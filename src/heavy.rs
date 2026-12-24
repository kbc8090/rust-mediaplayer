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
//! Videos without sound, or whose sound starts later (clips the player saved before
//! 24 Dec 2026), wait for it too: with sound, starting that takes long enough to hide a
//! slow first drawing, but here the clock runs at once, and a player just started
//! dropped 9 pictures for a drawing of 0.15 s (the same file was fine in a playlist:
//! only the first drawing is slow). Waiting costs these nothing: their first picture
//! shows as soon as before. A normal video would start 0.2 s later, so it doesn't wait.
//!
//! Every other video, and links, start as they always did.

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
const AHEAD: [(&str, &str); 4] = [
    ("vd-queue-enable", "yes"),
    ("vd-queue-max-samples", "12"),
    ("vd-queue-max-secs", "1"),
    ("vd-queue-max-bytes", "192MiB"),
];

/// Not drawn this long after its first picture was ready (the window is minimized): it
/// starts anyway
const UNDRAWN: Duration = Duration::from_millis(500);
/// And whatever happens, it doesn't wait longer than this
const LONGEST: Duration = Duration::from_secs(3);

/// How long a video gets before other files are read: from its opening, or (a heavy one,
/// or one that hasn't opened yet) from being asked for
const SETTLED: Duration = Duration::from_millis(500);
const HEAD_START: Duration = Duration::from_secs(2);

/// The window's thread is having mpv draw a picture that's waited for; how many of those
/// it has drawn; and one is waited for
static DRAWING: AtomicBool = AtomicBool::new(false);
static DRAWN: AtomicU32 = AtomicU32::new(0);
static WAITING: AtomicBool = AtomicBool::new(false);

fn is_heavy(w: i64, h: i64, fps: f64) -> bool {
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
    /// It should play then. (Not if mpv was paused already: after a video's end, say,
    /// and the player's "play" for this one still has to come.)
    play: bool,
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
        let video = opens_video(m, &path);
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
        if heavy && m.get_property::<String>("hwdec").is_ok_and(|h| h == "no") {
            for (name, value) in AHEAD {
                let _ = m.set_property(&format!("file-local-options/{name}"), value);
            }
        }
        let paused = m.get_property::<bool>("pause").unwrap_or(false);
        let _ = m.set_property("pause", "yes");
        *held = Some(Held { since: Instant::now(), ready: None, drawn, play: !paused });
    }

    /// Whether `path`, asked for `waited` ago, has had its start to itself, so that other
    /// files can be read from the same disk
    pub fn settled(&self, path: &str, waited: Duration) -> bool {
        let opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        waited >= HEAD_START
            || opened.as_ref().is_some_and(|(p, at, heavy)| p == path && !heavy && at.elapsed() >= SETTLED)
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
            *held = Some(Held { since: now, ready: Some(now), drawn, play: true });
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
        open();
        if held.as_ref().is_some_and(|h| h.play) {
            let _ = m.set_property("pause", "no");
        }
        Self::forget(&mut held);
        *self.watched.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Let it play if its first picture is drawn. True: still held, look again soon.
    pub fn tick(&self, m: &Mpv) -> bool {
        let mut held = self.lock();
        let Some(h) = held.as_ref() else { return false };
        let drawn = !DRAWING.load(Ordering::SeqCst)
            && h.ready.is_some_and(|r| DRAWN.load(Ordering::SeqCst) != h.drawn || r.elapsed() > UNDRAWN);
        if !drawn && h.since.elapsed() < LONGEST {
            return true;
        }
        if h.play {
            let _ = m.set_property("pause", "no");
        }
        Self::forget(&mut held);
        false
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
    /// It has no sound at all
    silent: bool,
}

/// None: not a video, or a link's
fn opens_video(m: &Mpv, path: &str) -> Option<Video> {
    use crate::files::{media_kind, MediaKind};
    if crate::online::is_url(path) || matches!(media_kind(path), Some(MediaKind::Image | MediaKind::Music)) {
        return None;
    }
    let mut video = None;
    let mut silent = true;
    for i in 0..m.get_property::<i64>("track-list/count").unwrap_or(0) {
        let of = |what: &str| format!("track-list/{i}/{what}");
        match m.get_property::<String>(&of("type")).unwrap_or_default().as_str() {
            "audio" => silent = false,
            // (not a cover)
            "video" if !m.get_property::<bool>(&of("image")).unwrap_or(false) => {
                let size = |what: &str| m.get_property::<i64>(&of(what)).unwrap_or(0);
                let fps = m.get_property::<f64>(&of("demux-fps")).unwrap_or(0.0);
                *video.get_or_insert(false) |= is_heavy(size("demux-w"), size("demux-h"), fps);
            }
            _ => {}
        }
    }
    video.map(|heavy| Video { heavy, silent })
}

/// Whether the sound of the video just starting comes in later than its picture
fn sound_is_late(m: &Mpv) -> bool {
    // (it has begun: most often it hasn't quite, so that alone says little)
    if m.get_property::<f64>("audio-pts").is_ok() {
        return false;
    }
    read_ahead_of_picture(&m.get_property::<String>("demuxer-cache-state").unwrap_or_default()).is_some_and(|s| s > LATE)
}

/// How much further mpv has read into the sound than into the picture, in seconds, from
/// its "demuxer-cache-state" (`"ts-per-stream":[{"type":"video",…,"reader-pts":0.08,…}`)
fn read_ahead_of_picture(state: &str) -> Option<f64> {
    let streams = state.split_once("\"ts-per-stream\"")?.1;
    let read = |kind: &str| {
        let of = streams.split('{').find(|s| s.contains(&format!("\"type\":\"{kind}\"")))?.split('}').next()?;
        let number = of.split_once("\"reader-pts\":")?.1;
        number.split(',').next()?.trim().parse::<f64>().ok()
    };
    Some(read("audio")? - read("video")?)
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
    const SMALL: &str = "av://lavfi:color=s=64x64:r=60[out0];sine=300[out1]";
    const SILENT: &str = "av://lavfi:color=s=64x64:r=60";
    const LATE_SOUND: &str = "av://lavfi:color=s=64x64:r=60[out0];sine=300,asetpts=PTS+1.5/TB[out1]";

    fn test_mpv() -> Arc<Mutex<Mpv>> {
        let mpv = Mpv::with_initializer(|init| {
            for (k, v) in [("vo", "null"), ("ao", "null"), ("idle", "yes"), ("load-scripts", "no"), ("ytdl", "no")] {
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
}
