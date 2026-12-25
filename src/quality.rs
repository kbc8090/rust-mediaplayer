//! Changing an online video's quality while it plays: the mpv side (the button and
//! its menu are in online.rs / menus.rs).
//!
//! The quality playing goes on until the new one is ready to take over, and the
//! sound isn't touched. A video stream can only be started at one of its key frames
//! (every 2-5 s; each picture between them is built on the one before), so:
//!
//! 1. A second mpv, without a window or sound, opens the new stream and finds a key
//!    frame a few seconds ahead of what's playing (`find_key_frame`).
//! 2. The new stream is added to the main mpv from that key frame on, with nothing
//!    before it (`joined_at`), and not shown yet.
//! 3. Just before the sound gets there, mpv is switched over to it. The last
//!    picture stays up while the new stream's data arrives (some 0.15-0.4 s).
//!
//! Simply adding the stream and showing it (as this did at first) is what mpv
//! offers, but mpv reads a stream added while playing from the *start of the
//! video*, and decodes its way to where the sound is by now: 25-30 s for Kyle, and
//! never for a 4K stream his PC decodes about as fast as it plays.
//!
//! Such a stream has no picture before its key frame, so the whole stream is added
//! as well once it's showing, and takes over at the first jump back. That way (with
//! a jump to the current moment) is also used while paused, and when no key frame
//! was found: mpv reads from the right place after a jump, but the sound waits for
//! the picture.

use crate::heavy::switch_to;
use crate::mpv_link::{Picture, Snapshot};
use crate::online::LinkInfo;
use libmpv2::events::Event;
use libmpv2::Mpv;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How far ahead the first key frame is looked for, and how much further each time
/// the one found is too near, in seconds
const LOOK_AHEAD: f64 = 3.0;
const LOOK_STEP: f64 = 2.0;
/// A key frame further away than this isn't waited for (after a jump back, say:
/// a nearer one is looked for instead)
const TOO_FAR: f64 = 25.0;

/// A key frame of the new stream, found by the second mpv
#[derive(Clone, Copy, Debug, PartialEq)]
struct KeyFrame {
    /// When it's shown, in the video's time
    at: f64,
    /// What the stream itself counts from (not 0 on some sites)
    start: f64,
    /// How long before it mpv is switched over, in seconds (`lead_for`)
    lead: f64,
    size: (i64, i64),
    fps: f64,
    /// The stream is VP9 (for a joined one, mpv says "rawvideo": the part before it)
    vp9: bool,
}

impl KeyFrame {
    /// The stream's format, for `switch_to` (None: nothing special, as mpv says)
    fn codec(&self) -> Option<&'static str> {
        self.vp9.then_some("vp9")
    }
}

/// The second mpv at work
struct Look {
    cancel: AtomicBool,
    /// None: still looking; Some(None): nothing found
    found: Mutex<Option<Option<KeyFrame>>>,
}

/// A stream added from a key frame on
#[derive(Clone)]
struct Joined {
    /// Its address in mpv, see `joined_at`
    edl: String,
    /// The stream's own address
    url: String,
    key: KeyFrame,
}

enum Stage {
    /// Nothing going on
    Idle,
    Looking(Arc<Look>),
    /// Added (or being added), until the sound is nearly at the key frame
    Waiting { j: Joined, since: Instant },
    /// Switched over: the last picture is up until the first new one
    Starting { since: Instant },
    /// The whole stream is being added, then shown with a jump
    Whole { since: Instant },
}

pub(crate) struct Switcher {
    stage: Stage,
    /// The one picked, until it's showing
    want: Option<Picture>,
    /// The stream playing (or starting) was added from a key frame on
    joined: Option<Joined>,
    /// What was playing before mpv was switched over, until the new one shows: its
    /// track (None: only the sound), and `joined` then. Gone back to if the new one
    /// doesn't open after all.
    before: Option<(Option<i64>, Option<Joined>)>,
    /// Where a jump was going that only the whole stream can show, until that's there
    jump: Option<f64>,
    /// The picture showing, as `Snapshot::picture` has it
    shown: Option<String>,
    /// Times a key frame was looked for, for this pick
    looks: u32,
    /// Counts the picks that couldn't be shown (for the player to say so)
    failures: u32,
    /// mpv has been told to forget the track picked when the file ends
    keeps_vid: bool,
}

impl Switcher {
    pub(crate) fn new() -> Self {
        Self { stage: Stage::Idle, want: None, joined: None, before: None, jump: None, shown: None, looks: 0, failures: 0, keeps_vid: false }
    }

    /// Another file is being opened
    pub(crate) fn reset(&mut self) {
        self.stop_looking();
        *self = Self { failures: self.failures, ..Self::new() };
    }

    fn stop_looking(&mut self) {
        if let Stage::Looking(l) = &self.stage {
            l.cancel.store(true, Ordering::Relaxed);
        }
        self.stage = Stage::Idle;
    }

    /// A quality picked: `tick` does the rest
    pub(crate) fn pick(&mut self, m: &Mpv, p: Picture) {
        if !self.keeps_vid {
            // (mpv would keep the track picked for the files after this one: a
            // setting of the file's own is undone as it ends)
            let now = m.get_property::<String>("vid").unwrap_or_else(|_| "auto".to_owned());
            let _ = m.set_property("file-local-options/vid", now.as_str());
            self.keeps_vid = true;
        }
        self.stop_looking();
        self.looks = 0;
        self.jump = None;
        self.want = Some(p);
    }

    /// Before a jump to `to` (None: somewhere): a stream without anything before
    /// its key frame is replaced by the whole one
    pub(crate) fn before_jump(&mut self, m: &Mpv, to: Option<f64>) {
        self.jump = None;
        let Some(j) = &self.joined else { return };
        if to.is_some_and(|t| t > j.key.at) {
            return;
        }
        if let Some(id) = track(m, &j.url) {
            switch_to(m, Some(id), None);
            self.joined = None;
            return;
        }
        // Not added yet (only just switched over): mpv will land on the key frame
        // instead, the first picture there is. The jump is made once it's there.
        self.jump = to;
        self.want.get_or_insert(Picture::Stream(j.url.clone()));
        if !matches!(self.stage, Stage::Whole { .. }) {
            self.whole(m);
        }
    }

    /// Where to go on from with another track: where the sound is, or a jump was going
    fn here(&mut self, m: &Mpv, s: &Snapshot) -> f64 {
        self.jump.take().or_else(|| m.get_property("time-pos").ok()).unwrap_or(s.time_pos)
    }

    /// Ten times a second, or sooner if this asks for it (how long until the next)
    pub(crate) fn tick(&mut self, m: &Mpv, s: &mut Snapshot, info: Option<&Arc<LinkInfo>>, wake: impl Fn() + Send + 'static) -> Option<Duration> {
        if !crate::online::is_url(&s.path) {
            return None;
        }
        let next = self.step(m, s, info, wake);
        s.picture.clone_from(&self.shown);
        s.picture_failures = self.failures;
        next
    }

    fn step(&mut self, m: &Mpv, s: &Snapshot, info: Option<&Arc<LinkInfo>>, wake: impl Fn() + Send + 'static) -> Option<Duration> {
        // The picture mpv is on (one that's starting isn't showing yet)
        let playing = m.get_property::<i64>("current-tracks/video/id").ok();
        let on = playing.map(|_| m.get_property::<String>("current-tracks/video/external-filename").unwrap_or_default());
        if !matches!(self.stage, Stage::Starting { .. } | Stage::Whole { .. }) {
            self.shown = match (&self.joined, &on) {
                (Some(j), Some(on)) if *on == j.edl => Some(j.url.clone()),
                _ => on,
            };
        }
        // Jumped to before the key frame (Repeat, for one): the whole stream
        if let (Some(j), Stage::Idle, None) = (&self.joined, &self.stage, &self.want) {
            if s.time_pos < j.key.at - 0.3 {
                self.want = Some(Picture::Stream(j.url.clone()));
                self.whole(m);
            }
        }
        let want = self.want.clone()?;
        let Picture::Stream(url) = &want else {
            // Only the sound, or the link's own picture: at once
            match want {
                Picture::Own => {
                    if let Some(id) = track(m, "") {
                        switch_to(m, Some(id), None);
                    }
                }
                _ => {
                    switch_to(m, None, None);
                }
            }
            self.joined = None;
            self.done(m, &want);
            return None;
        };
        let speed = m.get_property::<f64>("speed").unwrap_or(1.0).max(0.01);
        match &self.stage {
            Stage::Idle if self.shown.as_ref() == Some(url) => self.done(m, &want),
            // (paused: nothing plays on meanwhile, and no sound to interrupt)
            Stage::Idle | Stage::Looking(_) | Stage::Waiting { .. } if s.paused || s.eof => self.whole(m),
            Stage::Idle => self.look(m, s, url, speed, info, wake),
            Stage::Looking(l) => {
                let found = *l.found.lock().unwrap_or_else(|e| e.into_inner());
                match found {
                    None => {}
                    Some(None) => self.whole(m),
                    Some(Some(key)) if !in_reach(key.at - s.time_pos) => self.look(m, s, url, speed, info, wake),
                    Some(Some(key)) => {
                        let j = Joined { edl: joined_at(url, &key), url: url.clone(), key };
                        // ("async": this thread, and anything pressed meanwhile,
                        // doesn't wait for it to open)
                        let _ = m.command("async", &["video-add", &j.edl, "auto"]);
                        self.stage = Stage::Waiting { j, since: Instant::now() };
                    }
                }
            }
            Stage::Waiting { j, since } => {
                let Some(wait) = switch_in(j.key.at - s.time_pos, speed, j.key.lead) else {
                    self.look(m, s, url, speed, info, wake);
                    return None;
                };
                let Some(id) = track(m, &j.edl) else {
                    if since.elapsed() > Duration::from_secs(10) {
                        self.whole(m);
                    }
                    return None;
                };
                if wait > 0.01 {
                    return Some(Duration::from_secs_f64(wait.min(1.0)));
                }
                switch_to(m, Some(id), j.key.codec());
                let joined = self.joined.replace(j.clone());
                // (another one picked before the last had shown: still what was
                // playing before that)
                self.before.get_or_insert((playing, joined));
                self.stage = Stage::Starting { since: Instant::now() };
            }
            Stage::Starting { since } => {
                let Some(key) = self.joined.as_ref().map(|j| j.key) else {
                    // (a jump meanwhile: the whole stream took over)
                    self.done(m, &want);
                    return None;
                };
                if picture_showing(m) && s.time_pos >= key.at {
                    self.done(m, &want);
                } else if s.time_pos < key.at - 5.0 || (!s.paused && since.elapsed().as_secs_f64() > key.lead + 3.0) {
                    // (jumped back, or it's so late that mpv may never catch up)
                    self.whole(m);
                }
            }
            Stage::Whole { since } => {
                if let Some(id) = track(m, url) {
                    let at = self.here(m, s);
                    switch_to(m, Some(id), None);
                    let _ = m.command("seek", &[&format!("{at:.3}"), "absolute+exact"]);
                    self.joined = None;
                    self.done(m, &want);
                } else if since.elapsed() > Duration::from_secs(8) {
                    // It doesn't open: stay with what's playing, or was before mpv
                    // was switched over (with a jump to now: mpv would read a stream
                    // added while playing from its start)
                    self.want = None;
                    self.stage = Stage::Idle;
                    self.failures += 1;
                    if let Some((id, joined)) = self.before.take() {
                        let codec = joined.as_ref().and_then(|j| j.key.codec());
                        self.joined = joined;
                        if let Some(id) = id {
                            let at = self.here(m, s);
                            switch_to(m, Some(id), codec);
                            let _ = m.command("seek", &[&format!("{at:.3}"), "absolute+exact"]);
                        } else {
                            switch_to(m, None, None);
                        }
                    }
                    self.jump = None;
                }
            }
        }
        None
    }

    /// Look for a key frame ahead
    fn look(&mut self, m: &Mpv, s: &Snapshot, url: &str, speed: f64, info: Option<&Arc<LinkInfo>>, wake: impl Fn() + Send + 'static) {
        self.stop_looking();
        self.looks += 1;
        if self.looks > 5 {
            self.whole(m);
            return;
        }
        let look = Arc::new(Look { cancel: AtomicBool::new(false), found: Mutex::new(None) });
        let ask = Ask {
            url: url.to_owned(),
            at: s.time_pos,
            since: Instant::now(),
            speed,
            length: s.duration,
            user_agent: info.and_then(|i| i.user_agent.clone()),
            headers: info.map(|i| i.headers.clone()).unwrap_or_default(),
            settings: SITE_SETTINGS.iter().filter_map(|k| Some((*k, m.get_property::<String>(k).ok().filter(|v| !v.is_empty())?))).collect(),
        };
        let l = look.clone();
        let started = std::thread::Builder::new().name("key-frame".into()).spawn(move || {
            let found = find_key_frame(&ask, &l.cancel);
            *l.found.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
            wake();
        });
        match started {
            Ok(_) => self.stage = Stage::Looking(look),
            Err(_) => self.whole(m),
        }
    }

    /// Show the whole stream, with a jump to where the sound is
    fn whole(&mut self, m: &Mpv) {
        self.stop_looking();
        if let Some(Picture::Stream(url)) = &self.want {
            if track(m, url).is_none() {
                let _ = m.command("async", &["video-add", url, "auto"]);
            }
        }
        self.stage = Stage::Whole { since: Instant::now() };
    }

    /// The one picked is showing: let go of the others (each has its own connection
    /// and read-ahead), and have the whole stream at hand for a jump back
    fn done(&mut self, m: &Mpv, now: &Picture) {
        self.want = None;
        self.before = None;
        self.jump = None;
        self.stage = Stage::Idle;
        self.shown = match now {
            Picture::Off => None,
            Picture::Own => Some(String::new()),
            Picture::Stream(url) => Some(url.clone()),
        };
        let edl = self.joined.as_ref().map(|j| j.edl.as_str());
        let url = self.shown.as_deref();
        for (id, name) in tracks(m) {
            if !name.is_empty() && Some(name.as_str()) != edl && Some(name.as_str()) != url {
                let _ = m.command("video-remove", &[&id.to_string()]);
            }
        }
        if let (Some(_), Some(url)) = (edl, url) {
            if track(m, url).is_none() {
                let _ = m.command("async", &["video-add", url, "auto"]);
            }
        }
    }
}

/// Whether a key frame this far ahead can still be waited for, in seconds of the
/// video. (Down to the last moment: at 0.25x, mpv is only switched over 0.03 s
/// before it.)
fn in_reach(ahead: f64) -> bool {
    ahead > 0.0 && ahead < TOO_FAR
}

/// How long until mpv is to be switched over, in seconds, for a key frame this far
/// ahead in the video (None: it's not one to wait for)
fn switch_in(ahead: f64, speed: f64, lead: f64) -> Option<f64> {
    in_reach(ahead).then(|| ahead / speed - lead)
}

/// Whether the track mpv was switched to has shown a picture. Worked out from the
/// pictures shown, so mpv has it only then. (Not "video-params": the size is known
/// before anything is decoded, the rest once something is. A PC that can't catch up
/// decodes on and on without showing any of it.)
pub(crate) fn picture_showing(m: &Mpv) -> bool {
    m.get_property::<f64>("estimated-vf-fps").is_ok()
}

/// The file's picture tracks: mpv's number, and the address of one added while
/// playing ("" for the file's own)
fn tracks(m: &Mpv) -> Vec<(i64, String)> {
    let count = m.get_property::<i64>("track-list/count").unwrap_or(0);
    (0..count)
        .filter(|i| m.get_property::<String>(&format!("track-list/{i}/type")).is_ok_and(|t| t == "video"))
        .filter_map(|i| {
            let id = m.get_property::<i64>(&format!("track-list/{i}/id")).ok()?;
            Some((id, m.get_property::<String>(&format!("track-list/{i}/external-filename")).unwrap_or_default()))
        })
        .collect()
}

fn track(m: &Mpv, name: &str) -> Option<i64> {
    tracks(m).into_iter().find(|(_, n)| n == name).map(|(id, _)| id)
}

/// The stream from the key frame on, as an mpv edit list. mpv reads a stream added
/// while playing from its beginning (see the top): with nothing before the key
/// frame, that is the key frame. The "nothing" is a video of no pictures at all,
/// just the first line of a Y4M file: mpv takes the track's size and frame rate
/// from the first part. (5 ms past the key frame: a hair before it, and mpv would
/// start from the one before.)
fn joined_at(url: &str, k: &KeyFrame) -> String {
    let nothing = format!("memory://YUV4MPEG2 W{} H{} F{}:1000 C420\n", k.size.0, k.size.1, (k.fps * 1000.0).round());
    let part = |s: &str| format!("%{}%{s}", s.len());
    format!("edl://!no_chapters;{},start=0,length={:.3};{},start={:.3}", part(&nothing), k.at + 0.005, part(url), k.start + k.at + 0.005)
}

/// What the second mpv needs to know
struct Ask {
    url: String,
    /// What was playing, when, and how fast
    at: f64,
    since: Instant,
    speed: f64,
    length: f64,
    user_agent: Option<String>,
    headers: Vec<String>,
    /// The main mpv's settings for the site (`SITE_SETTINGS`)
    settings: Vec<(&'static str, String)>,
}

/// What mpv's yt-dlp script sets for the link playing, besides the headers: how
/// much to ask for at a time (YouTube slows down requests for a whole file; mpv
/// has its own setting for each of its two ways to fetch), a proxy and cookies
const SITE_SETTINGS: [&str; 5] = ["stream-lavf-o", "curl-max-request-size", "http-proxy", "cookies", "cookies-file"];

impl Ask {
    fn now(&self) -> f64 {
        self.at + self.since.elapsed().as_secs_f64() * self.speed
    }
}

/// A key frame far enough ahead that the new stream can be opened before the sound
/// gets there
fn find_key_frame(a: &Ask, cancel: &AtomicBool) -> Option<KeyFrame> {
    let m = Mpv::with_initializer(|init| {
        for (k, v) in [
            ("vo", "null"),
            ("ao", "null"),
            ("aid", "no"),
            ("sid", "no"),
            ("pause", "yes"),
            ("keep-open", "yes"),
            // A jump lands on the key frame, and shows (decodes) only that
            ("hr-seek", "no"),
            ("hwdec", "no"),
            ("vd-lavc-threads", "2"),
            // Each jump is really made over the network: it's timed
            ("cache", "no"),
            ("demuxer-seekable-cache", "no"),
            ("demuxer-max-bytes", "4MiB"),
            ("demuxer-max-back-bytes", "0"),
            ("osc", "no"),
            ("load-scripts", "no"),
            ("ytdl", "no"),
        ] {
            let _ = init.set_property(k, v);
        }
        Ok(())
    })
    .ok()?;
    if let Some(ua) = &a.user_agent {
        let _ = m.set_property("user-agent", ua.as_str());
    }
    for h in &a.headers {
        let _ = m.command("change-list", &["http-header-fields", "append", h]);
    }
    for (name, value) in &a.settings {
        let _ = m.set_property(name, value.as_str());
    }
    let mut aim = a.at + LOOK_AHEAD * a.speed;
    let _ = m.set_property("start", format!("{aim:.3}").as_str());
    let t = Instant::now();
    m.command("loadfile", &[&a.url]).ok()?;
    landed(&m, cancel)?;
    let opening = t.elapsed().as_secs_f64();
    let mut jump = opening;
    loop {
        let at = m.get_property::<f64>("time-pos").ok()?;
        // Too near: opening the stream in the main mpv takes about as long as here
        let soonest = a.now() + (opening * 1.3 + jump * 1.3 + 0.4) * a.speed;
        let near = at < soonest;
        if near {
            aim = aim.max(soonest) + LOOK_STEP * a.speed;
        } else {
            aim = at + 0.01;
        }
        if aim > a.length - 1.0 || aim - a.now() > TOO_FAR {
            return None;
        }
        // (the right one is jumped to once more, for how long that takes)
        let t = Instant::now();
        m.command("seek", &[&format!("{aim:.3}"), "absolute+keyframes"]).ok()?;
        landed(&m, cancel)?;
        jump = t.elapsed().as_secs_f64();
        if !near {
            let size = (m.get_property("video-params/w").ok()?, m.get_property("video-params/h").ok()?);
            let fps = m.get_property::<f64>("container-fps").ok().filter(|f| *f > 0.0).unwrap_or(30.0);
            return Some(KeyFrame {
                at,
                start: m.get_property::<f64>("demuxer-start-time").unwrap_or(0.0),
                lead: lead_for(jump, size, fps),
                size,
                fps,
                vp9: m.get_property::<String>("current-tracks/video/codec").is_ok_and(|c| c == "vp9"),
            });
        }
    }
}

/// How long before the key frame to switch over, from how long a jump to it took.
/// The last picture is held for about this long, so no longer than needed: too
/// late, and mpv has to decode the pictures it missed to catch up, which only a
/// stream near what the PC can manage is slow at. (Measured with libmpv, 80 ms too
/// late: 1440p was held 0.12 s and in step at once; 4K on one core 0.44 s, against
/// 0.26 s with time to spare.)
fn lead_for(jump: f64, size: (i64, i64), fps: f64) -> f64 {
    let heavy = (size.0 * size.1) as f64 * fps > 2560.0 * 1440.0 * 31.0;
    if heavy { (jump * 1.3 + 0.1).clamp(0.25, 1.5) } else { (jump * 1.1 + 0.03).clamp(0.08, 1.5) }
}

/// Wait until the second mpv shows where it was sent (None: it can't, or it isn't
/// needed any more)
fn landed(m: &Mpv, cancel: &AtomicBool) -> Option<()> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) && !cancel.load(Ordering::Relaxed) {
        match m.wait_event(0.1) {
            Some(Ok(Event::PlaybackRestart)) => return Some(()),
            Some(Ok(Event::EndFile(_) | Event::Shutdown) | Err(_)) => return None,
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_stream() {
        let k = KeyFrame { at: 125.0, start: 10.0, lead: 0.4, size: (3840, 2160), fps: 59.94, vp9: true };
        assert_eq!(
            joined_at("https://x/a;b,c", &k),
            "edl://!no_chapters;%48%memory://YUV4MPEG2 W3840 H2160 F59940:1000 C420\n,start=0,length=125.005;%15%https://x/a;b,c,start=135.005"
        );
    }

    /// Only a stream the PC may barely manage gets time to spare
    #[test]
    fn switched_in_time() {
        let near = |a: f64, b: f64| (a - b).abs() < 0.001;
        assert!(near(lead_for(0.1, (2560, 1440), 30.0), 0.14));
        assert!(near(lead_for(0.1, (1920, 1080), 60.0), 0.25));
        assert!(near(lead_for(0.2, (3840, 2160), 30.0), 0.36));
        assert!(near(lead_for(0.0, (640, 360), 30.0), 0.08) && near(lead_for(9.0, (640, 360), 30.0), 1.5));
    }

    #[test]
    fn key_frames_in_reach() {
        assert!(in_reach(3.0) && in_reach(0.3));
        assert!(!in_reach(-0.1) && !in_reach(0.0) && !in_reach(60.0));
    }

    /// The moment to switch isn't missed at any speed in the menu, by a tick that
    /// comes a little late either
    #[test]
    fn switched_at_every_speed() {
        for (speed, _) in crate::SPEEDS {
            for lead in [0.08, 0.14, 0.36, 1.5] {
                let mut ahead = 4.0 * speed;
                loop {
                    let wait = switch_in(ahead, speed, lead).unwrap_or_else(|| panic!("missed at {speed}x, {lead} s before"));
                    if wait <= 0.01 {
                        break;
                    }
                    ahead -= (wait.min(0.1) + 0.06) * speed;
                }
            }
        }
    }

    /// A small video written out in its address: `frames` pictures, 25 a second
    /// (these tests run the real mpv, without a window or sound)
    fn video(frames: usize) -> String {
        format!("memory://YUV4MPEG2 W16 H16 F25:1 C420\n{}", format!("FRAME\n{}", "a".repeat(384)).repeat(frames))
    }

    fn mpv_playing(url: &str) -> Mpv {
        let m = Mpv::with_initializer(|init| {
            for (k, v) in [("vo", "null"), ("ao", "null"), ("keep-open", "yes"), ("load-scripts", "no"), ("ytdl", "no")] {
                init.set_property(k, v)?;
            }
            Ok(())
        })
        .unwrap();
        m.command("loadfile", &[url]).unwrap();
        landed(&m, &AtomicBool::new(false)).expect("the test video plays");
        m
    }

    fn within_a_second(what: impl Fn() -> bool) -> bool {
        (0..20).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            what()
        })
    }

    /// mpv knows a track's size before it has any picture of it
    #[test]
    fn showing_only_with_a_picture() {
        let m = mpv_playing(&video(250));
        assert!(within_a_second(|| picture_showing(&m)));
        m.command("video-add", &[&video(0), "select"]).unwrap();
        assert!(!within_a_second(|| picture_showing(&m)), "no picture in it, but counted as showing");
    }

    /// A quality that doesn't open after mpv was switched over: back to the one before
    #[test]
    fn back_to_the_old_one() {
        let m = mpv_playing(&video(250));
        let key = KeyFrame { at: 5.0, start: 0.0, lead: 0.1, size: (16, 16), fps: 25.0, vp9: false };
        let j = Joined { edl: video(0), url: "http://127.0.0.1:1/gone".to_owned(), key };
        m.command("video-add", &[&j.edl, "auto"]).unwrap();
        let mut q = Switcher::new();
        q.want = Some(Picture::Stream(j.url.clone()));
        q.stage = Stage::Waiting { j, since: Instant::now() };
        let s = Snapshot { time_pos: 4.92, duration: 10.0, ..Snapshot::default() };
        q.step(&m, &s, None, || {});
        assert_eq!(m.get_property::<i64>("vid").unwrap(), 2, "switched over");
        q.stage = Stage::Whole { since: Instant::now() - Duration::from_secs(9) };
        q.step(&m, &s, None, || {});
        assert_eq!(q.failures, 1);
        assert_eq!(m.get_property::<i64>("vid").unwrap(), 1, "back to the old one");
        assert!(q.joined.is_none());
    }

    /// Jumping back just as mpv is switched over, before the whole stream is there
    #[test]
    fn a_jump_back_while_switching() {
        let m = mpv_playing(&video(250));
        m.set_property("time-pos", 4.7).unwrap();
        let key = KeyFrame { at: 5.0, start: 0.0, lead: 0.1, size: (16, 16), fps: 25.0, vp9: false };
        let url = video(250);
        let j = Joined { edl: joined_at(&url, &key), url: url.clone(), key };
        m.command("video-add", &[&j.edl, "auto"]).unwrap();
        let mut q = Switcher::new();
        q.want = Some(Picture::Stream(url));
        q.stage = Stage::Waiting { j, since: Instant::now() };
        let tick = |q: &mut Switcher| {
            std::thread::sleep(Duration::from_millis(20));
            let time_pos = m.get_property("time-pos").unwrap();
            q.step(&m, &Snapshot { time_pos, duration: 10.0, ..Snapshot::default() }, None, || {});
        };
        while !matches!(q.stage, Stage::Starting { .. }) {
            tick(&mut q);
        }
        q.before_jump(&m, Some(1.0));
        m.set_property("time-pos", 1.0).unwrap();
        for _ in 0..50 {
            tick(&mut q);
        }
        let at = m.get_property::<f64>("time-pos").unwrap();
        assert!((1.0..3.0).contains(&at), "jumped to 1 s, but at {at}");
        assert!(picture_showing(&m) && q.want.is_none());
    }

    /// A link that opened in another format: its VP9 stream is decoded in strips, with
    /// pictures ready ahead, from its first picture on; and what's not VP9 isn't
    #[test]
    fn a_picked_quality_is_decoded_its_own_way() {
        let m = mpv_playing(&video(250));
        let vp9 = std::env::temp_dir().join(format!("rmp-test-quality-{}.webm", std::process::id()));
        std::fs::write(&vp9, include_bytes!("../assets/test/vp9.webm")).unwrap();
        let url = vp9.to_string_lossy().into_owned();
        let how = || (m.get_property::<String>("vd-lavc-o").unwrap().contains("thread_type=slice"), m.get_property::<String>("vd-queue-enable").unwrap());
        assert_eq!(how(), (false, "no".into()));
        m.command("video-add", &[&url, "auto"]).unwrap();
        let mut q = Switcher::new();
        q.want = Some(Picture::Stream(url.clone()));
        q.stage = Stage::Whole { since: Instant::now() };
        let s = Snapshot { time_pos: 0.1, duration: 10.0, ..Snapshot::default() };
        q.step(&m, &s, None, || {});
        assert_eq!((m.get_property::<i64>("vid").unwrap(), how()), (2, (true, "yes".into())));
        q.want = Some(Picture::Own);
        q.step(&m, &s, None, || {});
        assert_eq!((m.get_property::<i64>("vid").unwrap(), how().0), (1, false));
        // (with no sound either there's nothing at all for a moment: it goes on all the same)
        assert!(within_a_second(|| picture_showing(&m)));
        assert_eq!((m.get_property::<bool>("eof-reached").unwrap(), m.get_property::<bool>("pause").unwrap()), (false, false));

        // From a key frame on: mpv calls that "rawvideo", whatever it is
        let m = mpv_playing(&video(250));
        let how = || (m.get_property::<String>("vd-lavc-o").unwrap().contains("thread_type=slice"), m.get_property::<String>("vd-queue-enable").unwrap());
        let at = m.get_property::<f64>("time-pos").unwrap() + 0.5;
        let key = KeyFrame { at, start: -at, lead: 0.2, size: (64, 64), fps: 25.0, vp9: true };
        let j = Joined { edl: joined_at(&url, &key), url: url.clone(), key };
        m.command("video-add", &[&j.edl, "auto"]).unwrap();
        let mut q = Switcher::new();
        q.want = Some(Picture::Stream(url));
        q.stage = Stage::Waiting { j, since: Instant::now() };
        q.step(&m, &Snapshot { time_pos: at - 0.2, duration: 10.0, ..Snapshot::default() }, None, || {});
        assert_eq!((m.get_property::<i64>("vid").unwrap(), how()), (2, (true, "yes".into())));
        assert!(within_a_second(|| picture_showing(&m)));
        // It's no use after all: back to the one before, in its own way too
        q.stage = Stage::Whole { since: Instant::now().checked_sub(Duration::from_secs(9)).unwrap() };
        q.want = Some(Picture::Stream("gone".to_owned()));
        q.step(&m, &s, None, || {});
        assert_eq!((m.get_property::<i64>("vid").unwrap(), how().0), (1, false));
        let _ = std::fs::remove_file(vp9);
    }
}
