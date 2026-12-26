//! Every conversation with mpv (except drawing) happens on this background thread.
//!
//! mpv's embedding docs require that the thread which draws the video never waits
//! for mpv's core, or the two can deadlock. Reading a property (time, volume, ...)
//! is such a wait. Old mpv (0.36 / early 2024) never made its core wait for the
//! drawing thread, so it didn't matter; newer mpv does, e.g. right after the
//! window size changes. Then our UI thread waited for the core, the core waited
//! for the video thread, and the video thread waited for us to draw, until a
//! 200 ms timeout broke it ("mpv_render_context_render() not being called or
//! stuck" in mpv's log). That was the resize hitching.
//!
//! So the UI never calls mpv directly any more: it queues requests here and reads
//! the latest state from a snapshot that this thread refreshes ~10 times a second.

use libmpv2::Mpv;
use std::collections::HashMap;
use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The player state as last seen by the worker
#[derive(Clone, Default)]
pub struct Snapshot {
    /// False until the first refresh has happened
    pub valid: bool,
    /// When `time_pos` was read (the UI moves the seek bar on smoothly from there)
    pub taken: Option<Instant>,
    /// How many times playback had (re)started when it was read, see PLAYBACK_RESTARTS
    pub restarts: u64,
    pub time_pos: f64,
    pub duration: f64,
    pub volume: f64,
    pub paused: bool,
    /// It really plays: pictures (or sound) are moving on. Not while a file is still
    /// opening, though it isn't paused then either.
    pub moving: bool,
    /// Some of what was opened last has been decoded: it's certain that it plays
    pub played: bool,
    /// It's going on by one picture (`frame-step`), which mpv does by playing for a moment:
    /// "paused" and not "moving" for the player all the same
    pub stepping: bool,
    pub muted: bool,
    pub eof: bool,
    /// Displayed video size (0 for audio-only / nothing loaded)
    pub dwidth: i64,
    pub dheight: i64,
    /// The picture's own size, before any turn (dwidth / dheight are after both
    /// its own and the player's)
    pub width: i64,
    pub height: i64,
    /// The turn the file itself asks for (a phone photo or video held upright),
    /// in degrees; not the player's own (video-rotate)
    pub rotate: i64,
    /// The video's frame rate (0 if unknown / no video)
    pub fps: f64,
    /// The file these details belong to (as passed to loadfile)
    pub path: String,
    /// No file loaded (also after a file / link failed to open)
    pub idle: bool,
    /// The title mpv knows the file by (a link's video title, once yt-dlp found it)
    pub media_title: String,
    /// Chapters (start time in seconds, title), empty if the file has none
    pub chapters: Arc<Vec<(f64, String)>>,
    /// The file's subtitle tracks (mpv's track id, the name shown in the
    /// subtitles menu), and the one showing (0: none)
    pub subs: Arc<Vec<(i64, String)>>,
    pub sid: i64,
    /// Video / audio details, only filled while the info overlay is open
    pub info: Arc<Vec<InfoRow>>,
    /// Which picture stream of a link is showing: "" the one it opened with, else
    /// the address of the one switched to; None without a picture (or not a link)
    pub picture: Option<String>,
    /// How many times a quality picked couldn't be shown (it goes up by one then)
    pub picture_failures: u32,
    /// The link it was told to open, once mpv is on it ("" for a file). `path` can
    /// be another address then: a playlist's link turns into those of its videos.
    pub link: String,
    /// A still picture is open (not a song's cover): it has no length or position
    pub still: bool,
    /// Files and links that didn't open: how many so far, and the last one (for a
    /// link, `link_info` has the reason, if yt-dlp gave one)
    pub failed: (u32, String),
    /// The last link's details from yt-dlp (or why it failed), once known
    pub link_info: Option<Arc<crate::online::LinkInfo>>,
    /// What the picture is: a real video, a song's cover art, or nothing (a song
    /// without a cover)
    pub video_kind: VideoKind,
    /// A song's artist and album tags ("" if it has none)
    pub artist: String,
    pub album: String,
    /// The year it came out, from its date tag ("" if none)
    pub year: String,
    /// The sound's codec ("flac", "mp3"...) and sample rate, for the FORMAT line
    pub audio_codec: String,
    pub audio_rate: i64,
    /// The sound's bitrate as it plays (bits/s; mpv works it out from the
    /// packets and refreshes it about once a second), for variable-bitrate songs
    pub audio_bitrate: f64,
    /// How many frames the file has, as mpv reckons it (0 if unknown: a still picture,
    /// or a very short animated one)
    pub frames: i64,
    /// Whether mpv takes its picture for a still one (it says so as soon as the file is
    /// open; None: not yet, or there's no picture)
    pub image: Option<bool>,
    /// The sound devices to play on (mpv's name, a short name to show), without
    /// "Windows default". Only kept up to date while asked for (`want_devices`).
    pub audio_devices: Arc<Vec<(String, String)>>,
}

impl Snapshot {
    /// mpv is on `file`, or on something that link turned into
    pub fn plays(&self, file: &str) -> bool {
        if crate::online::is_url(file) { self.link == file && !self.path.is_empty() } else { self.path == file }
    }

    /// `file` has played to its end. (Not the one before it: a reading taken just
    /// before another file was opened still says so, and skipped that one.)
    pub fn ended(&self, file: &str) -> bool {
        self.eof && self.plays(file)
    }

    /// `file` really plays (see `moving`)
    pub fn moves(&self, file: &str) -> bool {
        self.moving && self.plays(file)
    }
}

/// What is in the current file's picture
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum VideoKind {
    /// Not known yet (nothing open, or the file is still opening)
    #[default]
    Unknown,
    /// Sound only: no picture at all
    None,
    /// Sound with an embedded cover picture (album art)
    Cover,
    /// A video or a picture
    Video,
}

/// A line of the info overlay
#[derive(Clone)]
pub enum InfoRow {
    /// A heading ("Video", "Audio", ...)
    Section(&'static str),
    /// Label and value
    Item(&'static str, String),
}

enum Job {
    Set(String, String),
    Command(String, Vec<String>),
    /// true: switch on the live-resize settings (saving the current ones); false: restore
    ResizeMode(bool),
    /// Nothing to do, just refresh the snapshot now (instead of at the next tick)
    Wake,
    /// Play the sound on this device (mpv's name; "" = Windows default)
    AudioDevice(String),
    /// Show another of the link's picture streams, see quality.rs
    Picture(Picture),
}

/// A picture for the link playing (its quality), the sound carrying on
#[derive(Clone, Debug, PartialEq)]
pub enum Picture {
    /// None: only the sound
    Off,
    /// The one it opened with
    Own,
    /// The stream at this address
    Stream(String),
}

/// How many times mpv has said playback (re)started: a file's first picture is
/// ready (also after a seek). Counted by mpv's event thread.
pub static PLAYBACK_RESTARTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// What playback last (re)started for: the file, as given to mpv, and its
/// picture's own size and turn then (before the player's turn: mpv's width,
/// height, video-dec-params/rotate. Not dwidth / dheight: they're after every
/// turn, and right after the player turns a picture they can still be the old
/// ones when mpv says it's showing it again.)
pub static RESTART: Mutex<(String, i64, i64, i64)> = Mutex::new((String::new(), 0, 0, 0));

/// Signalled each time those two change
static RESTARTED: Condvar = Condvar::new();

/// Wait for mpv to say that a file is showing, `told` being how many times it had: it does
/// about a ms after its picture was picked up (see `pick_up`). Not long: should it not say
/// so, the redraws after this one see to it. (It can be the picture before the one wanted,
/// going through them quickly: that one is no reason to wait on either.)
pub fn wait_till_told(told: u64) {
    let not_yet = |_: &mut _| PLAYBACK_RESTARTS.load(Ordering::Relaxed) <= told;
    let last = RESTART.lock().unwrap_or_else(|e| e.into_inner());
    let _ = RESTARTED.wait_timeout_while(last, Duration::from_millis(20), not_yet);
}

/// That the file or link opened last didn't open, and what yt-dlp said about it (""
/// for a file): kept by `a_file_failed`, taken by the mpv thread
type FailedToOpen = Arc<Mutex<Option<String>>>;

// (libmpv2 has no call for mpv's hooks)
unsafe extern "C" {
    fn mpv_hook_add(ctx: *mut std::ffi::c_void, reply_userdata: u64, name: *const std::ffi::c_char, priority: i32) -> i32;
    fn mpv_hook_continue(ctx: *mut std::ffi::c_void, id: u64) -> i32;
}

/// mpv's "a hook has been reached" event: which, and the number to go on with
const EVENT_HOOK: u32 = 25;
#[repr(C)]
struct HookEvent {
    name: *const std::ffi::c_char,
    id: u64,
}

/// Have mpv stop at this point of opening a file (its "hooks") until `leave_hook`
pub(crate) fn add_hook(m: &Mpv, name: &'static CStr, priority: i32) {
    unsafe { mpv_hook_add(m.ctx.as_ptr().cast(), 0, name.as_ptr(), priority) };
}

/// Whether mpv is waiting at a hook: which one, and the number for `leave_hook`
pub(crate) fn hook_reached(event: &libmpv2::events::Event) -> Option<(&'static CStr, u64)> {
    let libmpv2::events::Event::Deprecated(e) = event else { return None };
    if e.event_id as u32 != EVENT_HOOK || e.data.is_null() {
        return None;
    }
    let hook = unsafe { &*e.data.cast::<HookEvent>() };
    // (its name goes with the event; only these are ever asked for)
    let name = unsafe { CStr::from_ptr(hook.name) };
    Some((if name == ON_FAIL { ON_FAIL } else { ON_PRELOADED }, hook.id))
}

pub(crate) fn leave_hook(m: &Mpv, id: u64) {
    unsafe { mpv_hook_continue(m.ctx.as_ptr().cast(), id) };
}

/// A file didn't open, and mpv hasn't moved on yet: its yt-dlp script throws yt-dlp's
/// answer away then, and with it the reason. (Only for one that fails, after the
/// script's own turn at 10: opening a file that works doesn't wait for this.)
const ON_FAIL: &CStr = c"on_load_fail";
/// A file is open, its tracks known, but no decoder has started yet
pub(crate) const ON_PRELOADED: &CStr = c"on_preloaded";

/// mpv is waiting at `ON_FAIL`
fn a_file_failed(m: &Mpv, failed: &FailedToOpen) {
    // (-1: this was replaced by another file while it opened)
    let current = m.get_property::<i64>("playlist-playing-pos").is_ok_and(|p| p >= 0);
    if current {
        let link = m.get_property::<String>("path").is_ok_and(|p| crate::online::is_url(&p));
        let answer = if link { m.get_property::<String>(crate::online::YTDL_RESULT).unwrap_or_default() } else { String::new() };
        *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(answer);
    }
}

pub struct MpvLink {
    tx: mpsc::Sender<Job>,
    state: Arc<Mutex<Arc<Snapshot>>>,
    want_info: Arc<AtomicBool>,
    want_devices: Arc<AtomicBool>,
    start: Arc<crate::heavy::Start>,
}

/// mpv's "yes" / "no"
pub fn yn(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

impl MpvLink {
    pub fn start(mpv: Arc<Mutex<Mpv>>) -> Self {
        Self::start_with(mpv, false)
    }

    /// For the seek-bar thumbnails' own mpv: its snapshot has only the position,
    /// length and picture size (all the thumbnails read), and it isn't listened
    /// to for PLAYBACK_RESTARTS / RESTART, which are the main player's
    pub fn start_lite(mpv: Arc<Mutex<Mpv>>) -> Self {
        Self::start_with(mpv, true)
    }

    fn start_with(mpv: Arc<Mutex<Mpv>>, lite: bool) -> Self {
        // (the thumbnails' mpv: its events aren't wanted, and with nothing
        // reading them its queue would fill and overflow)
        if lite {
            if let Ok(m) = mpv.lock() {
                // (each on its own: libmpv2's disable_all_events stops at the
                // first number this mpv doesn't have)
                for id in 2..32_u32 {
                    let _ = m.disable_event(id as _);
                }
            }
        }
        let (tx, rx) = mpsc::channel();
        let gave_up = FailedToOpen::default();
        let start = Arc::new(crate::heavy::Start::default());
        // mpv's events, on a thread of their own (only two things are listened
        // for: a file's first picture being ready, see PLAYBACK_RESTARTS and
        // RESTART, and a file that doesn't open, see ON_FAIL). mpv
        // takes calls from any thread, so this waits without holding the lock.
        if let Some(guard) = (!lite).then(|| mpv.lock().ok()).flatten() {
            // (mpv lives as long as the player: it's never dropped, the process
            // just ends)
            let events: &'static Mpv = unsafe { std::mem::transmute::<&Mpv, &'static Mpv>(&*guard) };
            add_hook(events, ON_FAIL, 20);
            add_hook(events, ON_PRELOADED, 0);
            let (wake, failed, start) = (tx.clone(), gave_up.clone(), start.clone());
            let _ = std::thread::Builder::new().name("mpv-events".into()).spawn(move || loop {
                match events.wait_event(1.0) {
                    Some(Ok(libmpv2::events::Event::PlaybackRestart)) => {
                        let path = events.get_property::<String>("path").unwrap_or_default();
                        let w = events.get_property::<i64>("width").unwrap_or(0);
                        let h = events.get_property::<i64>("height").unwrap_or(0);
                        let rotate = events.get_property::<i64>("video-dec-params/rotate").unwrap_or(0);
                        // (the next file already on its way while these were read
                        // (stepping quickly): its name with this one's size would
                        // be wrong, so nothing is stored; its own restart follows)
                        let same = events.get_property::<String>("path").is_ok_and(|p| p == path);
                        {
                            let mut last = RESTART.lock().unwrap_or_else(|e| e.into_inner());
                            if same {
                                *last = (path.clone(), w, h, rotate);
                            }
                            // (counted under the lock, or `wait_till_told` could miss it)
                            PLAYBACK_RESTARTS.fetch_add(1, Ordering::Relaxed);
                        }
                        RESTARTED.notify_all();
                        start.ready(events, path, w);
                        // (the position now, for the seek bar)
                        let _ = wake.send(Job::Wake);
                    }
                    Some(Ok(libmpv2::events::Event::Shutdown)) => break,
                    Some(Ok(event)) => {
                        if let Some((hook, id)) = hook_reached(&event) {
                            if hook == ON_FAIL {
                                a_file_failed(events, &failed);
                            } else {
                                start.preloaded(events);
                            }
                            leave_hook(events, id);
                            // (a heavy video's first picture is looked for from now on)
                            if start.holds() {
                                let _ = wake.send(Job::Wake);
                            }
                        }
                    }
                    _ => {}
                }
            });
        }
        let state = Arc::new(Mutex::new(Arc::new(Snapshot::default())));
        let want_info = Arc::new(AtomicBool::new(false));
        let want_devices = Arc::new(AtomicBool::new(false));
        let (st, wi, wd, wake, opening) = (state.clone(), want_info.clone(), want_devices.clone(), tx.clone(), start.clone());
        std::thread::Builder::new()
            .name("mpv-link".into())
            .spawn(move || run(mpv, rx, wake, st, wi, wd, gave_up, opening, lite))
            .expect("could not start the mpv worker thread");
        Self { tx, state, want_info, want_devices, start }
    }

    /// Set a property (any value mpv accepts as text: "yes", "80", "12.5", ...)
    pub fn set(&self, name: &str, value: impl ToString) {
        let _ = self.tx.send(Job::Set(name.to_owned(), value.to_string()));
    }

    pub fn command(&self, name: &str, args: &[&str]) {
        let _ = self.tx.send(Job::Command(name.to_owned(), args.iter().map(|s| s.to_string()).collect()));
    }

    pub fn resize_mode(&self, on: bool) {
        let _ = self.tx.send(Job::ResizeMode(on));
    }

    pub fn want_info(&self, on: bool) {
        // Just switched on: refresh right away, so the overlay has its details
        // within a moment instead of at the next 100 ms tick
        if !self.want_info.swap(on, Ordering::Relaxed) && on {
            let _ = self.tx.send(Job::Wake);
        }
    }

    /// Keep the list of sound devices up to date (while the Sound tab is open)
    pub fn want_devices(&self, on: bool) {
        if !self.want_devices.swap(on, Ordering::Relaxed) && on {
            let _ = self.tx.send(Job::Wake);
        }
    }

    /// Change the quality of the link playing: a few seconds later, the sound going
    /// on, see quality.rs
    pub fn show_picture(&self, p: Picture) {
        let _ = self.tx.send(Job::Picture(p));
    }

    /// Play the sound on this device (mpv's name; "" = Windows default). If it
    /// isn't connected, the Windows default plays until it is.
    pub fn audio_device(&self, name: &str) {
        let _ = self.tx.send(Job::AudioDevice(name.to_owned()));
    }

    /// How the file being played started (see heavy.rs), also for other threads
    pub fn opening(&self) -> Arc<crate::heavy::Start> {
        self.start.clone()
    }

    /// The most recent state. Never waits for mpv. (Shared, not copied: it's
    /// read every frame and changes ten times a second.)
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

/// Settings switched off during a live window resize: both put the window size
/// (height / shrink ratio) into mpv's shaders, forcing a recompile per new size.
const RESIZE_SETTINGS: [(&str, &str); 2] = [("dither-depth", "no"), ("correct-downscaling", "no")];

/// A JPEG XL picture that hasn't shown this long after it opened never will
const ENDLESS: Duration = Duration::from_secs(10);

/// How long after the last thing asked of mpv its state is still read as often as
/// while playing (a jump while paused takes a moment to show)
const REST_AFTER: Duration = Duration::from_millis(1500);

#[allow(clippy::too_many_arguments)]
fn run(mpv: Arc<Mutex<Mpv>>, rx: mpsc::Receiver<Job>, wake: mpsc::Sender<Job>, state: Arc<Mutex<Arc<Snapshot>>>, want_info: Arc<AtomicBool>, want_devices: Arc<AtomicBool>, gave_up: FailedToOpen, start: Arc<crate::heavy::Start>, lite: bool) {
    let mut resize_saved: Option<Vec<(String, String)>> = None;
    let mut dev = DeviceState::default();
    // Chapters are re-read only when the file or the chapter count changes
    let mut chapter_key: (String, i64) = (String::new(), -1);
    let mut chapters: Arc<Vec<(f64, String)>> = Arc::new(Vec::new());
    let mut subs_key: (String, i64) = (String::new(), -1);
    let mut subs: Arc<Vec<(i64, String)>> = Arc::new(Vec::new());
    // (and, read with those, its first sound track)
    let mut sound: Option<i64> = None;
    // Just after a file is opened, the snapshot is refreshed more often, so its
    // length, chapters and picture size reach the UI without waiting a full tick
    let mut quick_until: Option<Instant> = None;
    // yt-dlp's answer about the last link: the link opened ("" for a file), the
    // address read about (that link, or a video of its playlist), what was found
    let (mut link, mut link_read) = (String::new(), String::new());
    // What didn't open (`Snapshot::failed`); and the file or link being opened, when
    // it was handed to mpv (None: it plays, or has failed) and how many times
    // playback had started by then
    let mut failed = (0_u32, String::new());
    let mut file = String::new();
    let mut opening: Option<Instant> = None;
    let mut starts = 0;
    // Whether any of that file has been decoded, and whether it was found to have nothing in
    // it that can
    let (mut played, mut nothing) = (false, false);
    let mut link_info: Option<Arc<crate::online::LinkInfo>> = None;
    // Changing a link's quality, and how soon that has something to do
    let mut quality = crate::quality::Switcher::new();
    let mut quality_next: Option<Duration> = None;
    // A heavy video waits for its first picture to be drawn (see heavy.rs)
    let mut held = false;
    // Nothing moves by itself (paused, a picture, or nothing open), and since when nothing has
    // been asked of mpv
    let mut resting = false;
    let mut last_job = Instant::now();
    // Going on one picture (`Snapshot::stepping`), since when
    let mut stepping: Option<Instant> = None;
    // mpv went on to another file during the last reading: read it all again
    let mut again = false;
    loop {
        // Wait for work, or refresh the snapshot every 100 ms (25 ms just after a
        // file was opened; twice a second is plenty while nothing moves)
        // (and until a step to the next picture is done: the seek bar goes with it)
        let quick = stepping.is_some() || quick_until.is_some_and(|t| Instant::now() < t);
        let rest = resting && last_job.elapsed() > REST_AFTER;
        let tick = Duration::from_millis(if quick { 25 } else if rest { 500 } else { 100 });
        let tick = quality_next.map_or(tick, |t| t.min(tick));
        let tick = if held { Duration::from_millis(4) } else { tick };
        let tick = if std::mem::take(&mut again) { Duration::ZERO } else { tick };
        let mut jobs = Vec::new();
        match rx.recv_timeout(tick) {
            Ok(job) => jobs.push(job),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(job) = rx.try_recv() {
            jobs.push(job);
        }
        if !jobs.is_empty() {
            last_job = Instant::now();
        }
        // For repeated settings of the same property (e.g. dragging the seek bar)
        // only the last one matters
        let mut last_set: HashMap<String, usize> = HashMap::new();
        // (the same for seeks: only the last one waiting)
        let mut last_seek: Option<usize> = None;
        for (i, job) in jobs.iter().enumerate() {
            match job {
                Job::Set(name, _) => {
                    last_set.insert(name.clone(), i);
                }
                Job::Command(name, _) if name == "seek" => last_seek = Some(i),
                _ => {}
            }
        }

        let Ok(m) = mpv.lock() else { return };
        for (i, job) in jobs.into_iter().enumerate() {
            match job {
                Job::Set(name, value) => {
                    if last_set.get(&name) == Some(&i) {
                        if name == "time-pos" {
                            quality.before_jump(&m, value.parse().ok());
                        }
                        if name == "hwdec" {
                            start.decoding_method(&m, &value);
                        }
                        if !(name == "pause" && start.pause(value == "yes")) {
                            let _ = m.set_property(&name, value.as_str());
                        }
                    }
                    if name == "pause" {
                        stepping = None;
                    }
                    if name == "pause" && value == "no" {
                        // Until it moves (a moment later), for the seek bar
                        let soon = Instant::now() + Duration::from_millis(300);
                        quick_until = Some(quick_until.map_or(soon, |t| t.max(soon)));
                    }
                }
                Job::Command(name, _) if name == "seek" && last_seek != Some(i) => {}
                Job::Command(name, args) => {
                    if name == "loadfile" {
                        // (the chosen sound device unplugged since the last check:
                        // the Windows default, before the file opens. Opened on a
                        // device that isn't there, a song would stop at once.)
                        // (the list as last read, if that was within the last second:
                        // stepping through a folder doesn't ask Windows again per file)
                        if !dev.preferred.is_empty() {
                            let fresh = dev.read_at.is_some_and(|t| t.elapsed() < Duration::from_secs(1));
                            dev.check(&m, !fresh);
                        }
                        quick_until = Some(Instant::now() + Duration::from_millis(1500));
                        // Each file's chapters and subtitles are read afresh
                        chapter_key = (String::new(), -1);
                        subs_key = (String::new(), -1);
                        // Forget yt-dlp's answer about the last link: opening the same
                        // link again (or the retry after updating yt-dlp) must read the
                        // new answer, not keep the old one. (A video that played before
                        // and has since gone private kept its old "no error".)
                        link_read.clear();
                        link_info = None;
                        *gave_up.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        file = args.first().cloned().unwrap_or_default();
                        link = if crate::online::is_url(&file) { file.clone() } else { String::new() };
                        opening = Some(Instant::now());
                        starts = start.starts().0;
                        (played, nothing) = (false, false);
                        quality.reset();
                    }
                    if name == "seek" || name == "frame-back-step" {
                        let to = args.first().filter(|_| args.get(1).is_some_and(|how| how.starts_with("absolute")));
                        quality.before_jump(&m, to.and_then(|t| t.parse().ok()));
                    }
                    if name == "frame-step" || name == "frame-back-step" {
                        start.step();
                    }
                    match name.as_str() {
                        // (not in a song: there's no next picture, it just plays on)
                        "frame-step" if m.get_property::<bool>("current-tracks/video/albumart").is_ok_and(|cover| !cover) => stepping = Some(Instant::now()),
                        "loadfile" | "frame-back-step" => stepping = None,
                        _ => {}
                    }
                    let args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                    if name == "loadfile" {
                        start.replace(&m, || {
                            let _ = m.command(&name, &args);
                        });
                    } else {
                        let _ = m.command(&name, &args);
                    }
                }
                Job::ResizeMode(true) => {
                    if resize_saved.is_none() {
                        let mut saved = Vec::new();
                        for (k, v) in RESIZE_SETTINGS {
                            if let Ok(old) = m.get_property::<String>(k) {
                                if m.set_property(k, v).is_ok() {
                                    saved.push((k.to_owned(), old));
                                }
                            }
                        }
                        resize_saved = Some(saved);
                    }
                }
                Job::Picture(p) => {
                    quality.pick(&m, p);
                }
                Job::Wake => {}
                Job::AudioDevice(name) => {
                    dev.preferred = name;
                    let read = !dev.preferred.is_empty() || want_devices.load(Ordering::Relaxed);
                    dev.check(&m, read);
                }
                Job::ResizeMode(false) => {
                    if let Some(saved) = resize_saved.take() {
                        for (k, v) in &saved {
                            let _ = m.set_property(k, v.as_str());
                        }
                    }
                }
            }
        }

        held = start.tick(&m);

        // (the thumbnails' mpv: only what they read, not some 30 properties a tick)
        if lite {
            let s = Snapshot {
                valid: true,
                taken: Some(Instant::now()),
                time_pos: m.get_property::<f64>("time-pos").unwrap_or(0.0),
                duration: m.get_property::<f64>("duration").unwrap_or(0.0),
                dwidth: m.get_property::<i64>("dwidth").unwrap_or(0),
                dheight: m.get_property::<i64>("dheight").unwrap_or(0),
                ..Snapshot::default()
            };
            drop(m);
            resting = s.dwidth > 0; // (it's always paused: once the file is open)
            if let Ok(mut st) = state.lock() {
                *st = Arc::new(s);
            }
            continue;
        }
        // (before anything else is read: what follows is at least as new)
        let restarts = PLAYBACK_RESTARTS.load(Ordering::Relaxed);
        // (the next picture is there once mpv has paused again. Should it not: it plays)
        if stepping.is_some_and(|t| t.elapsed() > Duration::from_secs(1) || m.get_property::<bool>("pause").unwrap_or(true)) {
            stepping = None;
        }
        let on = m.get_property::<String>("path").unwrap_or_default();
        let mut s = Snapshot {
            stepping: stepping.is_some(),
            valid: true,
            restarts,
            taken: Some(Instant::now()),
            time_pos: m.get_property::<f64>("time-pos").unwrap_or(0.0),
            duration: m.get_property::<f64>("duration").unwrap_or(0.0),
            volume: m.get_property::<f64>("volume").unwrap_or(0.0),
            paused: stepping.is_some() || m.get_property::<bool>("pause").unwrap_or(true) && !start.holds(),
            played: false,
            moving: stepping.is_none() && !m.get_property::<bool>("core-idle").unwrap_or(true),
            muted: m.get_property::<bool>("mute").unwrap_or(false),
            eof: m.get_property::<bool>("eof-reached").unwrap_or(false),
            dwidth: m.get_property::<i64>("dwidth").unwrap_or(0),
            dheight: m.get_property::<i64>("dheight").unwrap_or(0),
            width: m.get_property::<i64>("width").unwrap_or(0),
            height: m.get_property::<i64>("height").unwrap_or(0),
            rotate: m.get_property::<i64>("video-dec-params/rotate").unwrap_or(0),
            fps: m
                .get_property::<f64>("container-fps")
                .ok()
                .filter(|f| *f > 0.0)
                .or_else(|| m.get_property::<f64>("estimated-vf-fps").ok())
                .unwrap_or(0.0),
            chapters: chapters.clone(),
            subs: subs.clone(),
            sid: m.get_property::<i64>("current-tracks/sub/id").unwrap_or(0),
            info: Arc::default(),
            path: String::new(),
            idle: m.get_property::<bool>("idle-active").unwrap_or(false),
            media_title: m.get_property::<String>("media-title").unwrap_or_default(),
            picture: None,
            picture_failures: 0,
            link: String::new(),
            still: false,
            failed: (0, String::new()),
            link_info: None,
            // (current-tracks/... only exist once the file has opened and its
            // tracks are chosen)
            video_kind: match m.get_property::<bool>("current-tracks/video/albumart") {
                Ok(true) => VideoKind::Cover,
                Ok(false) => VideoKind::Video,
                Err(_) if m.get_property::<i64>("current-tracks/video/id").is_ok() => VideoKind::Video,
                Err(_) if m.get_property::<i64>("current-tracks/audio/id").is_ok() => VideoKind::None,
                Err(_) => VideoKind::Unknown,
            },
            artist: m.get_property::<String>("metadata/by-key/artist").unwrap_or_default(),
            album: m.get_property::<String>("metadata/by-key/album").unwrap_or_default(),
            // (MP3s and most others call it "date" ("2010" or "2010-03-07"), some
            // FLACs "year"; the first four-digit year in it)
            year: ["metadata/by-key/date", "metadata/by-key/year", "metadata/by-key/originaldate"]
                .iter()
                .find_map(|k| m.get_property::<String>(k).ok().and_then(|d| year_in(&d)))
                .unwrap_or_default(),
            audio_codec: m.get_property::<String>("audio-codec-name").unwrap_or_default(),
            audio_rate: m.get_property::<i64>("audio-params/samplerate").unwrap_or(0),
            audio_bitrate: m.get_property::<f64>("audio-bitrate").unwrap_or(0.0),
            frames: m.get_property::<i64>("estimated-frame-count").unwrap_or(0),
            image: m.get_property::<bool>("current-tracks/video/image").ok(),
            audio_devices: Arc::new(Vec::new()),
        };
        // (mpv went on to another file in between: some of it is about the one before, its
        // position or length, say, and none of it can be told apart)
        let path = m.get_property::<String>("path").unwrap_or_default();
        if path != on {
            again = true;
            continue;
        }
        s.path.clone_from(&path);
        // The sound devices: listed while the Sound tab shows them (twice a
        // second), and checked every 3 s while one is chosen (unplugged:
        // the Windows default; plugged back in: that device again) or while
        // none could play the file's sound
        let showing = want_devices.load(Ordering::Relaxed);
        // (every 3 s while just watched for: the list is read holding mpv, so a
        // seek or pause pressed meanwhile waits for it)
        let every = Duration::from_millis(if showing { 500 } else { 3000 });
        if (showing || !dev.preferred.is_empty() || dev.silent.is_some()) && dev.read_at.is_none_or(|t| t.elapsed() >= every) {
            dev.check(&m, true);
        }
        s.audio_devices = dev.list.clone();
        let key = (path.clone(), m.get_property::<i64>("chapter-list/count").unwrap_or(0));
        s.still = s.video_kind == VideoKind::Video && s.duration <= 0.0 && s.image == Some(true);
        // (-1: mpv is still closing what was open before)
        if !link.is_empty() && m.get_property::<i64>("playlist-playing-pos").is_ok_and(|p| p >= 0) {
            s.link.clone_from(&link);
        }
        if key != chapter_key {
            let mut list = Vec::new();
            for i in 0..key.1 {
                let time = m.get_property::<f64>(&format!("chapter-list/{i}/time")).unwrap_or(0.0);
                let title = m
                    .get_property::<String>(&format!("chapter-list/{i}/title"))
                    .ok()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| format!("Chapter {}", i + 1));
                list.push((time, title));
            }
            chapters = Arc::new(list);
            s.chapters = chapters.clone();
            chapter_key = key;
        }
        // The subtitle tracks: read again when the file or its number of tracks
        // changes (a link's subtitles can arrive after it opened)
        let sk = (path.clone(), m.get_property::<i64>("track-list/count").unwrap_or(0));
        if sk != subs_key {
            let mut list = Vec::new();
            sound = None;
            for i in 0..sk.1 {
                let get = |k: &str| m.get_property::<String>(&format!("track-list/{i}/{k}")).unwrap_or_default();
                let kind = get("type");
                if kind != "sub" && (kind != "audio" || sound.is_some()) {
                    continue;
                }
                let Ok(id) = m.get_property::<i64>(&format!("track-list/{i}/id")) else { continue };
                if kind == "audio" {
                    sound = Some(id);
                    continue;
                }
                let flag = |k: &str| m.get_property::<bool>(&format!("track-list/{i}/{k}")).unwrap_or(false);
                let label = sub_label(list.len() + 1, &get("lang"), &get("title"), flag("forced"), &get("external-filename"));
                list.push((id, label));
            }
            number_the_same(&mut list);
            subs = Arc::new(list);
            s.subs = subs.clone();
            subs_key = sk;
        }
        dev.keep_audio_track(&m, &path, sound);
        // A link: once it plays (or mpv gives up on it), read what yt-dlp said
        // about it, once. (The app clears mpv's copy before opening each link.)
        if !s.path.is_empty() && link_info.as_ref().is_some_and(|i| i.url != s.path) {
            // (a file, or the next video of a link's playlist)
            link_info = None;
            quality.reset();
        }
        // Whether anything in the file has been decoded: a picture shown, or sound. (Not its
        // position: mpv puts a damaged video at its end at once. Nor its size and length:
        // they're at the start of the file, which may be all of it that's right.)
        let on_it = if link.is_empty() { s.path == file } else { !s.link.is_empty() };
        played = played || on_it && (s.audio_rate > 0 || m.get_property::<f64>("estimated-vf-fps").is_ok());
        let picture = link.is_empty() && crate::files::media_kind(&file) == Some(crate::files::MediaKind::Image);
        if crate::online::is_url(&s.path) && s.path != link_read && (s.duration > 0.0 || s.time_pos > 0.0 || s.still) {
            // (playing: it has a length or a position, or it's a picture. Not the picture size, which
            // is still the previous video's while a link is being looked up.)
            opening = None;
            let text = m.get_property::<String>(crate::online::YTDL_RESULT).unwrap_or_default();
            let parsed = crate::online::parse_link_result(&text);
            // Nothing there yet: try again next time. (Unless it has been playing a
            // while: a direct link to a media file never goes through yt-dlp, so
            // there's nothing to wait for.)
            if parsed.is_some() || s.time_pos > 5.0 || s.still {
                link_info = parsed.map(|info| Arc::new(crate::online::LinkInfo { url: s.path.clone(), ..info }));
                link_read.clone_from(&s.path);
            }
        } else if let (true, Some(since)) = (s.idle, opening) {
            // mpv gave up on it. (Just handed over, it still says it's idle: then
            // only if it said so at its hook. Not everything that fails gets there.)
            let answer = gave_up.lock().unwrap_or_else(|e| e.into_inner()).take();
            if answer.is_some() || since.elapsed() > Duration::from_secs(1) {
                if !link.is_empty() {
                    link_info = crate::online::parse_link_result(&answer.unwrap_or_default()).map(|info| Arc::new(crate::online::LinkInfo { url: link.clone(), ..info }));
                }
                failed = (failed.0 + 1, file.clone());
                opening = None;
            }
        } else if let (Some(since), true) = (opening, link.is_empty()) {
            // A file: it's playing. (Not once its length is known: mpv can still give
            // up on it then, when it can't decode anything in it.) mpv says so of a
            // damaged picture too: that has to show.
            let (times, path, _) = start.starts();
            if times > starts && path == file && (!picture || played || since.elapsed() > Duration::from_secs(3)) {
                opening = None;
            } else if picture && !played && start.open_for(&file).is_some_and(|t| t > ENDLESS) && m.get_property::<String>("current-tracks/video/codec").is_ok_and(|c| c == "jpegxl") {
                // (a JPEG XL that's cut short: mpv goes on trying to decode it for good,
                // with a whole core, and answers nothing for seconds meanwhile)
                let _ = m.command("stop", &[]);
                failed = (failed.0 + 1, file.clone());
                opening = None;
            }
        }
        // Damaged: mpv got it open, then found nothing in it to play, and is at its end. (It
        // didn't open, then, rather than having ended.) The same for a link when the site
        // refuses the video that yt-dlp found there: mpv opens its streams only once it
        // "plays" it, and has its length from yt-dlp.
        if on_it && s.eof && !played && (link.is_empty() || !s.still) {
            // (a picture is given a moment)
            if !nothing && !(picture && opening.is_some_and(|t| t.elapsed() < Duration::from_millis(500))) {
                failed = (failed.0 + 1, file.clone());
                (nothing, opening) = (true, None);
                if !link.is_empty() {
                    let _ = m.command("stop", &[]);
                }
            }
            s.eof = picture;
        }
        s.played = played;
        s.failed.clone_from(&failed);
        s.link_info = link_info.clone();
        let w = wake.clone();
        start.follow(&m, s.time_pos, s.moving, crate::heavy::is_heavy(s.width, s.height, s.fps).then_some(s.fps));
        quality_next = quality.tick(&m, &mut s, link_info.as_ref(), move || {
            let _ = w.send(Job::Wake);
        });
        if want_info.load(Ordering::Relaxed) {
            let li = link_info.as_ref().filter(|li| li.url == s.path && li.error.is_none());
            let stream = li.and_then(|li| li.stream_showing(s.picture.as_deref()));
            let mut info = read_info(&m, stream.map(|v| v.codec_name.as_str()).filter(|c| !c.is_empty()));
            if let Some(li) = li {
                info.push(InfoRow::Section("Online"));
                for (label, value) in li.info_rows(stream) {
                    info.push(InfoRow::Item(label, value));
                }
            }
            s.info = Arc::new(info);
        }
        drop(m);

        resting = (s.paused || s.idle || s.still) && opening.is_none();
        if let Ok(mut st) = state.lock() {
            *st = Arc::new(s);
        }
    }
}

/// Everything the info overlay shows about the file and playback
fn read_info(m: &Mpv, stream_codec: Option<&str>) -> Vec<InfoRow> {
    use InfoRow::{Item, Section};
    let text = |k: &str| m.get_property::<String>(k).ok().filter(|v| !v.is_empty());
    let float = |k: &str| m.get_property::<f64>(k).ok();
    let int = |k: &str| m.get_property::<i64>(k).ok();
    let mut info = Vec::new();
    // A real video, not a song (with or without its cover picture): only then
    // the Video section and the picture's lines under Playback
    let video = m.get_property::<i64>("current-tracks/video/id").is_ok()
        && !m.get_property::<bool>("current-tracks/video/albumart").unwrap_or(false);

    // ── Video
    if video {
        info.push(Section("Video"));
        let mut fmt = Vec::new();
        // (a quality switched to starts with an empty part, "rawvideo", see
        // quality.rs: what yt-dlp says it is then)
        let format = text("video-format").map(|f| if f == "rawvideo" { stream_codec.map(str::to_owned).unwrap_or(f) } else { f });
        if let Some(c) = format {
            fmt.push(codec_name(&c));
        }
        if let (Some(w), Some(h)) = (int("width"), int("height")) {
            if w > 0 && h > 0 {
                fmt.push(format!("{w}\u{d7}{h}"));
            }
        }
        if let Some(f) = float("container-fps").filter(|f| *f > 0.0).or_else(|| float("estimated-vf-fps")) {
            fmt.push(format!("{} fps", short_num(f)));
        }
        if let Some(pf) = text("video-params/pixelformat") {
            fmt.push(format!("{}-bit", bit_depth(&pf)));
        }
        match text("video-params/gamma").as_deref() {
            Some("pq") => fmt.push("HDR10".into()),
            Some("hlg") => fmt.push("HLG".into()),
            _ => {}
        }
        info.push(Item("Format", if fmt.is_empty() { "\u{2013}".into() } else { fmt.join("  \u{b7}  ") }));
        info.push(Item("Bitrate", float("video-bitrate").map_or("measuring\u{2026}".into(), bitrate)));
        let threads = match int("vd-lavc-threads") {
            Some(1) => "1 thread".to_owned(),
            Some(n) if n > 1 => format!("{n} threads"),
            // (see heavy.rs: a VP9 link)
            _ if text("vd-lavc-o").is_some_and(|o| o.contains("thread_type=slice")) => "all threads, in strips".to_owned(),
            _ => "all threads".to_owned(),
        };
        info.push(Item(
            "Decoder",
            match text("hwdec-current").as_deref() {
                None => "starting\u{2026}".to_owned(),
                Some("no") => format!("Software (CPU)  \u{b7}  {threads}"),
                Some(other) => format!("Hardware ({other})"),
            },
        ));
        let dropped = int("frame-drop-count").unwrap_or(0);
        let dec_dropped = int("decoder-frame-drop-count").unwrap_or(0);
        let late = int("vo-delayed-frame-count").unwrap_or(0);
        let mistimed = int("mistimed-frame-count").unwrap_or(0);
        info.push(Item(
            "Dropped",
            format!("{dropped}  \u{b7}  decoder {dec_dropped}  \u{b7}  late {late}  \u{b7}  mistimed {mistimed}"),
        ));

    }
    // ── Audio
    info.push(Section("Audio"));
    let has_audio = match text("audio-codec-name") {
        Some(codec) => {
            let mut a = vec![codec_name(&codec)];
            if let Some(sr) = int("audio-params/samplerate") {
                a.push(format!("{} kHz", short_num(sr as f64 / 1000.0)));
            }
            if let Some(ch) = text("audio-params/hr-channels") {
                a.push(channels_name(&ch));
            }
            info.push(Item("Format", a.join("  \u{b7}  ")));
            info.push(Item("Bitrate", float("audio-bitrate").map_or("measuring\u{2026}".into(), bitrate)));
            let mut o = Vec::new();
            if let Some(ao) = text("current-ao") {
                o.push(ao.to_uppercase());
            }
            if let Some(sr) = int("audio-out-params/samplerate") {
                o.push(format!("{} kHz", short_num(sr as f64 / 1000.0)));
            }
            if let Some(f) = text("audio-out-params/format") {
                o.push(sample_format_name(&f));
            }
            info.push(Item("Output", if o.is_empty() { "\u{2013}".into() } else { o.join("  \u{b7}  ") }));
            true
        }
        None => {
            info.push(Item("Format", "No audio track".into()));
            false
        }
    };

    // ── Playback
    info.push(Section("Playback"));
    let display = float("display-fps").unwrap_or(0.0);
    let sync = match text("video-sync").as_deref() {
        Some("display-resample") => {
            if m.get_property::<bool>("interpolation").unwrap_or(false) {
                "smooth motion"
            } else {
                "timed to display"
            }
        }
        _ => "timed to audio",
    };
    if video {
        info.push(Item(
            "Display",
            if display > 0.0 { format!("{display:.0} Hz  \u{b7}  {sync}") } else { sync.to_owned() },
        ));
    }
    if has_audio && video {
        let avsync = float("avsync").unwrap_or(0.0) * 1000.0;
        info.push(Item("A/V offset", format!("{avsync:+.0} ms")));
    }
    let scale = text("scale").unwrap_or_default();
    let dscale = text("dscale").unwrap_or_default();
    if video {
        info.push(Item("Scaling", format!("up {scale}  \u{b7}  down {dscale}")));
    }
    let ahead = float("demuxer-cache-duration").unwrap_or(0.0);
    info.push(Item("Buffered", format!("{ahead:.1} s ahead")));
    if let Some(v) = text("mpv-version") {
        info.push(Item("Engine", v));
    }
    info
}

/// "VP9", "H.264", "Opus", ... from FFmpeg's codec names
fn codec_name(c: &str) -> String {
    let c = c.to_ascii_lowercase();
    match c.as_str() {
        "h264" => "H.264",
        "hevc" | "h265" => "HEVC",
        "av1" => "AV1",
        "vp9" => "VP9",
        "vp8" => "VP8",
        "mpeg2video" => "MPEG-2",
        "mpeg4" => "MPEG-4",
        "prores" => "ProRes",
        "aac" => "AAC",
        "opus" => "Opus",
        "mp3" | "mp3float" => "MP3",
        "flac" => "FLAC",
        "vorbis" => "Vorbis",
        "ac3" => "Dolby Digital",
        "eac3" => "Dolby Digital Plus",
        "truehd" => "Dolby TrueHD",
        "dts" => "DTS",
        "alac" => "ALAC",
        "wmav2" | "wmapro" => "WMA",
        _ if c.starts_with("pcm") => "PCM",
        _ => return c.to_uppercase(),
    }
    .to_owned()
}

/// "Stereo", "5.1", ... from mpv's channel layout names
fn channels_name(ch: &str) -> String {
    match ch {
        "mono" => "Mono".to_owned(),
        "stereo" => "Stereo".to_owned(),
        other => other.to_owned(),
    }
}

/// "32-bit float", "16-bit", ... from mpv's sample format names
fn sample_format_name(f: &str) -> String {
    let base = f.trim_end_matches('p');
    match base {
        "float" => "32-bit float".to_owned(),
        "double" => "64-bit float".to_owned(),
        "s16" => "16-bit".to_owned(),
        "s24" => "24-bit".to_owned(),
        "s32" => "32-bit".to_owned(),
        "s64" => "64-bit".to_owned(),
        "u8" => "8-bit".to_owned(),
        _ if f.starts_with("spdif") => "passthrough".to_owned(),
        _ => f.to_owned(),
    }
}

/// Bits per colour from a pixel format name ("yuv420p10" is 10, "p010" is 10,
/// "nv12" / "yuv420p" are 8)
fn bit_depth(pf: &str) -> u32 {
    if pf.starts_with("p010") {
        return 10;
    }
    if pf.starts_with("p016") {
        return 16;
    }
    let digits: String = pf.chars().rev().take_while(|c| c.is_ascii_digit()).collect::<Vec<_>>().into_iter().rev().collect();
    // (only 9..16 are bit depths: "rgb24" or "bgr0" end in digits that aren't)
    digits.parse::<u32>().ok().filter(|n| (9..=16).contains(n)).unwrap_or(8)
}

/// "18.4 Mb/s" or "160 kb/s"
fn bitrate(bits_per_sec: f64) -> String {
    if bits_per_sec >= 1_000_000.0 {
        format!("{:.1} Mb/s", bits_per_sec / 1_000_000.0)
    } else {
        format!("{:.0} kb/s", bits_per_sec / 1000.0)
    }
}

/// 60 → "60", 23.976 → "23.976", 44.1 → "44.1"
fn short_num(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// A subtitle track's name in the subtitles menu: its language ("German", from
/// "ger" / "de"), with the track's own name where it adds something ("English
/// (SDH)", "Spanish (Latin America)"); a separate subtitle file (`file`: where it is) without a
/// language by its file name; "Track 3" when nothing is known about it
fn sub_label(n: usize, lang: &str, title: &str, forced: bool, file: &str) -> String {
    // (mpv's title for a file beside the video is what's left of its name without the
    // video's: "en.sdh.srt", or just "srt")
    let (beside, online) = (!file.is_empty(), crate::online::is_url(file));
    let title = match (beside && !online, language_name(lang)) {
        (false, _) => title.trim(),
        (true, None) => file.rsplit(['/', '\\']).next().unwrap_or(file),
        (true, Some(_)) if title.split('.').any(|t| t.eq_ignore_ascii_case("sdh")) => "SDH",
        (true, Some(_)) => "",
    };
    let has = |a: &str, b: &str| a.to_lowercase().contains(&b.to_lowercase());
    let mut s = match (language_name(lang), title.is_empty()) {
        (_, false) if online => title.to_owned(),
        (Some(l), true) => l,
        (None, true) => format!("Track {n}"),
        (None, false) => title.to_owned(),
        // ("English [SDH]" for an English track; "Brazilian Portuguese" for "pt-BR")
        (Some(l), false) if has(title, l.split(" (").next().unwrap_or(&l)) => title.to_owned(),
        (Some(l), false) if title.contains(['(', '[']) => format!("{l} \u{b7} {title}"),
        (Some(l), false) => format!("{l} ({title})"),
    };
    if forced && !has(&s, "forced") {
        s.push_str(" (Forced)");
    }
    // (a long file name: cut short, the menu stays a sensible width. A file's keeps its
    // end: beside a video they all start with that one's name)
    let long = s.chars().count();
    if long > 46 && beside && !online {
        s = ['\u{2026}'].into_iter().chain(s.chars().skip(long - 45)).collect();
    } else if long > 46 {
        s = s.chars().take(45).chain(['\u{2026}']).collect();
    }
    s
}

/// Tracks with the same name: "English", "English (2)", "English (3)"
fn number_the_same(list: &mut [(i64, String)]) {
    let names: Vec<String> = list.iter().map(|(_, name)| name.clone()).collect();
    for (i, (_, name)) in list.iter_mut().enumerate() {
        let before = names[..i].iter().filter(|n| *n == name).count();
        if before > 0 {
            *name = format!("{name} ({})", before + 1);
        }
    }
}

/// A language's English name from its code: "en", "eng", "pt-BR", "zh-Hans",
/// "es-419". None for no code or "undetermined"; an unknown code as it is.
fn language_name(code: &str) -> Option<String> {
    const NAMES: &[(&str, &[&str])] = &[
        ("English", &["en", "eng"]), ("Arabic", &["ar", "ara"]), ("Bulgarian", &["bg", "bul"]),
        ("Catalan", &["ca", "cat"]), ("Chinese", &["zh", "chi", "zho", "cmn"]), ("Cantonese", &["yue"]),
        ("Croatian", &["hr", "hrv", "scr"]), ("Czech", &["cs", "cze", "ces"]), ("Danish", &["da", "dan"]),
        ("Dutch", &["nl", "dut", "nld"]), ("Estonian", &["et", "est"]), ("Finnish", &["fi", "fin"]),
        ("French", &["fr", "fre", "fra"]), ("German", &["de", "ger", "deu"]), ("Greek", &["el", "gre", "ell"]),
        ("Hebrew", &["he", "iw", "heb"]), ("Hindi", &["hi", "hin"]), ("Hungarian", &["hu", "hun"]),
        ("Icelandic", &["is", "ice", "isl"]), ("Indonesian", &["id", "in", "ind"]), ("Italian", &["it", "ita"]),
        ("Japanese", &["ja", "jpn"]), ("Korean", &["ko", "kor"]), ("Latvian", &["lv", "lav"]),
        ("Lithuanian", &["lt", "lit"]), ("Malay", &["ms", "may", "msa"]), ("Norwegian", &["no", "nor"]),
        ("Norwegian Bokm\u{e5}l", &["nb", "nob"]), ("Norwegian Nynorsk", &["nn", "nno"]),
        ("Persian", &["fa", "per", "fas"]), ("Polish", &["pl", "pol"]), ("Portuguese", &["pt", "por"]),
        ("Romanian", &["ro", "rum", "ron"]), ("Russian", &["ru", "rus"]), ("Serbian", &["sr", "srp", "scc"]),
        ("Slovak", &["sk", "slo", "slk"]), ("Slovenian", &["sl", "slv"]), ("Spanish", &["es", "spa"]),
        ("Swedish", &["sv", "swe"]), ("Tamil", &["ta", "tam"]), ("Telugu", &["te", "tel"]), ("Thai", &["th", "tha"]),
        ("Turkish", &["tr", "tur"]), ("Ukrainian", &["uk", "ukr"]), ("Vietnamese", &["vi", "vie"]),
        ("Filipino", &["fil"]), ("Tagalog", &["tl", "tgl"]), ("Bengali", &["bn", "ben"]), ("Urdu", &["ur", "urd"]),
        ("Malayalam", &["ml", "mal"]), ("Kannada", &["kn", "kan"]), ("Marathi", &["mr", "mar"]),
        ("Gujarati", &["gu", "guj"]), ("Punjabi", &["pa", "pan"]), ("Basque", &["eu", "baq", "eus"]),
        ("Galician", &["gl", "glg"]), ("Welsh", &["cy", "wel", "cym"]), ("Irish", &["ga", "gle"]),
        ("Albanian", &["sq", "alb", "sqi"]), ("Macedonian", &["mk", "mac", "mkd"]), ("Bosnian", &["bs", "bos"]),
        ("Georgian", &["ka", "geo", "kat"]), ("Armenian", &["hy", "arm", "hye"]), ("Kazakh", &["kk", "kaz"]),
        ("Swahili", &["sw", "swa"]), ("Afrikaans", &["af", "afr"]), ("Latin", &["la", "lat"]),
        ("Mongolian", &["mn", "mon"]), ("Khmer", &["km", "khm"]), ("Lao", &["lo", "lao"]),
        ("Burmese", &["my", "bur", "mya"]), ("Nepali", &["ne", "nep"]), ("Sinhala", &["si", "sin"]),
        ("Azerbaijani", &["az", "aze"]), ("Uzbek", &["uz", "uzb"]), ("Belarusian", &["be", "bel"]),
        ("Esperanto", &["eo", "epo"]), ("Faroese", &["fo", "fao"]), ("Luxembourgish", &["lb", "ltz"]),
        ("Maltese", &["mt", "mlt"]), ("Amharic", &["am", "amh"]), ("Somali", &["so", "som"]),
        ("Yoruba", &["yo", "yor"]), ("Zulu", &["zu", "zul"]), ("Hausa", &["ha", "hau"]), ("Javanese", &["jv", "jav"]),
        ("Kurdish", &["ku", "kur"]), ("Pashto", &["ps", "pus"]), ("Tatar", &["tt", "tat"]), ("Maori", &["mi", "mao", "mri"]),
        ("Hawaiian", &["haw"]), ("Samoan", &["sm", "smo"]), ("Quechua", &["qu", "que"]), ("Northern Sami", &["se", "sme"]),
    ];
    const REGIONS: &[(&str, &str)] = &[
        ("br", "Brazil"), ("pt", "Portugal"), ("419", "Latin America"), ("mx", "Mexico"), ("es", "Spain"),
        ("us", "US"), ("gb", "UK"), ("ca", "Canada"), ("au", "Australia"), ("fr", "France"), ("be", "Belgium"),
        ("ch", "Switzerland"), ("at", "Austria"), ("cn", "China"), ("tw", "Taiwan"), ("hk", "Hong Kong"),
        ("sg", "Singapore"), ("hans", "Simplified"), ("hant", "Traditional"),
    ];
    let mut parts = code.trim().split(['-', '_']).filter(|p| !p.is_empty());
    let base = parts.next()?.to_ascii_lowercase();
    if matches!(base.as_str(), "und" | "mis" | "mul" | "zxx" | "unknown") {
        return None;
    }
    let mut name = NAMES.iter().find(|(_, codes)| codes.contains(&base.as_str())).map_or_else(|| code.trim().to_owned(), |(n, _)| (*n).to_owned());
    if name != code.trim() {
        let rest: Vec<String> = parts
            .map(|p| REGIONS.iter().find(|(c, _)| c.eq_ignore_ascii_case(p)).map_or_else(|| p.to_owned(), |(_, r)| (*r).to_owned()))
            .collect();
        if !rest.is_empty() {
            name = format!("{name} ({})", rest.join(", "));
        }
    }
    Some(name)
}

/// The first plausible year (1000-2999) written in a date tag
fn year_in(date: &str) -> Option<String> {
    let b = date.as_bytes();
    (0..b.len().saturating_sub(3)).find_map(|i| {
        let w = &b[i..i + 4];
        let digits = w.iter().all(u8::is_ascii_digit);
        let alone = (i == 0 || !b[i - 1].is_ascii_digit()) && b.get(i + 4).is_none_or(|c| !c.is_ascii_digit());
        (digits && alone && (w[0] == b'1' || w[0] == b'2')).then(|| date[i..i + 4].to_owned())
    })
    // ("20100307": the year at the front)
    .or_else(|| {
        let w = b.get(..4)?;
        (w.iter().all(u8::is_ascii_digit) && (w[0] == b'1' || w[0] == b'2')).then(|| date[..4].to_owned())
    })
}

/// The chosen sound device, and what mpv is set to
#[derive(Default)]
struct DeviceState {
    /// What was chosen (mpv's name; "" = Windows default)
    preferred: String,
    /// What mpv's audio-device was last set to here ("" = not yet: mpv's own "auto")
    applied: String,
    /// The devices last listed, and when
    list: Arc<Vec<(String, String)>>,
    read_at: Option<Instant>,
    /// The file's audio track and the file, while one plays (to bring it back
    /// if the device went away under it, see `keep_audio_track`)
    track: Option<(String, i64)>,
    /// The device was just switched away from one that went missing
    lost: bool,
    /// The file playing has sound, but it's off: no device could play it
    silent: Option<Silent>,
}

/// See `DeviceState::silent`
struct Silent {
    since: Instant,
    /// The last try to have it back, how long until the next one, and the devices then
    tried: Instant,
    wait: Duration,
    devices: Arc<Vec<(String, String)>>,
}

impl DeviceState {
    /// Read the devices (if `read`), then point mpv at the chosen one if it's
    /// there, or at the Windows default if not
    fn check(&mut self, m: &Mpv, read: bool) {
        if read {
            self.list = Arc::new(read_devices(m));
            self.read_at = Some(Instant::now());
        }
        let there = !self.preferred.is_empty() && self.list.iter().any(|(n, _)| *n == self.preferred);
        let target = if there { self.preferred.as_str() } else { "auto" };
        let current = if self.applied.is_empty() { "auto" } else { self.applied.as_str() };
        if target != current {
            // (from a device to the Windows default because that device is gone,
            // rather than by choice)
            self.lost = target == "auto" && !self.preferred.is_empty();
            let _ = m.set_property("audio-device", target);
            self.applied = target.to_owned();
        }
    }

    /// A device that goes away while it plays makes mpv drop the sound track (it can't
    /// open the device again), and mpv doesn't select it again by itself. So that's done
    /// here: at once after switching to the Windows default, else when the devices
    /// change, or after 3 s, 6 s, 12 s... (`first`: the file's first sound track, for one
    /// whose sound was never on.)
    fn keep_audio_track(&mut self, m: &Mpv, path: &str, first: Option<i64>) {
        if let Ok(id) = m.get_property::<i64>("current-tracks/audio/id") {
            // (copied only when it changes, not every tick)
            if self.track.as_ref().is_none_or(|(p, i)| p != path || *i != id) {
                self.track = Some((path.to_owned(), id));
            }
            (self.lost, self.silent) = (false, None);
            return;
        }
        if self.track.as_ref().is_some_and(|(p, _)| p != path) {
            (self.track, self.silent) = (None, None);
        }
        let Some(id) = first.map(|f| self.track.as_ref().map_or(f, |(_, id)| *id)) else {
            self.silent = None;
            return;
        };
        let now = Instant::now();
        let s = self.silent.get_or_insert_with(|| Silent { since: now, tried: now, wait: Duration::from_secs(3), devices: self.list.clone() });
        let changed = s.devices != self.list;
        // (not in the first second: mpv may just be opening the file)
        if self.lost && self.track.is_some() || s.since.elapsed() > Duration::from_secs(1) && (changed || s.tried.elapsed() > s.wait) {
            // (for this file only: mpv would keep the number for the files after it)
            let _ = m.set_property("file-local-options/aid", id);
            let _ = m.set_property("aid", id);
            s.wait = if changed { Duration::from_secs(3) } else { s.wait * 2 };
            (s.tried, s.devices, self.lost) = (now, self.list.clone(), false);
        }
    }
}

/// The sound devices Windows has (mpv's audio-device-list): mpv's name and a
/// short name ("Speakers (Realtek(R) Audio)" is "Speakers"; two with the same
/// short name keep their whole names)
fn read_devices(m: &Mpv) -> Vec<(String, String)> {
    let n = m.get_property::<i64>("audio-device-list/count").unwrap_or(0);
    let mut all = Vec::new();
    for i in 0..n {
        let name = m.get_property::<String>(&format!("audio-device-list/{i}/name")).unwrap_or_default();
        let desc = m.get_property::<String>(&format!("audio-device-list/{i}/description")).unwrap_or_default();
        if !name.is_empty() && name != "auto" {
            all.push((name, desc));
        }
    }
    // (mpv can list the same devices once per way of playing sound: only
    // WASAPI's, the one it plays through on Windows)
    if all.iter().any(|(n, _)| n.starts_with("wasapi/")) {
        all.retain(|(n, _)| n.starts_with("wasapi/"));
    }
    short_device_names(all)
}

fn short_device_names(all: Vec<(String, String)>) -> Vec<(String, String)> {
    let short = |d: &str| {
        let d = d.trim();
        let s = d.find(" (").map_or(d, |i| d[..i].trim());
        if s.is_empty() { d.to_owned() } else { s.to_owned() }
    };
    let shorts: Vec<String> = all.iter().map(|(n, d)| if d.trim().is_empty() { n.clone() } else { short(d) }).collect();
    all.into_iter()
        .zip(&shorts)
        .map(|((n, d), s)| {
            let twice = shorts.iter().filter(|o| *o == s).count() > 1;
            let shown = if twice && !d.trim().is_empty() { d.trim().to_owned() } else { s.clone() };
            (n, shown)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names() {
        let v = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        let got = short_device_names(vec![
            v("wasapi/1", "Speakers (Realtek(R) Audio)"),
            v("wasapi/2", "SAMSUNG (AMD High Definition Audio Device)"),
            v("wasapi/3", "Headphones (USB Audio)"),
            v("wasapi/4", "Headphones (Bluetooth)"),
            v("wasapi/5", ""),
        ]);
        let shown: Vec<&str> = got.iter().map(|(_, s)| s.as_str()).collect();
        assert_eq!(shown, ["Speakers", "SAMSUNG", "Headphones (USB Audio)", "Headphones (Bluetooth)", "wasapi/5"]);
    }

    /// The old file's reading can still arrive just after another is opened: its end
    /// isn't the new one's, nor does the new one play yet
    #[test]
    fn a_reading_counts_for_its_own_file_only() {
        let s = Snapshot { path: "a.mp3".into(), eof: true, moving: true, ..Default::default() };
        assert!(s.ended("a.mp3") && !s.ended("b.mp3"));
        assert!(s.moves("a.mp3") && !s.moves("b.mp3"));
        assert!(!Snapshot { path: "a.mp3".into(), ..Default::default() }.moves("a.mp3"));
    }

    fn test_mpv() -> Mpv {
        Mpv::with_initializer(|init| {
            for (k, v) in [("vo", "null"), ("ao", "null"), ("idle", "yes"), ("load-scripts", "no"), ("ytdl", "no")] {
                init.set_property(k, v)?;
            }
            Ok(())
        })
        .unwrap()
    }

    fn wait_for(what: &dyn Fn() -> bool) {
        let since = Instant::now();
        while !what() {
            assert!(since.elapsed() < Duration::from_secs(20), "waited too long");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// mpv says that playback has started again after every jump, also while paused, to
    /// the end and back from it, in a song as well: the seek bar waits for that word, and
    /// the reading that comes with it is of the new place. (The real mpv.)
    #[test]
    fn every_jump_is_told() {
        let video = format!("memory://YUV4MPEG2 W16 H16 F25:1 C420\n{}", format!("FRAME\n{}", "a".repeat(384)).repeat(100));
        // (4 seconds of nothing, 8000 bytes a second)
        let song = std::env::temp_dir().join(format!("rmp-test-jumps-{}.wav", std::process::id()));
        let mut wav = b"RIFF\x24\x7D\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1F\0\0\x40\x1F\0\0\x01\0\x08\0data\0\x7D\0\0".to_vec();
        wav.resize(44 + 32000, 0x80);
        std::fs::write(&song, wav).unwrap();
        for file in [video, song.to_string_lossy().into_owned()] {
            let m = test_mpv();
            m.set_property("keep-open", "yes").unwrap();
            let link = MpvLink::start(Arc::new(Mutex::new(m)));
            link.command("loadfile", &[&file, "replace"]);
            wait_for(&|| link.snapshot().moving);
            for (pause, to) in [("no", 1.0), ("yes", 2.0), ("yes", 4.0), ("yes", 0.5), ("no", 4.0), ("no", 1.5)] {
                link.set("pause", pause);
                let told = PLAYBACK_RESTARTS.load(Ordering::Relaxed);
                let asked = Instant::now();
                link.set("time-pos", to);
                wait_for(&|| link.snapshot().restarts > told);
                let (at, took) = (link.snapshot().time_pos, asked.elapsed());
                assert!((at - to).abs() < 0.3 && took < Duration::from_millis(500), "to {to}, pause {pause}: at {at} after {took:?}");
            }
        }
        let _ = std::fs::remove_file(&song);
    }

    /// Going on one picture (F), mpv plays for a moment and pauses again: that isn't playing
    /// for the player (the seek bar ran on for up to 0.1 s and slipped back, 3 pictures in
    /// a short clip). The time only goes forward, to the next picture's. (The real mpv.)
    #[test]
    fn a_step_is_not_playing() {
        let video = format!("memory://YUV4MPEG2 W16 H16 F25:1 C420\n{}", format!("FRAME\n{}", "a".repeat(384)).repeat(100));
        let m = test_mpv();
        m.set_property("keep-open", "yes").unwrap();
        let link = MpvLink::start(Arc::new(Mutex::new(m)));
        link.command("loadfile", &[&video, "replace"]);
        wait_for(&|| link.snapshot().moving);
        link.set("pause", "yes");
        wait_for(&|| link.snapshot().paused && !link.snapshot().moving);
        for presses in [1, 1, 5] {
            let (from, asked) = (link.snapshot().time_pos, Instant::now());
            let mut last = from;
            for i in 0..100 {
                if i % 6 == 0 && i / 6 < presses {
                    link.command("frame-step", &[]);
                }
                std::thread::sleep(Duration::from_millis(5));
                let s = link.snapshot();
                if s.taken.is_some_and(|t| t > asked) {
                    assert!(s.paused && !s.moving, "it says it plays");
                    assert!(s.time_pos >= last - 0.001, "{last} -> {}", s.time_pos);
                    last = s.time_pos;
                }
            }
            assert!((last - from - 0.04 * presses as f64).abs() < 0.001, "{presses} on from {from}: {last}");
        }
        // Playing on right after a step is playing, at once
        link.command("frame-step", &[]);
        link.set("pause", "no");
        wait_for(&|| link.snapshot().moving && !link.snapshot().paused);
        // Stepping from playing: it says so until mpv has paused
        link.command("frame-step", &[]);
        wait_for(&|| link.snapshot().stepping);
        wait_for(&|| !link.snapshot().stepping && link.snapshot().paused);
        // A song has no next picture: it just plays on
        let song = std::env::temp_dir().join(format!("rmp-test-step-{}.wav", std::process::id()));
        let mut wav = b"RIFF\x24\x7D\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1F\0\0\x40\x1F\0\0\x01\0\x08\0data\0\x7D\0\0".to_vec();
        wav.resize(44 + 32000, 0x80);
        std::fs::write(&song, wav).unwrap();
        link.command("loadfile", &[&song.to_string_lossy(), "replace"]);
        link.set("pause", "no");
        wait_for(&|| link.snapshot().path.ends_with(".wav") && link.snapshot().moving);
        link.command("frame-step", &[]);
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(5));
            let s = link.snapshot();
            assert!(s.moving && !s.paused && !s.stepping, "the song stands still");
        }
        let _ = std::fs::remove_file(&song);
    }

    /// mpv's state is read ten times a second only while something moves, and an
    /// action while paused still shows at once. (The real mpv.)
    #[test]
    fn asks_less_often_while_nothing_moves() {
        let link = MpvLink::start(Arc::new(Mutex::new(test_mpv())));
        let readings = |secs: f64| {
            let (since, mut last, mut n) = (Instant::now(), link.snapshot().taken, 0);
            while since.elapsed().as_secs_f64() < secs {
                std::thread::sleep(Duration::from_millis(5));
                let taken = link.snapshot().taken;
                n += u32::from(taken != last);
                last = taken;
            }
            n
        };
        // Nothing open: it isn't paused, but nothing moves either
        wait_for(&|| link.snapshot().valid);
        assert!(!link.snapshot().paused && !link.snapshot().moving);
        std::thread::sleep(REST_AFTER);
        assert!(readings(1.5) <= 4);

        link.command("loadfile", &["av://lavfi:testsrc=s=64x64:r=25", "replace"]);
        wait_for(&|| link.snapshot().moving);
        std::thread::sleep(Duration::from_millis(1600)); // (more often just after opening)
        assert!(readings(1.0) >= 6);

        link.set("pause", "yes");
        wait_for(&|| link.snapshot().paused);
        assert!(!link.snapshot().moving);
        std::thread::sleep(REST_AFTER + Duration::from_millis(100));
        assert!(readings(1.5) <= 4);
        let asked = Instant::now();
        link.set("volume", "40");
        wait_for(&|| link.snapshot().volume == 40.0);
        assert!(asked.elapsed() < Duration::from_millis(200));
        // Playing again: more often for a moment, to see it start
        link.set("pause", "no");
        assert!(readings(0.3) >= 6);
    }

    /// A picture opened without mpv's first look at it (see `picture_options`) is
    /// known by its size when mpv says it's showing. (The real mpv.)
    #[test]
    fn a_pictures_size_is_known_at_once() {
        // (48 x 32, grey, uncompressed)
        let mut bmp = b"BM\x36\x12\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x30\0\0\0\x20\0\0\0\x01\0\x18\0".to_vec();
        bmp.resize(54, 0);
        bmp.resize(54 + 48 * 3 * 32, 0x80);
        let file = std::env::temp_dir().join(format!("rmp-test-{}.bmp", std::process::id()));
        std::fs::write(&file, bmp).unwrap();
        let path = file.to_string_lossy().into_owned();
        let m = test_mpv();
        m.command("loadfile", &[&path, "replace", "-1", crate::picture_options(&crate::files::look_at(&path))]).unwrap();
        wait_for(&|| matches!(m.wait_event(0.1), Some(Ok(libmpv2::events::Event::PlaybackRestart))));
        assert_eq!((m.get_property::<i64>("width"), m.get_property::<i64>("height")), (Ok(48), Ok(32)));
        let _ = std::fs::remove_file(&file);
    }

    /// A see-through picture laid onto grey (see `vf_chain`) comes out as a plain PNG's
    /// colours, without going through a format of its own (slower by half: every dot of
    /// the picture changed twice more). (The real mpv.)
    #[test]
    fn a_see_through_picture_is_laid_onto_grey() {
        let m = test_mpv();
        let flat = crate::adjust::Adjust::default().vf_chain(false, false, true, 0).unwrap();
        m.command("vf", &["set", &flat]).unwrap();
        for format in ["rgba", "yuva420p", "pal8", "rgba64le", "rgb24"] {
            m.command("loadfile", &[&format!("av://lavfi:color=red@0.5:s=64x64,format={format}"), "replace"]).unwrap();
            wait_for(&|| matches!(m.wait_event(0.1), Some(Ok(libmpv2::events::Event::PlaybackRestart))));
            assert_eq!(m.get_property::<String>("video-out-params/pixelformat").as_deref(), Ok("rgb24"), "{format}");
        }
    }

    /// A still GIF or WebP is known for one as soon as it shows (its picture bar has no
    /// play button; the player used to wait 1.5 s for mpv's number of frames, which it
    /// only says of moving ones). (The real mpv.)
    #[test]
    fn a_still_gif_or_webp_is_known_at_once() {
        // (2 x 2, one frame or two)
        let files: [(&str, bool, &[u8]); 5] = [
            ("still.gif", false, b"GIF89a\x02\0\x02\0\xF0\0\0\xFF\0\0\0\0\0!\xF9\x04\0\0\0\0\0!\xFF\x0BImageMagick\x0Egamma=0.454545\0,\0\0\0\0\x02\0\x02\0\0\x02\x02\x84Q\0;"),
            // (one that says it shows for a second)
            ("slow.gif", false, b"GIF89a\x02\0\x02\0\xF0\0\0\xFF\0\0\0\0\0!\xF9\x04\0d\0\0\0!\xFF\x0BImageMagick\x0Egamma=0.454545\0,\0\0\0\0\x02\0\x02\0\0\x02\x02\x84Q\0;"),
            ("moving.gif", true, b"GIF89a\x02\0\x02\0\xF0\0\0\xFF\0\0\0\0\0!\xFF\x0BNETSCAPE2.0\x03\x01\0\0\0!\xF9\x04\0\x14\0\0\0!\xFF\x0BImageMagick\x0Egamma=0.454545\0,\0\0\0\0\x02\0\x02\0\0\x02\x02\x84Q\0!\xF9\x04\0\x14\0\0\0!\xFF\x0BImageMagick\x0Egamma=0.454545\0,\0\0\0\0\x02\0\x02\0\x80\0\0\xFF\0\0\0\x02\x02\x84Q\0;"),
            ("still.webp", false, b"RIFF<\0\0\0WEBPVP8 0\0\0\0\xD0\x01\0\x9D\x01*\x02\0\x02\0\x02\04%\xA0\x02t\xBA\x01\xF8\0\x03\xB0\0\xFE\xF0\xC4\x0B\xFF \xB9au\xC8\xD7\xFF ?\xE4\x07\xFC\x80\xFF\xF8\xF2\0\0\0"),
            ("moving.webp", true, b"RIFF\x84\0\0\0WEBPVP8X\x0A\0\0\0\x02\0\0\0\x01\0\0\x01\0\0ANIM\x06\0\0\0\xFF\xFF\xFF\xFF\0\0ANMF(\0\0\0\0\0\0\0\0\0\x01\0\0\x01\0\0\xC8\0\0\x02VP8L\x0F\0\0\0/\x01@\0\0\x07\x10\xFD\x8F\xFE\x07\x22\xA2\xFF\x01\0ANMF(\0\0\0\0\0\0\0\0\0\x01\0\0\x01\0\0\xC8\0\0\0VP8L\x0F\0\0\0/\x01@\0\0\x07\x10\xD1\xFF\xFE\x07\x22\xA2\xFF\x01\0"),
        ];
        let m = test_mpv();
        m.set_property("image-display-duration", "inf").unwrap();
        let link = MpvLink::start(Arc::new(Mutex::new(m)));
        // (and under another kind's name, as pictures from the web can be)
        let wrong = files.map(|(name, moves, bytes)| (format!("{name}.jpg"), moves, bytes));
        for (name, moves, bytes) in files.map(|(name, moves, bytes)| (name.to_owned(), moves, bytes)).into_iter().chain(wrong) {
            let file = std::env::temp_dir().join(format!("rmp-moves-{}-{name}", std::process::id()));
            std::fs::write(&file, bytes).unwrap();
            let path = file.to_string_lossy().into_owned();
            let look = crate::files::look_at(&path);
            link.command("loadfile", &[&path, "replace", "-1", crate::picture_options(&look)]);
            wait_for(&|| link.snapshot().path == path && link.snapshot().dwidth == 2);
            // (what's read right after it shows)
            let shown = link.snapshot().taken;
            wait_for(&|| link.snapshot().taken != shown);
            assert_eq!(crate::picture_moves(&look, &link.snapshot()), Some(moves), "{name}");
            let _ = std::fs::remove_file(&file);
        }
    }

    /// A JPEG whose filters change while it shows (that has mpv draw it again) stays
    /// open: with Repeat on, mpv opened it over and over, a hundred times a second.
    /// (The real mpv.)
    #[test]
    fn a_jpeg_isnt_opened_over_and_over() {
        let file = std::env::temp_dir().join(format!("rmp-test-{}.jpg", std::process::id()));
        let jpeg = jpeg_encoder::Encoder::new_file(&file, 90).unwrap();
        jpeg.encode(&[0x80; 64 * 32 * 3], 64, 32, jpeg_encoder::ColorType::Rgb).unwrap();
        let path = file.to_string_lossy().into_owned();
        let m = test_mpv();
        m.set_property("keep-open", "yes").unwrap();
        m.set_property("image-display-duration", "inf").unwrap();
        m.set_property("loop-file", if crate::wants_loop(&crate::files::look_at(&path), true, false) { "inf" } else { "no" }).unwrap();
        m.command("loadfile", &[&path, "replace", "-1", crate::picture_options(&crate::files::look_at(&path))]).unwrap();
        let restarted = || matches!(m.wait_event(0.05), Some(Ok(libmpv2::events::Event::PlaybackRestart)));
        wait_for(&restarted);
        m.set_property("vf", "lavfi=[hqdn3d=2]").unwrap();
        let t = Instant::now();
        let mut again = 0;
        while t.elapsed() < Duration::from_secs(1) {
            again += restarted() as u32;
        }
        assert!(again <= 3, "opened {again} times more");
        let _ = std::fs::remove_file(&file);
    }

    /// A file that can't be played (damaged, or gone) is reported, each time, and one
    /// that plays isn't: else a playlist stopped there for good. (The real mpv.)
    #[test]
    fn a_file_that_doesnt_open_is_reported() {
        let dir = std::env::temp_dir();
        let bad = |name: &str, start: &[u8]| {
            let file = dir.join(format!("rmp-test-bad-{}-{name}", std::process::id()));
            let noise = (0..200_000_u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8);
            std::fs::write(&file, start.iter().copied().chain(noise).collect::<Vec<_>>()).unwrap();
            file
        };
        // (mpv says a damaged photo is showing, only without a size)
        let (video, photo, jpeg) = (bad("a.mp4", b""), bad("a.jpg", b""), bad("b.jpg", b"\xFF\xD8\xFF\xE0"));
        // (a song that starts well, 9 seconds long by its header, and is noise from there:
        // mpv says it has ended at once)
        let mut flac = b"fLaC\x80\0\0\x22\x10\0\x10\0\0\0\0\0\0\0\x0A\xC4\x40\xF0\0\x06\x0E\xC4".to_vec();
        flac.resize(42, 0);
        let song = bad("c.flac", &flac);
        let gone = dir.join("rmp-test-no-such-file.mp3");
        let m = test_mpv();
        m.set_property("keep-open", "yes").unwrap();
        m.set_property("image-display-duration", "inf").unwrap();
        let link = MpvLink::start(Arc::new(Mutex::new(m)));
        for (times, file) in [(1, &video), (2, &gone), (3, &gone), (4, &photo), (5, &jpeg), (6, &song)] {
            let file = file.to_string_lossy().into_owned();
            let asked = Instant::now();
            link.command("loadfile", &[&file, "replace", "-1", crate::picture_options(&crate::files::look_at(&file))]);
            wait_for(&|| link.snapshot().failed.0 == times);
            assert_eq!(link.snapshot().failed.1, file);
            assert!(asked.elapsed() < Duration::from_secs(3));
            // (nor has it ended: a playlist of nothing but these, on repeat, opened
            // them over and over. A picture never counts as ended, see main.rs.)
            assert!(times == 4 || !link.snapshot().ended(&file), "{file}");
        }
        link.command("loadfile", &["av://lavfi:testsrc=s=64x64:r=25", "replace"]);
        link.set("pause", "no"); // (as the player does: mpv pauses at a file's end)
        wait_for(&|| link.snapshot().moving);
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(link.snapshot().failed.0, 6);
        for file in [video, photo, jpeg, song] {
            let _ = std::fs::remove_file(&file);
        }
    }

    /// Why a link didn't open is known (and that it didn't, at once), though mpv's
    /// yt-dlp script throws the answer away as the file ends. (The real mpv, with a
    /// small script in that one's place.)
    #[test]
    fn says_why_a_link_failed() {
        let script = std::env::temp_dir().join(format!("rmp-test-{}.lua", std::process::id()));
        let lua = r#"
            local name = "user-data/mpv/ytdl/json-subprocess-result"
            mp.add_hook("on_load_fail", 10, function()
                mp.set_property_native(name, { status = 1, stdout = "", stderr = "ERROR: [youtube] abc: Private video" })
            end)
            mp.add_hook("on_after_end_file", 50, function() mp.del_property(name) end)
            mp.set_property("user-data/ready", "yes")
        "#;
        std::fs::write(&script, lua).unwrap();
        let m = test_mpv();
        m.command("load-script", &[&script.to_string_lossy()]).unwrap();
        wait_for(&|| m.get_property::<String>("user-data/ready").is_ok_and(|v| v.contains("yes")));
        let link = MpvLink::start(Arc::new(Mutex::new(m)));
        for times in 1..=2 {
            link.command("loadfile", &["http://127.0.0.1:1/film", "replace"]);
            wait_for(&|| link.snapshot().failed.0 == times);
            let s = link.snapshot();
            assert_eq!(s.failed.1, "http://127.0.0.1:1/film");
            assert_eq!(s.link_info.as_ref().and_then(|i| i.error.as_deref()), Some("Private video"));
        }
        let _ = std::fs::remove_file(&script);
    }

    /// A link whose video the site then refuses, though yt-dlp found it: mpv has its length
    /// at once, opens the streams later, and is just at its end. It's reported as not
    /// having opened; one that plays to its end isn't. (The real mpv, with a small script
    /// that puts the streams together as mpv's own does for yt-dlp.)
    #[test]
    fn a_link_whose_streams_are_refused_did_not_open() {
        let id = std::process::id();
        let video = std::env::temp_dir().join(format!("rmp-test-streams-{id}.mp4"));
        std::fs::write(&video, include_bytes!("../assets/test/4k60.mp4")).unwrap();
        let video = video.to_string_lossy().into_owned();
        let script = std::env::temp_dir().join(format!("rmp-test-streams-{id}.lua"));
        let lua = r#"
            mp.add_hook("on_load", 10, function()
                local url = mp.get_property("stream-open-filename", "")
                local at, length = "http://127.0.0.1:1/gone", 60
                if url:find("/good") then at, length = [[VIDEO]], 0.3 end
                mp.set_property("stream-open-filename", "edl://!no_clip;!delay_open,media_type=video,codec=h264,w=64,h=64,fps=60;%"
                    .. #at .. "%" .. at .. ",length=" .. length)
            end)
            mp.set_property("user-data/ready", "yes")
        "#;
        std::fs::write(&script, lua.replace("VIDEO", &video)).unwrap();
        let m = test_mpv();
        m.set_property("keep-open", "yes").unwrap();
        m.command("load-script", &[&script.to_string_lossy()]).unwrap();
        wait_for(&|| m.get_property::<String>("user-data/ready").is_ok_and(|v| v.contains("yes")));
        let link = MpvLink::start(Arc::new(Mutex::new(m)));
        for times in 1..=2 {
            let url = "https://www.youtube.com/watch?v=refused";
            link.command("loadfile", &[url, "replace"]);
            link.set("pause", "no");
            wait_for(&|| link.snapshot().failed == (times, url.to_owned()));
            // (nor has it ended, and mpv lets go of it)
            assert!(!link.snapshot().ended(url) && !link.snapshot().played);
            wait_for(&|| link.snapshot().idle);
        }
        let url = "https://www.youtube.com/watch?v=/good";
        link.command("loadfile", &[url, "replace"]);
        link.set("pause", "no");
        wait_for(&|| link.snapshot().ended(url));
        assert!(link.snapshot().played);
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(link.snapshot().failed.0, 2);
        for file in [std::path::PathBuf::from(video), script] {
            let _ = std::fs::remove_file(file);
        }
    }

    /// What's read just as mpv goes from one file to the next is never the old one's
    /// under the new one's name. (The real mpv.)
    #[test]
    fn no_reading_is_of_two_files() {
        let y4m = |n: usize, c: &str| format!("memory://YUV4MPEG2 W16 H16 F25:1 C420\n{}", format!("FRAME\n{}", c.repeat(384)).repeat(n));
        let (long, short) = (y4m(500, "a"), y4m(50, "b"));
        let link = MpvLink::start(Arc::new(Mutex::new(test_mpv())));
        for _ in 0..40 {
            link.command("loadfile", &[&long, "replace", "-1", "start=15"]);
            wait_for(&|| link.snapshot().path == long && link.snapshot().time_pos > 14.0);
            link.command("loadfile", &[&short, "replace"]);
            wait_for(&|| {
                let s = link.snapshot();
                assert!(s.path != short || (s.time_pos < 10.0 && s.duration < 10.0), "at {} of {}", s.time_pos, s.duration);
                s.path == short && s.duration > 0.0
            });
        }
    }

    /// A picture or video whose start is fine and the rest isn't: mpv knows its size and
    /// length, puts it at its end at once, and there's nothing to see. A picture that's cut
    /// short can also keep mpv busy for good (JPEG XL). All are reported, and good ones, a
    /// single picture long too, aren't. (The real mpv.)
    #[test]
    fn damaged_after_a_good_start_is_reported() {
        let dir = std::env::temp_dir();
        let write = |name: &str, bytes: &[u8]| {
            let file = dir.join(format!("rmp-test-start-{}-{name}", std::process::id()));
            std::fs::write(&file, bytes).unwrap();
            file.to_string_lossy().into_owned()
        };
        let noise = |n: usize| (0..n as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect::<Vec<_>>();
        let video = include_bytes!("../assets/test/4k60.mp4");
        let data = video.windows(4).position(|w| w == b"mdat").unwrap() + 4;
        let gif = b"GIF89a\x40\0\x40\0\xF0\0\0\xFF\0\0\0\0\0,\0\0\0\0\x40\0\x40\0\0\x02";
        let jxl = include_bytes!("../assets/test/still.jxl");
        let bad = [
            write("a.gif", gif),
            write("b.mp4", &[&video[..data], &noise(video.len() - data)].concat()),
            write("c.mp4", &[&video[..data], &vec![0; video.len() - data]].concat()),
            write("d.jxl", &jxl[..jxl.len() / 2]),
        ];
        let m = test_mpv();
        m.set_property("keep-open", "yes").unwrap();
        m.set_property("image-display-duration", "inf").unwrap();
        let link = MpvLink::start(Arc::new(Mutex::new(m)));
        let open = |file: &str| {
            let picture = crate::files::media_kind(file) == Some(crate::files::MediaKind::Image);
            link.command("loadfile", &[file, "replace", "-1", if picture { crate::picture_options(&crate::files::look_at(file)) } else { "" }]);
            link.set("pause", "no");
        };
        for (i, file) in bad.iter().enumerate() {
            open(file);
            let since = Instant::now();
            wait_for(&|| {
                assert!(since.elapsed() < ENDLESS + Duration::from_secs(6));
                assert!(!link.snapshot().ended(file) || crate::files::media_kind(file) == Some(crate::files::MediaKind::Image), "{file} has ended");
                link.snapshot().failed.0 == i as u32 + 1
            });
            assert_eq!(&link.snapshot().failed.1, file);
        }
        let good = [write("e.jxl", jxl), write("f.mp4", video)];
        for file in &good {
            open(file);
            wait_for(&|| link.snapshot().path == *file && link.snapshot().width > 0);
            std::thread::sleep(Duration::from_millis(900));
            assert_eq!(link.snapshot().failed.0, bad.len() as u32, "{file}");
        }
        for file in bad.iter().chain(&good) {
            let _ = std::fs::remove_file(file);
        }
    }

    /// A link to a file with nothing in it that plays is reported as well, and one to a
    /// still picture has opened: it's read no more often than one on disk. (The real mpv.)
    #[test]
    fn a_link_without_a_length() {
        let serve = |name: &str, bytes: Vec<u8>| {
            use std::io::{Read, Write};
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}/{name}", server.local_addr().unwrap());
            std::thread::spawn(move || {
                for asked in server.incoming() {
                    let Ok(mut s) = asked else { return };
                    let _ = s.read(&mut [0; 4096]);
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
                    let _ = s.write_all(&bytes);
                }
            });
            address
        };
        // (a song that starts well, without saying how long it is, and is noise from there)
        let mut flac = b"fLaC\x80\0\0\x22\x10\0\x10\0\0\0\0\0\0\0\x0A\xC4\x40\xF0\0\0\0\0".to_vec();
        flac.resize(42, 0);
        flac.extend((0..200_000_u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8));
        let mut bmp = b"BM\x36\x12\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x30\0\0\0\x20\0\0\0\x01\0\x18\0".to_vec();
        bmp.resize(54, 0);
        bmp.resize(54 + 48 * 3 * 32, 0x80);
        let (song, picture) = (serve("a.flac", flac), serve("a.bmp", bmp));
        let m = test_mpv();
        m.set_property("keep-open", "yes").unwrap();
        m.set_property("image-display-duration", "inf").unwrap();
        let link = MpvLink::start(Arc::new(Mutex::new(m)));
        link.command("loadfile", &[&song, "replace"]);
        wait_for(&|| link.snapshot().failed.0 == 1);
        assert_eq!(link.snapshot().failed.1, song);
        link.command("loadfile", &[&picture, "replace"]);
        link.set("pause", "no");
        wait_for(&|| link.snapshot().path == picture && link.snapshot().still);
        std::thread::sleep(Duration::from_millis(1800));
        let (since, mut last, mut n) = (Instant::now(), link.snapshot().taken, 0);
        while since.elapsed() < Duration::from_millis(1500) {
            std::thread::sleep(Duration::from_millis(5));
            let taken = link.snapshot().taken;
            n += u32::from(taken != last);
            last = taken;
        }
        assert!(n <= 4, "{n} times in 1.5 s");
        assert_eq!(link.snapshot().failed.0, 1);
    }

    /// The sound device can't play for a while (switched off with the TV): the sound comes
    /// back by itself, on the same track, and the next file has its own. (The real mpv.)
    #[test]
    fn the_sound_comes_back() {
        let m = test_mpv();
        m.set_property("ao-pcm-file", "Z:\\no\\such\\folder\\sound.wav").unwrap();
        let m = Arc::new(Mutex::new(m));
        let link = MpvLink::start(m.clone());
        let track = || m.lock().unwrap().get_property::<i64>("current-tracks/audio/id").ok();
        let two = "av://lavfi:testsrc=s=64x64:r=25[out0];sine=300[out1];sine=600[out2]";
        link.command("loadfile", &[two, "replace", "-1", "aid=2"]);
        wait_for(&|| link.snapshot().path == two && track() == Some(2));
        std::thread::sleep(Duration::from_millis(100));
        link.set("ao", "pcm");
        wait_for(&|| track().is_none());
        link.set("ao", "null");
        wait_for(&|| track() == Some(2));
        let one = "av://lavfi:testsrc=s=64x64:r=25[out0];sine=300[out1]";
        link.command("loadfile", &[one, "replace"]);
        wait_for(&|| link.snapshot().path == one && link.snapshot().moving);
        assert_eq!(track(), Some(1));
        // (switched off already as the video opens)
        link.set("ao", "pcm");
        link.command("loadfile", &[two, "replace"]);
        wait_for(&|| link.snapshot().path == two && link.snapshot().moving);
        assert_eq!(track(), None);
        link.set("ao", "null");
        wait_for(&|| track() == Some(1));
    }

    #[test]
    fn subtitle_names() {
        let file = |lang: &str, title: &str, forced: bool, name: &str| sub_label(1, lang, title, forced, name);
        assert_eq!(file("", "srt", false, r"C:\Films\Film (2019).srt"), "Film (2019).srt");
        let long = file("", "b.srt", false, &format!(r"C:\Films\{}.b.srt", "A.Long.Name".repeat(8)));
        assert!(long.chars().count() == 46 && long.ends_with("Name.b.srt"), "{long}");
        assert_eq!(file("en", "en.srt", false, r"C:\Films\Film.en.srt"), "English");
        assert_eq!(file("en", "en.forced.srt", true, r"C:\Films\Film.en.forced.srt"), "English (Forced)");
        assert_eq!(file("en", "en.sdh.srt", false, r"C:\Films\Film.en.sdh.srt"), "English (SDH)");
        assert_eq!(file("en", "Film.en.srt", false, r"C:\Films\Film.en.srt"), "English");
        // (a link's: yt-dlp gives them their names)
        assert_eq!(file("de", "German (auto)", false, "https://a.b/c.vtt"), "German (auto)");
        // (in the file itself)
        assert_eq!(file("ger", "", false, ""), "German");
        assert_eq!(file("eng", "SDH", false, ""), "English (SDH)");
        assert_eq!(file("", "", false, ""), "Track 1");
        let mut list: Vec<(i64, String)> = ["English", "German", "English", "English"].iter().map(|n| (0, n.to_string())).collect();
        number_the_same(&mut list);
        let names: Vec<&str> = list.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(names, ["English", "German", "English (2)", "English (3)"]);
    }
}
