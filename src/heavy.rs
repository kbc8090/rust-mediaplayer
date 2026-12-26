//! A smoother start for videos an older PC only just keeps up with (4K at 60 fps).
//!
//! mpv starts the sound and the clock as soon as the first picture is decoded. Drawing
//! that one takes much longer than the ones after it (the graphics driver prepares its
//! programs and textures), so the video began behind, and dropped pictures to catch up
//! while its decoder was still getting going. So for these videos mpv waits, paused,
//! until the first picture is drawn, and decodes a few pictures ahead all along.
//! Measured with 4K60 VP9 on 4 cores, 0.1-0.2 s for the first drawing: 6-49 pictures
//! dropped at the start before, 0-1 now; it moves 0.1-0.2 s later.
//!
//! They also wait until those pictures ahead are there (Kyle's clip: six pictures of
//! 400-900 KB in its first second, the others 20). Moving as soon as the first one was
//! drawn, it dropped 5-8 of the first 60, on any PC that decodes it only just in time;
//! with the reserve 1-2. A fast PC fills it at once, a slow one waits 0.15 s longer.
//! Without sound none is left out at all (there's nothing to keep up with: a late picture
//! just shows late), unless the PC is so slow that it would play in slow motion. And
//! everything else keeps out of the way of such a video: the seek bar's thumbnails open it
//! only when the seek bar is hovered (their decoder, 1.2 s into the video, cost 4-8 more),
//! and the controls are redrawn with its pictures, not in between (a PC that only just
//! manages: 6-8 dropped instead of 13-18).
//!
//! Videos without sound, or whose sound starts later (clips the player saved before
//! 24 Dec 2026), wait for it too: with sound, starting that takes long enough to hide a
//! slow first drawing, but here the clock runs at once, and a player just started
//! dropped 9 pictures for a drawing of 0.15 s (the same file was fine in a playlist:
//! only the first drawing is slow). Waiting costs these nothing: their first picture
//! shows as soon as before. A normal video would start 0.2 s later, so it doesn't wait.
//!
//! What counts is the first *new* picture: as mpv closes the video before, it has that
//! one's last picture drawn again, 10 ms before the new one's first (`waiting`).
//!
//! Every other video, and links, start as they always did. A VP9 link is decoded another
//! way, though (`in_strips`), and 12 pictures ahead too. Decided again for every quality
//! picked (`switch_to`).
//!
//! While it plays, a heavy video (links too) has busy moments that take longer to decode
//! than to show: Kyle's 4K60 link, twice its usual bitrate whenever much moves. So once it
//! plays, up to a second of pictures is kept ready instead of 12, as far as there's memory
//! (`stock`, `Pace::grow`), filled in the calmer moments. And when they do run out, the late pictures
//! show (`Late`). mpv leaves out every picture that's late, all but ten a second. That's
//! right when showing them takes too long; when decoding does, they're decoded already:
//! nothing is gained, a PC a few percent too slow showed 11 of 60, and the picture was as
//! far behind the sound either way. (A picture that takes half a second to draw, though:
//! shown one and all, they were 5 s behind the sound after 6. So only with none waiting.)
//! Measured with bursts 15% too heavy, of 3 and 6 s: 770
//! dropped before; 89 with 40 pictures ready, none with 60; none with 12 and the late ones
//! shown (0.4 s behind the sound at worst, made up for after).
//!
//! From 0.2 s behind, the decoder is also told to skip pictures that no other one is built
//! on: H.264 and HEVC have some (measured far too heavy: 1.4 s behind after 4 s instead of
//! 2.5). VP9 and AV1 have none it can skip, so on a PC far too slow for one of those the
//! picture gets ever later, whatever mpv does with it: only a lower quality helps.

use libmpv2::Mpv;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Pictures a second times their size, from which a video counts as heavy: 4K from
/// 48 fps on, not 4K at 30 or 1440p at 60
const HEAVY: f64 = 300e6;

/// How much further mpv has read into the sound than into the picture as a video starts,
/// in seconds, from which the sound starts late (0.4 at most when they start together)
const LATE: f64 = 0.6;

/// Pictures decoded ahead (12 MB each at 4K, twice that in 10 bits), and at most this much
const AHEAD_PICTURES: usize = 12;
const AHEAD_BYTES: u64 = 192 << 20;

/// FFmpeg's option for that (see `in_strips`)
const STRIPS: &str = "thread_type=slice";

/// And while it plays, if there's memory for them: a second's worth ("vd-queue-max-secs"),
/// up to 120 fps
const MOST_PICTURES: i64 = 120;

/// Later than this at two looks (0.1 s apart), pictures count as late; and as on time
/// again below that
const BEHIND: f64 = 0.05;
const ON_TIME: f64 = 0.02;
/// Later than this, those that no other picture is built on aren't decoded at all
const TOO_LATE: f64 = 0.2;

/// Not drawn this long after its first picture was ready (the window is minimized): it
/// starts anyway
const UNDRAWN: Duration = Duration::from_millis(500);
/// And whatever happens, it doesn't wait longer than this
const LONGEST: Duration = Duration::from_secs(3);

/// Drawn, but its decoder isn't as far ahead as it can be: it waits for that, this long
/// at most, and not once the decoder hasn't got any further for a while (it can't: fewer
/// pictures fit in memory, or the video is that short)
const RESERVE_LIMIT: Duration = Duration::from_millis(400);
const STUCK: Duration = Duration::from_millis(100);

/// How long a video gets before other files are read, from its opening: a heavy one more
const SETTLED: Duration = Duration::from_millis(500);
const HEAD_START: Duration = Duration::from_secs(2);
/// And this long to open at all (a hard disk that slept)
const OPENING: Duration = Duration::from_secs(10);

/// The window's thread is having mpv draw a picture that's waited for; how many of those
/// it has drawn; one is waited for; and it's there by now
static DRAWING: AtomicBool = AtomicBool::new(false);
static DRAWN: AtomicU32 = AtomicU32::new(0);
static WAITING: AtomicBool = AtomicBool::new(false);
static THERE: AtomicBool = AtomicBool::new(false);
/// mpv is going from one of a link's pictures to another without a decoder for a moment
/// (see `switch_to`): one of these
static BETWEEN: AtomicU32 = AtomicU32::new(NOT_BETWEEN);
const NOT_BETWEEN: u32 = 0;
const LEFT: u32 = 1;
/// The black in between has been hidden: the next picture is the new one's
const BLACK: u32 = 2;

/// (`w`, `h`, `fps`: 0 while not known)
pub fn is_heavy(w: i64, h: i64, fps: f64) -> bool {
    // (a file that doesn't say its frame rate: it may well be 60)
    let fps = if fps > 0.0 { fps } else { 60.0 };
    w.max(0) as f64 * h.max(0) as f64 * fps >= HEAVY
}

/// Whether a video waits for its first picture to be drawn, and this may be it. `again`:
/// mpv only wants what it showed last drawn again. As it closes the video before, it does
/// that twice, the second time 10 ms before the new one's first picture.
pub fn waiting(again: bool) -> bool {
    WAITING.load(Ordering::SeqCst) && (!again || THERE.load(Ordering::SeqCst))
}

/// Whether what mpv has to draw isn't for showing: the black between two of a link's
/// pictures (`again`: as for `waiting`; the new one's first picture is none of those, nor
/// is one of the old one's that was still to be drawn)
pub fn between(again: bool) -> bool {
    if again {
        let _ = BETWEEN.compare_exchange(LEFT, BLACK, Ordering::SeqCst, Ordering::SeqCst);
        return BETWEEN.load(Ordering::SeqCst) != NOT_BETWEEN;
    }
    let _ = BETWEEN.compare_exchange(BLACK, NOT_BETWEEN, Ordering::SeqCst, Ordering::SeqCst);
    false
}

/// Lasts as long as mpv draws that picture
pub struct Drawing;

pub fn drawing() -> Drawing {
    DRAWING.store(true, Ordering::SeqCst);
    Drawing
}

impl Drop for Drawing {
    fn drop(&mut self) {
        DRAWN.fetch_add(1, Ordering::SeqCst);
        DRAWING.store(false, Ordering::SeqCst);
    }
}

/// A video held (paused) until its first picture is drawn
struct Held {
    since: Instant,
    /// When its first picture was ready to be drawn
    ready: Option<Instant>,
    /// `DRAWN` as it opened
    drawn: u32,
    /// Its decoder's reserve, if it has one to fill
    reserve: Option<Reserve>,
    /// It should play then. (Not if mpv was paused already: after a video's end, say,
    /// and the player's "play" for this one still has to come.)
    play: bool,
}

/// Pictures decoded ahead before a heavy video starts
struct Reserve {
    fps: f64,
    /// How far the decoder has read now, in seconds from the picture showing, and since when
    read: f64,
    since: Instant,
    /// Since when it's the only thing waited for
    waiting: Option<Instant>,
}

impl Reserve {
    fn new(fps: f64) -> Self {
        Self { fps, read: 0.0, since: Instant::now(), waiting: None }
    }

    /// Whether there's no use waiting for it any longer. `ahead`: how far the decoder has
    /// read now; `working`: how many pictures it works on at once, besides those done;
    /// `ready`: since when there's a first picture (it may have been at that one for long);
    /// `last`: nothing else is waited for.
    fn done(&mut self, ahead: f64, working: usize, ready: Option<Instant>, last: bool) -> bool {
        if ahead > self.read {
            (self.read, self.since) = (ahead, Instant::now());
        }
        if !last {
            return false;
        }
        let waiting = *self.waiting.get_or_insert_with(Instant::now);
        let full = ((AHEAD_PICTURES + working) as f64 - 0.5) / if self.fps > 0.0 { self.fps } else { 60.0 };
        self.read >= full || self.since.max(ready.unwrap_or(waiting)).elapsed() > STUCK || waiting.elapsed() > RESERVE_LIMIT
    }
}

#[derive(Default)]
struct Pace {
    /// More pictures are kept ready than the 12 of the start
    ready: Option<Ready>,
    late: Late,
    /// It was a heavy video at the last look
    heavy: bool,
}

struct Ready {
    /// This many at most now
    pictures: i64,
    /// Since the video was here
    from: f64,
    /// Where it was at the last look
    at: f64,
}

impl Pace {
    /// Ten more pictures may be ready with each second played, the video now being at `at`:
    /// how many, if that changes. All at once, the decoder would keep every core busy for
    /// a second as the video starts, or after a jump, and the drawing would wait for it
    /// (Kyle's clip dropped 7 pictures more).
    fn grow(&mut self, at: f64) -> Option<i64> {
        let r = self.ready.get_or_insert(Ready { pictures: 0, from: at, at });
        if !(-0.1..1.0).contains(&(at - r.at)) {
            r.from = at; // (it jumped)
        }
        r.at = at;
        let now = (AHEAD_PICTURES as i64 + ((at - r.from) * 10.0) as i64).clamp(AHEAD_PICTURES as i64, MOST_PICTURES);
        (std::mem::replace(&mut r.pictures, now) != now).then_some(now)
    }
}

/// Whether late pictures are left out (mpv's way) or shown
#[derive(Default)]
struct Late {
    /// They were late at the last look
    before: bool,
    /// They're shown: how late they were, and when that was
    shown: Option<(f64, Instant)>,
    /// And the decoder leaves out what it can (`TOO_LATE`)
    skipping: bool,
    /// Showing them didn't help: not again until they've been on time
    gave_up: bool,
}

impl Late {
    /// How late the picture is now, and how much of the video is decoded and waiting to be
    /// shown (both in seconds; None: not known): what mpv's "framedrop" is to be from now
    /// on, if that changes.
    ///
    /// With enough of them waiting, leaving some out makes up for a hitch at once, or for
    /// drawing that takes too long. With none, the decoder is what's slow, and those that
    /// come are shown, late or not. That ends when they're on time again; or enough are
    /// waiting; or they get no further towards it for a second (the decoder keeps up, but
    /// a 60 Hz screen shows no more pictures a second than the video has).
    ///
    /// Then what's waiting by now goes at once, 0.2 s of it, and the next ones show again
    /// while the decoder gets ahead once more. Meant to be so: in the player 0.6 s were made
    /// up for within 2.5 s of the busy part's end, at nearly full smoothness. (Tried: mpv's
    /// way until it's on time again, or for a second: 8-10 pictures a second meanwhile, and
    /// later. And showing them from the first one left out, 10 ms late, not from `BEHIND`: no
    /// more of them showed in the busy parts, 0.3-0.6 s behind instead of 0.06-0.15.)
    fn look(&mut self, late: f64, waiting: Option<f64>, now: Instant) -> Option<&'static str> {
        if late < ON_TIME {
            self.gave_up = false;
        }
        let enough = waiting.is_some_and(|w| w >= late);
        let Some((was, since)) = self.shown else {
            let before = std::mem::replace(&mut self.before, late > BEHIND);
            if !(before && self.before) || enough || self.gave_up {
                return None;
            }
            self.shown = Some((late, now));
            return Some("no");
        };
        // (a guess, that the decoder is what's slow, isn't to put the picture seconds behind)
        self.gave_up = waiting.is_none() && late > 1.0;
        if late >= ON_TIME && !enough && !self.gave_up {
            if late > TOO_LATE && !self.skipping {
                self.skipping = true;
                return Some("decoder");
            }
            if now.saturating_duration_since(since) < Duration::from_secs(1) {
                return None;
            }
            if (late - was).abs() > 0.01 {
                self.shown = Some((late, now));
                return None;
            }
        }
        (self.before, self.shown, self.skipping) = (false, None, false);
        Some("vo")
    }
}

/// Whether a silent video that shows every picture keeps up: a PC that can't at all isn't
/// to play it in slow motion
#[derive(Default)]
struct Unhurried {
    /// When it was last looked at, and where it was then (None: it wasn't moving)
    last: Option<(Instant, f64)>,
    /// For how long it has been watched, how far it went, and how far it should have
    took: f64,
    went: f64,
    due: f64,
    /// It was too slow for the second before too
    slow: bool,
}

impl Unhurried {
    /// `at`: where it is now. Whether it's too slow: for two seconds on end (one alone may
    /// be the hard disk). Where it jumped or began again (Repeat) says nothing.
    fn too_slow(&mut self, at: f64, moving: bool, speed: f64, now: Instant) -> bool {
        let Some((then, was)) = std::mem::replace(&mut self.last, moving.then_some((now, at))) else { return false };
        let (took, went) = (now.saturating_duration_since(then).as_secs_f64(), at - was);
        if !moving || went < 0.0 || went > took * speed + 0.5 {
            return false;
        }
        (self.took, self.went, self.due) = (self.took + took, self.went + went, self.due + took * speed);
        if self.took < 1.0 {
            return false;
        }
        let slow = self.went < 0.85 * self.due;
        (self.took, self.went, self.due) = (0.0, 0.0, 0.0);
        std::mem::replace(&mut self.slow, slow) && slow
    }
}

/// Whether every picture of a silent video can be shown: not if it has more a second than
/// the screen (120 fps on a TV played at half its speed). `hz`: as Windows rounds it
/// (59 is 59.94)
fn screen_keeps_up(fps: f64, hz: Option<f64>) -> bool {
    hz.is_none_or(|hz| fps <= (hz + 1.0) * 1.01)
}

/// How much of the video is waiting to be shown, in seconds, when its decoder has read
/// this far `ahead` and is `working` on so many pictures
fn ready(ahead: f64, working: usize, fps: f64) -> f64 {
    (ahead - working as f64 / if fps > 0.0 { fps } else { 60.0 }).max(0.0)
}

/// How many pictures the decoder works on at once
fn working_on(m: &Mpv) -> usize {
    if m.get_property::<String>("vd-lavc-o").is_ok_and(|o| o.contains(STRIPS)) {
        return 1;
    }
    let threads = match m.get_property::<i64>("vd-lavc-threads").unwrap_or(0) {
        // (mpv's own choice: one more than the processor has)
        0 => std::thread::available_parallelism().map_or(1, |n| n.get() + 1).min(16),
        n => n.max(1) as usize,
    };
    at_once(&m.get_property::<String>("current-tracks/video/codec").unwrap_or_default(), threads)
}

/// FFmpeg's own decoders: a picture for each thread. AV1's (dav1d) has several threads on
/// each: the square root of their number, rounded up, and one more it holds on to.
/// (Measured: 5 with 13 threads, 4 with 5.)
fn at_once(codec: &str, threads: usize) -> usize {
    if codec == "av1" { ((threads as f64).sqrt().ceil() as usize).min(8) + 1 } else { threads }
}

/// How long drawing one of mpv's pictures takes, in microseconds
static DRAW_TIME: AtomicU32 = AtomicU32::new(0);

pub fn drew(ms: f32) {
    DRAW_TIME.store((ms * 1000.0) as u32, Ordering::Relaxed);
}

/// Whether drawing a picture, in so many ms, leaves time to spare before the next one
fn draws_quickly(ms: f64, fps: f64) -> bool {
    ms < 800.0 / if fps > 0.0 { fps } else { 60.0 }
}

/// Shared by the thread that talks to mpv and the one that gets its events
#[derive(Default)]
pub struct Start {
    /// Gone on or back by one picture since it was asked for (it may not even be open yet)
    stepped: AtomicBool,
    held: Mutex<Option<Held>>,
    /// `DRAWN` as a video opened that isn't held, until it starts: held then if its sound
    /// turns out to start late
    watched: Mutex<Option<u32>>,
    /// The file that opened last, when, and whether it's a heavy video
    opened: Mutex<Option<(String, Instant, bool)>>,
    /// A silent heavy video of which every picture shows, as long as it keeps up
    unhurried: Mutex<Option<Unhurried>>,
    /// How the video playing keeps up
    pace: Mutex<Pace>,
    /// How many times playback has (re)started, and the last time's file and width:
    /// `PLAYBACK_RESTARTS` and `RESTART`, of this mpv only (the tests have several)
    starts: Mutex<(u64, String, i64)>,
}

impl Start {
    fn lock(&self) -> MutexGuard<'_, Option<Held>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A file is open, its decoders not started yet (mpv waits meanwhile)
    pub fn preloaded(&self, m: &Mpv) {
        let path = m.get_property::<String>("path").unwrap_or_default();
        *self.pace.lock().unwrap_or_else(|e| e.into_inner()) = Pace::default();
        let online = crate::online::is_url(&path);
        let video = video_in(m);
        if online {
            // (settled now for all of the link's qualities: changed while it plays, mpv
            // starts the decoder again from the last key frame, and stands still for seconds)
            let strips = pictures(m).next().is_some_and(|p| in_strips(&p.codec, processor_threads()));
            if strips {
                let _ = m.set_property("file-local-options/vd-lavc-o", STRIPS);
            }
            // (one picture at a time, none would be ready ahead for a slow one)
            if strips || video.as_ref().is_some_and(|v| v.heavy) {
                set_ahead(m);
            }
        }
        BETWEEN.store(NOT_BETWEEN, Ordering::SeqCst);
        *self.unhurried.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(v) = video.as_ref().filter(|v| v.heavy && v.silent && (online || is_a_video(&path))) {
            self.show_every_picture(m, v.fps);
        }
        let video = video.filter(|_| !online && is_a_video(&path));
        let heavy = video.as_ref().is_some_and(|v| v.heavy);
        *self.opened.lock().unwrap_or_else(|e| e.into_inner()) = Some((path, Instant::now(), heavy));
        let Some(video) = video else { return };
        let mut held = self.lock();
        // (-1: another file was opened meanwhile)
        if m.get_property::<i64>("playlist-playing-pos").is_ok_and(|p| p < 0) {
            return;
        }
        let drawn = DRAWN.load(Ordering::SeqCst);
        THERE.store(false, Ordering::SeqCst);
        WAITING.store(true, Ordering::SeqCst);
        if !heavy && !video.silent {
            *self.watched.lock().unwrap_or_else(|e| e.into_inner()) = Some(drawn);
            return;
        }
        // (whatever the decoding method: the card may turn out not to know this format, and
        // mpv decodes it on the processor then)
        let reserve = heavy.then(|| Reserve::new(video.fps));
        if heavy {
            set_ahead(m);
        }
        let paused = m.get_property::<bool>("pause").unwrap_or(false) || self.stepped.load(Ordering::SeqCst);
        let _ = m.set_property("pause", "yes");
        *held = Some(Held { since: Instant::now(), ready: None, drawn, reserve, play: !paused });
    }

    /// Nothing to keep up with: every picture shows, a late one late
    fn show_every_picture(&self, m: &Mpv, fps: f64) {
        if screen_keeps_up(fps, crate::taskbar::screen_hz()) {
            let _ = m.set_property("file-local-options/framedrop", "no");
            *self.unhurried.lock().unwrap_or_else(|e| e.into_inner()) = Some(Unhurried::default());
        }
    }

    /// Whether `path`, asked for `waited` ago, has had its start to itself, so that other
    /// files can be read from the same disk. (Or another one opened since: that has.)
    pub fn settled(&self, path: &str, waited: Duration) -> bool {
        match self.opened.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some((p, at, heavy)) => at.elapsed() >= if *heavy { HEAD_START } else { SETTLED } && (p == path || waited >= HEAD_START),
            None => waited >= OPENING,
        }
    }

    /// Whether `path` has been open for a moment and is no heavy video. (Not open yet: no,
    /// it may well be one.)
    pub fn light(&self, path: &str) -> bool {
        let opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        opened.as_ref().is_some_and(|(p, at, heavy)| p == path && !heavy && at.elapsed() >= SETTLED)
    }

    /// mpv says playback (re)starts: the first picture is ready
    pub fn ready(&self, m: &Mpv, path: String, width: i64) {
        {
            let mut s = self.starts.lock().unwrap_or_else(|e| e.into_inner());
            *s = (s.0 + 1, path, width);
        }
        THERE.store(true, Ordering::SeqCst);
        let mut held = self.lock();
        if let Some(h) = held.as_mut() {
            h.ready.get_or_insert_with(Instant::now);
            return;
        }
        let Some(drawn) = self.watched.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let paused = m.get_property::<bool>("pause").unwrap_or(true) || self.stepped.load(Ordering::SeqCst);
        if DRAWN.load(Ordering::SeqCst) == drawn && !paused && sound_is_late(m) {
            let _ = m.set_property("pause", "yes");
            let now = Instant::now();
            *held = Some(Held { since: now, ready: Some(now), drawn, reserve: None, play: true });
        } else {
            WAITING.store(false, Ordering::SeqCst);
        }
    }

    pub fn starts(&self) -> (u64, String, i64) {
        self.starts.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Paused or played by the player. True: nothing to tell mpv, which is held.
    pub fn pause(&self, on: bool) -> bool {
        let mut held = self.lock();
        self.stepped.store(false, Ordering::SeqCst);
        let Some(h) = held.as_mut() else { return false };
        if on {
            Self::forget(&mut held);
        } else {
            h.play = true;
        }
        true
    }

    /// Going on or back by one picture, which pauses: it isn't to play by itself any more
    pub fn step(&self) {
        let mut held = self.lock();
        self.stepped.store(true, Ordering::SeqCst);
        self.let_go(&mut held);
    }

    /// The decoding method is being changed: what may be ready is worked out afresh
    pub fn decoding_method(&self, m: &Mpv, method: &str) {
        self.pace.lock().unwrap_or_else(|e| e.into_inner()).ready = None;
        room_for(m, method);
    }

    /// How long ago mpv had `path` open, its decoder about to start
    pub fn open_for(&self, path: &str) -> Option<Duration> {
        self.opened.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|(p, ..)| p == path).map(|(_, at, _)| at.elapsed())
    }

    /// Have mpv open something (`open`): what was held isn't any more
    pub fn replace(&self, m: &Mpv, open: impl FnOnce()) {
        let mut held = self.lock();
        self.stepped.store(false, Ordering::SeqCst);
        *self.opened.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.unhurried.lock().unwrap_or_else(|e| e.into_inner()) = None;
        open();
        if held.as_ref().is_some_and(|h| h.play) {
            let _ = m.set_property("pause", "no");
        }
        self.let_go(&mut held);
    }

    fn let_go(&self, held: &mut Option<Held>) {
        // (only if it was this mpv's: the thumbnails' one opens things too)
        let watched = self.watched.lock().unwrap_or_else(|e| e.into_inner()).take();
        if held.is_some() || watched.is_some() {
            Self::forget(held);
        }
    }

    /// Let it play if its first picture is drawn (and a heavy one's reserve is full).
    /// True: still held, look again soon.
    pub fn tick(&self, m: &Mpv) -> bool {
        let mut held = self.lock();
        let Some(h) = held.as_mut() else { return false };
        room_after_all(m);
        let drawn = !DRAWING.load(Ordering::SeqCst)
            && h.ready.is_some_and(|r| DRAWN.load(Ordering::SeqCst) != h.drawn || r.elapsed() > UNDRAWN);
        // (none with the card decoding: that's quick enough)
        if h.reserve.is_some() && m.get_property::<String>("hwdec-current").is_ok_and(|how| how != "no") {
            h.reserve = None;
        }
        let full = h.reserve.as_mut().is_none_or(|r| r.done(decoder_ahead(m).unwrap_or(0.0), working_on(m), h.ready, drawn));
        if !(drawn && full) && h.since.elapsed() < LONGEST {
            return true;
        }
        if h.play {
            let _ = m.set_property("pause", "no");
        }
        Self::forget(&mut held);
        false
    }

    /// Called while a file is open, ten times a second, with its position, whether it's
    /// moving, and a heavy video's frame rate (now: a link's quality can change)
    pub fn follow(&self, m: &Mpv, at: f64, moving: bool, heavy: Option<f64>) {
        // (no black was drawn in between, and the new one shows)
        if BETWEEN.load(Ordering::SeqCst) != NOT_BETWEEN && crate::quality::picture_showing(m) {
            BETWEEN.store(NOT_BETWEEN, Ordering::SeqCst);
        }
        if moving {
            room_after_all(m);
            self.keep_pace(m, at, heavy);
        }
        self.not_in_slow_motion(m, at, moving);
    }

    /// Pictures kept ready, and what happens to late ones: see the notes at the top
    fn keep_pace(&self, m: &Mpv, at: f64, heavy: Option<f64>) {
        let mut pace = self.pace.lock().unwrap_or_else(|e| e.into_inner());
        let began = !std::mem::replace(&mut pace.heavy, heavy.is_some());
        let Some(fps) = heavy else {
            // (a lighter quality picked)
            if pace.ready.take().is_some() {
                room_for(m, &m.get_property::<String>("hwdec-current").unwrap_or_default());
            }
            let silent = !began && self.unhurried.lock().unwrap_or_else(|e| e.into_inner()).take().is_some();
            let late = std::mem::take(&mut pace.late);
            if late.shown.is_some() || silent {
                let _ = m.set_property("file-local-options/framedrop", "vo");
            }
            return;
        };
        let how = m.get_property::<String>("hwdec-current").unwrap_or_default();
        if how == "no" {
            if pace.ready.is_none() {
                let _ = m.set_property("file-local-options/vd-queue-max-bytes", stock(free_memory()) as i64);
            }
            if let Some(pictures) = pace.grow(at) {
                let _ = m.set_property("file-local-options/vd-queue-max-samples", pictures);
            }
        } else if pace.ready.take().is_some() {
            room_for(m, &how);
        }
        if m.get_property::<i64>("current-tracks/audio/id").is_err() {
            // (nothing to be late for. A heavy quality of a silent link picked: as if it
            // had opened with that)
            if began && self.unhurried.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
                self.show_every_picture(m, fps);
            }
            return;
        }
        let late = m.get_property::<f64>("avsync").unwrap_or(0.0);
        // (mpv doesn't say after a link's quality was changed, and what stays in the
        // graphics card can't be ready ahead: slow drawing tells, then. Not otherwise:
        // with every core busy decoding, it's slow now and then too)
        let ahead = if how == "nvdec" { None } else { decoder_ahead(m) };
        let waiting = ahead.map(|a| ready(a, working_on(m), fps)).or_else(|| {
            (!draws_quickly(DRAW_TIME.load(Ordering::Relaxed) as f64 / 1000.0, fps)).then_some(f64::MAX)
        });
        let Some(how) = pace.late.look(late, waiting, Instant::now()) else { return };
        if how == "no" && !screen_keeps_up(fps, crate::taskbar::screen_hz()) {
            // (some have to be left out: showing each would play it in slow motion)
            pace.late = Late { gave_up: true, ..Late::default() };
            return;
        }
        let _ = m.set_property("file-local-options/framedrop", how);
    }

    /// A PC that can't keep up at all isn't to play a silent video in slow motion: there
    /// pictures are left out after all
    fn not_in_slow_motion(&self, m: &Mpv, at: f64, moving: bool) {
        let mut unhurried = self.unhurried.lock().unwrap_or_else(|e| e.into_inner());
        let Some(u) = unhurried.as_mut() else { return };
        if u.too_slow(at, moving, m.get_property::<f64>("speed").unwrap_or(1.0), Instant::now()) {
            let _ = m.set_property("file-local-options/framedrop", "vo");
            *unhurried = None;
        }
    }

    /// mpv is paused only because the video is held: not for the player to show
    pub fn holds(&self) -> bool {
        self.lock().as_ref().is_some_and(|h| h.play)
    }

    fn forget(held: &mut Option<Held>) {
        *held = None;
        WAITING.store(false, Ordering::SeqCst);
    }
}

/// A video being opened
struct Video {
    heavy: bool,
    fps: f64,
    /// It has no sound at all
    silent: bool,
}

/// One of a file's or link's moving pictures (not a cover)
struct Picture {
    /// mpv's number for it, its size, and frame rate (0: not known)
    id: i64,
    size: (i64, i64),
    fps: f64,
    codec: String,
}

impl Picture {
    fn heavy(&self) -> bool {
        is_heavy(self.size.0, self.size.1, self.fps)
    }
}

fn tracks<'a>(m: &'a Mpv, kind: &'a str) -> impl Iterator<Item = i64> + 'a {
    (0..m.get_property::<i64>("track-list/count").unwrap_or(0)).filter(move |i| m.get_property::<String>(&format!("track-list/{i}/type")).is_ok_and(|t| t == kind))
}

fn pictures(m: &Mpv) -> impl Iterator<Item = Picture> + '_ {
    tracks(m, "video").filter(|i| !m.get_property::<bool>(&format!("track-list/{i}/image")).unwrap_or(false)).map(|i| {
        let number = |what: &str| m.get_property::<i64>(&format!("track-list/{i}/{what}")).unwrap_or(0);
        Picture {
            id: number("id"),
            size: (number("demux-w"), number("demux-h")),
            fps: m.get_property::<f64>(&format!("track-list/{i}/demux-fps")).unwrap_or(0.0),
            codec: m.get_property::<String>(&format!("track-list/{i}/codec")).unwrap_or_default(),
        }
    })
}

/// By a file's name (one it doesn't know may be a video)
fn is_a_video(path: &str) -> bool {
    use crate::files::{media_kind, MediaKind};
    !matches!(media_kind(path), Some(MediaKind::Image | MediaKind::Music))
}

/// The picture of what's opening, if it has one (a heavy one, if it has several)
fn video_in(m: &Mpv) -> Option<Video> {
    let all: Vec<Picture> = pictures(m).collect();
    let one = all.iter().find(|p| p.heavy()).or(all.first())?;
    Some(Video { heavy: one.heavy(), fps: one.fps, silent: tracks(m, "audio").next().is_none() })
}

/// Have the file opening decoded 12 pictures ahead
fn set_ahead(m: &Mpv) {
    let _ = m.set_property("file-local-options/vd-queue-enable", "yes");
    let _ = m.set_property("file-local-options/vd-queue-max-secs", "1");
    room_for(m, &m.get_property::<String>("hwdec").unwrap_or_default());
}

/// How many pictures may be ready with this decoding method, where they are at all: 12,
/// or just one where they stay in the graphics card, which has only so many to fill
fn room_for(m: &Mpv, method: &str) {
    let pictures = if method == "nvdec" { 1 } else { AHEAD_PICTURES as i64 };
    let _ = m.set_property("file-local-options/vd-queue-max-bytes", AHEAD_BYTES as i64);
    let _ = m.set_property("file-local-options/vd-queue-max-samples", pictures);
}

/// Room for one picture only, but the graphics card doesn't know this format: mpv decodes
/// it on the processor
fn room_after_all(m: &Mpv) {
    if m.get_property::<i64>("vd-queue-max-samples").is_ok_and(|n| n == 1)
        && m.get_property::<String>("hwdec-current").is_ok_and(|how| how == "no")
    {
        room_for(m, "no");
    }
}

/// Another of a link's pictures from now on (mpv's track number; None: no picture):
/// decoded the way a link opened with that would be. `codec`: its format, if mpv doesn't
/// know (see quality.rs: a stream joined in).
///
/// mpv reads how many pictures to keep ready as it makes the new one's decoder. Whether
/// it works in strips can't change under a decoder at work (that stops the sound too), so
/// then there's none in between. mpv would show black meanwhile: see `between`. (Without
/// sound too: it doesn't take the video for over.)
pub fn switch_to(m: &Mpv, track: Option<i64>, codec: Option<&str>) {
    let Some(id) = track else {
        BETWEEN.store(NOT_BETWEEN, Ordering::SeqCst);
        let _ = m.set_property("vid", "no");
        return;
    };
    let new = pictures(m).find(|p| p.id == id);
    let strips = new.as_ref().is_some_and(|p| in_strips(codec.unwrap_or(&p.codec), processor_threads()));
    if (strips || new.is_some_and(|p| p.heavy())) && m.get_property::<String>("vd-queue-enable").is_ok_and(|on| on == "no") {
        set_ahead(m);
    }
    if strips != m.get_property::<String>("vd-lavc-o").is_ok_and(|o| o.contains(STRIPS)) {
        BETWEEN.store(LEFT, Ordering::SeqCst);
        let _ = m.set_property("vid", "no");
        let _ = m.set_property("file-local-options/vd-lavc-o", if strips { STRIPS } else { "" });
    }
    let _ = m.set_property("vid", id);
}

/// How many bytes of pictures a heavy video may have ready, with so many free in memory:
/// at 4K 60 pictures are 750 MB, a second's worth, and 12 are 192 MB in 10 bits
fn stock(free: u64) -> u64 {
    (free / 4).clamp(AHEAD_BYTES, 768 << 20)
}

/// Bytes of memory free now (0: Windows doesn't say)
fn free_memory() -> u64 {
    let mut s = MemoryStatus { length: std::mem::size_of::<MemoryStatus>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut s) } == 0 { 0 } else { s.free }
}

/// MEMORYSTATUSEX
#[repr(C)]
#[derive(Default)]
struct MemoryStatus {
    length: u32,
    load: u32,
    total: u64,
    free: u64,
    /// (the page file's and the address space's)
    others: [u64; 5],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
}

/// Whether an online video in this format is decoded in strips, on a processor that runs
/// this many threads at once.
///
/// FFmpeg's own way is to work on several pictures at once. But much of YouTube's VP9 is
/// made so that a picture can only be read once the one before it has been: however many
/// cores there are, some 2.5 of them are kept busy, and 4K at 60 fps stutters with the
/// processor at a quarter. The other way is one picture at a time, in the upright strips
/// it's made of (8 from 1440p up, 4 at 1080p). Measured on a heavy 4K60 stream: at most 50
/// pictures a second the first way; in strips 48-57 with 4 cores, 72 worked out for 6 and
/// 110 for 9. (With few cores it gains little, and VP9 without that hitch loses by it.)
/// The first picture comes sooner as well, as there aren't 13 of them to work through
/// before one is shown: 0.08 s instead of 0.34 at 1440p60.
fn in_strips(codec: &str, threads: usize) -> bool {
    codec == "vp9" && threads >= 8
}

/// How many threads the processor runs at once (the tests: as if on a big one)
fn processor_threads() -> usize {
    if cfg!(test) { 12 } else { std::thread::available_parallelism().map_or(1, |n| n.get()) }
}

/// Whether the sound of the video just starting comes in later than its picture
fn sound_is_late(m: &Mpv) -> bool {
    // (it has begun: most often it hasn't quite, so that alone says little)
    if m.get_property::<f64>("audio-pts").is_ok() {
        return false;
    }
    read_ahead_of_picture(&m.get_property::<String>("demuxer-cache-state").unwrap_or_default()).is_some_and(|s| s > LATE)
}

/// How far the video's decoder has read beyond the picture showing, in seconds
fn decoder_ahead(m: &Mpv) -> Option<f64> {
    let state = m.get_property::<String>("demuxer-cache-state").ok()?;
    // (the file's own time, which needn't start at 0 (.ts): "time-pos" does)
    let start = m.get_property::<f64>("demuxer-start-time").unwrap_or(0.0);
    Some(read_to(&state, "video")? - start - m.get_property::<f64>("time-pos").ok()?)
}

/// How much further mpv has read into the sound than into the picture, in seconds
fn read_ahead_of_picture(state: &str) -> Option<f64> {
    Some(read_to(state, "audio")? - read_to(state, "video")?)
}

/// How far mpv has read into the sound or the picture, in seconds, from its
/// "demuxer-cache-state" (`"ts-per-stream":[{"type":"video",…,"reader-pts":0.08,…}`)
fn read_to(state: &str, kind: &str) -> Option<f64> {
    let streams = state.split_once("\"ts-per-stream\"")?.1;
    let of = streams.split('{').find(|s| s.contains(&format!("\"type\":\"{kind}\"")))?.split('}').next()?;
    of.split_once("\"reader-pts\":")?.1.split(',').next()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mpv_link::MpvLink;
    use libmpv2::Mpv;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    #[test]
    fn which_videos_are_heavy() {
        for (w, h, fps) in [(3840, 2160, 60.0), (2160, 3840, 59.94), (3840, 2160, 50.0), (3840, 1600, 60.0), (2560, 1440, 120.0)] {
            assert!(is_heavy(w, h, fps), "{w} x {h}, {fps}");
        }
        for (w, h, fps) in [(3840, 2160, 23.976), (3840, 2160, 30.0), (2560, 1440, 60.0), (1920, 1080, 60.0), (1920, 1080, 0.0), (0, 0, 60.0)] {
            assert!(!is_heavy(w, h, fps), "{w} x {h}, {fps}");
        }
        // (a 4K file that doesn't say: it may well be)
        assert!(is_heavy(3840, 2160, 0.0));
    }

    /// (as mpv 0.42 writes it)
    #[test]
    fn sound_that_starts_late() {
        let state = |sound: &str| {
            format!(r#"{{"cache-end":9.4,"ts-per-stream":[{{"type":"video","cache-duration":9.4,"reader-pts":0.083000,"cache-end":9.483}}{sound}],"bof-cached":false,"seekable-ranges":[]}}"#)
        };
        let sound = |at: &str| state(&format!(r#",{{"type":"audio","cache-duration":7.9,"reader-pts":{at},"cache-end":9.4}}"#));
        assert!(read_ahead_of_picture(&sound("1.511306")).is_some_and(|s| s > LATE));
        assert!(read_ahead_of_picture(&sound("0.386306")).is_some_and(|s| s < LATE));
        assert_eq!(read_ahead_of_picture(&state("")), None);
        assert_eq!(read_ahead_of_picture(""), None);
    }

    /// (what's drawn is counted for the whole program: one test at a time)
    static DRAWS: Mutex<()> = Mutex::new(());

    const BIG: &str = "av://lavfi:color=s=3840x2160:r=60";
    /// (its pictures take 8 ms each to come)
    const BIG_AND_SLOW: &str = "av://lavfi:color=s=3840x2160:r=60,realtime=speed=2";
    /// (they come at half the speed they should)
    const BIG_AND_TOO_SLOW: &str = "av://lavfi:color=s=3840x2160:r=60,realtime=speed=0.5";
    const BIG_WITH_SOUND: &str = "av://lavfi:color=s=3840x2160:r=60[out0];sine=300[out1]";
    const SMALL: &str = "av://lavfi:color=s=64x64:r=60[out0];sine=300[out1]";
    const SMALL_AND_TOO_SLOW: &str = "av://lavfi:color=s=64x64:r=60,realtime=speed=0.5";
    const SILENT: &str = "av://lavfi:color=s=64x64:r=60";
    const LATE_SOUND: &str = "av://lavfi:color=s=64x64:r=60[out0];sine=300,asetpts=PTS+1.5/TB[out1]";

    fn test_mpv() -> Arc<Mutex<Mpv>> {
        let mpv = Mpv::with_initializer(|init| {
            for (k, v) in [("vo", "null"), ("ao", "null"), ("idle", "yes"), ("load-scripts", "no"), ("ytdl", "no"), ("cache-pause", "no")] {
                init.set_property(k, v)?;
            }
            Ok(())
        });
        Arc::new(Mutex::new(mpv.unwrap()))
    }

    /// A playlist's lengths are read half a second after its first video has opened, but
    /// 2 seconds after a heavy one has. (The real mpv.)
    #[test]
    fn other_files_are_read_once_it_has_settled() {
        let link = MpvLink::start(test_mpv());
        let start = link.opening();
        let open = |file: &str| {
            link.command("loadfile", &[file, "replace"]);
            link.set("pause", "no");
            let since = Instant::now();
            while !link.snapshot().moves(file) {
                assert!(since.elapsed() < Duration::from_secs(10), "waited too long");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let soon = Duration::from_millis(700);
        assert!(!start.settled(SMALL, soon), "nothing has opened");
        open(SMALL);
        assert!(!start.settled(SMALL, soon), "it only just opened");
        std::thread::sleep(SETTLED);
        assert!(start.settled(SMALL, soon));
        assert!(!start.settled(BIG, soon), "that's another file");
        open(BIG);
        std::thread::sleep(SETTLED);
        assert!(!start.settled(BIG, soon) && !start.settled(SMALL, soon));
        std::thread::sleep(HEAD_START - SETTLED);
        assert!(start.settled(BIG, HEAD_START));
    }

    /// A video without sound, or whose sound starts later, has nothing to hold the clock
    /// back while a player just started draws its first picture: it waits for that. One
    /// with sound doesn't. (The real mpv; the drawing is the test's.)
    #[test]
    fn a_video_without_sound_at_its_start_waits_too() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let link = MpvLink::start(test_mpv());
        for (file, waits) in [(SILENT, true), (LATE_SOUND, true), (SMALL, false), (LATE_SOUND, true)] {
            link.command("loadfile", &[file, "replace"]);
            link.set("pause", "no");
            let since = Instant::now();
            while !(link.snapshot().plays(file) && link.snapshot().dwidth == 64) {
                assert!(since.elapsed() < Duration::from_secs(10), "waited too long");
                std::thread::sleep(Duration::from_millis(1));
            }
            let first = drawing();
            std::thread::sleep(UNDRAWN + Duration::from_millis(200));
            let s = link.snapshot();
            assert_eq!(s.time_pos < 0.1, waits, "{file}: at {}", s.time_pos);
            assert!(!s.paused, "{file}: the player shows it as paused");
            drop(first);
            std::thread::sleep(Duration::from_millis(200));
            assert!(link.snapshot().moves(file), "{file}");
        }
    }

    /// A 4K60 video starts once its first picture is drawn; others at once. (The real
    /// mpv; the drawing is the test's.)
    #[test]
    fn a_heavy_video_waits_for_its_first_picture() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        let get = |name: &str| mpv.lock().unwrap().get_property::<String>(name).unwrap_or_default();
        let wait_for = |what: &dyn Fn() -> bool| {
            let since = Instant::now();
            while !what() {
                assert!(since.elapsed() < Duration::from_secs(10), "waited too long");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let open = |file: &str| {
            link.command("loadfile", &[file, "replace"]);
            link.set("pause", "no"); // (as the player does)
        };
        // Open, its first picture ready, but not drawn yet
        let open_big = || {
            open(BIG);
            wait_for(&|| get("path") == BIG && get("dwidth") == "3840");
        };
        let moves = || link.snapshot().moves(BIG);

        open_big();
        let first = drawing();
        std::thread::sleep(UNDRAWN + Duration::from_millis(300)); // (a slow drawing is waited for)
        assert!(!moves(), "it started before its picture was drawn");
        assert!(!link.snapshot().paused, "the player shows it as paused");
        assert_eq!(get("vd-queue-enable"), "yes");
        drop(first);
        let drawn = Instant::now();
        wait_for(&moves);
        assert!(drawn.elapsed() < Duration::from_millis(100));

        // Paused meanwhile: it stays paused, until it's played
        open_big();
        link.set("pause", "yes");
        wait_for(&|| link.snapshot().paused);
        drop(drawing());
        std::thread::sleep(UNDRAWN + Duration::from_millis(300));
        assert!(link.snapshot().paused && !moves());
        link.set("pause", "no");
        wait_for(&moves);

        // Gone on (or back) by one picture meanwhile: that pauses too
        for (step, open_yet) in [("frame-step", true), ("frame-back-step", true), ("frame-step", false)] {
            open(SMALL);
            wait_for(&|| get("path") == SMALL);
            open(BIG);
            wait_for(&|| !open_yet || get("path") == BIG && get("dwidth") == "3840");
            link.command(step, &[]);
            wait_for(&|| get("path") == BIG && get("dwidth") == "3840");
            std::thread::sleep(Duration::from_millis(50));
            drop(drawing());
            std::thread::sleep(UNDRAWN + Duration::from_millis(300));
            assert!(link.snapshot().paused && !moves(), "it plays on after a {step}");
        }

        // Nothing drawn at all (minimized): it plays anyway
        open_big();
        wait_for(&moves);

        // Another one opened meanwhile, and one that isn't heavy: at once
        open_big();
        open(SMALL);
        let asked = Instant::now();
        wait_for(&|| link.snapshot().moves(SMALL));
        assert!(asked.elapsed() < UNDRAWN);
        assert_eq!(get("vd-queue-enable"), "no");
    }

    /// A heavy video doesn't move before a reserve of pictures is decoded: some clips have
    /// their heaviest pictures in the first second. (The real mpv.)
    #[test]
    fn a_heavy_video_starts_with_its_reserve_full() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        for _ in 0..3 {
            link.command("loadfile", &[BIG_AND_SLOW, "replace"]);
            link.set("pause", "no");
            let since = Instant::now();
            let get = |name: &str| mpv.lock().unwrap().get_property::<String>(name).unwrap_or_default();
            while get("dwidth") != "3840" || !link.opening().holds() {
                assert!(since.elapsed() < Duration::from_secs(10), "waited too long");
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(drawing());
            let drawn = Instant::now();
            while link.opening().holds() {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(drawn.elapsed() < RESERVE_LIMIT + Duration::from_millis(100), "{:?}", drawn.elapsed());
            let ahead = decoder_ahead(&mpv.lock().unwrap()).unwrap();
            assert!(ahead > 11.0 / 60.0, "{ahead} s ahead");
        }
    }

    /// The decoder doesn't read on while it's busy with a big first picture: that doesn't
    /// count as getting no further
    #[test]
    fn a_reserve_is_waited_for() {
        let ago = |ms| Instant::now().checked_sub(Duration::from_millis(ms));
        let reserve = |fps| Reserve { read: 0.05, since: ago(300).unwrap(), ..Reserve::new(fps) };
        // (4 threads)
        assert!(!reserve(60.0).done(0.05, 4, ago(2), true), "its first picture has only just come");
        assert!(reserve(60.0).done(0.05, 4, ago(200), true), "no further since that");
        assert!(!reserve(60.0).done(0.2, 4, ago(200), true), "it has read on");
        assert!(reserve(60.0).done(0.26, 4, ago(2), true), "full: 12 and one for each of 4 threads");
        assert!(!reserve(60.0).done(0.26, 13, ago(2), true), "with 13 it isn't");
        assert!(!reserve(60.0).done(0.26, 4, ago(2), false), "not drawn yet");
        assert!(!reserve(30.0).done(0.26, 4, ago(2), true));
        assert!(!reserve(0.0).done(0.2, 4, ago(2), true) && reserve(0.0).done(0.26, 4, ago(2), true), "60 when it doesn't say");
    }

    /// Without sound there's nothing to keep up with: no picture of a heavy video is left
    /// out. With sound, and in the next video, as always. (The real mpv.)
    #[test]
    fn a_silent_heavy_video_leaves_no_picture_out() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        // (nor where the screen can't show each one. Without a real screen, Windows doesn't
        // say: then as always.)
        let hz = crate::taskbar::screen_hz();
        let too_many = format!("av://lavfi:color=s=3840x2160:r={}", 2.0 * hz.unwrap_or(72.0));
        for (file, how, heavy) in [(BIG, "no", true), (BIG_WITH_SOUND, "vo", true), (BIG, "no", true), (&too_many, if hz.is_some() { "vo" } else { "no" }, true), (SILENT, "vo", false)] {
            link.command("loadfile", &[file, "replace"]);
            link.set("pause", "no");
            let since = Instant::now();
            while !link.snapshot().moves(file) {
                assert!(since.elapsed() < Duration::from_secs(10), "waited too long");
                std::thread::sleep(Duration::from_millis(2));
            }
            std::thread::sleep(SETTLED);
            assert_eq!(link.opening().light(file), !heavy, "{file}");
            assert!(!link.opening().light("another file"));
            assert_eq!(mpv.lock().unwrap().get_property::<String>("framedrop").unwrap(), how, "{file}");
        }
    }

    /// But a PC that can't keep up at all mustn't play it in slow motion: pictures are left
    /// out again. (The real mpv.)
    #[test]
    fn a_silent_heavy_video_does_not_run_slow() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        for (file, how) in [(BIG_AND_TOO_SLOW, "vo"), (BIG, "no")] {
            link.command("loadfile", &[file, "replace"]);
            link.set("pause", "no");
            let since = Instant::now();
            while !link.snapshot().moves(file) {
                assert!(since.elapsed() < Duration::from_secs(10), "waited too long");
                std::thread::sleep(Duration::from_millis(2));
            }
            std::thread::sleep(Duration::from_millis(2500));
            assert_eq!(mpv.lock().unwrap().get_property::<String>("framedrop").unwrap(), how, "{file}");
        }
    }

    /// Played for a while, looked at ten times a second: after how many looks it's too slow.
    /// `at`: where the video is by then
    fn slow_after(secs: f64, speed: f64, at: impl Fn(f64) -> f64) -> Option<usize> {
        let (start, mut u) = (Instant::now(), Unhurried::default());
        (0..(secs * 10.0) as usize).find(|i| {
            let t = *i as f64 / 10.0;
            u.too_slow(at(t), true, speed, start + Duration::from_secs_f64(t))
        })
    }

    #[test]
    fn whether_a_video_keeps_up() {
        assert_eq!(slow_after(20.0, 1.0, |t| t), None);
        assert_eq!(slow_after(20.0, 1.0, |t| t * 0.9), None, "a little late");
        assert!(slow_after(20.0, 1.0, |t| t * 0.5).is_some_and(|n| n <= 23), "half its speed, for two seconds");
        assert_eq!(slow_after(20.0, 0.5, |t| t * 0.5), None, "its speed set to that");
        assert!(slow_after(20.0, 2.0, |t| t).is_some());
        // The hard disk held it up, once
        assert_eq!(slow_after(20.0, 1.0, |t| if t < 5.0 { t } else { (t - 0.4).max(5.0) }), None);
        // It jumped, on and back
        assert_eq!(slow_after(20.0, 1.0, |t| if t < 5.0 { t } else { t + 60.0 }), None);
        assert_eq!(slow_after(20.0, 1.0, |t| if t < 5.0 { t } else { t - 0.7 }), None);
        // On Repeat, shorter than a second or not
        for length in [0.5, 0.9, 1.05, 3.0] {
            assert_eq!(slow_after(20.0, 1.0, |t| t % length), None, "{length} s");
            assert!(slow_after(20.0, 1.0, |t| (t * 0.5) % length).is_some(), "{length} s, at half its speed");
        }
        let mut u = Unhurried::default();
        for i in 0..40 {
            assert!(!u.too_slow(5.0, false, 1.0, Instant::now() + Duration::from_millis(i * 100)), "paused");
        }
    }

    /// A silent video with more pictures a second than the screen mustn't show each of them
    #[test]
    fn what_a_screen_can_show() {
        assert!(screen_keeps_up(60.0, Some(60.0)) && screen_keeps_up(60.0, Some(59.0)) && screen_keeps_up(59.94, Some(60.0)));
        assert!(screen_keeps_up(120.0, Some(144.0)) && screen_keeps_up(240.0, Some(500.0)) && screen_keeps_up(24.0, Some(23.0)));
        assert!(!screen_keeps_up(120.0, Some(60.0)) && !screen_keeps_up(144.0, Some(120.0)) && !screen_keeps_up(60.0, Some(50.0)));
        assert!(screen_keeps_up(120.0, None), "Windows doesn't say");
    }

    /// How much is kept decoded: all it may at most, or a quarter of the memory that's free
    #[test]
    fn how_much_is_kept_decoded() {
        const GB: u64 = 1 << 30;
        assert_eq!(stock(16 * GB), 768 << 20);
        assert_eq!(stock(2 * GB), 512 << 20);
        assert_eq!(stock(GB / 4), 192 << 20, "12 pictures, whatever happens");
        assert_eq!(stock(0), 192 << 20, "Windows doesn't say");
    }

    /// A heavy video gets as many pictures ahead as there's memory for, once it plays (it
    /// still starts with 12); no other one does. (The real mpv.)
    #[test]
    fn a_heavy_video_is_decoded_far_ahead() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        let online = served(include_bytes!("../assets/test/vp9.webm"), "video.webm");
        link.set("loop-file", "inf"); // (it's a second long)
        for (file, far) in [(BIG_WITH_SOUND, true), (online.as_str(), false), (BIG, true), (SMALL, false)] {
            link.command("loadfile", &[file, "replace"]);
            link.set("pause", "no");
            let since = Instant::now();
            while !link.snapshot().moves(file) {
                assert!(since.elapsed() < Duration::from_secs(10), "waited too long");
                std::thread::sleep(Duration::from_millis(2));
            }
            let samples = || mpv.lock().unwrap().get_property::<i64>("vd-queue-max-samples").unwrap();
            std::thread::sleep(Duration::from_millis(400));
            let soon = samples();
            assert!(soon < 25 || !far, "{file}: {soon} at once, all cores busy with it");
            std::thread::sleep(Duration::from_millis(800));
            assert_eq!(samples() > soon, far, "{file}: {soon}, then {}", samples());
        }
    }

    /// The stock is filled little by little, also after a jump
    #[test]
    fn a_stock_grows_slowly() {
        let mut p = Pace::default();
        assert_eq!((p.grow(5.0), p.grow(5.05), p.grow(5.11), p.grow(5.12)), (Some(12), None, Some(13), None));
        let mut at = 5.12;
        while at < 20.0 {
            at += 0.1;
            p.grow(at);
        }
        assert_eq!((p.ready.as_ref().unwrap().pictures, p.grow(20.1)), (120, None), "then the time and the memory are the limit");
        assert_eq!((p.grow(30.0), p.grow(30.5)), (Some(12), Some(17)), "a jump: nothing is ready");
        assert_eq!(p.grow(27.0), Some(12));
    }

    /// Late pictures are left out only when that helps
    #[test]
    fn when_late_pictures_show() {
        let at = |ms| Instant::now() + Duration::from_millis(ms);
        let none = Some(0.01); // (none ready)
        let mut l = Late::default();
        assert_eq!(l.look(0.0, none, at(0)), None);
        assert_eq!(l.look(0.2, none, at(100)), None, "a moment's hitch");
        assert_eq!(l.look(0.0, none, at(200)), None);
        assert_eq!(l.look(0.08, none, at(300)), None);
        assert_eq!(l.look(0.1, none, at(400)), Some("no"), "still late, and there are none ready to go on with");
        assert_eq!(l.look(0.2, none, at(900)), None);
        assert_eq!(l.look(0.3, none, at(1500)), Some("decoder"), "ever later: it's to leave out what it can");
        assert_eq!(l.look(0.35, none, at(1600)), None);
        assert_eq!(l.look(0.2, Some(0.1), at(2600)), None, "catching up by itself");
        assert_eq!(l.look(0.01, none, at(3000)), Some("vo"));
        // On a 60 Hz screen it can't catch up by itself: as late as it was, a second later
        assert_eq!((l.look(0.19, none, at(4000)), l.look(0.19, none, at(4100))), (None, Some("no")));
        assert_eq!(l.look(0.192, none, at(4500)), None);
        assert_eq!(l.look(0.187, none, at(5200)), Some("vo"));
        // Enough of them ready again to make up for it at once
        assert_eq!((l.look(0.3, none, at(6000)), l.look(0.3, none, at(6100))), (None, Some("no")));
        assert_eq!(l.look(0.25, Some(0.4), at(6200)), Some("vo"));
        // Late with pictures ready: it's showing them that takes too long
        for ms in [7000, 7100, 7200] {
            assert_eq!(l.look(0.5, Some(0.8), at(ms)), None);
        }
    }

    /// After a quality change mpv doesn't say what's ready: not for long then
    #[test]
    fn late_pictures_when_nothing_is_known() {
        let at = |ms| Instant::now() + Duration::from_millis(ms);
        let mut l = Late::default();
        assert_eq!((l.look(0.2, None, at(0)), l.look(0.2, None, at(100))), (None, Some("no")));
        assert_eq!(l.look(0.6, None, at(500)), Some("decoder"));
        assert_eq!(l.look(1.1, None, at(900)), Some("vo"), "it doesn't help");
        assert_eq!((l.look(1.2, None, at(1000)), l.look(1.3, None, at(1100))), (None, None), "nor will it");
        assert_eq!(l.look(0.0, None, at(1200)), None);
        assert_eq!((l.look(0.2, None, at(1300)), l.look(0.2, None, at(1400))), (None, Some("no")), "another time");
    }

    /// Pictures ready, in seconds: those the decoder is still working on aren't
    #[test]
    fn how_many_are_ready() {
        assert!((ready(0.5, 1, 60.0) - 0.4833).abs() < 0.001, "in strips: one at a time");
        assert!((ready(0.5, 13, 60.0) - 0.2833).abs() < 0.001);
        assert_eq!(ready(0.1, 13, 60.0), 0.0);
        assert!((ready(0.5, 1, 0.0) - 0.4833).abs() < 0.001, "60 when it doesn't say");
    }

    /// A graphics card that's too slow itself: showing every picture would only make it later
    #[test]
    fn what_counts_as_drawn_quickly() {
        assert!(draws_quickly(5.2, 60.0) && draws_quickly(0.0, 60.0) && draws_quickly(12.0, 48.0));
        assert!(!draws_quickly(14.0, 60.0) && !draws_quickly(500.0, 60.0) && !draws_quickly(6.0, 144.0));
    }

    /// A heavy video with sound, its pictures coming too slowly: all of them show. (The
    /// real mpv.)
    #[test]
    fn a_heavy_video_that_comes_too_slowly_shows_every_picture() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        let get = |name: &str| mpv.lock().unwrap().get_property::<String>(name).unwrap_or_default();
        // (the sound comes on its own: the picture isn't to hold it up)
        link.set("audio-files", "av://lavfi:sine=300");
        // ("decoder": all that it decodes, see TOO_LATE)
        for (file, how) in [(BIG_AND_TOO_SLOW, "decoder"), (BIG_AND_SLOW, "vo"), (SMALL_AND_TOO_SLOW, "vo"), (BIG_AND_TOO_SLOW, "decoder")] {
            link.command("loadfile", &[file, "replace"]);
            link.set("pause", "no");
            let since = Instant::now();
            while !link.snapshot().moves(file) {
                assert!(since.elapsed() < Duration::from_secs(10), "waited too long");
                std::thread::sleep(Duration::from_millis(2));
            }
            std::thread::sleep(Duration::from_millis(1500));
            assert_eq!(get("framedrop"), how, "{file}, late: {}", get("avsync"));
        }
    }

    /// Waits until `what`, 10 s at most
    fn wait_for(what: impl Fn() -> bool) {
        let since = Instant::now();
        while !what() {
            assert!(since.elapsed() < Duration::from_secs(10), "waited too long");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The decoding method set to the graphics card, which can't do this one: its pictures
    /// are ready ahead all the same, and all threads decode them. (The real mpv.)
    #[test]
    fn a_heavy_video_the_card_cannot_decode_is_ready_ahead_too() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        for how in ["auto-copy", "nvdec"] {
            let mpv = test_mpv();
            let link = MpvLink::start(mpv.clone());
            let get = |name: &str| mpv.lock().unwrap().get_property::<String>(name).unwrap_or_default();
            link.set("hwdec", how);
            link.command("loadfile", &[BIG_AND_SLOW, "replace"]);
            link.set("pause", "no");
            wait_for(|| get("dwidth") == "3840" && link.opening().holds());
            drop(drawing());
            wait_for(|| !link.opening().holds());
            assert_eq!((get("vd-queue-enable"), get("vd-lavc-threads")), ("yes".into(), "0".into()), "{how}");
            let ahead = decoder_ahead(&mpv.lock().unwrap()).unwrap();
            assert!(ahead > 11.0 / 60.0, "{how}: {ahead} s ahead");
        }
    }

    /// The thumbnails' mpv opening something is no business of the video that's waiting
    #[test]
    fn thumbnails_do_not_end_the_waiting() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let (mpv, thumbs) = (test_mpv(), test_mpv());
        let (link, lite) = (MpvLink::start(mpv.clone()), MpvLink::start_lite(thumbs.clone()));
        link.command("loadfile", &[BIG, "replace"]);
        link.set("pause", "no");
        wait_for(|| link.opening().holds());
        assert!(waiting(false));
        lite.command("loadfile", &[SMALL]);
        wait_for(|| lite.snapshot().dwidth == 64);
        assert!(waiting(false) && link.opening().holds(), "its first drawing isn't looked out for any more");
        link.command("loadfile", &[SMALL, "replace"]);
        wait_for(|| link.snapshot().moves(SMALL));
        assert!(!waiting(false));
    }

    /// The video before is drawn again as it closes: that isn't the new one's first picture
    #[test]
    fn an_old_picture_is_not_waited_for() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        link.command("loadfile", &["av://lavfi:color=s=3840x2160:r=60,realtime=speed=0.03", "replace"]);
        link.set("pause", "no");
        wait_for(|| link.opening().holds());
        assert!(waiting(false) && !waiting(true));
        wait_for(|| THERE.load(Ordering::SeqCst));
        assert!(waiting(true), "its own, drawn again before it was drawn at all");
        link.command("loadfile", &[SMALL, "replace"]);
        wait_for(|| link.snapshot().moves(SMALL));
    }

    /// The black between two of a link's pictures doesn't show, whatever comes after does
    #[test]
    fn nothing_black_in_between() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!between(true) && !between(false));
        BETWEEN.store(LEFT, Ordering::SeqCst);
        assert!(!between(false), "one of the old one's that was still waiting");
        assert!(between(true) && between(true));
        assert!(!between(false), "the new one's first picture");
        assert!(!between(true));

        // (none was seen: over all the same, once the new one shows. The real mpv.)
        let link = MpvLink::start(test_mpv());
        link.command("loadfile", &[SMALL, "replace"]);
        link.set("pause", "no");
        wait_for(|| link.snapshot().moves(SMALL));
        BETWEEN.store(LEFT, Ordering::SeqCst);
        wait_for(|| !between(true));
    }

    /// Other files are read once a video has had its time from opening on, however long
    /// that took (a hard disk that slept)
    #[test]
    fn a_slow_disk_gets_its_time() {
        let ago = |ms| Instant::now().checked_sub(Duration::from_millis(ms)).unwrap();
        let start = Start::default();
        let opened = |what: Option<(&str, u64, bool)>| *start.opened.lock().unwrap() = what.map(|(p, ms, heavy)| (p.to_owned(), ago(ms), heavy));
        let after = |secs| start.settled("a", Duration::from_secs(secs));
        opened(None);
        assert!(!after(3) && !after(9), "it's still opening");
        assert!(after(11), "it never will");
        opened(Some(("a", 1500, true)));
        assert!(!after(5), "a heavy one, just open");
        opened(Some(("a", 2100, true)));
        assert!(after(5));
        assert!(!start.light("a"));
        opened(Some(("a", 300, false)));
        assert!(!after(1) && !start.light("a"));
        opened(Some(("a", 600, false)));
        assert!(after(1) && start.light("a") && !start.light("b"));
        // (another one picked from the playlist meanwhile, or still the one before)
        opened(Some(("b", 600, false)));
        assert!(!after(1) && after(3));
        opened(Some(("b", 600, true)));
        assert!(!after(3));
    }

    /// How far the decoder is ahead, in a file whose time doesn't start at 0. (The real mpv.)
    #[test]
    fn ahead_in_a_file_that_starts_late() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        link.command("loadfile", &["av://lavfi:color=s=3840x2160:r=60,setpts=PTS+30/TB", "replace"]);
        link.set("pause", "no");
        wait_for(|| link.snapshot().dwidth == 3840);
        std::thread::sleep(Duration::from_millis(200));
        let ahead = decoder_ahead(&mpv.lock().unwrap()).unwrap();
        assert!((0.0..1.0).contains(&ahead), "{ahead} s ahead");
        // (it's waiting to be drawn: not into the next test)
        wait_for(|| !link.opening().holds());
    }

    /// How many pictures each decoder really works on: those read beyond the 12 that are
    /// ready. (The real mpv, all on 13 threads.)
    #[test]
    fn how_many_a_decoder_works_on() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        for (name, file, fps) in [("4k60.mp4", &include_bytes!("../assets/test/4k60.mp4")[..], 60.0), ("av1.webm", &include_bytes!("../assets/test/av1.webm")[..], 60.0)] {
            let mpv = test_mpv();
            let m = mpv.lock().unwrap();
            for (k, v) in [("vd-lavc-threads", "13"), ("pause", "yes"), ("vd-queue-enable", "yes"), ("vd-queue-max-samples", "12"), ("vd-queue-max-bytes", "192MiB")] {
                m.set_property(k, v).unwrap();
            }
            m.command("loadfile", &[&served(file, name)]).unwrap();
            wait_for(|| m.get_property::<i64>("dwidth").unwrap_or(0) > 0);
            std::thread::sleep(Duration::from_millis(700));
            let read = decoder_ahead(&m).unwrap() * fps;
            let working = working_on(&m) as f64;
            assert!((read - 12.0 - working).abs() < 1.6, "{name}: {read} pictures read, {working} being worked on");
        }
    }

    /// A link without sound: no picture is left out either, but it doesn't wait. (The real mpv.)
    #[test]
    fn a_silent_heavy_link_leaves_no_picture_out() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        let online = served(include_bytes!("../assets/test/4k60.mp4"), "video.mp4");
        for (file, how) in [(online.as_str(), "no"), (SMALL, "vo")] {
            link.command("loadfile", &[file, "replace"]);
            link.set("pause", "no");
            wait_for(|| link.snapshot().moves(file));
            assert!(!link.opening().holds());
            assert_eq!(mpv.lock().unwrap().get_property::<String>("framedrop").unwrap(), how, "{file}");
        }
    }

    /// H pressed until it's back at Software: a VP9 link has its pictures ready ahead
    /// again. (The real mpv.)
    #[test]
    fn going_round_the_decoding_methods() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        let online = served(include_bytes!("../assets/test/vp9.webm"), "video.webm");
        link.set("loop-file", "inf");
        link.command("loadfile", &[&online, "replace"]);
        link.set("pause", "no");
        wait_for(|| link.snapshot().moves(&online));
        let samples = || mpv.lock().unwrap().get_property::<i64>("vd-queue-max-samples").unwrap();
        assert_eq!(samples(), 12);
        for how in ["auto-copy", "nvdec", "no"] {
            link.set("hwdec", how);
            wait_for(|| mpv.lock().unwrap().get_property::<String>("hwdec").unwrap() == how);
            std::thread::sleep(Duration::from_millis(400));
            // (this PC has no card for it: software all along)
            assert_eq!(samples(), 12, "{how}");
        }
    }

    /// H pressed while a heavy video plays that the graphics card doesn't know: its reserve
    /// still gets the memory there is. (The real mpv; no card for it here either.)
    #[test]
    fn another_decoding_method_keeps_the_stock() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        link.command("loadfile", &[BIG_WITH_SOUND, "replace"]);
        link.set("pause", "no");
        let get = |name: &str| mpv.lock().unwrap().get_property::<i64>(name).unwrap();
        let stocked = || get("vd-queue-max-bytes") > AHEAD_BYTES as i64;
        wait_for(stocked);
        for how in ["auto-copy", "no", "auto-copy", "no"] {
            link.set("hwdec", how);
            wait_for(|| mpv.lock().unwrap().get_property::<String>("hwdec").unwrap() == how);
            std::thread::sleep(Duration::from_millis(600));
            assert!(stocked(), "{how}: {} bytes", get("vd-queue-max-bytes"));
        }
    }

    #[test]
    fn what_is_decoded_in_strips() {
        assert!(in_strips("vp9", 12) && in_strips("vp9", 8));
        assert!(!in_strips("vp9", 4), "no faster with so few");
        assert!(!in_strips("h264", 12) && !in_strips("av1", 12) && !in_strips("", 12));
    }

    /// A web server for one file: its address
    fn served(file: &'static [u8], name: &str) -> String {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/{name}", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for asked in server.incoming() {
                let Ok(mut s) = asked else { return };
                let _ = s.read(&mut [0; 4096]);
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", file.len());
                let _ = s.write_all(file);
            }
        });
        address
    }

    /// A VP9 link is decoded in strips, before its first picture (changing that later
    /// stops it for seconds); a file of one's own isn't, nor what's opened after the link.
    /// (The real mpv.)
    #[test]
    fn a_vp9_link_is_decoded_in_strips() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        let vp9 = include_bytes!("../assets/test/vp9.webm");
        let own = std::env::temp_dir().join("rmp-test-vp9.webm");
        std::fs::write(&own, vp9).unwrap();
        let (own, online) = (own.to_string_lossy().into_owned(), served(vp9, "video.webm"));
        // (a heavy one in another format has pictures ready ahead, but isn't cut up)
        let big = served(include_bytes!("../assets/test/4k60.mp4"), "video.mp4");
        for (file, strips, ahead) in [(online.as_str(), true, true), (own.as_str(), false, false), (big.as_str(), false, true), (SMALL, false, false), (online.as_str(), true, true)] {
            link.command("loadfile", &[file, "replace"]);
            link.set("pause", "no");
            let since = Instant::now();
            while !link.snapshot().moves(file) {
                assert!(since.elapsed() < Duration::from_secs(10), "waited too long for {file}");
                std::thread::sleep(Duration::from_millis(2));
            }
            let m = mpv.lock().unwrap();
            assert_eq!(m.get_property::<String>("vd-lavc-o").unwrap().contains("thread_type=slice"), strips, "{file}");
            assert_eq!(m.get_property::<String>("vd-queue-enable").unwrap() == "yes", ahead, "{file}");
        }
        let _ = std::fs::remove_file(own);
    }
}
