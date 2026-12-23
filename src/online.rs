//! Online video: playing links (YouTube and the other sites yt-dlp supports).
//!
//! mpv has yt-dlp support built in: given a link, it runs yt-dlp to find the video
//! and audio streams and then plays those itself. yt-dlp.exe and deno.exe (the
//! JavaScript runtime yt-dlp needs to solve YouTube's puzzles; it finds it beside
//! itself) are shipped next to the player. This module holds the format choices
//! from the Online video panel, the Open URL box's state, following a link while it
//! loads, and keeping yt-dlp up to date.

use super::*;
use crate::mpv_link::Snapshot;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum VideoCodec {
    H264,
    Vp9,
    Av1,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum AudioCodec {
    Aac,
    Opus,
}

/// Highest quality choices, by picture height (0 = audio only)
pub(crate) const QUALITIES: [u32; 9] = [0, 360, 480, 720, 1080, 1440, 2160, 2880, 4320];

/// Preferred audio language: (code yt-dlp reports, name). "" = the video's own.
pub(crate) const LANGUAGES: [(&str, &str); 29] = [
    ("", "Default"),
    ("en", "English"),
    ("ru", "Russian"),
    ("ar", "Arabic"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("de", "German"),
    ("el", "Greek"),
    ("es", "Spanish"),
    ("fi", "Finnish"),
    ("fil", "Filipino"),
    ("fr", "French"),
    ("hi", "Hindi"),
    ("id", "Indonesian"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("ms", "Malay"),
    ("nl", "Dutch"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("pt-BR", "Portuguese (Brazil)"),
    ("ro", "Romanian"),
    ("sv", "Swedish"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("vi", "Vietnamese"),
    ("zh", "Chinese"),
];

/// Which formats to ask yt-dlp for (the Online video panel)
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Online {
    pub(crate) codec: VideoCodec,
    /// One of QUALITIES
    pub(crate) max_height: u32,
    /// 50 / 60 fps when offered
    pub(crate) hfr: bool,
    pub(crate) hdr: bool,
    pub(crate) audio: AudioCodec,
    /// A code from LANGUAGES ("" = the video's own)
    pub(crate) language: &'static str,
}

impl Default for Online {
    /// VP9 (decoded in hardware by most graphics cards, unlike AV1 on older ones),
    /// up to 1080p, 50/60 fps, no HDR (most monitors are SDR), Opus audio
    fn default() -> Self {
        Self { codec: VideoCodec::Vp9, max_height: 1080, hfr: true, hdr: false, audio: AudioCodec::Opus, language: "" }
    }
}

impl Online {
    /// yt-dlp's format selector (`-f`): the best video plus the best audio (in the
    /// chosen language when there's a choice), or audio alone; a single combined
    /// file if the site has no separate streams
    pub(crate) fn format(&self) -> String {
        let lang = self.language;
        let video = if self.max_height == 0 { "" } else { "bv*+" };
        let mut alts = Vec::new();
        if !lang.is_empty() {
            // Exactly the language, or a regional variant of it ("en-US"); a plain
            // prefix match would let Finnish ("fi") pick Filipino ("fil")
            alts.push(format!("{video}ba[language={lang}]"));
            alts.push(format!("{video}ba[language^={lang}-]"));
        }
        alts.push(format!("{video}ba"));
        alts.push("b".to_owned());
        alts.join("/")
    }

    /// yt-dlp's format sorting (`-S`): preferences in order, each falling back to
    /// the next best thing when a video doesn't have it. `res:1080` = the largest
    /// picture up to 1080p; `vcodec:vp9` = VP9, else the codecs ranked below it
    /// (H.264), and only then the ones above it (AV1).
    pub(crate) fn sort(&self) -> String {
        let mut s = Vec::new();
        if self.max_height > 0 {
            s.push(format!("res:{}", self.max_height));
        }
        s.push(if self.hfr { "fps" } else { "fps:30" }.to_owned());
        s.push(if self.hdr { "hdr:12" } else { "hdr:sdr" }.to_owned());
        s.push(
            match self.codec {
                VideoCodec::H264 => "vcodec:h264",
                VideoCodec::Vp9 => "vcodec:vp9",
                VideoCodec::Av1 => "vcodec:av01",
            }
            .to_owned(),
        );
        s.push(
            match self.audio {
                AudioCodec::Aac => "acodec:aac",
                AudioCodec::Opus => "acodec:opus",
            }
            .to_owned(),
        );
        s.join(",")
    }

    /// How well a stream suits these choices, against others of the same size: in
    /// the order `sort` gives yt-dlp (a stream without sound in it first, as the
    /// sound is playing already)
    fn rank(&self, s: &VideoStream) -> (bool, i64, bool, i64, i64) {
        // (yt-dlp's "up to this": the highest up to it, then the least above it)
        let up_to = |v: i64, limit: i64| if v <= limit { v } else { -v };
        let fps = s.fps.round() as i64;
        let codec = match self.codec {
            VideoCodec::H264 => 1,
            VideoCodec::Vp9 => 3,
            VideoCodec::Av1 => 4,
        };
        (s.alone, if self.hfr { fps } else { up_to(fps, 30) }, s.hdr == self.hdr, up_to(s.codec, codec), s.kbps as i64)
    }

    /// "1080p", "Audio only"
    pub(crate) fn quality_label(&self) -> String {
        if self.max_height == 0 {
            "Audio only".to_owned()
        } else {
            format!("{}p", self.max_height)
        }
    }

    /// One step up (+1) or down (-1) the QUALITIES list
    pub(crate) fn step_quality(&mut self, dir: i32) {
        let i = QUALITIES.iter().position(|q| *q == self.max_height).unwrap_or(4) as i32;
        self.max_height = QUALITIES[(i + dir).clamp(0, QUALITIES.len() as i32 - 1) as usize];
    }

    pub(crate) fn language_name(&self) -> &'static str {
        LANGUAGES.iter().find(|(c, _)| *c == self.language).map_or("Default", |(_, n)| n)
    }

    // ── settings.txt ──────────────────────────────────────────────────────────
    pub(crate) fn codec_key(&self) -> &'static str {
        match self.codec {
            VideoCodec::H264 => "h264",
            VideoCodec::Vp9 => "vp9",
            VideoCodec::Av1 => "av1",
        }
    }

    pub(crate) fn audio_key(&self) -> &'static str {
        match self.audio {
            AudioCodec::Aac => "aac",
            AudioCodec::Opus => "opus",
        }
    }

    /// Apply one `name=value` line of settings.txt; false if it isn't ours
    pub(crate) fn read_setting(&mut self, key: &str, value: &str) -> bool {
        match key {
            "online_codec" => {
                self.codec = match value {
                    "h264" => VideoCodec::H264,
                    "av1" => VideoCodec::Av1,
                    _ => VideoCodec::Vp9,
                }
            }
            "online_max_quality" => {
                let h = if value == "audio" { 0 } else { value.parse().unwrap_or(1080) };
                self.max_height = if QUALITIES.contains(&h) { h } else { 1080 };
            }
            "online_hfr" => self.hfr = value == "yes",
            "online_hdr" => self.hdr = value == "yes",
            "online_audio" => self.audio = if value == "aac" { AudioCodec::Aac } else { AudioCodec::Opus },
            "online_language" => {
                self.language = LANGUAGES.iter().find(|(c, _)| *c == value).map_or("", |(c, _)| c);
            }
            _ => return false,
        }
        true
    }

    /// Our lines for settings.txt
    pub(crate) fn settings_lines(&self) -> Vec<String> {
        vec![
            format!("online_codec={}", self.codec_key()),
            format!(
                "online_max_quality={}",
                if self.max_height == 0 { "audio".to_owned() } else { self.max_height.to_string() }
            ),
            format!("online_hfr={}", yn(self.hfr)),
            format!("online_hdr={}", yn(self.hdr)),
            format!("online_audio={}", self.audio_key()),
            format!("online_language={}", self.language),
        ]
    }
}

// ── Links ─────────────────────────────────────────────────────────────────────

/// A link for yt-dlp rather than a file on disk
pub(crate) fn is_url(s: &str) -> bool {
    // (called several times a frame: compared in place, no lowercased copy)
    let s = s.trim_start().as_bytes();
    ["http://", "https://", "ytdl://"].iter().any(|p| s.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p.as_bytes())))
}

/// A pasted / typed link, with "https://" added when it was left off
/// ("www.youtube.com/watch?v=…", "youtu.be/…"); None if it isn't a link
pub(crate) fn normalize_url(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() || t.contains(char::is_whitespace) {
        return None;
    }
    if is_url(t) {
        return Some(t.to_owned());
    }
    let l = t.to_ascii_lowercase();
    let bare = ["www.", "youtube.com/", "m.youtube.com/", "youtu.be/", "music.youtube.com/"];
    bare.iter().any(|b| l.starts_with(b)).then(|| format!("https://{t}"))
}

/// A link without "https://" and "www.", shown until the video's title is known
pub(crate) fn short_url(s: &str) -> String {
    let t = s.trim();
    let t = t.split_once("://").map_or(t, |(_, rest)| rest);
    t.strip_prefix("www.").unwrap_or(t).to_owned()
}

/// yt-dlp.exe beside the player, if it's there
pub(crate) fn ytdlp_path() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?.parent()?.join("yt-dlp.exe");
    p.is_file().then_some(p)
}

// ── Updating yt-dlp (only when a link fails) ──────────────────────────────────
// YouTube changes how its pages work every few weeks, and an older yt-dlp then
// stops working. Nothing is checked in the background: only when a link fails to
// open (or save) does yt-dlp update itself (`yt-dlp -U`, from GitHub), and the
// link is tried once more with the new version.

/// What `yt-dlp -U` did
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum UpdateOutcome {
    Updated,
    /// Already the newest version: the problem is the link, not yt-dlp
    UpToDate,
    /// Couldn't update (offline, the folder can't be written to, ...)
    Failed,
}

/// A command for a helper program (yt-dlp, ffmpeg, taskkill) that runs without a
/// console window flashing up
fn hidden_command(exe: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cmd = std::process::Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// The last `yt-dlp -U`: when it finished and what it did. Updates run one at a
/// time (a link and a save can both fail at once); one that finished in the
/// last two minutes stands for a second ask, so that one doesn't run `-U` again
/// and hear "up to date" after the first has just updated it.
static LAST_UPDATE: std::sync::Mutex<Option<(std::time::Instant, UpdateOutcome)>> = std::sync::Mutex::new(None);

/// Run `yt-dlp -U` and wait for it (call on a thread of its own)
pub(crate) fn update_ytdlp() -> UpdateOutcome {
    let mut last = LAST_UPDATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, outcome)) = *last {
        if outcome != UpdateOutcome::Failed && at.elapsed() < std::time::Duration::from_secs(120) {
            return outcome;
        }
    }
    let outcome = run_ytdlp_update();
    *last = Some((std::time::Instant::now(), outcome));
    outcome
}

fn run_ytdlp_update() -> UpdateOutcome {
    let Some(exe) = ytdlp_path() else { return UpdateOutcome::Failed };
    let mut cmd = hidden_command(exe);
    cmd.arg("-U")
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let Ok(out) = cmd.output() else { return UpdateOutcome::Failed };
    let text = String::from_utf8_lossy(&out.stdout);
    if text.contains("Updated yt-dlp to") {
        UpdateOutcome::Updated
    } else if text.contains("is up to date") {
        UpdateOutcome::UpToDate
    } else {
        UpdateOutcome::Failed
    }
}

/// A link that failed being retried: yt-dlp updating, then the link again
pub(crate) struct LinkRetry {
    url: String,
    since: std::time::Instant,
    /// Why it failed the first time (yt-dlp's error), for the message
    reason: Option<String>,
    outcome: Arc<std::sync::Mutex<Option<UpdateOutcome>>>,
}

// ── What yt-dlp found (or why it failed) ──────────────────────────────────────

/// Where mpv keeps yt-dlp's answer for the last link it opened (its exit status,
/// its JSON about the video, and its error messages)
pub(crate) const YTDL_RESULT: &str = "user-data/mpv/ytdl/json-subprocess-result";

/// A link's details from yt-dlp
#[derive(Debug, Default)]
pub(crate) struct LinkInfo {
    /// The link they belong to
    pub(crate) url: String,
    /// Why yt-dlp couldn't open it (None: it could)
    pub(crate) error: Option<String>,
    /// Extra lines for the info panel (Tab), before those about the streams
    /// (see `info_rows`)
    pub(crate) rows: Vec<(&'static str, String)>,
    /// The picture streams it can be played with (its qualities, several of each)
    pub(crate) streams: Vec<VideoStream>,
    /// The one it opened with (yt-dlp's name for it; "" when opened as sound only)
    pub(crate) opened: String,
    /// What the site wants to be asked with: the user agent and other HTTP headers
    /// ("Name: value")
    pub(crate) user_agent: Option<String>,
    pub(crate) headers: Vec<String>,
    /// The sound's line for the info panel, and its size in bytes (None: not
    /// known, or it comes in the same stream as the picture)
    pub(crate) sound: Option<String>,
    pub(crate) sound_size: Option<f64>,
    /// A small video-only stream of it, for the seek-bar thumbnails
    pub(crate) preview: Option<PreviewStream>,
    /// YouTube's own seek-bar preview pictures (sheets of small frames, the
    /// way YouTube does it): used for thumbnails instead of the preview stream
    pub(crate) storyboard: Option<std::sync::Arc<Storyboard>>,
    /// A live stream (Twitch, a YouTube live...): no end, so no seeking along a bar
    pub(crate) live: bool,
    /// YouTube's "most replayed" graph, when it has one
    pub(crate) heatmap: Option<std::sync::Arc<Heatmap>>,
}

/// One picture stream of a link, as yt-dlp describes it
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct VideoStream {
    /// yt-dlp's name for it ("248")
    pub(crate) id: String,
    pub(crate) url: String,
    /// The number it's known by: 1080 for "1080p". The site's own name for it
    /// when it gives one (a wide film's 1080p has fewer lines), else its shorter
    /// side. 0: unknown.
    pub(crate) lines: u32,
    /// Its shorter side, what yt-dlp's `res` goes by
    pub(crate) res: u32,
    pub(crate) fps: f64,
    pub(crate) hdr: bool,
    /// H.264 1, HEVC 2, VP9 3, AV1 4 (yt-dlp's order), others 0
    codec: i64,
    /// "VP9"
    pub(crate) codec_name: String,
    /// The picture alone, without sound in the same stream
    alone: bool,
    /// Can be opened by its address alone, see `playable`
    direct: bool,
    kbps: f64,
    size: Option<f64>,
    /// For the info panel: "248 · 1080p · VP9 · 3.0 Mb/s"
    pub(crate) details: String,
}

impl VideoStream {
    /// "1080p60", "1440p24": always with the frame rate (Kyle's wish; YouTube
    /// leaves out 24-30), if the site says it. 23.976 is "24".
    pub(crate) fn label(&self) -> String {
        let fps = if self.fps >= 1.0 { format!("{}", self.fps.round()) } else { String::new() };
        format!("{}p{fps}", self.lines)
    }

    /// One of yt-dlp's formats (None: no picture in it)
    fn read(f: &serde_json::Value) -> Option<Self> {
        let text = |k: &str| f[k].as_str().filter(|s| !s.trim().is_empty() && *s != "none").map(str::to_owned);
        let vcodec = text("vcodec")?;
        let id = text("format_id").unwrap_or_default();
        let fps = f["fps"].as_f64().unwrap_or(0.0);
        let mut parts = vec![id.clone()];
        if let Some(h) = f["height"].as_u64() {
            parts.push(if fps > 31.0 { format!("{h}p{}", fps.round()) } else { format!("{h}p") });
        }
        let codec = codec_label(&vcodec);
        let rank = match codec.as_str() {
            "H.264" => 1,
            "HEVC" => 2,
            "VP9" => 3,
            "AV1" => 4,
            _ => 0,
        };
        parts.push(codec.clone());
        let range = text("dynamic_range").filter(|d| d != "SDR");
        parts.extend(range.clone());
        let kbps = f["vbr"].as_f64().or_else(|| f["tbr"].as_f64()).unwrap_or(0.0);
        if kbps > 0.0 {
            parts.push(format!("{:.1} Mb/s", kbps / 1000.0));
        }
        let sides = [f["height"].as_u64(), f["width"].as_u64()];
        let res = sides.into_iter().flatten().filter(|n| *n > 0).min().unwrap_or(0) as u32;
        // ("1080p60", "1440p60 HDR": YouTube's own names)
        let named = text("format_note").and_then(|n| {
            let (digits, _) = n.split_once('p')?;
            digits.parse::<u32>().ok().filter(|l| (100..10_000).contains(l))
        });
        Some(Self {
            id,
            url: text("url").unwrap_or_default(),
            lines: named.unwrap_or(res),
            res,
            fps,
            hdr: range.is_some(),
            codec: rank,
            codec_name: codec,
            alone: text("acodec").is_none(),
            direct: Self::playable(f),
            kbps,
            size: f["filesize"].as_f64().or_else(|| f["filesize_approx"].as_f64()),
            details: parts.join(" \u{b7} "),
        })
    }

    /// Something mpv can switch to by its address alone: a plain file or an HLS
    /// playlist, not one listed as pieces, copy-protected, broken, or blown up
    /// from a smaller one by the site ("AI-upscaled")
    fn playable(f: &serde_json::Value) -> bool {
        let protocol = f["protocol"].as_str().unwrap_or("");
        let note = f["format_note"].as_str().unwrap_or("");
        matches!(protocol, "https" | "http" | "m3u8" | "m3u8_native")
            && f["url"].as_str().is_some_and(is_url)
            && !f["fragments"].is_array()
            && matches!(f["has_drm"], serde_json::Value::Null | serde_json::Value::Bool(false))
            && !["DAMAGED", "MISSING POT", "AI-upscaled"].iter().any(|w| note.contains(w))
    }
}

impl LinkInfo {
    /// The qualities to choose from, largest first: one stream for each, the one
    /// the Online video settings would take (or the one it opened with)
    pub(crate) fn qualities(&self, o: &Online) -> Vec<VideoStream> {
        let mut best: Vec<&VideoStream> = Vec::new();
        for s in self.streams.iter().filter(|s| s.lines > 0) {
            match best.iter_mut().find(|b| b.lines == s.lines) {
                Some(b) => {
                    if s.id == self.opened || (b.id != self.opened && o.rank(s) > o.rank(b)) {
                        *b = s;
                    }
                }
                None => best.push(s),
            }
        }
        best.sort_by_key(|s| std::cmp::Reverse(s.lines));
        best.into_iter().cloned().collect()
    }

    /// The stream whose picture is showing (`picture`: see `Snapshot::picture`)
    pub(crate) fn stream_showing(&self, picture: Option<&str>) -> Option<&VideoStream> {
        match picture? {
            "" => self.streams.iter().find(|s| s.id == self.opened),
            url => self.streams.iter().find(|s| s.url == url),
        }
    }

    /// The info panel's lines, with `video` as the picture playing
    pub(crate) fn info_rows(&self, video: Option<&VideoStream>) -> Vec<(&'static str, String)> {
        let mut rows = self.rows.clone();
        if let Some(v) = video {
            rows.push(("Video stream", v.details.clone()));
        }
        if let Some(a) = &self.sound {
            rows.push(("Audio stream", a.clone()));
        }
        let size = match video {
            Some(v) if v.alone && self.sound.is_some() => v.size.zip(self.sound_size).map(|(v, a)| v + a),
            Some(v) => v.size,
            None => self.sound_size,
        };
        if let Some(size) = size.filter(|s| *s > 0.0) {
            let mb = size / 1_000_000.0;
            let text = if mb >= 1000.0 { format!("{:.2} GB", mb / 1000.0) } else { format!("{mb:.0} MB") };
            rows.push(("Size to save", format!("about {text}")));
        }
        rows
    }
}

/// How much each stretch of a video gets replayed (YouTube's "most replayed"):
/// equal stretches from the start to `end`, each 0..1 (1: the most replayed)
#[derive(Debug, PartialEq)]
pub(crate) struct Heatmap {
    pub(crate) values: Vec<f32>,
    pub(crate) end: f64,
}

impl Heatmap {
    /// The graph's height at `secs`, smoothed between the stretches (0..1)
    pub(crate) fn at(&self, secs: f64) -> f32 {
        let n = self.values.len();
        if n == 0 || self.end <= 0.0 {
            return 0.0;
        }
        // (Catmull-Rom through the middles of the stretches)
        let u = (secs / self.end * n as f64 - 0.5).clamp(0.0, (n - 1) as f64);
        let i = (u.floor() as usize).min(n - 1);
        let f = (u - i as f64) as f32;
        let v = |k: isize| self.values[k.clamp(0, n as isize - 1) as usize];
        let (p0, p1, p2, p3) = (v(i as isize - 1), v(i as isize), v(i as isize + 1), v(i as isize + 2));
        let y = 0.5 * (2.0 * p1 + (p2 - p0) * f + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * f * f + (3.0 * p1 - p0 - 3.0 * p2 + p3) * f * f * f);
        y.clamp(0.0, 1.0)
    }
}

/// yt-dlp's "heatmap": a list of {start_time, end_time, value}
fn parse_heatmap(j: &serde_json::Value) -> Option<std::sync::Arc<Heatmap>> {
    let points = j["heatmap"].as_array()?;
    let values: Vec<f32> = points.iter().map(|p| p["value"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0) as f32).collect();
    let end = points.last()?["end_time"].as_f64()?;
    // (a flat or missing graph says nothing)
    if values.len() < 10 || end <= 0.0 || values.iter().all(|&v| v <= 0.0) {
        return None;
    }
    Some(std::sync::Arc::new(Heatmap { values, end }))
}

/// A video's storyboard: pictures every few seconds, laid out in a grid on
/// each of a series of sheets (JPEG images)
#[derive(Debug, PartialEq)]
pub(crate) struct Storyboard {
    /// Each sheet's address, in order
    pub(crate) sheets: Vec<String>,
    pub(crate) cols: u32,
    pub(crate) rows: u32,
    /// One picture's size, in pixels
    pub(crate) w: u32,
    pub(crate) h: u32,
    /// Seconds between pictures
    pub(crate) every: f64,
    /// How many pictures there really are (the last sheet is usually only
    /// partly filled), from the video's length; None if that isn't known
    pub(crate) count: Option<usize>,
}

impl Storyboard {
    /// The picture for `secs`: which sheet, and where on it (mpv's crop:
    /// "WxH+X+Y")
    pub(crate) fn tile(&self, secs: f64) -> (usize, String) {
        let per = (self.cols * self.rows).max(1) as usize;
        let last = (self.sheets.len() * per).min(self.count.unwrap_or(usize::MAX)).saturating_sub(1);
        let i = ((secs.max(0.0) / self.every) as usize).min(last);
        let (sheet, at) = (i / per, (i % per) as u32);
        let (x, y) = ((at % self.cols) * self.w, (at / self.cols) * self.h);
        (sheet, format!("{}x{}+{}+{}", self.w, self.h, x, y))
    }
}

/// yt-dlp's storyboard formats (YouTube's "sb0", "sb1"…): the sharpest one
fn parse_storyboard(j: &serde_json::Value) -> Option<std::sync::Arc<Storyboard>> {
    let duration = j["duration"].as_f64().filter(|d| *d > 0.0);
    let best = j["formats"]
        .as_array()?
        .iter()
        .filter(|f| f["format_note"].as_str() == Some("storyboard"))
        .filter_map(|f| {
            let n = |k: &str| f[k].as_u64().and_then(|v| u32::try_from(v).ok()).filter(|v| *v > 0);
            let fps = f["fps"].as_f64().filter(|v| *v > 0.0)?;
            let sheets: Vec<String> = f["fragments"].as_array()?.iter().filter_map(|g| g["url"].as_str().map(str::to_owned)).collect();
            if sheets.is_empty() {
                return None;
            }
            let every = 1.0 / fps;
            let count = duration.map(|d| ((d / every).ceil() as usize).max(1));
            Some(Storyboard { sheets, cols: n("columns")?, rows: n("rows")?, w: n("width")?, h: n("height")?, every, count })
        })
        .max_by_key(|s| s.w * s.h)?;
    Some(std::sync::Arc::new(best))
}

/// A low-resolution video stream the thumbnail player can open directly
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PreviewStream {
    pub(crate) url: String,
    pub(crate) user_agent: Option<String>,
    /// Other HTTP headers the site wants ("Name: value")
    pub(crate) headers: Vec<String>,
}

/// Read mpv's copy of yt-dlp's answer (None if there isn't one)
pub(crate) fn parse_link_result(text: &str) -> Option<LinkInfo> {
    use serde_json::Value;
    let outer: Value = serde_json::from_str(text).ok()?;
    let stdout = outer["stdout"].as_str().unwrap_or("");
    if outer["status"].as_i64() != Some(0) || stdout.trim().is_empty() {
        let stderr = outer["stderr"].as_str().unwrap_or("");
        let error = error_from_lines(stderr.lines()).unwrap_or_else(|| match outer["error_string"].as_str() {
            Some("init") => "yt-dlp.exe couldn't be started".to_owned(),
            _ => "yt-dlp couldn't read this link".to_owned(),
        });
        return Some(LinkInfo { error: Some(error), ..Default::default() });
    }
    let j: Value = serde_json::from_str(stdout).ok()?;
    let text = |v: &Value| v.as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned);
    let mut rows = Vec::new();

    if let Some(site) = text(&j["webpage_url_domain"]).or_else(|| text(&j["extractor_key"])) {
        rows.push(("Site", site));
    }
    if let Some(who) = text(&j["channel"]).or_else(|| text(&j["uploader"])) {
        rows.push(("Channel", who));
    }
    if let Some(d) = text(&j["upload_date"]).and_then(|d| nice_date(&d)) {
        rows.push(("Uploaded", d));
    }
    if j["is_live"].as_bool() == Some(true) || text(&j["live_status"]).as_deref() == Some("is_live") {
        rows.push(("Live", "Yes".to_owned()));
    }
    if let Some(v) = j["view_count"].as_u64() {
        let mut views = thousands(v);
        if let Some(l) = j["like_count"].as_u64() {
            views = format!("{views} \u{b7} {} likes", thousands(l));
        }
        rows.push(("Views", views));
    }
    // The streams yt-dlp picked (two when the video and audio come separately)
    let picked: Vec<&Value> = match j["requested_formats"].as_array() {
        Some(list) => list.iter().collect(),
        None => vec![&j],
    };
    let mut streams = Vec::new();
    let mut opened = String::new();
    let (mut user_agent, mut headers) = (None, Vec::new());
    let (mut sound, mut sound_size) = (None, None);
    for f in &picked {
        let has = |k: &str| text(&f[k]).is_some_and(|c| c != "none");
        let video = VideoStream::read(f);
        if let Some(v) = &video {
            opened.clone_from(&v.id);
            (user_agent, headers) = http_headers(f);
            streams.push(v.clone());
        }
        if has("acodec") {
            let id = text(&f["format_id"]).unwrap_or_default();
            let mut parts = vec![id, codec_label(&text(&f["acodec"]).unwrap_or_default())];
            if let Some(br) = f["abr"].as_f64().filter(|b| *b > 0.0) {
                parts.push(format!("{} kb/s", br.round()));
            }
            if let Some(lang) = text(&f["language"]) {
                parts.push(language_label(&lang));
            }
            sound = Some(parts.join(" \u{b7} "));
            if video.is_none() {
                sound_size = f["filesize"].as_f64().or_else(|| f["filesize_approx"].as_f64());
            }
        }
    }
    // The other qualities it comes in
    for f in j["formats"].as_array().into_iter().flatten() {
        streams.extend(VideoStream::read(f).filter(|v| v.direct && v.id != opened));
    }

    // Thumbnails: a small video-only stream that can be opened straight (not a
    // playlist of pieces), nearest 240p; H.264 first (cheapest to decode)
    let preview = if j["is_live"].as_bool() == Some(true) {
        None
    } else {
        j["formats"].as_array().and_then(|formats| {
            formats
                .iter()
                .filter(|f| {
                    let v = text(&f["vcodec"]).unwrap_or_default();
                    let a = text(&f["acodec"]).unwrap_or_else(|| "none".to_owned());
                    let h = f["height"].as_u64().unwrap_or(0);
                    !v.is_empty() && v != "none" && a == "none" && (120..=480).contains(&h)
                        && text(&f["protocol"]).is_some_and(|p| p == "https" || p == "http")
                        && text(&f["url"]).is_some()
                })
                .min_by_key(|f| {
                    let h = f["height"].as_u64().unwrap_or(0) as i64;
                    let v = text(&f["vcodec"]).unwrap_or_default();
                    let rank = if v.starts_with("avc") { 0 } else if v.starts_with("vp") { 1 } else { 2 };
                    ((h - 240).abs(), rank)
                })
                .map(|f| {
                    let (user_agent, headers) = http_headers(f);
                    PreviewStream { url: text(&f["url"]).unwrap_or_default(), user_agent, headers }
                })
        })
    };
    let live = j["is_live"].as_bool() == Some(true) || text(&j["live_status"]).as_deref() == Some("is_live");
    let heatmap = if live { None } else { parse_heatmap(&j) };
    let storyboard = if live { None } else { parse_storyboard(&j) };
    Some(LinkInfo { url: String::new(), error: None, rows, streams, opened, user_agent, headers, sound, sound_size, preview, live, heatmap, storyboard })
}

/// The user agent and the other HTTP headers ("Name: value") a stream is asked for with
fn http_headers(f: &serde_json::Value) -> (Option<String>, Vec<String>) {
    let mut user_agent = None;
    let mut headers = Vec::new();
    for (k, v) in f["http_headers"].as_object().into_iter().flatten() {
        let Some(v) = v.as_str() else { continue };
        if k.eq_ignore_ascii_case("user-agent") {
            user_agent = Some(v.to_owned());
        } else {
            headers.push(format!("{k}: {v}"));
        }
    }
    (user_agent, headers)
}

/// "20240312" → "12 Mar 2024"
fn nice_date(d: &str) -> Option<String> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    if d.len() != 8 || !d.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let month: usize = d[4..6].parse().ok()?;
    let day: u32 = d[6..8].parse().ok()?;
    Some(format!("{day} {} {}", MONTHS.get(month.checked_sub(1)?)?, &d[..4]))
}

/// 1234567 → "1,234,567"
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// yt-dlp's codec names in plain words ("avc1.640028" → "H.264")
fn codec_label(c: &str) -> String {
    let c = c.to_ascii_lowercase();
    let name = if c.starts_with("avc") || c.starts_with("h264") {
        "H.264"
    } else if c.starts_with("hev") || c.starts_with("hvc") || c.starts_with("h265") {
        "HEVC"
    } else if c.starts_with("vp09") || c.starts_with("vp9") {
        "VP9"
    } else if c.starts_with("av01") || c == "av1" {
        "AV1"
    } else if c.starts_with("mp4a") || c == "aac" {
        "AAC"
    } else if c.starts_with("opus") {
        "Opus"
    } else if c.starts_with("ec-3") || c.starts_with("eac3") {
        "E-AC-3"
    } else if c.starts_with("ac-3") || c == "ac3" {
        "AC-3"
    } else {
        return c;
    };
    name.to_owned()
}

/// "de" / "en-US" → "German" / "English (en-US)"
fn language_label(code: &str) -> String {
    if let Some((_, name)) = LANGUAGES.iter().find(|(c, _)| !c.is_empty() && c.eq_ignore_ascii_case(code)) {
        return (*name).to_owned();
    }
    let base = code.split('-').next().unwrap_or(code);
    match LANGUAGES.iter().find(|(c, _)| !c.is_empty() && c.eq_ignore_ascii_case(base)) {
        Some((_, name)) => format!("{name} ({code})"),
        None => code.to_owned(),
    }
}

// ── The Open URL box and a link being opened ─────────────────────────────────

/// The Open URL box while it's open
pub(crate) struct UrlBox {
    pub(crate) text: String,
    /// Give the text field the keyboard (when the box has just opened)
    pub(crate) focus: bool,
    /// The field's right-click menu: where, whether there's text to paste, and
    /// the selection (start, end, in characters) it was opened on
    pub(crate) menu: Option<(egui::Pos2, bool, (usize, usize))>,
}

/// The Open URL box's text field (it keeps the keyboard; nothing else does)
pub(crate) const URL_FIELD: &str = "url_field";

/// A link being opened: since when, and whether mpv has started on it
pub(crate) struct UrlLoad {
    pub(crate) since: std::time::Instant,
    pub(crate) seen: bool,
    /// When mpv gave up on it (the message waits a moment for yt-dlp's reason)
    pub(crate) failed_at: Option<std::time::Instant>,
}

/// The qualities of the online video playing (the quality button and its menu)
pub(crate) struct Quality {
    /// What yt-dlp said about the link
    info: Arc<LinkInfo>,
    /// Largest first, see `LinkInfo::qualities`
    pub(crate) list: Vec<VideoStream>,
    /// The one playing (None: only the sound)
    now: Option<usize>,
    /// One picked and not showing yet, and `Snapshot::picture_failures` when it was
    wanted: Option<(Option<usize>, u32)>,
    /// When the last one picked took over, for the button to show it (`arriving`)
    changed: Option<std::time::Instant>,
}

/// How long the button's text takes to turn from grey to white, in seconds
const ARRIVING: f32 = 0.55;

impl Quality {
    /// The one picked, or else playing (None: "Audio only")
    pub(crate) fn shown(&self) -> Option<usize> {
        self.wanted.map_or(self.now, |(w, _)| w)
    }

    /// One picked isn't showing yet (what was playing goes on until it is)
    pub(crate) fn opening(&self) -> bool {
        self.wanted.is_some()
    }

    /// While the one picked has just taken over: how far along the button's text is
    /// in turning white, 0 to 1
    pub(crate) fn arriving(&self) -> Option<f32> {
        let t = self.changed?.elapsed().as_secs_f32() / ARRIVING;
        (t < 1.0).then_some(t)
    }

    /// For the button: "1080p60", "Audio"
    pub(crate) fn label(&self, i: Option<usize>) -> String {
        i.and_then(|i| self.list.get(i)).map_or("Audio".to_owned(), VideoStream::label)
    }

    fn picture(&self, i: Option<usize>) -> mpv_link::Picture {
        match i.and_then(|i| self.list.get(i)) {
            None => mpv_link::Picture::Off,
            // (the one it opened with too: taking it up again where the sound
            // comes from makes mpv seek there, a gap of 0.3 s in the sound)
            Some(s) if s.direct => mpv_link::Picture::Stream(s.url.clone()),
            Some(_) => mpv_link::Picture::Own,
        }
    }
}

impl FluentMediaPlayer {
    /// Open the Open URL box, filled in with the clipboard if it holds a link
    pub(crate) fn show_url_box(&mut self) {
        let text = taskbar::clipboard_text().and_then(|t| normalize_url(&t)).unwrap_or_default();
        self.url_box = Some(UrlBox { text, focus: true, menu: None });
        self.main_menu = false;
    }

    /// Play a link: no previous / next (there's no folder) and no seek-bar
    /// thumbnails (they'd need yt-dlp run a second time)
    pub(crate) fn open_url(&mut self, url: &str) {
        self.url_box = None;
        self.playlist = None;
        self.folder_files = Vec::new();
        self.folder_index = None;
        self.scan_gen += 1; // a folder scan still running is no longer wanted
        self.media_title.clear();
        self.link_error = None;
        self.apply_online();
        self.link_retry = None;
        // (mpv's copy of yt-dlp's answer is for the previous link: clear it, so
        // whatever is there after this one has loaded or failed is about this one)
        self.link.command("del", &[YTDL_RESULT]);
        self.url_load = Some(UrlLoad { since: std::time::Instant::now(), seen: false, failed_at: None });
        self.load_entry(url);
    }

    /// Hand the Online video choices to mpv's yt-dlp support (used for the next
    /// link opened)
    pub(crate) fn apply_online(&self) {
        self.link.set("ytdl-format", self.online.format());
        // (change-list "append" takes the value as it is: the sort string has commas,
        // which a plain set would split into separate options)
        self.link.command("change-list", &["ytdl-raw-options", "clr", ""]);
        self.link.command("change-list", &["ytdl-raw-options", "append", &format!("format-sort={}", self.online.sort())]);
    }

    /// Follow a link being opened: done once mpv is playing it, failed if mpv gave
    /// up on it (yt-dlp couldn't find a video there, no internet, ...)
    pub(crate) fn track_url_load(&mut self, ctx: &egui::Context, snap: &Snapshot) {
        let Some(load) = self.url_load.as_mut() else { return };
        // (the first moment can still show the previous file: the same link
        // opened again would look loaded already)
        if load.since.elapsed() < std::time::Duration::from_millis(150) {
            return;
        }
        if snap.path == self.current_file {
            load.seen = true;
            // (not the picture size: mpv keeps the previous video's while a link is
            // still being looked up, which looked like the link had loaded)
            if snap.duration > 0.0 || snap.time_pos > 0.0 {
                self.url_load = None;
                return;
            }
        }
        if !(load.seen && snap.idle) {
            return;
        }
        // Failed. Wait a moment for yt-dlp's answer, to say why.
        let info = snap.link_info.as_ref().filter(|i| i.url == self.current_file);
        let failed_at = *load.failed_at.get_or_insert_with(std::time::Instant::now);
        if info.is_none() && failed_at.elapsed() < std::time::Duration::from_millis(1500) {
            return;
        }
        let reason = info.and_then(|i| i.error.clone());
        self.url_load = None;
        self.has_file = false;
        let url = self.current_file.clone();
        if ytdlp_path().is_none() {
            self.show_link_error("Couldn't open this link", "yt-dlp.exe isn't in the player's folder".to_owned());
        } else if reason.as_deref().is_some_and(update_wont_help) {
            // (private, removed, a bad link...: updating yt-dlp wouldn't change that)
            self.show_link_error("Couldn't open this link", reason.unwrap_or_default());
        } else if self.retried_url.as_deref() != Some(url.as_str()) {
            // First failure for this link: maybe yt-dlp is out of date. Update it
            // and try again once.
            self.retried_url = Some(url.clone());
            let outcome = Arc::new(std::sync::Mutex::new(None));
            let (slot, ctx) = (outcome.clone(), ctx.clone());
            std::thread::spawn(move || {
                let o = update_ytdlp();
                if let Ok(mut s) = slot.lock() {
                    *s = Some(o);
                }
                ctx.request_repaint();
            });
            self.link_retry = Some(LinkRetry { url, since: std::time::Instant::now(), reason, outcome });
        } else {
            let why = reason.unwrap_or_else(|| "yt-dlp couldn't play it".to_owned());
            self.show_link_error("Couldn't open this link", format!("{why} (even with the newest yt-dlp)"));
        }
    }

    /// yt-dlp has finished updating after a link failed: try the link again, or
    /// say why not
    pub(crate) fn poll_link_retry(&mut self) {
        let Some(outcome) = self.link_retry.as_ref().and_then(|r| r.outcome.lock().ok().and_then(|mut o| o.take())) else {
            return;
        };
        let Some(retry) = self.link_retry.take() else { return };
        let why = retry.reason.unwrap_or_else(|| "yt-dlp couldn't play it".to_owned());
        match outcome {
            // (unless something else has been opened in the meantime)
            UpdateOutcome::Updated if self.current_file == retry.url && !self.has_file => self.open_url(&retry.url),
            UpdateOutcome::Updated => {}
            UpdateOutcome::UpToDate => {
                self.show_link_error("Couldn't open this link", format!("{why} (yt-dlp is already the newest version)"));
            }
            UpdateOutcome::Failed => {
                self.show_link_error("Couldn't open this link", format!("{why} (updating yt-dlp didn't work: offline?)"));
            }
        }
    }

    /// Keep up with which quality is playing (every frame)
    pub(crate) fn follow_quality(&mut self, ctx: &egui::Context, snap: &Snapshot) {
        // (not a live stream: two of its streams, each with its own idea of when
        // "now" is, wouldn't line up)
        let info = snap
            .link_info
            .as_ref()
            .filter(|i| is_url(&self.current_file) && i.url == snap.path && i.error.is_none() && !i.live && !i.streams.is_empty());
        let Some(info) = info else {
            self.quality = None;
            return;
        };
        if !self.quality.as_ref().is_some_and(|q| Arc::ptr_eq(&q.info, info)) {
            let list = info.qualities(&self.online);
            self.quality = (!list.is_empty()).then(|| Quality { info: info.clone(), list, now: None, wanted: None, changed: None });
        }
        let Some(q) = self.quality.as_mut() else { return };
        // (no picture for a moment while the file opens is not "Audio only")
        if snap.picture.is_some() || snap.video_kind == mpv_link::VideoKind::None {
            q.now = snap.picture.as_deref().and_then(|p| info.stream_showing(Some(p))).and_then(|s| q.list.iter().position(|l| l.id == s.id));
        }
        let Some((wanted, failures)) = q.wanted else { return };
        if q.now == wanted {
            q.wanted = None;
            q.changed = Some(std::time::Instant::now());
        } else if snap.picture_failures != failures {
            // It didn't open: what was playing goes on
            q.wanted = None;
            let what = wanted.map_or(String::new(), |i| q.list[i].label());
            self.show_link_error("Couldn't change the quality", format!("{what} didn't open. Opening the link again may help."));
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    /// Picked from the quality menu (None: "Audio only"): for this video only, the
    /// Online video settings stay as they are for the next link
    pub(crate) fn pick_quality(&mut self, pick: Option<usize>) {
        let Some(q) = self.quality.as_mut() else { return };
        if pick == q.shown() {
            return;
        }
        q.wanted = Some((pick, self.link.snapshot().picture_failures));
        let picture = q.picture(pick);
        // (from "Audio only": black until the new picture's there, not the frame
        // it was switched off on)
        if q.now.is_none() {
            VIDEO_STALE.with(|s| s.set(true));
        }
        self.link.show_picture(picture);
    }

    /// The Online video settings for saving the video: at the quality it's
    /// playing at, if that was changed
    fn save_settings(&self, source: &str) -> Online {
        let mut o = self.online;
        if let Some(q) = self.quality.as_ref().filter(|q| q.info.url == source) {
            match q.shown() {
                Some(i) if q.list[i].id != q.info.opened => o.max_height = q.list[i].res,
                Some(_) => {}
                None => o.max_height = 0,
            }
        }
        o
    }

    fn show_link_error(&mut self, title: &'static str, detail: String) {
        self.link_error = Some((std::time::Instant::now(), title, detail));
    }
}

/// While a link opens: a spinner and "Opening link…" in the middle. While
/// yt-dlp updates after a failure: the spinner, why, and what happens next. If it
/// failed for good: a note saying why, for a few seconds.
pub(crate) fn draw_link_status(app: &FluentMediaPlayer, ctx: &egui::Context) {
    let screen = ctx.viewport_rect();
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::unique("link_status")));
    let c = screen.center();
    let text_col = Color32::from_rgb(222, 222, 222);
    let dim = Color32::from_rgb(170, 170, 170);
    let spinner = |since: std::time::Instant| {
        // A ring with a turning accent arc
        let t = since.elapsed().as_secs_f32();
        let r = 15.0;
        let at = c - vec2(0.0, 14.0);
        p.circle_stroke(at, r, Stroke::new(3.0_f32, Color32::from_rgba_premultiplied(40, 40, 40, 40)));
        let pts: Vec<Pos2> = (0..=24)
            .map(|i| {
                let a = t * 5.0 + i as f32 / 24.0 * 1.6;
                at + r * vec2(a.cos(), a.sin())
            })
            .collect();
        p.add(egui::Shape::line(pts, Stroke::new(3.0_f32, app.accent)));
        ctx.request_repaint();
    };
    // Lines of text under the spinner / in the note, centred, wrapped if long
    let lines = |at: Pos2, items: &[(&str, FontId, Color32)]| {
        let width = (screen.width() - 80.0).clamp(200.0, 520.0);
        let mut y = at.y;
        for (t, f, col) in items {
            let g = p.layout((*t).to_owned(), f.clone(), *col, width);
            let size = g.size();
            p.galley(pos2(at.x - size.x / 2.0, y), g, Color32::WHITE);
            y += size.y + 4.0;
        }
    };
    if let Some(load) = &app.url_load {
        spinner(load.since);
        lines(c + vec2(0.0, 14.0), &[("Opening video URL\u{2026}", FontId::proportional(14.0), text_col)]);
    } else if let Some(retry) = &app.link_retry {
        spinner(retry.since);
        let reason = retry.reason.as_deref().map(|r| format!("It didn't open: {r}"));
        let mut items = vec![("Updating yt-dlp\u{2026}", FontId::proportional(14.5), text_col)];
        if let Some(r) = &reason {
            items.push((r.as_str(), FontId::proportional(12.5), dim));
        }
        items.push((
            "The link didn't open, and yt-dlp may be out of date. It will try the link again with the new version.",
            FontId::proportional(12.5),
            dim,
        ));
        lines(c + vec2(0.0, 14.0), &items);
    } else if let Some((t0, title, detail)) = &app.link_error {
        let age = t0.elapsed().as_secs_f32();
        const SHOW: f32 = 8.0;
        if age < SHOW {
            // A small dark note, below the middle (clear of the home screen's ribbon)
            let a = ((SHOW - age) / 0.4).min(1.0);
            let top = pos2(c.x, screen.top() + screen.height() * 0.70);
            // (laid out once to measure, then drawn over its backing)
            let width = (screen.width() - 80.0).clamp(200.0, 520.0);
            let g1 = p.layout((*title).to_owned(), FontId::proportional(14.0), text_col.gamma_multiply(a), width);
            let g2 = p.layout(detail.clone(), FontId::proportional(12.5), dim.gamma_multiply(a), width);
            let w = g1.size().x.max(g2.size().x);
            let h = g1.size().y + 4.0 + g2.size().y;
            let r = Rect::from_min_size(pos2(top.x - w / 2.0, top.y), vec2(w, h)).expand2(vec2(16.0, 10.0));
            p.rect_filled(r, 10.0, Color32::from_rgb(36, 36, 36).gamma_multiply(0.92 * a));
            let (s1, s2) = (g1.size(), g2.size());
            p.galley(pos2(top.x - s1.x / 2.0, top.y), g1, Color32::WHITE);
            p.galley(pos2(top.x - s2.x / 2.0, top.y + s1.y + 4.0), g2, Color32::WHITE);
            ctx.request_repaint();
        }
    }
}

// ── Saving a link to a file (Save video as…) ──────────────────────────────────
// yt-dlp downloads the same video and audio that are playing (the Online video
// settings, or the quality picked for this video), and ffmpeg (shipped beside it) joins them into one file in the
// folder picked: .mp4 for H.264 / AV1 with AAC, .webm for VP9 / AV1 with Opus,
// .mkv for any other mix. "Audio only" saves just the sound (.opus / .m4a).

/// What's being downloaded
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SavePart {
    Video,
    Audio,
    /// One file with both
    Both,
}

/// Where a save has got to
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SaveStage {
    /// yt-dlp is looking the video up
    Starting,
    /// Downloading, and how far that part has got (0–1, when known)
    Downloading(SavePart, Option<f32>),
    /// Downloaded: ffmpeg is joining the video and audio (true), or tidying up
    Finishing(bool),
    /// It failed: yt-dlp is updating, then it tries again
    Updating,
    /// Cutting a clip out of a file on this PC (ffmpeg), and how far (0–1)
    Cutting(Option<f32>),
    /// Saved, at this path
    Done(String),
    /// Didn't work: why
    Failed(String),
}

/// A save in progress, or just finished (the card in the top right shows it).
/// Dropping one that's still running cancels it.
pub(crate) struct SaveJob {
    pub(crate) title: String,
    /// When it started (the card shows how long it has been going)
    started: std::time::Instant,
    stage: Arc<std::sync::Mutex<SaveStage>>,
    /// When it finished (the card stays a few seconds after that)
    pub(crate) ended: Option<std::time::Instant>,
    /// Shared with the thread running yt-dlp, to cancel it
    run: Arc<SaveRun>,
}

/// The running yt-dlp: its process group (yt-dlp and what it starts, ended
/// together), its process id (if the group couldn't be made), and "cancelled"
#[derive(Default)]
struct SaveRun {
    group: std::sync::Mutex<Option<taskbar::ProcessGroup>>,
    pid: std::sync::atomic::AtomicU32,
    cancelled: std::sync::atomic::AtomicBool,
    /// How big the file being downloaded has got (a clip's download, done by
    /// ffmpeg, reports no progress of its own: this shows it's moving)
    bytes: std::sync::atomic::AtomicU64,
    /// yt-dlp is running (the size watcher stops when it isn't)
    live: std::sync::atomic::AtomicBool,
}

impl SaveRun {
    fn cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// End yt-dlp and everything it started
    fn end(&self) {
        if let Some(g) = self.group.lock().ok().and_then(|mut g| g.take()) {
            g.end();
            return;
        }
        let pid = self.pid.load(std::sync::atomic::Ordering::Relaxed);
        if pid == 0 {
            return;
        }
        // (no group: end yt-dlp and what it started by process id)
        let mut cmd = hidden_command("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let _ = cmd.status();
    }
}

/// How one run of yt-dlp went
struct Attempt {
    saved: Option<String>,
    /// The file's name, for tidying up after a failure
    file: Option<String>,
    error: Option<String>,
}

impl SaveJob {
    pub(crate) fn stage(&self) -> SaveStage {
        self.stage.lock().map(|s| s.clone()).unwrap_or(SaveStage::Starting)
    }

    pub(crate) fn running(&self) -> bool {
        !matches!(self.stage(), SaveStage::Done(_) | SaveStage::Failed(_))
    }

    /// While downloading without a percentage: how much so far, and for how
    /// long ("2.6 MB · 0:12"), so a slow download doesn't look stuck
    pub(crate) fn progress_note(&self) -> Option<String> {
        if !matches!(self.stage(), SaveStage::Starting | SaveStage::Downloading(_, None)) {
            return None;
        }
        let secs = self.started.elapsed().as_secs();
        let time = format!("{}:{:02}", secs / 60, secs % 60);
        let bytes = self.run.bytes.load(std::sync::atomic::Ordering::Relaxed);
        Some(if bytes > 0 { format!("{:.1} MB \u{b7} {time}", bytes as f64 / 1_000_000.0) } else { time })
    }

    fn failed(title: String, why: &str) -> Self {
        SaveJob {
            title,
            started: std::time::Instant::now(),
            stage: Arc::new(std::sync::Mutex::new(SaveStage::Failed(why.to_owned()))),
            ended: None,
            run: Arc::default(),
        }
    }

    /// Start yt-dlp saving `url` into `folder`, with the formats from `o`. If it
    /// fails, yt-dlp updates itself and it's tried once more.
    fn start(ctx: &egui::Context, url: &str, title: String, folder: &str, o: Online, clip: Option<(f64, f64)>) -> Self {
        let Some(exe) = ytdlp_path() else {
            return Self::failed(title, "yt-dlp.exe isn't in the player's folder");
        };
        let tools = exe.parent().map(Path::to_path_buf).unwrap_or_default();
        if !tools.join("ffmpeg.exe").is_file() {
            return Self::failed(title, "ffmpeg.exe isn't in the player's folder");
        }
        let audio_only = o.max_height == 0;
        let mut args: Vec<std::ffi::OsString> = Vec::new();
        let mut add = |a: &str| args.push(a.into());
        for a in ["--no-playlist", "--newline", "--no-mtime", "--encoding", "utf-8"] {
            add(a);
        }
        add("-f");
        add(&o.format());
        add("-S");
        // A clip prefers WebM streams (VP9 / Opus): ffmpeg can jump straight to
        // the clip in those, while in YouTube's MP4 streams (H.264 / AV1) it has to
        // read everything before the clip first. Same quality settings otherwise;
        // sites without WebM still get MP4.
        add(&if clip.is_some() { format!("vext:webm,aext:webm,{}", o.sort()) } else { o.sort() });
        add("--merge-output-format");
        add("mp4/webm/mkv");
        add("-P");
        add(folder);
        // A clip: only that stretch is downloaded (yt-dlp has ffmpeg fetch just that
        // part of the streams), cut at the nearest keyframes, no re-encoding
        let mut tag = String::new();
        if let Some((a, b)) = clip {
            add("--download-sections");
            add(&format!("*{a:.2}-{b:.2}"));
            // The clip starts at the keyframe before its start, so its first
            // moments have negative times; players then show the wrong length and
            // jump ahead when it starts. This moves the clip's start to 0:00.
            add("--downloader-args");
            add("ffmpeg_o:-avoid_negative_ts make_zero");
            tag = format!(" [{}]", clip_tag(a, b));
        }
        add("-o");
        // (audio gets its own name: as "Title.webm" it would be taken for an earlier
        // save of the video, and that file used and deleted)
        let audio = if audio_only { " (audio)" } else { "" };
        add(&format!("%(title).140B{audio}{tag}.%(ext)s"));
        // Progress, the file's name before it downloads (to tidy up after a cancel),
        // and where it ended up; one line each, easy to read back
        for a in ["--progress", "--progress-template", PROGRESS_TEMPLATE] {
            add(a);
        }
        for a in ["--print", "before_dl:RMP-FILE %(filename)s", "--print", "after_move:RMP-SAVED %(filepath)s", "--no-simulate"] {
            add(a);
        }
        if audio_only {
            add("-x"); // the sound on its own: .opus or .m4a rather than .webm
        }
        add("--ffmpeg-location");
        args.push(tools.into_os_string());
        args.push("--".into());
        args.push(url.into());

        let stage = Arc::new(std::sync::Mutex::new(SaveStage::Starting));
        let run = Arc::new(SaveRun::default());
        let (st, shared, ctx) = (stage.clone(), run.clone(), ctx.clone());
        std::thread::spawn(move || {
            let set = |s: SaveStage| {
                if let Ok(mut slot) = st.lock() {
                    *slot = s;
                }
                ctx.request_repaint();
            };
            let mut attempt = run_ytdlp(&exe, &args, &shared, &set);
            let mut note = "";
            // Failed (not cancelled): maybe yt-dlp is out of date. Update, try again.
            // (Not when the error is about the video itself: private, removed...)
            if attempt.saved.is_none() && !shared.cancelled() && !attempt.error.as_deref().is_some_and(update_wont_help) {
                set(SaveStage::Updating);
                match update_ytdlp() {
                    UpdateOutcome::Updated if !shared.cancelled() => {
                        // (the first try's half-downloaded pieces: the new yt-dlp
                        // may pick other formats, under other names)
                        if let Some(f) = &attempt.file {
                            remove_leftovers(f);
                        }
                        set(SaveStage::Starting);
                        attempt = run_ytdlp(&exe, &args, &shared, &set);
                        note = " (even with the newest yt-dlp)";
                    }
                    UpdateOutcome::Updated => {}
                    UpdateOutcome::UpToDate => note = " (yt-dlp is already the newest version)",
                    UpdateOutcome::Failed => note = " (updating yt-dlp didn't work: offline?)",
                }
            }
            match attempt.saved {
                Some(path) => set(SaveStage::Done(path)),
                None => {
                    if let Some(f) = &attempt.file {
                        remove_leftovers(f);
                    }
                    let why = attempt.error.unwrap_or_else(|| "yt-dlp stopped before the video was saved".to_owned());
                    set(SaveStage::Failed(format!("{why}{note}")));
                }
            }
        });
        SaveJob { title, started: std::time::Instant::now(), stage, ended: None, run }
    }
}

/// Run yt-dlp once with `args`, passing its progress on through `set`
fn run_ytdlp(exe: &Path, args: &[std::ffi::OsString], run: &Arc<SaveRun>, set: &dyn Fn(SaveStage)) -> Attempt {
    use std::io::BufRead;
    use std::sync::atomic::Ordering;
    let mut cmd = hidden_command(exe);
    cmd.args(args)
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let failed = |why: &str| Attempt { saved: None, file: None, error: Some(why.to_owned()) };
    if run.cancelled() {
        return failed("Cancelled");
    }
    let Ok(mut child) = cmd.spawn() else { return failed("Couldn't start yt-dlp.exe") };
    run.pid.store(child.id(), Ordering::Relaxed);
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        if let Ok(mut g) = run.group.lock() {
            *g = taskbar::ProcessGroup::new(child.as_raw_handle() as isize);
        }
    }
    // (cancelled while it was starting)
    if run.cancelled() {
        run.end();
    }
    let errors = child.stderr.take().map(|e| std::thread::spawn(move || last_error(e)));
    let (mut file, mut saved) = (None, None);
    let (mut had_video, mut had_audio) = (false, false);
    if let Some(out) = child.stdout.take() {
        for line in std::io::BufReader::new(out).split(b'\n') {
            let Ok(line) = line else { break };
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("RMP-PROGRESS ") {
                if let Some(s) = read_progress(rest, &mut had_video, &mut had_audio) {
                    set(s);
                }
            } else if let Some(p) = line.strip_prefix("RMP-FILE ") {
                file = Some(p.to_owned());
                // (found the video; downloading starts. Clips report no progress:
                // watch the file grow instead, "<name>.part" while ffmpeg writes it)
                set(SaveStage::Downloading(SavePart::Both, None));
                run.live.store(true, Ordering::Relaxed);
                let (watch, part) = (run.clone(), PathBuf::from(format!("{p}.part")));
                std::thread::spawn(move || {
                    while watch.live.load(Ordering::Relaxed) {
                        if let Ok(md) = std::fs::metadata(&part) {
                            watch.bytes.store(md.len(), Ordering::Relaxed);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(400));
                    }
                });
            } else if let Some(p) = line.strip_prefix("RMP-SAVED ") {
                saved = Some(p.to_owned());
            }
        }
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    run.live.store(false, Ordering::Relaxed);
    let error = errors.and_then(|t| t.join().ok()).flatten();
    if let Ok(mut g) = run.group.lock() {
        *g = None;
    }
    run.pid.store(0, Ordering::Relaxed);
    Attempt { saved: saved.filter(|_| ok), file, error }
}

impl Drop for SaveJob {
    /// Closing the card (or the player) while it's saving cancels it
    fn drop(&mut self) {
        if self.running() {
            self.run.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
            self.run.end();
        }
    }
}

/// yt-dlp's progress lines: video codec | audio codec | status | bytes so far |
/// total bytes | estimated total (the codecs say whether it's the video or audio)
const PROGRESS_TEMPLATE: &str = "download:RMP-PROGRESS %(info.vcodec)s|%(info.acodec)s|%(progress.status)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s";

fn read_progress(line: &str, had_video: &mut bool, had_audio: &mut bool) -> Option<SaveStage> {
    let f: Vec<&str> = line.split('|').collect();
    if f.len() < 6 {
        return None;
    }
    let has = |c: &str| c != "none" && c != "NA" && !c.is_empty();
    let part = match (has(f[0]), has(f[1])) {
        (true, false) => SavePart::Video,
        (false, true) => SavePart::Audio,
        _ => SavePart::Both,
    };
    match part {
        SavePart::Video => *had_video = true,
        SavePart::Audio => *had_audio = true,
        SavePart::Both => {}
    }
    if f[2] == "finished" {
        // (the video comes first: when it's done, the audio is next, not the end)
        if part == SavePart::Video && !*had_audio {
            return Some(SaveStage::Downloading(part, Some(1.0)));
        }
        return Some(SaveStage::Finishing(*had_video && *had_audio));
    }
    let num = |s: &str| s.parse::<f64>().ok().filter(|n| *n > 0.0);
    let done = num(f[3]).unwrap_or(0.0);
    let frac = num(f[4]).or_else(|| num(f[5])).map(|total| (done / total).clamp(0.0, 1.0) as f32);
    Some(SaveStage::Downloading(part, frac))
}

/// The last error yt-dlp wrote, shortened for the card: "ERROR: [youtube]
/// abc123: Video unavailable" becomes "Video unavailable"
fn last_error(stderr: std::process::ChildStderr) -> Option<String> {
    use std::io::BufRead;
    let lines: Vec<String> = std::io::BufReader::new(stderr)
        .split(b'\n')
        .map_while(Result::ok)
        .map(|l| String::from_utf8_lossy(&l).into_owned())
        .collect();
    error_from_lines(lines.iter().map(String::as_str))
}

/// Is yt-dlp's error about the video itself (private, removed, blocked, needs a
/// sign-in, a bad link...)? Then a newer yt-dlp wouldn't help, so it isn't
/// updated: the reason is shown straight away.
pub(crate) fn update_wont_help(error: &str) -> bool {
    const ABOUT_THE_VIDEO: &[&str] = &[
        "private video",
        "video is private",
        "video unavailable",
        "is unavailable",
        "has been removed",
        "been terminated",
        "no longer available",
        "does not exist",
        "not found",
        // (the HTTP errors themselves: bare "404" / "410" also turned up inside
        // numbers and addresses in messages that an update would have fixed)
        "http error 404",
        "http error 410",
        "copyright",
        "sign in",
        "log in",
        "login",
        "logged-in",
        "cookies",
        "members-only",
        "members only",
        "join this channel",
        "age-restricted",
        "confirm your age",
        "inappropriate",
        "premieres in",
        "live event will begin",
        "is offline",
        "geo restriction",
        "your country",
        "not a valid url",
        "unsupported url",
        "unable to resolve",
        "getaddrinfo",
        "name or service not known",
    ];
    let e = error.to_lowercase();
    ABOUT_THE_VIDEO.iter().any(|k| e.contains(k))
}

/// The last "ERROR: ..." line among yt-dlp's messages, shortened (see last_error)
fn error_from_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut last = None;
    for line in lines {
        let line = line.trim();
        let Some(mut msg) = line.strip_prefix("ERROR:").map(str::trim) else { continue };
        if msg.starts_with('[') {
            if let Some(i) = msg.find("] ") {
                msg = &msg[i + 2..];
            }
        }
        // a video id followed by a colon
        if let Some((first, rest)) = msg.split_once(": ") {
            if !first.contains(' ') && first.len() <= 20 {
                msg = rest;
            }
        }
        last = Some(msg.chars().take(160).collect());
    }
    last
}

/// After a cancel or failure: delete the half-downloaded pieces of `file`
/// ("Title.f303.webm", "Title.f303.webm.part", "Title.temp.webm", …), and only those
fn remove_leftovers(file: &str) {
    let path = Path::new(file);
    let (Some(dir), Some(stem)) = (path.parent(), path.file_stem().map(|s| s.to_string_lossy().into_owned())) else {
        return;
    };
    let leftover = |name: &str| -> bool {
        let Some(rest) = name.strip_prefix(stem.as_str()) else { return false };
        if !rest.starts_with('.') {
            return false;
        }
        if rest.ends_with(".part") || rest.ends_with(".ytdl") || rest.contains(".part-Frag") || rest.starts_with(".temp.") {
            return true;
        }
        // ".f<format id>.<ext>": one downloaded part, never joined
        rest.strip_prefix(".f")
            .and_then(|r| r.split_once('.'))
            .is_some_and(|(id, ext)| !id.is_empty() && id.bytes().any(|b| b.is_ascii_digit()) && !id.contains(' ') && !ext.contains('.'))
    };
    // (the files can stay locked for a moment after yt-dlp has been ended)
    for _ in 0..5 {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        let mut left = false;
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if leftover(&name) && std::fs::remove_file(e.path()).is_err() {
                left = true;
            }
        }
        if !left {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

/// Open the file's folder in Explorer with the file selected
pub(crate) fn show_in_folder(path: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // (explorer needs the path quoted after the comma, exactly like this; and
        // it's started outside the player's job, so it stays open after the player)
        let open = |flags: u32| {
            std::process::Command::new("explorer.exe")
                .raw_arg(format!("/select,\"{path}\""))
                .creation_flags(flags)
                .spawn()
        };
        if open(0x0100_0000 /* CREATE_BREAKAWAY_FROM_JOB */).is_err() {
            let _ = open(0);
        }
    }
    #[cfg(not(windows))]
    let _ = path;
}

impl FluentMediaPlayer {
    /// Save video as…: ask for a folder (the save starts once one is picked)
    pub(crate) fn ask_save_folder(&mut self) {
        if !self.has_file || !is_url(&self.current_file) {
            return;
        }
        self.save_pending = Some(SavePending { source: self.current_file.clone(), title: self.file_name(), clip: None });
        taskbar::folder_dialog(self.hwnd);
    }

    /// Save clip as…: ask for a folder for the clip being set up
    pub(crate) fn ask_clip_folder(&mut self) {
        let Some(c) = &self.clip else { return };
        if !self.has_file {
            return;
        }
        self.save_pending = Some(SavePending { source: self.current_file.clone(), title: self.file_name(), clip: Some((c.start, c.end)) });
        taskbar::folder_dialog(self.hwnd);
    }

    /// A folder was picked for Save video as… / Save clip as…
    pub(crate) fn start_save(&mut self, ctx: &egui::Context, folder: &str) {
        let Some(p) = self.save_pending.take() else { return };
        let online = self.save_settings(&p.source);
        // (one at a time: a save still running is replaced, which cancels it)
        self.save = Some(match p.clip {
            Some((a, b)) => {
                self.clip = None;
                let title = format!("{} \u{b7} {}\u{2013}{}", p.title, fmt_tenths(a), fmt_tenths(b));
                if is_url(&p.source) {
                    SaveJob::start(ctx, &p.source, title, folder, online, Some((a, b)))
                } else {
                    SaveJob::cut_local(ctx, &p.source, title, folder, a, b)
                }
            }
            None => SaveJob::start(ctx, &p.source, p.title, folder, online, None),
        });
    }

    /// Save clip as…: start setting up a clip, from the playhead
    pub(crate) fn start_clip(&mut self) {
        if self.has_file && self.duration > 1.0 && !self.live && self.clip.is_none() && !is_archive_entry(&self.current_file) {
            self.clip = Some(ClipUi::new(self.time_pos, self.duration));
            self.main_menu = false;
        }
    }
}

// ── Save clip as… ─────────────────────────────────────────────────────────────
// A stretch of the video, marked on the seek bar (which zooms in around it) and
// in a panel at the top. Saved without re-encoding: fast and lossless, but the
// clip begins at the keyframe at or just before its start (up to a few seconds
// early). Links: yt-dlp downloads only that stretch. Files here: ffmpeg cuts it.

/// Waiting for a folder to be picked: what to save
pub(crate) struct SavePending {
    /// The link or file
    source: String,
    title: String,
    /// A clip (start, end in seconds), or None for the whole video
    clip: Option<(f64, f64)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ClipEnd {
    Start,
    End,
}

/// The clip being set up
pub(crate) struct ClipUi {
    pub(crate) start: f64,
    pub(crate) end: f64,
    /// The seek bar shows only the stretch around the clip (Z switches)
    pub(crate) zoom: bool,
    /// That stretch (kept still while an end is dragged, re-fitted after)
    pub(crate) view: (f64, f64),
    /// Play the clip over and over while setting it up
    pub(crate) repeat: bool,
    /// Typing a time: which end, and the text so far
    pub(crate) editing: Option<(ClipEnd, String)>,
    /// An end being dragged on the seek bar
    pub(crate) dragging: Option<ClipEnd>,
}

/// The time field being typed in (it keeps the keyboard while it's open)
pub(crate) const CLIP_FIELD: &str = "clip_field";

impl ClipUi {
    /// A 30-second clip from `at` (or the whole video, if that's shorter)
    pub(crate) fn new(at: f64, duration: f64) -> Self {
        let len = 30.0_f64.min(duration);
        let start = at.clamp(0.0, (duration - len).max(0.0));
        let mut c = ClipUi { start, end: start + len, zoom: true, view: (0.0, duration), repeat: true, editing: None, dragging: None };
        c.refit(duration);
        c
    }

    pub(crate) fn time(&self, which: ClipEnd) -> f64 {
        match which {
            ClipEnd::Start => self.start,
            ClipEnd::End => self.end,
        }
    }

    /// The stretch the seek bar shows: around the clip, or the whole video
    pub(crate) fn bar_range(&self, duration: f64) -> (f64, f64) {
        if self.zoom { self.view } else { (0.0, duration) }
    }

    /// The seek bar shows less than the whole video
    pub(crate) fn zoomed_in(&self, duration: f64) -> bool {
        self.zoom && (self.view.1 - self.view.0) < duration - 0.5
    }

    /// Centre the zoomed stretch on the clip: four times its length, at least a
    /// minute (or the whole video, when that's barely longer)
    pub(crate) fn refit(&mut self, duration: f64) {
        let len = (self.end - self.start).max(1.0);
        let span = (len * 4.0).max(60.0);
        if span >= duration * 0.8 {
            self.view = (0.0, duration);
            return;
        }
        let mid = (self.start + self.end) / 2.0;
        let a = (mid - span / 2.0).clamp(0.0, duration - span);
        self.view = (a, a + span);
    }

    /// Move one end to `t` (Set to now, typing, [ and ]). Moving the start past
    /// the end (or the end before the start) carries the other end along.
    pub(crate) fn set(&mut self, which: ClipEnd, t: f64, duration: f64) {
        let len = (self.end - self.start).max(1.0);
        let t = t.clamp(0.0, duration);
        match which {
            ClipEnd::Start => {
                self.start = t.min(duration - 0.5).max(0.0);
                if self.end <= self.start + 0.5 {
                    self.end = (self.start + len).min(duration);
                }
            }
            ClipEnd::End => {
                self.end = t.max(0.5);
                if self.start >= self.end - 0.5 {
                    self.start = (self.end - len).max(0.0);
                }
            }
        }
        self.refit(duration);
    }

    /// Drag one end to `t` (the ends never cross; the view stays put)
    pub(crate) fn drag(&mut self, which: ClipEnd, t: f64, duration: f64) {
        match which {
            // (min / max, not clamp: on a video under half a second long the
            // limits cross, and clamp then stops the player)
            ClipEnd::Start => self.start = t.min(self.end - 0.5).max(0.0),
            ClipEnd::End => self.end = t.max(self.start + 0.5).min(duration),
        }
        self.dragging = Some(which);
    }
}

/// 750.25 → "12:30.2" (1:02:30.2 past an hour)
pub(crate) fn fmt_tenths(t: f64) -> String {
    let tenths = (t.max(0.0) * 10.0).floor() as u64;
    let (h, m, s, d) = (tenths / 36000, (tenths / 600) % 60, (tenths / 10) % 60, tenths % 10);
    if h > 0 { format!("{h}:{m:02}:{s:02}.{d}") } else { format!("{m}:{s:02}.{d}") }
}

/// A typed time: "12:30", "12:30.5", "1:02:30", or seconds ("750.5")
pub(crate) fn parse_time(text: &str) -> Option<f64> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut total = 0.0;
    for (i, p) in parts.iter().enumerate() {
        let v: f64 = p.trim().parse().ok().filter(|v: &f64| *v >= 0.0 && v.is_finite())?;
        // (minutes and seconds after the first part stay under 60)
        if i > 0 && v >= 60.0 {
            return None;
        }
        total = total * 60.0 + v;
    }
    Some(total)
}

/// For file names: 750, 795 → "12m30s-13m15s"
fn clip_tag(a: f64, b: f64) -> String {
    let one = |t: f64| {
        let t = t.max(0.0).round() as u64;
        let (h, m, s) = (t / 3600, (t / 60) % 60, t % 60);
        if h > 0 { format!("{h}h{m:02}m{s:02}s") } else { format!("{m}m{s:02}s") }
    };
    format!("{}-{}", one(a), one(b))
}

/// Containers a clip of a file here keeps (others become .mkv, which holds anything)
const CLIP_KEEPS: [&str; 14] = ["mp4", "m4v", "mov", "mkv", "webm", "ts", "m2ts", "mts", "mp3", "m4a", "flac", "ogg", "opus", "wav"];

impl SaveJob {
    /// Cut `start`..`end` out of the file at `path` into `folder` with ffmpeg
    fn cut_local(ctx: &egui::Context, path: &str, title: String, folder: &str, start: f64, end: f64) -> Self {
        let Some(ffmpeg) = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("ffmpeg.exe")))
            .filter(|p| p.is_file())
        else {
            return Self::failed(title, "ffmpeg.exe isn't in the player's folder");
        };
        let src = Path::new(path);
        let stem = src.file_stem().map_or_else(|| "clip".to_owned(), |s| s.to_string_lossy().into_owned());
        let ext = src
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .filter(|e| CLIP_KEEPS.contains(&e.as_str()))
            .unwrap_or_else(|| "mkv".to_owned());
        // "Name [12m30s-13m15s].mp4", or "... (2).mp4" if that's taken
        let base = format!("{stem} [{}]", clip_tag(start, end));
        let mut out = Path::new(folder).join(format!("{base}.{ext}"));
        let mut n = 2;
        while out.exists() {
            out = Path::new(folder).join(format!("{base} ({n}).{ext}"));
            n += 1;
        }
        let mut args: Vec<std::ffi::OsString> = Vec::new();
        for a in ["-hide_banner", "-nostdin", "-loglevel", "error", "-nostats", "-progress", "pipe:1", "-ss"] {
            args.push(a.into());
        }
        args.push(format!("{start:.3}").into());
        args.push("-to".into());
        args.push(format!("{end:.3}").into());
        args.push("-i".into());
        args.push(path.into());
        // The pictures and sound (not cover art, subtitles or data), copied as they are
        for a in ["-map", "0:V?", "-map", "0:a?", "-c", "copy", "-avoid_negative_ts", "make_zero", "-map_metadata", "0"] {
            args.push(a.into());
        }
        if matches!(ext.as_str(), "mp4" | "m4v" | "mov" | "m4a") {
            args.push("-movflags".into());
            args.push("+faststart".into());
        }
        args.push("-n".into());
        args.push(out.clone().into_os_string());

        let stage = Arc::new(std::sync::Mutex::new(SaveStage::Cutting(None)));
        let run = Arc::new(SaveRun::default());
        let (st, shared, ctx) = (stage.clone(), run.clone(), ctx.clone());
        let length = (end - start).max(0.1);
        std::thread::spawn(move || {
            let set = |s: SaveStage| {
                if let Ok(mut slot) = st.lock() {
                    *slot = s;
                }
                ctx.request_repaint();
            };
            let result = run_ffmpeg_cut(&ffmpeg, &args, &shared, length, &set);
            match result {
                Ok(()) if out.is_file() => set(SaveStage::Done(out.to_string_lossy().into_owned())),
                other => {
                    // (a half-written clip is no use)
                    for _ in 0..5 {
                        if !out.exists() || std::fs::remove_file(&out).is_ok() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(300));
                    }
                    let why = other.err().unwrap_or_else(|| "ffmpeg didn't write the clip".to_owned());
                    set(SaveStage::Failed(why));
                }
            }
        });
        SaveJob { title, started: std::time::Instant::now(), stage, ended: None, run }
    }
}

/// Run ffmpeg once, reading its progress ("out_time_us=…" lines) as it cuts
fn run_ffmpeg_cut(exe: &Path, args: &[std::ffi::OsString], run: &SaveRun, length: f64, set: &dyn Fn(SaveStage)) -> Result<(), String> {
    use std::io::BufRead;
    use std::sync::atomic::Ordering;
    let mut cmd = hidden_command(exe);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if run.cancelled() {
        return Err("Cancelled".to_owned());
    }
    let mut child = cmd.spawn().map_err(|_| "Couldn't start ffmpeg.exe".to_owned())?;
    run.pid.store(child.id(), Ordering::Relaxed);
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        if let Ok(mut g) = run.group.lock() {
            *g = taskbar::ProcessGroup::new(child.as_raw_handle() as isize);
        }
    }
    if run.cancelled() {
        run.end();
    }
    // (ffmpeg's error messages: the last line says what went wrong)
    let errors = child.stderr.take().map(|e| {
        std::thread::spawn(move || {
            std::io::BufReader::new(e)
                .lines()
                .map_while(Result::ok)
                .filter(|l| !l.trim().is_empty())
                .last()
        })
    });
    if let Some(out) = child.stdout.take() {
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.trim().parse::<f64>().ok()) {
                set(SaveStage::Cutting(Some(((us / 1e6) / length).clamp(0.0, 1.0) as f32)));
            }
        }
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    let error = errors.and_then(|t| t.join().ok()).flatten();
    if let Ok(mut g) = run.group.lock() {
        *g = None;
    }
    run.pid.store(0, Ordering::Relaxed);
    if ok { Ok(()) } else { Err(error.map(|e| e.chars().take(160).collect()).unwrap_or_else(|| "ffmpeg couldn't cut the clip".to_owned())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link as yt-dlp describes one from YouTube: a wide 60 fps film
    fn link() -> LinkInfo {
        let f = |id: &str, note: &str, w: u32, h: u32, fps: u32, codec: &str, more: serde_json::Value| {
            let mut v = serde_json::json!({
                "format_id": id, "format_note": note, "width": w, "height": h, "fps": fps, "vcodec": codec,
                "acodec": "none", "protocol": "https", "url": format!("https://x/{id}"), "tbr": 1000, "filesize": 5_000_000,
            });
            v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            v
        };
        let no = || serde_json::json!({});
        let sound = serde_json::json!({ "format_id": "251", "vcodec": "none", "acodec": "opus", "abr": 128,
            "protocol": "https", "url": "https://x/251", "filesize": 1_000_000 });
        let opened = f("303", "1080p60", 1920, 804, 60, "vp9", no());
        let j = serde_json::json!({
            "requested_formats": [opened, sound],
            "formats": [
                { "format_id": "sb0", "vcodec": "none", "acodec": "none", "protocol": "mhtml", "url": "https://x/sb0" },
                sound,
                f("18", "360p", 640, 268, 30, "avc1.42001E", serde_json::json!({ "acodec": "mp4a.40.2", "tbr": 9000 })),
                f("134", "360p", 640, 268, 30, "avc1.4d401e", no()),
                f("243", "360p", 640, 268, 30, "vp9", no()),
                f("396", "360p", 640, 268, 30, "av01.0.01M.08", no()),
                f("299", "1080p60", 1920, 804, 60, "avc1.64002a", no()),
                opened,
                f("399", "1080p60", 1920, 804, 60, "av01.0.09M.08", no()),
                f("308", "1440p60", 2560, 1072, 60, "vp9", no()),
                f("336", "1440p60 HDR", 2560, 1072, 60, "vp09.02.51.10", serde_json::json!({ "dynamic_range": "HDR10" })),
                f("315", "2160p60", 3840, 1608, 60, "vp9", serde_json::json!({ "has_drm": true })),
                f("701", "2160p60", 3840, 1608, 60, "av01.0.13M.10", serde_json::json!({ "fragments": [] })),
            ],
        });
        let text = serde_json::json!({ "status": 0, "stdout": j.to_string() }).to_string();
        parse_link_result(&text).unwrap()
    }

    #[test]
    fn one_stream_for_each_quality() {
        let info = link();
        let ids = |o: &Online| info.qualities(o).iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        let o = Online::default();
        assert_eq!(info.qualities(&o).iter().map(VideoStream::label).collect::<Vec<_>>(), ["1440p60", "1080p60", "360p30"]);
        assert_eq!(ids(&o), ["308", "303", "243"]);
        // (1080p stays the one it opened with, whatever the settings say now)
        assert_eq!(ids(&Online { codec: VideoCodec::H264, ..o }), ["308", "303", "134"]);
        assert_eq!(ids(&Online { codec: VideoCodec::Av1, hdr: true, ..o }), ["336", "303", "396"]);
    }

    #[test]
    fn info_panel_follows_the_picture() {
        let info = link();
        let row = |p: Option<&str>, name: &str| {
            info.info_rows(info.stream_showing(p)).into_iter().find(|(n, _)| *n == name).map(|(_, v)| v)
        };
        assert_eq!(row(Some(""), "Video stream").unwrap(), "303 \u{b7} 804p60 \u{b7} VP9 \u{b7} 1.0 Mb/s");
        assert!(row(Some("https://x/308"), "Video stream").unwrap().starts_with("308 \u{b7} 1072p60"));
        assert_eq!(row(Some(""), "Size to save").unwrap(), "about 6 MB");
        assert_eq!((row(None, "Video stream"), row(None, "Size to save").unwrap()), (None, "about 1 MB".to_owned()));
    }
}
