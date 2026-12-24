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
//! Every other video, and links, start as they always did. A VP9 link is decoded another
//! way, though (`in_strips`), and 12 pictures ahead too.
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

/// Pictures decoded ahead (12 MB each at 4K, twice that in 10 bits, and at most this much)
const AHEAD_PICTURES: usize = 12;
const AHEAD: [(&str, &str); 4] = [
    ("vd-queue-enable", "yes"),
    ("vd-queue-max-samples", "12"), // (AHEAD_PICTURES)
    ("vd-queue-max-secs", "1"),
    ("vd-queue-max-bytes", "192MiB"),
];

/// FFmpeg's option for that (see `in_strips`)
const STRIPS: &str = "thread_type=slice";

/// And while it plays, if there's memory for them: a second's worth ("vd-queue-max-secs"),
/// up to 120 fps
const MOST_PICTURES: i64 = 120;

/// Later than this at two looks (0.1 s apart), pictures count as late; and as on time
/// again below that
const BEHIND: f64 = 0.05;
const ON_TIME: f64 = 0.02;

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

/// How long a video gets before other files are read: from its opening, or (a heavy one,
/// or one that hasn't opened yet) from being asked for
const SETTLED: Duration = Duration::from_millis(500);
const HEAD_START: Duration = Duration::from_secs(2);

/// The window's thread is having mpv draw a picture that's waited for; how many of those
/// it has drawn; and one is waited for
static DRAWING: AtomicBool = AtomicBool::new(false);
static DRAWN: AtomicU32 = AtomicU32::new(0);
static WAITING: AtomicBool = AtomicBool::new(false);

/// (`w`, `h`, `fps`: 0 while not known)
pub fn is_heavy(w: i64, h: i64, fps: f64) -> bool {
    // (a file that doesn't say its frame rate: it may well be 60)
    let fps = if fps > 0.0 { fps } else { 60.0 };
    w.max(0) as f64 * h.max(0) as f64 * fps >= HEAVY
}

/// Whether a video waits for its first picture to be drawn
pub fn waiting() -> bool {
    WAITING.load(Ordering::SeqCst)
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
    /// How far the decoder has read when it's full, in seconds from the picture showing
    full: f64,
    /// How far it has now, and since when
    read: f64,
    since: Instant,
    /// Since when it's the only thing waited for
    waiting: Option<Instant>,
}

impl Reserve {
    /// `working`: how many the decoder works on at once, besides those done
    fn new(fps: f64, working: usize) -> Self {
        let pictures = (AHEAD_PICTURES + working) as f64 - 0.5;
        Self { full: pictures / if fps > 0.0 { fps } else { 60.0 }, read: 0.0, since: Instant::now(), waiting: None }
    }

    /// Whether there's no use waiting for it any longer. `ahead`: how far the decoder has
    /// read now; `ready`: since when there's a first picture (it may have been at that one
    /// for long); `last`: nothing else is waited for.
    fn done(&mut self, ahead: f64, ready: Option<Instant>, last: bool) -> bool {
        if ahead > self.read {
            (self.read, self.since) = (ahead, Instant::now());
        }
        if !last {
            return false;
        }
        let waiting = *self.waiting.get_or_insert_with(Instant::now);
        self.read >= self.full || self.since.max(ready.unwrap_or(waiting)).elapsed() > STUCK || waiting.elapsed() > RESERVE_LIMIT
    }
}

#[derive(Default)]
struct Pace {
    /// More pictures are kept ready than the 12 of the start
    ready: Option<Ready>,
    late: Late,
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
            if now.saturating_duration_since(since) < Duration::from_secs(1) {
                return None;
            }
            if (late - was).abs() > 0.01 {
                self.shown = Some((late, now));
                return None;
            }
        }
        (self.before, self.shown) = (false, None);
        Some("vo")
    }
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
    match m.get_property::<i64>("vd-lavc-threads").unwrap_or(0) {
        // (mpv's own choice: one more than the processor has)
        0 => std::thread::available_parallelism().map_or(1, |n| n.get() + 1).min(16),
        n => n.max(1) as usize,
    }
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
    held: Mutex<Option<Held>>,
    /// `DRAWN` as a video opened that isn't held, until it starts: held then if its sound
    /// turns out to start late
    watched: Mutex<Option<u32>>,
    /// The file that opened last, when, and whether it's a heavy video
    opened: Mutex<Option<(String, Instant, bool)>>,
    /// A silent heavy video of which every picture shows, as long as it keeps up: when it
    /// was last looked at, and where it was then (None: it wasn't moving)
    unhurried: Mutex<Option<Option<(Instant, f64)>>>,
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
            let strips = in_strips(&picture_codec(m), processor_threads());
            if strips {
                let _ = m.set_property("file-local-options/vd-lavc-o", STRIPS);
            }
            // (one picture at a time, none would be ready ahead for a slow one. Not where a
            // graphics card keeps them: it has only so many pictures to fill)
            let ahead = strips || video.as_ref().is_some_and(|v| v.heavy);
            if ahead && m.get_property::<String>("hwdec").is_ok_and(|h| h != "nvdec") {
                set_ahead(m);
            }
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
        WAITING.store(true, Ordering::SeqCst);
        if !heavy && !video.silent {
            *self.watched.lock().unwrap_or_else(|e| e.into_inner()) = Some(drawn);
            return;
        }
        // (not with the graphics card decoding: it has only so many pictures to fill)
        let mut reserve = None;
        if heavy && m.get_property::<String>("hwdec").is_ok_and(|h| h == "no") {
            set_ahead(m);
            reserve = Some(Reserve::new(video.fps, working_on(m)));
        }
        // (nothing to keep up with: every picture shows, a late one late)
        if heavy && video.silent {
            let _ = m.set_property("file-local-options/framedrop", "no");
            *self.unhurried.lock().unwrap_or_else(|e| e.into_inner()) = Some(None);
        }
        let paused = m.get_property::<bool>("pause").unwrap_or(false);
        let _ = m.set_property("pause", "yes");
        *held = Some(Held { since: Instant::now(), ready: None, drawn, reserve, play: !paused });
    }

    /// Whether `path`, asked for `waited` ago, has had its start to itself, so that other
    /// files can be read from the same disk
    pub fn settled(&self, path: &str, waited: Duration) -> bool {
        let opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        waited >= HEAD_START
            || opened.as_ref().is_some_and(|(p, at, heavy)| p == path && !heavy && at.elapsed() >= SETTLED)
    }

    /// Whether `path` is open and a heavy video
    pub fn heavy(&self, path: &str) -> bool {
        self.opened.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|(p, _, heavy)| p == path && *heavy)
    }

    /// mpv says playback (re)starts: the first picture is ready
    pub fn ready(&self, m: &Mpv, path: String, width: i64) {
        {
            let mut s = self.starts.lock().unwrap_or_else(|e| e.into_inner());
            *s = (s.0 + 1, path, width);
        }
        let mut held = self.lock();
        if let Some(h) = held.as_mut() {
            h.ready.get_or_insert_with(Instant::now);
            return;
        }
        let Some(drawn) = self.watched.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let paused = m.get_property::<bool>("pause").unwrap_or(true);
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
        let Some(h) = held.as_mut() else { return false };
        if on {
            Self::forget(&mut held);
        } else {
            h.play = true;
        }
        true
    }

    /// Have mpv open something (`open`): what was held isn't any more
    pub fn replace(&self, m: &Mpv, open: impl FnOnce()) {
        let mut held = self.lock();
        *self.opened.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.unhurried.lock().unwrap_or_else(|e| e.into_inner()) = None;
        open();
        if held.as_ref().is_some_and(|h| h.play) {
            let _ = m.set_property("pause", "no");
        }
        Self::forget(&mut held);
        *self.watched.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Let it play if its first picture is drawn (and a heavy one's reserve is full).
    /// True: still held, look again soon.
    pub fn tick(&self, m: &Mpv) -> bool {
        let mut held = self.lock();
        let Some(h) = held.as_mut() else { return false };
        let drawn = !DRAWING.load(Ordering::SeqCst)
            && h.ready.is_some_and(|r| DRAWN.load(Ordering::SeqCst) != h.drawn || r.elapsed() > UNDRAWN);
        let full = h.reserve.as_mut().is_none_or(|r| r.done(decoder_ahead(m).unwrap_or(0.0), h.ready, drawn));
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
        if moving {
            self.keep_pace(m, at, heavy);
        }
        self.not_in_slow_motion(m, at, moving);
    }

    /// Pictures kept ready, and what happens to late ones: see the notes at the top
    fn keep_pace(&self, m: &Mpv, at: f64, heavy: Option<f64>) {
        let mut pace = self.pace.lock().unwrap_or_else(|e| e.into_inner());
        let far = heavy.is_some() && m.get_property::<String>("hwdec-current").is_ok_and(|h| h == "no");
        if far {
            if pace.ready.is_none() {
                let _ = m.set_property("file-local-options/vd-queue-max-bytes", stock(free_memory()) as i64);
            }
            if let Some(pictures) = pace.grow(at) {
                let _ = m.set_property("file-local-options/vd-queue-max-samples", pictures);
            }
        } else if pace.ready.take().is_some() {
            set_ahead(m);
        }
        // (0 without sound: nothing to be late for)
        let late = heavy.map_or(0.0, |_| m.get_property::<f64>("avsync").unwrap_or(0.0));
        let waiting = if late > BEHIND {
            let fps = heavy.unwrap_or(0.0);
            // (mpv doesn't say after a link's quality was changed: slow drawing tells, then.
            // Not otherwise: with every core busy decoding, it's slow now and then too)
            decoder_ahead(m).map(|a| ready(a, working_on(m), fps)).or_else(|| {
                (!draws_quickly(DRAW_TIME.load(Ordering::Relaxed) as f64 / 1000.0, fps)).then_some(f64::MAX)
            })
        } else {
            None // (not asked for then)
        };
        if let Some(how) = pace.late.look(late, waiting, Instant::now()) {
            let _ = m.set_property("file-local-options/framedrop", how);
        }
    }

    /// A PC that can't keep up at all isn't to play a silent video in slow motion: there
    /// pictures are left out after all
    fn not_in_slow_motion(&self, m: &Mpv, at: f64, moving: bool) {
        let mut unhurried = self.unhurried.lock().unwrap_or_else(|e| e.into_inner());
        let Some(from) = unhurried.as_mut() else { return };
        let Some((since, was)) = (*from).filter(|_| moving) else {
            *from = moving.then(|| (Instant::now(), at));
            return;
        };
        let took = since.elapsed().as_secs_f64();
        if took < 1.0 {
            return;
        }
        *from = Some((Instant::now(), at));
        if too_slow(took, at - was, m.get_property::<f64>("speed").unwrap_or(1.0)) {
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

/// Whether a video that went on by `went` seconds in `took` (played at `speed`) runs slow
fn too_slow(took: f64, went: f64, speed: f64) -> bool {
    // (backwards: it jumped)
    (0.0..0.85 * took * speed).contains(&went)
}

/// By a file's name (one it doesn't know may be a video)
fn is_a_video(path: &str) -> bool {
    use crate::files::{media_kind, MediaKind};
    !matches!(media_kind(path), Some(MediaKind::Image | MediaKind::Music))
}

/// The picture of what's opening, if it has one
fn video_in(m: &Mpv) -> Option<Video> {
    let mut video: Option<(bool, f64)> = None;
    let mut silent = true;
    for i in 0..m.get_property::<i64>("track-list/count").unwrap_or(0) {
        let of = |what: &str| format!("track-list/{i}/{what}");
        match m.get_property::<String>(&of("type")).unwrap_or_default().as_str() {
            "audio" => silent = false,
            // (not a cover)
            "video" if !m.get_property::<bool>(&of("image")).unwrap_or(false) => {
                let size = |what: &str| m.get_property::<i64>(&of(what)).unwrap_or(0);
                let fps = m.get_property::<f64>(&of("demux-fps")).unwrap_or(0.0);
                let heavy = is_heavy(size("demux-w"), size("demux-h"), fps);
                if heavy || video.is_none() {
                    video = Some((heavy, fps));
                }
            }
            _ => {}
        }
    }
    video.map(|(heavy, fps)| Video { heavy, fps, silent })
}

/// Have the file opening decoded 12 pictures ahead
fn set_ahead(m: &Mpv) {
    for (name, value) in AHEAD {
        let _ = m.set_property(&format!("file-local-options/{name}"), value);
    }
}

/// How many bytes of pictures a heavy video may have ready, with so many free in memory:
/// at 4K 60 pictures are 750 MB, a second's worth, and 12 are 192 MB in 10 bits
fn stock(free: u64) -> u64 {
    (free / 4).clamp(192 << 20, 768 << 20)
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

/// The format of an online video's picture ("" without one)
fn picture_codec(m: &Mpv) -> String {
    (0..m.get_property::<i64>("track-list/count").unwrap_or(0))
        .find(|i| m.get_property::<String>(&format!("track-list/{i}/type")).is_ok_and(|t| t == "video"))
        .and_then(|i| m.get_property::<String>(&format!("track-list/{i}/codec")).ok())
        .unwrap_or_default()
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
    Some(read_to(&state, "video")? - m.get_property::<f64>("time-pos").ok()?)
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
    /// 2 seconds after a heavy one was asked for, or one that takes long. (The real mpv.)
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
        let reserve = |fps| Reserve { read: 0.05, since: ago(300).unwrap(), ..Reserve::new(fps, 4) }; // (4 threads)
        assert!(!reserve(60.0).done(0.05, ago(2), true), "its first picture has only just come");
        assert!(reserve(60.0).done(0.05, ago(200), true), "no further since that");
        assert!(!reserve(60.0).done(0.2, ago(200), true), "it has read on");
        assert!(reserve(60.0).done(0.26, ago(2), true), "full: 12 and one for each of 4 threads");
        assert!(!reserve(60.0).done(0.26, ago(2), false), "not drawn yet");
        assert!(!reserve(30.0).done(0.26, ago(2), true));
        assert!(!reserve(0.0).done(0.2, ago(2), true) && reserve(0.0).done(0.26, ago(2), true), "60 when it doesn't say");
    }

    /// Without sound there's nothing to keep up with: no picture of a heavy video is left
    /// out. With sound, and in the next video, as always. (The real mpv.)
    #[test]
    fn a_silent_heavy_video_leaves_no_picture_out() {
        let _one = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        let mpv = test_mpv();
        let link = MpvLink::start(mpv.clone());
        for (file, how, heavy) in [(BIG, "no", true), (BIG_WITH_SOUND, "vo", true), (BIG, "no", true), (SILENT, "vo", false)] {
            link.command("loadfile", &[file, "replace"]);
            link.set("pause", "no");
            let since = Instant::now();
            while !link.snapshot().moves(file) {
                assert!(since.elapsed() < Duration::from_secs(10), "waited too long");
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(link.opening().heavy(file), heavy, "{file}");
            assert!(!link.opening().heavy("another file"));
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

    #[test]
    fn whether_a_video_keeps_up() {
        assert!(!too_slow(1.0, 0.95, 1.0) && !too_slow(1.0, 0.88, 1.0), "a little late");
        assert!(too_slow(1.0, 0.5, 1.0));
        assert!(!too_slow(1.0, 0.5, 0.5) && too_slow(1.0, 1.0, 2.0), "its speed set to that");
        assert!(!too_slow(1.0, -3.0, 1.0) && !too_slow(1.0, 9.0, 1.0), "it jumped");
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
        assert_eq!(l.look(0.3, none, at(1500)), None, "ever later");
        assert_eq!(l.look(0.2, Some(0.1), at(2600)), None, "catching up by itself");
        assert_eq!(l.look(0.01, none, at(3000)), Some("vo"));
        // On a 60 Hz screen it can't catch up by itself: as late as it was, a second later
        assert_eq!((l.look(0.3, none, at(4000)), l.look(0.3, none, at(4100))), (None, Some("no")));
        assert_eq!(l.look(0.302, none, at(4500)), None);
        assert_eq!(l.look(0.297, none, at(5200)), Some("vo"));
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
        assert_eq!(l.look(0.6, None, at(500)), None);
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
        for (file, how) in [(BIG_AND_TOO_SLOW, "no"), (BIG_AND_SLOW, "vo"), (SMALL_AND_TOO_SLOW, "vo"), (BIG_AND_TOO_SLOW, "no")] {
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
