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
        self.sort_with(None)
    }

    /// The same for a clip: of the streams with the best picture, a WebM one (VP9 /
    /// Opus) before the codec chosen. ffmpeg can jump straight to the clip in
    /// those, while in YouTube's MP4 streams (H.264 / AV1) it has to read
    /// everything before the clip first.
    fn clip_sort(&self) -> String {
        self.sort_with(Some("vext:webm,aext:webm"))
    }

    fn sort_with(&self, before_codec: Option<&str>) -> String {
        let mut s = Vec::new();
        if self.max_height > 0 {
            s.push(format!("res:{}", self.max_height));
        }
        s.push(if self.hfr { "fps" } else { "fps:30" }.to_owned());
        s.push(if self.hdr { "hdr:12" } else { "hdr:sdr" }.to_owned());
        s.extend(before_codec.map(str::to_owned));
        s.push(
            match self.codec {
                VideoCodec::H264 => "vcodec:h264",
                VideoCodec::Vp9 => "vcodec:vp9",
                VideoCodec::Av1 => "vcodec:av01",
            }
            .to_owned(),
        );
        // (between pictures alike in all that, one without sound in it: the sound
        // codec below, meant for the separate sound, would favour a small file with
        // both in it, and the sound's own settings didn't count)
        s.push("+hasaud".to_owned());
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

/// The link as yt-dlp takes it: without the "ytdl://" that tells mpv to use yt-dlp
fn page_address(url: &str) -> &str {
    let url = url.trim_start();
    match url.get(..7) {
        Some(p) if p.eq_ignore_ascii_case("ytdl://") => &url[7..],
        _ => url,
    }
}

// ── YouTube's videos, looked up the quick way ─────────────────────────────────
// yt-dlp asks YouTube about a video twice, as two devices. Only the first one's answer
// (a Samsung TV's) needs Deno, which works through YouTube's whole player script for
// it, every time: 6 s in all on Kyle's PC, 3 without that device, with the same streams.
// So a video is asked for without it first, and as yt-dlp does by itself if it doesn't
// open. (Deno is still used the quick way for videos that need it: yt-dlp goes on to
// other devices by itself for those made for children or with an age limit.)

/// What yt-dlp is told for that: its own choice of devices, without the one that needs
/// Deno. (Not the other one by its name: yt-dlp changes its choice as YouTube does.)
const QUICK_WAY: &str = "extractor-args=youtube:player_client=default,-tv_samsung";

/// Which links are looked up the quick way
#[derive(Default)]
pub(crate) struct QuickLinks {
    /// The last one that didn't open that way: it's opened as yt-dlp does by itself
    not_this: Option<String>,
    /// One that didn't did open the other way: YouTube may have changed something, so
    /// it isn't tried again until the player is closed
    off: bool,
}

impl QuickLinks {
    /// Whether `url` is to be looked up the quick way now
    fn suits(&self, url: &str) -> bool {
        !self.off && self.not_this.as_deref() != Some(url) && youtube_video(url)
    }

    /// `url` plays
    fn opened(&mut self, url: &str) {
        if self.not_this.as_deref() == Some(url) {
            self.off = true;
        }
    }

    /// `url` didn't open (`error`: what yt-dlp said, if it did). Whether to open it once
    /// more, now not the quick way.
    fn try_without(&mut self, url: &str, error: Option<&str>) -> bool {
        if !self.suits(url) || error.is_some_and(same_either_way) {
            return false;
        }
        self.not_this = Some(url.to_owned());
        true
    }
}

/// yt-dlp's errors that would be the same whichever way it asks
fn same_either_way(error: &str) -> bool {
    const SAME: &[&str] = &[
        "private video",
        "video is private",
        "has been removed",
        "been terminated",
        "no longer available",
        "copyright",
        "members-only",
        "members only",
        "join this channel",
        "your country",
        "premieres in",
        "live event will begin",
        "unable to resolve",
        "getaddrinfo",
        "name or service not known",
    ];
    let e = error.to_lowercase();
    SAME.iter().any(|k| e.contains(k))
}

/// Whether `url` is one video on YouTube (not a playlist or channel: mpv opens their
/// videos one after the other by itself, so none could be tried the other way)
fn youtube_video(url: &str) -> bool {
    let url = page_address(url);
    let Some((_, rest)) = url.split_once("://") else { return false };
    let (host, page) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    match ["www.", "m.", "music."].iter().find_map(|p| host.strip_prefix(p)).unwrap_or(&host) {
        "youtu.be" => !page.is_empty(),
        "youtube.com" | "youtube-nocookie.com" => {
            page.split_once('?').is_some_and(|(at, asked)| at == "watch" && asked.split('&').any(|a| a.starts_with("v=")))
                || ["shorts/", "live/", "embed/"].iter().any(|p| page.starts_with(p)) && !page.starts_with("embed/videoseries")
        }
        _ => false,
    }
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
    /// The site has it in several parts, one video all the same
    pub(crate) parts: bool,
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
    /// "VP9" ("" if the site doesn't say)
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

    /// One of yt-dlp's formats (None: no picture in it; a site that says nothing
    /// about it: see `known`)
    fn read(f: &serde_json::Value) -> Option<Self> {
        let text = |k: &str| f[k].as_str().filter(|s| !s.trim().is_empty() && *s != "none").map(str::to_owned);
        if f["vcodec"].as_str() == Some("none") {
            return None;
        }
        let id = text("format_id").unwrap_or_default();
        let fps = f["fps"].as_f64().unwrap_or(0.0);
        let mut parts = vec![id.clone()];
        if let Some(h) = f["height"].as_u64() {
            parts.push(if fps > 31.0 { format!("{h}p{}", fps.round()) } else { format!("{h}p") });
        }
        let codec = text("vcodec").map(|c| codec_label(&c)).unwrap_or_default();
        let rank = match codec.as_str() {
            "H.264" => 1,
            "HEVC" => 2,
            "VP9" => 3,
            "AV1" => 4,
            _ => 0,
        };
        parts.extend(Some(codec.clone()).filter(|c| !c.is_empty()));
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
            alone: f["acodec"].as_str() == Some("none"),
            direct: Self::playable(f),
            kbps,
            size: f["filesize"].as_f64().or_else(|| f["filesize_approx"].as_f64()),
            details: parts.join(" \u{b7} "),
        })
    }

    /// The site says something about its picture (some leave out the codec, some
    /// say nothing at all: then it could just as well be a song)
    fn known(&self) -> bool {
        self.lines > 0 || !self.codec_name.is_empty()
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
    /// the Online video settings would take (or the one it opened with). `size`:
    /// the picture it opened with, for a site that doesn't say (`sizeless`).
    pub(crate) fn qualities(&self, o: &Online, size: Option<(i64, i64)>) -> Vec<VideoStream> {
        let own = self.sizeless().zip(size).map(|(s, (w, h))| {
            let lines = w.min(h).clamp(0, 100_000) as u32;
            VideoStream { lines, res: lines, ..s.clone() }
        });
        let mut best: Vec<&VideoStream> = Vec::new();
        for s in self.streams.iter().chain(&own).filter(|s| s.lines > 0) {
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

    /// The stream it opened with, if the site doesn't say how large its picture is
    fn sizeless(&self) -> Option<&VideoStream> {
        self.stream_showing(Some("")).filter(|s| s.lines == 0)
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
        if let Some(v) = video.filter(|v| !v.details.is_empty()) {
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
        streams.extend(VideoStream::read(f).filter(|v| v.direct && v.known() && v.id != opened));
    }
    // (nothing known about any, as for a plain video file: nothing to choose or tell)
    if !streams.iter().any(VideoStream::known) {
        streams.clear();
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
    let parts = j["_type"].as_str() == Some("multi_video");
    let heatmap = if live { None } else { parse_heatmap(&j) };
    let storyboard = if live { None } else { parse_storyboard(&j) };
    Some(LinkInfo { url: String::new(), error: None, rows, streams, opened, user_agent, headers, sound, sound_size, preview, live, parts, heatmap, storyboard })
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

/// A link being opened
pub(crate) struct UrlLoad {
    pub(crate) since: std::time::Instant,
    /// How many links hadn't opened by then (`Snapshot::failed`)
    pub(crate) failures: u32,
    /// Its second try, after yt-dlp was updated
    pub(crate) again: bool,
    /// How far into it to start (`start_at`), should it be opened once more
    pub(crate) start: Option<f32>,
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
        self.window_for(Some(MediaKind::Video));
        self.drop_playlist();
        self.folder_files = Vec::new();
        self.folder_index = None;
        self.scan_gen += 1; // a folder scan still running is no longer wanted
        self.load_entry(url);
    }

    /// A link is about to be handed to mpv: opened by itself, or from a playlist
    pub(crate) fn prepare_link(&mut self) {
        self.apply_online(self.quick_links.suits(&self.current_file));
        // (mpv's copy of yt-dlp's answer is for the previous link: clear it, so
        // whatever is there after this one has loaded or failed is about this one)
        self.link.command("del", &[YTDL_RESULT]);
        self.url_load = Some(UrlLoad { since: std::time::Instant::now(), failures: self.link.snapshot().failed.0, again: false, start: self.start_at });
    }

    /// Hand the Online video choices to mpv's yt-dlp support (used for the next
    /// link opened; `quick`: see `QuickLinks`)
    pub(crate) fn apply_online(&self, quick: bool) {
        self.link.set("ytdl-format", self.online.format());
        // (change-list "append" takes the value as it is: the sort string has commas,
        // which a plain set would split into separate options)
        self.link.command("change-list", &["ytdl-raw-options", "clr", ""]);
        self.link.command("change-list", &["ytdl-raw-options", "append", &format!("format-sort={}", self.online.sort())]);
        if quick {
            self.link.command("change-list", &["ytdl-raw-options", "append", QUICK_WAY]);
        }
    }

    /// Follow a link being opened: done once some of it has played, failed if mpv gave
    /// up on it (yt-dlp couldn't find a video there, the site refused it, no internet, ...)
    pub(crate) fn track_url_load(&mut self, ctx: &egui::Context, snap: &Snapshot) {
        let Some(load) = self.url_load.as_ref().or(self.url_opened.as_ref()) else { return };
        // (the first moment can still show the previous file: the same link
        // opened again would look loaded already)
        if load.since.elapsed() < std::time::Duration::from_millis(150) {
            return;
        }
        if snap.failed.0 == load.failures || snap.failed.1 != self.current_file {
            if snap.plays(&self.current_file) && (snap.played || snap.still) {
                self.dead_links = 0;
                self.quick_links.opened(&self.current_file);
                (self.url_load, self.url_opened) = (None, None);
            } else if self.url_load.is_some() && snap.plays(&self.current_file) && (snap.duration > 0.0 || snap.time_pos > 0.0) {
                // Open: it shows from here on. (Not the picture size: mpv keeps the
                // previous video's while a link is still being looked up, which looked
                // like the link had loaded.)
                self.url_opened = self.url_load.take();
            }
            return;
        }
        let (again, start) = (load.again, load.start);
        (self.url_load, self.url_opened) = (None, None);
        let url = self.current_file.clone();
        let reason = snap.link_info.as_ref().filter(|i| i.url == url).and_then(|i| i.error.clone());
        if ytdlp_path().is_none() {
            self.link_failed("yt-dlp.exe isn't in the player's folder".to_owned());
        } else if self.quick_links.try_without(&url, reason.as_deref()) {
            // (the same entry still: how many were dead before it, and which way it was
            // come to, stay as they are, or a playlist of dead links would never stop)
            let (dead, way, by_itself) = (self.dead_links, self.step_way, self.by_itself);
            self.start_at = start;
            self.load_entry(&url);
            (self.dead_links, self.step_way, self.by_itself) = (dead, way, by_itself);
        } else if reason.as_deref().is_some_and(update_wont_help) {
            // (private, removed, a bad link...: updating yt-dlp wouldn't change that)
            self.link_failed(reason.unwrap_or_default());
        } else if again {
            let why = reason.unwrap_or_else(|| "yt-dlp couldn't play it".to_owned());
            self.link_failed(format!("{why} (even with the newest yt-dlp)"));
        } else {
            // Maybe yt-dlp is out of date. Update it and try the link once more.
            self.has_file = false;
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
        }
    }

    /// The link didn't open, and that's final: say so. In a playlist, on to the
    /// next entry (unless none of them opens).
    fn link_failed(&mut self, detail: String) {
        self.has_file = false;
        let mut detail = detail;
        if let (Some(_), Some(i)) = (&self.playlist, self.folder_index) {
            let name = self.playlist_rows.get(i).map_or_else(String::new, |r| if is_url(&r.title) { short_url(&r.title) } else { r.title.clone() });
            detail = format!("{name}: {detail}");
            self.skip_dead();
        }
        self.show_link_error("Couldn't open this link", detail);
    }

    /// yt-dlp has finished updating after a link failed: try the link again, or
    /// say why not (not if something else has been opened meanwhile: load_entry
    /// forgets the retry)
    pub(crate) fn poll_link_retry(&mut self) {
        let Some(outcome) = self.link_retry.as_ref().and_then(|r| r.outcome.lock().ok().and_then(|mut o| o.take())) else {
            return;
        };
        let Some(retry) = self.link_retry.take() else { return };
        let why = retry.reason.unwrap_or_else(|| "yt-dlp couldn't play it".to_owned());
        match outcome {
            UpdateOutcome::Updated => {
                self.load_entry(&retry.url);
                if let Some(load) = self.url_load.as_mut() {
                    load.again = true;
                }
            }
            UpdateOutcome::UpToDate => self.link_failed(format!("{why} (yt-dlp is already the newest version)")),
            UpdateOutcome::Failed => self.link_failed(format!("{why} (updating yt-dlp didn't work: offline?)")),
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
            let mut size = None;
            if info.sizeless().is_some() && snap.video_kind != mpv_link::VideoKind::None {
                // (as mpv said it when it showed this video's first picture)
                let r = mpv_link::RESTART.lock().unwrap_or_else(|e| e.into_inner());
                if r.0 != snap.path || r.1 <= 0 || r.2 <= 0 {
                    drop(r);
                    self.quality = None;
                    return;
                }
                size = Some((r.1, r.2));
            }
            let list = info.qualities(&self.online, size);
            self.quality = (!list.is_empty()).then(|| Quality { info: info.clone(), list, now: None, wanted: None, changed: None });
        }
        let Some(q) = self.quality.as_mut() else { return };
        // (no picture for a moment while the file opens is not "Audio only")
        if snap.picture.is_some() || snap.video_kind == mpv_link::VideoKind::None {
            q.now = snap.picture.as_deref().and_then(|p| info.stream_showing(Some(p))).and_then(|s| q.list.iter().position(|l| l.id == s.id));
            if q.now.is_none() && snap.picture.is_some() {
                // (a picture that isn't in the list: no button rather than "Audio")
                self.quality = None;
                return;
            }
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
                Some(i) if q.list[i].id != q.info.opened => o.max_height = if q.list[i].res > 0 { q.list[i].res } else { q.list[i].lines },
                None if q.opening() || self.video_kind == VideoKind::None => o.max_height = 0,
                _ => {}
            }
        }
        o
    }

    pub(crate) fn show_link_error(&mut self, title: &'static str, detail: String) {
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
    error: Option<String>,
}

/// One download at a time: one that was cancelled can still be tidying up when the
/// same video is saved again
static SAVING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// How much from before its start a clip is first copied with, in seconds, to be cut
/// from that (`Stretch::Last`). A copy's picture can only start at a key frame.
/// Straight from the source, an online clip's sound started seconds after its picture
/// (they're separate downloads, and only the picture goes back to a key frame), and
/// a .ts one's picture seconds after its sound (such files have no list of key
/// frames, so it was the next one).
const CLIP_LEAD: f64 = 12.0;

/// What to tell yt-dlp to save a link: the formats from `o`, `clip` to download
/// only that stretch (and CLIP_LEAD before it), `parts` for a video the site has in several (`LinkInfo`)
fn save_args(url: &str, o: &Online, clip: Option<(f64, f64)>, parts: bool) -> Vec<String> {
    let audio_only = o.max_height == 0;
    let mut args: Vec<String> = Vec::new();
    let mut add = |list: &[&str]| args.extend(list.iter().map(|a| (*a).to_owned()));
    add(&["--no-playlist", "--newline", "--no-mtime", "--encoding", "utf-8"]);
    if !parts {
        // (a page with several videos: the first, not all of them)
        add(&["--playlist-items", "1"]);
    }
    add(&["-f", &o.format(), "-S", &if clip.is_some() { o.clip_sort() } else { o.sort() }]);
    add(&["--merge-output-format", "mp4/webm/mkv"]);
    // A clip: only that part is downloaded (yt-dlp has ffmpeg fetch just that much
    // of the streams), no re-encoding
    let mut tag = String::new();
    if let Some((a, b)) = clip {
        add(&["--download-sections", &format!("*{:.2}-{b:.2}", (a - CLIP_LEAD).max(0.0))]);
        // It starts at the keyframe before that, so its first moments have
        // negative times. This moves its start to 0:00.
        add(&["--downloader-args", "ffmpeg_o:-avoid_negative_ts make_zero"]);
        tag = format!(" [{}]", clip_tag(a, b));
    }
    let audio = if audio_only { " (audio)" } else { "" };
    add(&["-o", &format!("%(title).140B{audio}{tag}.%(ext)s")]);
    // Progress, the file's name before it downloads (to watch it grow), and where
    // it ended up; one line each, easy to read back
    add(&["--progress", "--progress-template", PROGRESS_TEMPLATE]);
    add(&["--print", "before_dl:RMP-FILE %(filename)s", "--print", "after_move:RMP-SAVED %(filepath)s", "--no-simulate"]);
    if audio_only {
        add(&["-x"]); // the sound on its own: .opus or .m4a rather than .webm
    }
    add(&["--", page_address(url)]);
    args
}

/// The folder a download is put together in, inside the one picked: yt-dlp takes a
/// file that's there already under the video's name for the finished download (the
/// same video saved at another quality, say). Always the same for the same video
/// and settings: a save cut short by closing the player carries on from its pieces.
fn work_folder(folder: &Path, args: &[String]) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    args.hash(&mut h);
    folder.join(format!("saving-{:08x}", h.finish() as u32))
}

/// `name`.`ext` in `folder`, or "`name` (2).`ext`" and so on if that's taken
fn free_name(folder: &Path, name: &str, ext: &str) -> PathBuf {
    let mut out = folder.join(format!("{name}.{ext}"));
    let mut n = 2;
    while out.exists() {
        out = folder.join(format!("{name} ({n}).{ext}"));
        n += 1;
    }
    out
}

/// The finished download in its work folder. `saved`: where yt-dlp said it is.
/// None: it isn't there.
fn downloaded(work: &Path, saved: &str) -> Option<PathBuf> {
    let file = PathBuf::from(saved);
    if file.is_file() {
        return Some(file);
    }
    // (a video in parts: yt-dlp joins them, and names only the last part)
    std::fs::read_dir(work).ok()?.flatten().map(|e| e.path()).find(|p| p.is_file() && !is_piece(p))
}

/// The finished `file` out of its work folder and into the one picked, never over a
/// file that's there
fn take_out(work: &Path, folder: &Path, file: PathBuf) -> Option<PathBuf> {
    let (name, ext) = (file.file_stem()?.to_string_lossy().into_owned(), file.extension()?.to_string_lossy().into_owned());
    // (it can stay locked for a moment, by a virus scanner for one)
    for _ in 0..10 {
        let out = free_name(folder, &name, &ext);
        if std::fs::rename(&file, &out).is_ok() {
            remove_work(work);
            return Some(out);
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    Some(file)
}

/// One of the pieces yt-dlp makes on the way ("Title.f303.webm",
/// "Title.f303.webm.part", "Title.temp.webm", …)
fn is_piece(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let before_ext = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let format = before_ext.rsplit_once(".f").is_some_and(|(_, id)| !id.contains(' ') && id.bytes().any(|b| b.is_ascii_digit()));
    name.ends_with(".part") || name.ends_with(".ytdl") || name.contains(".part-Frag") || before_ext.ends_with(".temp") || format
}

/// The work folder with whatever is in it (after a cancel or failure: its pieces)
fn remove_work(work: &Path) {
    // (the files can stay locked for a moment after yt-dlp has been ended)
    for _ in 0..10 {
        if std::fs::remove_dir_all(work).is_ok() || !work.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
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

    /// Start yt-dlp saving into `folder` (`args`: see `save_args`). If it fails,
    /// yt-dlp updates itself and it's tried once more. `clip`: how many seconds, the
    /// last ones of what's downloaded.
    fn start(ctx: &egui::Context, title: String, folder: &str, args: Vec<String>, clip: Option<f64>) -> Self {
        let Some(exe) = ytdlp_path() else {
            return Self::failed(title, "yt-dlp.exe isn't in the player's folder");
        };
        let tools = exe.parent().map(Path::to_path_buf).unwrap_or_default();
        let ffmpeg = tools.join("ffmpeg.exe");
        if !ffmpeg.is_file() {
            return Self::failed(title, "ffmpeg.exe isn't in the player's folder");
        }
        let folder = PathBuf::from(folder);
        let work = work_folder(&folder, &args);
        // (first, as `args` ends with the link)
        let mut all: Vec<std::ffi::OsString> = vec!["-P".into(), work.clone().into(), "--ffmpeg-location".into(), tools.into()];
        all.extend(args.into_iter().map(Into::into));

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
            let _one = SAVING.lock().unwrap_or_else(|e| e.into_inner());
            if std::fs::create_dir_all(&work).is_err() {
                set(SaveStage::Failed("Files can't be written to that folder".to_owned()));
                return;
            }
            let mut attempt = run_ytdlp(&exe, &all, &shared, &set);
            let mut note = "";
            // Failed (not cancelled): maybe yt-dlp is out of date. Update, try again.
            // (Not when the error is about the video itself: private, removed...)
            if attempt.saved.is_none() && !shared.cancelled() && !attempt.error.as_deref().is_some_and(update_wont_help) {
                set(SaveStage::Updating);
                match update_ytdlp() {
                    UpdateOutcome::Updated if !shared.cancelled() => {
                        // (not with the first try's pieces: the new yt-dlp may
                        // pick other formats)
                        remove_work(&work);
                        set(SaveStage::Starting);
                        attempt = run_ytdlp(&exe, &all, &shared, &set);
                        note = " (even with the newest yt-dlp)";
                    }
                    UpdateOutcome::Updated => {}
                    UpdateOutcome::UpToDate => note = " (yt-dlp is already the newest version)",
                    UpdateOutcome::Failed => note = " (updating yt-dlp didn't work: offline?)",
                }
            }
            let mut file = attempt.saved.and_then(|p| downloaded(&work, &p));
            if let (Some(whole), Some(secs)) = (&file, clip) {
                // (in a folder inside the work folder: it keeps the name)
                let out = work.join("clip").join(whole.file_name().unwrap_or_default());
                let _ = std::fs::remove_file(&out); // (cut short by closing the player)
                match cut(&ffmpeg, whole, &out, Stretch::Last(secs), &shared, &set) {
                    Ok(()) => file = Some(out),
                    Err(why) => (file, attempt.error, note) = (None, Some(why), ""),
                }
            }
            match file.and_then(|f| take_out(&work, &folder, f)) {
                Some(path) => set(SaveStage::Done(path.to_string_lossy().into_owned())),
                None => {
                    remove_work(&work);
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
    let failed = |why: &str| Attempt { saved: None, error: Some(why.to_owned()) };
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
    let mut saved = None;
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
    Attempt { saved: saved.filter(|_| ok), error }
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
    /// Something is being saved already: one at a time (says so)
    fn busy_saving(&mut self) -> bool {
        let Some(job) = self.save.as_ref().filter(|j| j.running()) else { return false };
        let detail = format!("Wait until \u{201c}{}\u{201d} is done, or close its card to cancel it.", job.title);
        self.show_link_error("Still saving", detail);
        true
    }

    /// A live stream has no end to save up to (says so)
    fn live_now(&mut self) -> bool {
        if self.live {
            self.show_link_error("A live stream can't be saved", "It can be once the stream has ended.".to_owned());
        }
        self.live
    }

    /// What's playing, to save it: for a link the address mpv is on (a playlist's
    /// link has turned into its videos')
    fn to_save(&self, clip: Option<(f64, f64)>) -> SavePending {
        let source = if self.link_now.is_empty() { &self.current_file } else { &self.link_now }.clone();
        let parts = self.link.snapshot().link_info.as_ref().is_some_and(|i| i.url == source && i.parts);
        SavePending { source, title: self.file_name(), clip, parts }
    }

    /// Save video as…: ask for a folder (the save starts once one is picked)
    pub(crate) fn ask_save_folder(&mut self) {
        if !self.has_file || !is_url(&self.current_file) || self.live_now() || self.busy_saving() {
            return;
        }
        self.save_pending = Some(self.to_save(None));
        taskbar::folder_dialog(self.hwnd);
    }

    /// Save clip as…: ask for a folder for the clip being set up
    pub(crate) fn ask_clip_folder(&mut self) {
        let Some(range) = self.clip.as_ref().map(|c| (c.start, c.end)) else { return };
        if !self.has_file || self.busy_saving() {
            return;
        }
        self.save_pending = Some(self.to_save(Some(range)));
        taskbar::folder_dialog(self.hwnd);
    }

    /// A folder was picked for Save video as… / Save clip as…
    pub(crate) fn start_save(&mut self, ctx: &egui::Context, folder: &str) {
        let Some(p) = self.save_pending.take() else { return };
        // (again: the folder was asked for a while ago)
        if self.busy_saving() || (p.clip.is_none() && p.source == self.link_now && self.live_now()) {
            return;
        }
        let mut title = p.title;
        if let Some((a, b)) = p.clip {
            self.clip = None;
            title = format!("{title} \u{b7} {}\u{2013}{}", fmt_tenths(a), fmt_tenths(b));
        }
        self.save = Some(match p.clip {
            Some((a, b)) if !is_url(&p.source) => SaveJob::cut_local(ctx, &p.source, title, folder, a, b),
            _ => {
                let args = save_args(&p.source, &self.save_settings(&p.source), p.clip, p.parts);
                SaveJob::start(ctx, title, folder, args, p.clip.map(|(a, b)| b - a))
            }
        });
    }

    /// A clip can be saved of what's playing (a link or a file here; not a file
    /// inside an archive, which ffmpeg can't read, nor a moving picture)
    pub(crate) fn can_clip(&self) -> bool {
        self.has_file && self.duration > 1.0 && !self.live && !self.is_picture() && !is_archive_entry(&self.current_file)
    }

    /// Save clip as…: start setting up a clip, from the playhead
    pub(crate) fn start_clip(&mut self) {
        if self.can_clip() && self.clip.is_none() {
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
    /// See `LinkInfo::parts`
    parts: bool,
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
const CLIP_KEEPS: [&str; 13] = ["mp4", "m4v", "mov", "mkv", "webm", "ts", "m2ts", "mts", "mp3", "m4a", "ogg", "opus", "wav"];
/// Songs whose clip is written anew as .flac, which loses nothing. FLAC copied as it
/// is keeps the whole song's length in its header; the others ffmpeg can only read.
const CLIP_TO_FLAC: [&str; 5] = ["flac", "aiff", "aif", "ape", "wv"];

/// What a clip of `path` is saved as: its ending
fn clip_ext(path: &str) -> String {
    let ext = Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        e if CLIP_TO_FLAC.contains(&e) => "flac".to_owned(),
        e if CLIP_KEEPS.contains(&e) => ext,
        _ => "mkv".to_owned(),
    }
}

/// Videos without a list of their key frames (see CLIP_LEAD)
const UNLISTED: [&str; 5] = ["ts", "m2ts", "mts", "mpg", "mpeg"];

/// Which part of a file to cut out, in seconds
#[derive(Clone, Copy)]
enum Stretch {
    Between(f64, f64),
    /// The last so many
    Last(f64),
}

/// What to tell ffmpeg to cut `what` out of `path` into `out`
fn cut_args(path: &Path, out: &Path, what: Stretch) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    let mut add = |list: &[&str]| args.extend(list.iter().map(Into::into));
    add(&["-hide_banner", "-nostdin", "-loglevel", "error", "-nostats", "-progress", "pipe:1"]);
    // (.avi and .mpg don't store a time for every picture, and .mkv needs one)
    add(&["-fflags", "+genpts"]);
    match what {
        Stretch::Between(start, end) => add(&["-ss", &format!("{start:.3}"), "-to", &format!("{end:.3}")]),
        Stretch::Last(secs) => add(&["-sseof", &format!("-{secs:.3}")]),
    }
    args.extend(["-i".into(), path.into()]);
    let mut add = |list: &[&str]| args.extend(list.iter().map(Into::into));
    // The pictures and sound (not cover art, subtitles or data), copied as they are
    add(&["-map", "0:V?", "-map", "0:a?", "-c", "copy", "-avoid_negative_ts", "make_zero", "-map_metadata", "0"]);
    match out.extension().and_then(|e| e.to_str()) {
        Some("flac") => add(&["-c:a", "flac"]),
        // (by itself ffmpeg writes .m4v for iPods, which can't have HEVC in it)
        Some("m4v") => add(&["-f", "mp4", "-movflags", "+faststart"]),
        Some("mp4" | "mov" | "m4a") => add(&["-movflags", "+faststart"]),
        _ => {}
    }
    add(&["-n"]);
    args.push(out.into());
    args
}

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
        let stem = Path::new(path).file_stem().map_or_else(|| "clip".to_owned(), |s| s.to_string_lossy().into_owned());
        // "Name [12m30s-13m15s].mp4", or "... (2).mp4" if that's taken
        let name = format!("{stem} [{}]", clip_tag(start, end));
        let out = free_name(Path::new(folder), &name, &clip_ext(path));
        let work = work_folder(Path::new(folder), &[path.to_owned(), name]);
        let path = PathBuf::from(path);

        let stage = Arc::new(std::sync::Mutex::new(SaveStage::Cutting(None)));
        let run = Arc::new(SaveRun::default());
        let (st, shared, ctx) = (stage.clone(), run.clone(), ctx.clone());
        std::thread::spawn(move || {
            let set = |s: SaveStage| {
                if let Ok(mut slot) = st.lock() {
                    *slot = s;
                }
                ctx.request_repaint();
            };
            let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            // (first into an .mkv, which has that list, and the clip from there)
            let more = work.join("more.mkv");
            let _ = std::fs::remove_file(&more); // (cut short by closing the player)
            let early = Stretch::Between((start - CLIP_LEAD).max(0.0), end);
            let listed = UNLISTED.contains(&ext.as_str()) && cut(&ffmpeg, &path, &more, early, &shared, &set).is_ok();
            let result = if listed {
                cut(&ffmpeg, &more, &out, Stretch::Last(end - start), &shared, &set)
            } else {
                // (also if an .mkv can't hold it: Blu-ray's own sound, say)
                cut(&ffmpeg, &path, &out, Stretch::Between(start, end), &shared, &set)
            };
            if work.exists() {
                remove_work(&work);
            }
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

/// Cut `what` out of `path` into `out` (its folder is made if it isn't there) with
/// ffmpeg, reading its progress ("out_time_us=…" lines) as it goes
fn cut(ffmpeg: &Path, path: &Path, out: &Path, what: Stretch, run: &SaveRun, set: &dyn Fn(SaveStage)) -> Result<(), String> {
    use std::io::BufRead;
    use std::sync::atomic::Ordering;
    let length = match what {
        Stretch::Between(start, end) => end - start,
        Stretch::Last(secs) => secs,
    };
    if let Some(dir) = out.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut cmd = hidden_command(ffmpeg);
    cmd.args(cut_args(path, out, what))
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
                set(SaveStage::Cutting(Some(((us / 1e6) / length.max(0.1)).clamp(0.0, 1.0) as f32)));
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
        let ids = |o: &Online| info.qualities(o, None).iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        let o = Online::default();
        assert_eq!(info.qualities(&o, None).iter().map(VideoStream::label).collect::<Vec<_>>(), ["1440p60", "1080p60", "360p30"]);
        assert_eq!(ids(&o), ["308", "303", "243"]);
        // (1080p stays the one it opened with, whatever the settings say now)
        assert_eq!(ids(&Online { codec: VideoCodec::H264, ..o }), ["308", "303", "134"]);
        assert_eq!(ids(&Online { codec: VideoCodec::Av1, hdr: true, ..o }), ["336", "303", "396"]);
    }

    /// Which links are looked up the quick way: YouTube's videos one by one
    #[test]
    fn single_videos_are_looked_up_the_quick_way() {
        for url in [
            "https://www.youtube.com/watch?v=XWVIcRCHzHM",
            "https://youtube.com/watch?app=desktop&v=abc&list=PL1&t=5s",
            "HTTPS://WWW.YouTube.com/watch?v=abc",
            "https://m.youtube.com/watch?v=abc",
            "https://music.youtube.com/watch?v=abc",
            "https://youtu.be/abc?t=5",
            "https://www.youtube.com/shorts/abc",
            "https://www.youtube.com/live/abc",
            "ytdl://https://youtu.be/abc",
        ] {
            assert!(QuickLinks::default().suits(url), "{url}");
        }
        for url in [
            "https://www.youtube.com/playlist?list=PL1",
            "https://www.youtube.com/watch?list=PL1",
            "https://www.youtube.com/embed/videoseries?list=PL1",
            "https://www.youtube.com/@somebody",
            "https://www.youtube.com/",
            "https://youtu.be/",
            "https://vimeo.com/123",
            "https://notyoutube.com/watch?v=abc",
            "https://x.example/?u=https://youtu.be/abc",
            "ytdl://ytsearch:cats",
        ] {
            assert!(!QuickLinks::default().suits(url), "{url}");
        }
    }

    /// One that doesn't open the quick way is opened once more as yt-dlp does by itself.
    /// If it opens then, the quick way isn't tried again.
    #[test]
    fn a_link_gets_one_more_try_without_the_quick_way() {
        let (a, b) = ("https://youtu.be/a", "https://youtu.be/b");
        let mut q = QuickLinks::default();
        q.opened(a);
        assert!(q.suits(a) && q.suits(b));
        // (dead either way: once more, and that's it; others are still quick)
        assert!(q.try_without(a, Some("Video unavailable")));
        assert!(!q.suits(a) && q.suits(b));
        assert!(!q.try_without(a, Some("Video unavailable")));
        q.opened(b);
        assert!(q.suits(b));
        // (yt-dlp found it, but it didn't play: no error to show)
        assert!(q.try_without(b, None));
        q.opened(b);
        assert!(!q.suits(a) && !q.suits(b) && !q.suits("https://youtu.be/c"));
        assert!(!q.try_without("https://youtu.be/c", None));
        // (nothing another way of asking would change; and other sites have no quick way)
        for error in ["Private video. Sign in if you've been granted access to this video", "<urlopen error [Errno 11001] getaddrinfo failed>"] {
            assert!(!QuickLinks::default().try_without(a, Some(error)), "{error}");
        }
        assert!(!QuickLinks::default().try_without("https://vimeo.com/123", None));
    }

    /// What yt-dlp is told arrives in one piece, comma and all, beside the sorting. (The
    /// real mpv.)
    #[test]
    fn mpv_takes_the_quick_way_whole() {
        let m = libmpv2::Mpv::new().unwrap();
        let sort = format!("format-sort={}", Online::default().sort());
        for way in [&sort, QUICK_WAY] {
            m.command("change-list", &["ytdl-raw-options", "append", way]).unwrap();
        }
        let told = m.get_property::<String>("ytdl-raw-options").unwrap();
        assert!(told.contains("youtube:player_client=default,-tv_samsung") && told.contains("res:1080,fps"), "{told}");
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

    /// yt-dlp's answer for a site's formats, the one opened first
    fn answer(formats: &[serde_json::Value]) -> LinkInfo {
        let j = serde_json::json!({ "requested_formats": [formats[0]], "formats": formats });
        parse_link_result(&serde_json::json!({ "status": 0, "stdout": j.to_string() }).to_string()).unwrap()
    }

    /// A stream whose codec the site doesn't say (Rumble's MP4 files) is a picture
    /// all the same; without its size too, it has the one mpv shows
    #[test]
    fn a_stream_without_a_codec_is_in_the_list() {
        let hls = serde_json::json!({ "format_id": "hls-720", "vcodec": "avc1.4d401f", "acodec": "mp4a.40.2", "width": 1280, "height": 720,
            "protocol": "m3u8_native", "url": "https://x/720.m3u8" });
        let mp4 = serde_json::json!({ "format_id": "mp4-1080p", "width": 1920, "height": 1080, "fps": 30, "protocol": "https", "url": "https://x/1080.mp4" });
        let info = answer(&[mp4, hls.clone()]);
        let labels = |i: &LinkInfo, size| i.qualities(&Online::default(), size).iter().map(VideoStream::label).collect::<Vec<_>>();
        assert_eq!(labels(&info, None), ["1080p30", "720p"]);
        assert_eq!(info.stream_showing(Some("")).unwrap().details, "mp4-1080p \u{b7} 1080p");

        let info = answer(&[serde_json::json!({ "format_id": "source", "protocol": "https", "url": "https://x/s.mp4" }), hls]);
        assert!(info.sizeless().is_some());
        assert_eq!(labels(&info, Some((1920, 1080))), ["1080p", "720p"]);
        assert_eq!(labels(&info, None), ["720p"]);

        // (a plain file, nothing known about it: no list; and a song isn't a picture)
        assert!(answer(&[serde_json::json!({ "format_id": "0", "protocol": "https", "url": "https://x/a.mp4" })]).streams.is_empty());
        assert!(answer(&[serde_json::json!({ "format_id": "a", "vcodec": "none", "acodec": "opus", "protocol": "https", "url": "https://x/a" })]).streams.is_empty());
    }

    /// The order yt-dlp is asked to choose streams in
    #[test]
    fn streams_are_chosen_by_picture_first() {
        let o = Online { codec: VideoCodec::H264, max_height: 360, ..Online::default() };
        assert_eq!(o.sort(), "res:360,fps,hdr:sdr,vcodec:h264,+hasaud,acodec:opus");
        assert_eq!(o.clip_sort(), "res:360,fps,hdr:sdr,vext:webm,aext:webm,vcodec:h264,+hasaud,acodec:opus");
    }

    #[test]
    fn saving_asks_for_one_video_by_its_address() {
        let has = |args: &[String], pair: [&str; 2]| args.windows(2).any(|w| w == pair);
        let one = save_args("YTDL://youtu.be/abc", &Online::default(), None, false);
        assert!(has(&one, ["--", "youtu.be/abc"]) && has(&one, ["--playlist-items", "1"]));
        // (one video in several parts: all of them)
        let parts = save_args("https://x/1", &Online::default(), None, true);
        assert!(has(&parts, ["--", "https://x/1"]) && !parts.iter().any(|a| a == "--playlist-items"));
        // The same save carries on in the same folder; another quality or clip has its own
        let work = |args: &[String]| work_folder(Path::new("d"), args);
        assert_eq!(work(&one), work(&save_args("YTDL://youtu.be/abc", &Online::default(), None, false)));
        let other = Online { max_height: 720, ..Online::default() };
        assert_ne!(work(&one), work(&save_args("YTDL://youtu.be/abc", &other, None, false)));
        let clip = |a, b| save_args("YTDL://youtu.be/abc", &Online::default(), Some((a, b)), false);
        assert_ne!(work(&one), work(&clip(1.0, 2.0)));
        // A clip is fetched with some of what's before it (as much as there is)
        assert!(has(&clip(3662.0, 3665.0), ["--download-sections", "*3650.00-3665.00"]));
        assert!(has(&clip(5.0, 8.0), ["--download-sections", "*0.00-8.00"]));
    }

    /// A folder of its own for a test, emptied
    fn test_folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rmp-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("saving-1")).unwrap();
        d
    }

    #[test]
    fn a_finished_download_never_replaces_a_file() {
        let folder = test_folder("save");
        let work = folder.join("saving-1");
        std::fs::write(folder.join("Film.webm"), "720p").unwrap();
        std::fs::write(work.join("Film.webm"), "1080p").unwrap();
        std::fs::write(work.join("Film.f303.webm.part"), "a piece").unwrap();
        let take = |saved: &str| take_out(&work, &folder, downloaded(&work, saved)?);
        let out = take(&work.join("Film.webm").to_string_lossy()).unwrap();
        assert_eq!(out, folder.join("Film (2).webm"));
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "1080p");
        assert_eq!(std::fs::read_to_string(folder.join("Film.webm")).unwrap(), "720p");
        assert!(!work.exists());

        // (a video in parts: yt-dlp names the last part, gone once they're joined)
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("Show.f12.mp4"), "a piece").unwrap();
        std::fs::write(work.join("Show.mp4"), "joined").unwrap();
        let out = take(&work.join("Show part 2.mp4").to_string_lossy()).unwrap();
        assert_eq!(std::fs::read_to_string(out).unwrap(), "joined");
        assert_eq!(take("gone.mp4"), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn clips_are_cut_to_a_kind_that_can_hold_them() {
        let cut = |path: &str, what| {
            let out = PathBuf::from(format!("clip.{}", clip_ext(path)));
            cut_args(Path::new(path), &out, what).iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ")
        };
        let args = |path: &str| cut(path, Stretch::Between(1.0, 2.5));
        for song in ["a.flac", "a.AIFF", "a.wv", "a.ape"] {
            assert!(args(song).ends_with("-c:a flac -n clip.flac"), "{}", args(song));
        }
        assert!(args("a.m4v").ends_with("-f mp4 -movflags +faststart -n clip.m4v"));
        assert!(args("a.mp3").ends_with("-map_metadata 0 -n clip.mp3"));
        assert!(args("a.avi").contains("-fflags +genpts -ss 1.000 -to 2.500 -i a.avi ") && args("a.avi").ends_with("clip.mkv"));
        assert!(cut("a.webm", Stretch::Last(3.0)).contains("-fflags +genpts -sseof -3.000 -i a.webm "));
    }
}
