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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The player state as last seen by the worker
#[derive(Clone, Default)]
pub struct Snapshot {
    /// False until the first refresh has happened
    pub valid: bool,
    /// When `time_pos` was read (the UI moves the seek bar on smoothly from there)
    pub taken: Option<Instant>,
    pub time_pos: f64,
    pub duration: f64,
    pub volume: f64,
    pub paused: bool,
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
    /// How many frames the file has, as mpv reckons it (1 for a still picture,
    /// more for an animated GIF / WebP; 0 if unknown)
    pub frames: i64,
    /// The sound devices to play on (mpv's name, a short name to show), without
    /// "Windows default". Only kept up to date while asked for (`want_devices`).
    pub audio_devices: Arc<Vec<(String, String)>>,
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
    /// Show another of the link's picture streams, see `show_picture`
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

impl Picture {
    /// As `Snapshot::picture` has it once it's showing
    fn name(&self) -> Option<&str> {
        match self {
            Picture::Off => None,
            Picture::Own => Some(""),
            Picture::Stream(url) => Some(url),
        }
    }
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

pub struct MpvLink {
    tx: mpsc::Sender<Job>,
    state: Arc<Mutex<Arc<Snapshot>>>,
    want_info: Arc<AtomicBool>,
    want_devices: Arc<AtomicBool>,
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
        // mpv's events, on a thread of their own (only one thing is listened
        // for: a file's first picture being ready, see PLAYBACK_RESTARTS and
        // RESTART). mpv takes calls from any thread, so this waits without
        // holding the lock.
        if let Some(guard) = (!lite).then(|| mpv.lock().ok()).flatten() {
            // (mpv lives as long as the player: it's never dropped, the process
            // just ends)
            let events: &'static Mpv = unsafe { std::mem::transmute::<&Mpv, &'static Mpv>(&*guard) };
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
                        if same {
                            *RESTART.lock().unwrap_or_else(|e| e.into_inner()) = (path, w, h, rotate);
                        }
                        PLAYBACK_RESTARTS.fetch_add(1, Ordering::Relaxed);
                    }
                    Some(Ok(libmpv2::events::Event::Shutdown)) => break,
                    _ => {}
                }
            });
        }
        let (tx, rx) = mpsc::channel();
        let state = Arc::new(Mutex::new(Arc::new(Snapshot::default())));
        let want_info = Arc::new(AtomicBool::new(false));
        let want_devices = Arc::new(AtomicBool::new(false));
        let (st, wi, wd) = (state.clone(), want_info.clone(), want_devices.clone());
        std::thread::Builder::new()
            .name("mpv-link".into())
            .spawn(move || run(mpv, rx, st, wi, wd, lite))
            .expect("could not start the mpv worker thread");
        Self { tx, state, want_info, want_devices }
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

    /// Change the quality of the link playing. The sound isn't interrupted, and the
    /// last picture stays up until the new stream's first (see `show_picture`).
    pub fn show_picture(&self, p: Picture) {
        let _ = self.tx.send(Job::Picture(p));
    }

    /// Play the sound on this device (mpv's name; "" = Windows default). If it
    /// isn't connected, the Windows default plays until it is.
    pub fn audio_device(&self, name: &str) {
        let _ = self.tx.send(Job::AudioDevice(name.to_owned()));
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

fn run(mpv: Arc<Mutex<Mpv>>, rx: mpsc::Receiver<Job>, state: Arc<Mutex<Arc<Snapshot>>>, want_info: Arc<AtomicBool>, want_devices: Arc<AtomicBool>, lite: bool) {
    let mut resize_saved: Option<Vec<(String, String)>> = None;
    let mut dev = DeviceState::default();
    // Chapters are re-read only when the file or the chapter count changes
    let mut chapter_key: (String, i64) = (String::new(), -1);
    let mut chapters: Arc<Vec<(f64, String)>> = Arc::new(Vec::new());
    let mut subs_key: (String, i64) = (String::new(), -1);
    let mut subs: Arc<Vec<(i64, String)>> = Arc::new(Vec::new());
    // Just after a file is opened, the snapshot is refreshed more often, so its
    // length, chapters and picture size reach the UI without waiting a full tick
    let mut quick_until: Option<Instant> = None;
    // Software fallback check (see below): which file, since when, and whether done
    let mut fallback_check: (String, Instant, bool) = (String::new(), Instant::now(), false);
    // yt-dlp's answer about the last link: which link was read, the link being
    // opened (kept while mpv is idle after a failure), and what was found
    let (mut link_read, mut last_link) = (String::new(), String::new());
    let mut link_info: Option<Arc<crate::online::LinkInfo>> = None;
    // The picture picked for the link playing (None: as it opened), and whether
    // it's showing, with those before it let go
    let mut picture: Option<(Picture, bool)> = None;
    loop {
        // Wait for work, or refresh the snapshot every 100 ms (25 ms just after a
        // file was opened)
        let quick = quick_until.is_some_and(|t| Instant::now() < t);
        let tick = Duration::from_millis(if quick { 25 } else { 100 });
        let mut jobs = Vec::new();
        match rx.recv_timeout(tick) {
            Ok(job) => jobs.push(job),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(job) = rx.try_recv() {
            jobs.push(job);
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
                        let _ = m.set_property(&name, value.as_str());
                    }
                    if name == "hwdec" {
                        // New decoding method: check the fallback again
                        fallback_check = (String::new(), Instant::now(), false);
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
                        // Each file opened is checked afresh: the software
                        // fallback (the same file opened again had kept the old
                        // "done", and its single thread), and its chapters
                        fallback_check = (String::new(), Instant::now(), false);
                        chapter_key = (String::new(), -1);
                        subs_key = (String::new(), -1);
                        // Forget yt-dlp's answer about the last link: opening the same
                        // link again (or the retry after updating yt-dlp) must read the
                        // new answer, not keep the old one. (A video that played before
                        // and has since gone private kept its old "no error".)
                        link_read.clear();
                        link_info = None;
                        picture = None;
                        // (and the last link mpv was on: right after this command
                        // mpv still reports itself idle, which read as "that link
                        // gave up" and, for the same link opened again after it
                        // failed, took the not-yet-there answer as final: no
                        // thumbnails or details for the attempt that worked)
                        last_link.clear();
                        // A previous file may have needed software threads (see below);
                        // a hardware decoder gets its single thread back
                        if m.get_property::<String>("hwdec").is_ok_and(|h| h != "no") {
                            let _ = m.set_property("vd-lavc-threads", 1_i64);
                        }
                    }
                    let args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                    let _ = m.command(&name, &args);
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
                    if picture.is_none() {
                        // (mpv would keep the track picked for the files after
                        // this one: a setting of the file's own is undone as it ends)
                        let now = m.get_property::<String>("vid").unwrap_or_else(|_| "auto".to_owned());
                        let _ = m.set_property("file-local-options/vid", now.as_str());
                    }
                    // (another codec perhaps, which the graphics card may or may
                    // not decode: checked again, as for a new file)
                    fallback_check = (String::new(), Instant::now(), false);
                    if m.get_property::<String>("hwdec").is_ok_and(|h| h != "no") {
                        let _ = m.set_property("vd-lavc-threads", 1_i64);
                    }
                    show_picture(&m, &p, true);
                    picture = Some((p, false));
                    quick_until = Some(Instant::now() + Duration::from_secs(3));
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
            if let Ok(mut st) = state.lock() {
                *st = Arc::new(s);
            }
            continue;
        }
        let mut s = Snapshot {
            valid: true,
            taken: Some(Instant::now()),
            time_pos: m.get_property::<f64>("time-pos").unwrap_or(0.0),
            duration: m.get_property::<f64>("duration").unwrap_or(0.0),
            volume: m.get_property::<f64>("volume").unwrap_or(0.0),
            paused: m.get_property::<bool>("pause").unwrap_or(true),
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
            audio_devices: Arc::new(Vec::new()),
        };
        // The sound devices: listed while the Sound tab shows them (twice a
        // second), and checked every 3 s while one is chosen (unplugged:
        // the Windows default; plugged back in: that device again)
        let showing = want_devices.load(Ordering::Relaxed);
        // (every 3 s while just watched for: the list is read holding mpv, so a
        // seek or pause pressed meanwhile waits for it)
        let every = Duration::from_millis(if showing { 500 } else { 3000 });
        if (showing || !dev.preferred.is_empty()) && dev.read_at.is_none_or(|t| t.elapsed() >= every) {
            dev.check(&m, true);
        }
        let key = (
            m.get_property::<String>("path").unwrap_or_default(),
            m.get_property::<i64>("chapter-list/count").unwrap_or(0),
        );
        dev.keep_audio_track(&m, &key.0);
        s.audio_devices = dev.list.clone();
        let path = key.0.clone();
        s.path = path.clone();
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
            for i in 0..sk.1 {
                let get = |k: &str| m.get_property::<String>(&format!("track-list/{i}/{k}")).unwrap_or_default();
                if get("type") != "sub" {
                    continue;
                }
                let Ok(id) = m.get_property::<i64>(&format!("track-list/{i}/id")) else { continue };
                let flag = |k: &str| m.get_property::<bool>(&format!("track-list/{i}/{k}")).unwrap_or(false);
                let label = sub_label(list.len() + 1, &get("lang"), &get("title"), flag("forced"), flag("external"));
                list.push((id, label));
            }
            // (two tracks with the same name: "English", "English (2)")
            for i in 1..list.len() {
                let same = list[..i].iter().filter(|(_, l)| *l == list[i].1).count();
                if same > 0 {
                    list[i].1 = format!("{} ({})", list[i].1, same + 1);
                }
            }
            subs = Arc::new(list);
            s.subs = subs.clone();
            subs_key = sk;
        }
        // Hardware decoding was asked for, but this file's format can't be decoded
        // by the GPU (AV1 on older cards, say): mpv quietly decodes it in software,
        // still held to the single thread meant for the hardware decoder, and 1440p
        // or 4K at 60 fps can't keep up on one core. Give it all threads back and
        // reload the video track. (Checked for the first seconds of each file: mpv
        // can also give up on the GPU a moment into decoding.)
        if fallback_check.0 != path {
            fallback_check = (path, Instant::now(), false);
        }
        if !fallback_check.2 && fallback_check.1.elapsed() < Duration::from_secs(4) {
            let wanted = m.get_property::<String>("hwdec").unwrap_or_default();
            let current = m.get_property::<String>("hwdec-current");
            let image = m.get_property::<bool>("current-tracks/video/image").unwrap_or(false);
            if wanted != "no"
                && current.as_deref() == Ok("no")
                && !image
                && m.get_property::<i64>("vd-lavc-threads").unwrap_or(0) == 1
            {
                let _ = m.set_property("vd-lavc-threads", 0_i64);
                let _ = m.command("video-reload", &[]);
                fallback_check.2 = true;
            }
        }
        // A link: once it plays (or mpv gives up on it), read what yt-dlp said
        // about it, once. (The app clears mpv's copy before opening each link.)
        if crate::online::is_url(&s.path) {
            last_link.clone_from(&s.path);
        } else if !s.path.is_empty() {
            last_link.clear();
            link_info = None;
        }
        // (playing: it has a length or a position. Not the picture size, which is
        // still the previous video's while a link is being looked up.)
        let ready = if crate::online::is_url(&s.path) && (s.duration > 0.0 || s.time_pos > 0.0) {
            Some(s.path.clone())
        } else if s.idle && !last_link.is_empty() {
            Some(last_link.clone())
        } else {
            None
        };
        if let Some(url) = ready.filter(|u| *u != link_read) {
            let text = m.get_property::<String>(crate::online::YTDL_RESULT).unwrap_or_default();
            let parsed = crate::online::parse_link_result(&text);
            // Nothing there yet: try again next time. (Unless mpv gave up, or it
            // has been playing a while: a direct link to a media file never goes
            // through yt-dlp, so there's nothing to wait for.)
            if parsed.is_some() || s.idle || s.time_pos > 5.0 {
                link_info = parsed.map(|mut info| {
                    info.url.clone_from(&url);
                    Arc::new(info)
                });
                link_read = url;
            }
        }
        s.link_info = link_info.clone();
        if crate::online::is_url(&s.path) && s.video_kind == VideoKind::Video {
            s.picture = Some(m.get_property::<String>("current-tracks/video/external-filename").unwrap_or_default());
        }
        if let Some((want, settled)) = &mut picture {
            // (two qualities picked quickly: the first can be the last to load)
            let showing = s.picture.as_deref() == want.name();
            if !showing {
                show_picture(&m, want, false);
            } else if !*settled {
                drop_other_pictures(&m, want);
            }
            *settled = showing;
        }
        if want_info.load(Ordering::Relaxed) {
            let mut info = read_info(&m);
            if let Some(li) = link_info.as_ref().filter(|li| li.url == s.path && li.error.is_none()) {
                info.push(InfoRow::Section("Online"));
                for (label, value) in li.info_rows(li.stream_showing(s.picture.as_deref())) {
                    info.push(InfoRow::Item(label, value));
                }
            }
            s.info = Arc::new(info);
        }
        drop(m);

        if let Ok(mut st) = state.lock() {
            *st = Arc::new(s);
        }
    }
}

/// The file's picture tracks: mpv's number, and the address of one added while
/// playing ("" for the file's own)
fn picture_tracks(m: &Mpv) -> Vec<(i64, String)> {
    let count = m.get_property::<i64>("track-list/count").unwrap_or(0);
    (0..count)
        .filter(|i| m.get_property::<String>(&format!("track-list/{i}/type")).is_ok_and(|t| t == "video"))
        .filter_map(|i| {
            let id = m.get_property::<i64>(&format!("track-list/{i}/id")).ok()?;
            Some((id, m.get_property::<String>(&format!("track-list/{i}/external-filename")).unwrap_or_default()))
        })
        .collect()
}

/// Switch to a picture stream of the link playing. One that isn't there yet is
/// added beside what's playing (`load`): only the picture is opened, at the
/// moment the sound has reached, and mpv keeps the last frame up meanwhile.
/// Opening the link again at the new quality takes yt-dlp's 3-4 s in silence.
/// (Measured, 50 Mb/s: the picture held 0.5 s for 720p, 1-2 s for 1440p. mpv's
/// `all_formats`, every quality a track from the start, stopped the sound too.)
fn show_picture(m: &Mpv, want: &Picture, load: bool) {
    let Some(name) = want.name() else {
        let _ = m.set_property("vid", "no");
        return;
    };
    match picture_tracks(m).into_iter().find(|(_, url)| url == name) {
        Some((id, _)) => {
            let _ = m.set_property("vid", id);
        }
        // ("async": this thread, and anything pressed meanwhile, doesn't wait for it)
        None if load && !name.is_empty() => {
            let _ = m.command("async", &["video-add", name, "select"]);
        }
        None => {}
    }
}

/// Once the picture picked is showing: let go of the ones added before it (each
/// has its own connection and read-ahead)
fn drop_other_pictures(m: &Mpv, want: &Picture) {
    for (id, url) in picture_tracks(m) {
        if !url.is_empty() && Some(url.as_str()) != want.name() {
            let _ = m.command("video-remove", &[&id.to_string()]);
        }
    }
}

/// Everything the info overlay shows about the file and playback
fn read_info(m: &Mpv) -> Vec<InfoRow> {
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
        if let Some(c) = text("video-format") {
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

/// The first plausible year (1000-2999) written in a date tag
/// A subtitle track's name in the subtitles menu: its language ("German", from
/// "ger" / "de"), with the track's own name where it adds something ("English
/// (SDH)", "Spanish (Latin America)"); a separate subtitle file by its file name;
/// "Track 3" when the file says nothing about it
fn sub_label(n: usize, lang: &str, title: &str, forced: bool, external: bool) -> String {
    let title = title.trim();
    let has = |a: &str, b: &str| a.to_lowercase().contains(&b.to_lowercase());
    let mut s = match (language_name(lang), title.is_empty()) {
        (_, false) if external => title.to_owned(),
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
    // (a long file name: cut short, the menu stays a sensible width)
    if s.chars().count() > 46 {
        s = s.chars().take(45).chain(['\u{2026}']).collect();
    }
    s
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

    /// A device that goes away while it plays makes mpv drop the sound track
    /// (it can't open the device again). Once switched to the Windows default,
    /// the track is selected again.
    fn keep_audio_track(&mut self, m: &Mpv, path: &str) {
        match m.get_property::<i64>("current-tracks/audio/id") {
            Ok(id) => {
                // (copied only when it changes, not every tick)
                if self.track.as_ref().is_none_or(|(p, i)| p != path || *i != id) {
                    self.track = Some((path.to_owned(), id));
                }
                self.lost = false;
            }
            Err(_) => {
                if let Some((p, id)) = &self.track {
                    if self.lost && *p == path {
                        let _ = m.set_property("aid", *id);
                        // (once: if even the Windows default can't play, not again
                        // and again)
                        self.lost = false;
                    }
                }
                if self.track.as_ref().is_some_and(|(p, _)| *p != path) {
                    self.track = None;
                }
            }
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
    use super::short_device_names;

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
}
