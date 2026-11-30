// ── Song lists: a .txt of "Artist - Title" lines, played from YouTube Music ───
// A playlist exported as text (from TuneMyMusic and the like: one song a line,
// "TOTO - Africa", sometimes with the version after another " - ", "Jump - 2015
// Remaster") dropped on the window becomes a playlist. Each song is looked up on
// YouTube Music (its songs: the record labels' own uploads, the album versions)
// just before it plays, with yt-dlp, and plays as sound only. The next one is
// looked up while one plays. A song nothing fits is skipped.

use crate::files::{has_ext, PlaylistEntry};
use std::path::{Path, PathBuf};

/// How a song of a list is kept in the playlist until it's been found: not a
/// file, not a link (see `song_query`)
const PREFIX: &str = "ytmusic-song:";

/// The song a playlist entry stands for ("TOTO - Africa"), if it's one of a
/// song list's
pub(crate) fn song_query(path: &str) -> Option<&str> {
    path.strip_prefix(PREFIX)
}

/// A .txt whose lines are songs ("Artist - Title"); other text files aren't
pub(crate) fn is_song_list(path: &str) -> bool {
    has_ext(path, &["txt"]) && !read_song_list(Path::new(path)).is_empty()
}

/// The songs of a song list, in order. Nothing if it doesn't look like one: most
/// of its lines must be "Artist - Title", and none very long.
pub(crate) fn read_song_list(path: &Path) -> Vec<PlaylistEntry> {
    let Ok(meta) = std::fs::metadata(path) else { return Vec::new() };
    if meta.len() > 2_000_000 {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
    let text = crate::files::playlist_text(&bytes);
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let songs: Vec<&str> = lines.iter().copied().filter(|l| l.len() <= 300 && split(l).is_some()).collect();
    if songs.is_empty() || songs.len() * 10 < lines.len() * 9 {
        return Vec::new();
    }
    songs
        .into_iter()
        .map(|l| PlaylistEntry { path: PathBuf::from(format!("{PREFIX}{l}")), title: Some(l.to_owned()), secs: None })
        .collect()
}

/// "Artist - Title - Version" → artist, title (the version left on: see `search_title`)
fn split(line: &str) -> Option<(&str, &str)> {
    let (artist, title) = line.split_once(" - ")?;
    let (artist, title) = (artist.trim(), title.trim());
    (!artist.is_empty() && !title.is_empty()).then_some((artist, title))
}

/// The title to look for: without Spotify's notes that the recording is the same
/// one ("2015 Remaster", "Mono", "Single Version", "Radio Edit", "From "Top Gun""),
/// which YouTube Music names differently or not at all. Notes that mean another
/// recording ("Live", "Extended Dance Version", "Pt. 1") stay.
fn search_title(title: &str) -> String {
    let same_recording = |note: &str| {
        let n = note.to_lowercase();
        let n = n.trim_matches(|c: char| c == '(' || c == ')' || c == '[' || c == ']' || c.is_whitespace());
        n.contains("remaster")
            || n.starts_with("from ")
            || n.starts_with("love theme from")
            || n.starts_with("main title")
            || ["mono", "stereo", "stereo version", "mono version", "single version", "radio edit", "radio mix", "original album version", "us single version", "uk single version"]
                .contains(&n)
            || n.ends_with("\" version")
            || n == "7\" version"
            || n.starts_with("mono/")
    };
    let mut t = title.to_owned();
    // " - 2015 Remaster" and the like, at the end (one or two of them)
    for _ in 0..2 {
        if let Some((head, note)) = t.rsplit_once(" - ") {
            if same_recording(note) {
                t = head.trim().to_owned();
                continue;
            }
        }
        break;
    }
    // "(2022 Remaster)", "[2023 Remaster]" at the end
    for (open, close) in [('(', ')'), ('[', ']')] {
        if t.ends_with(close) {
            if let Some(i) = t.rfind(open) {
                if same_recording(&t[i..]) {
                    t = t[..i].trim().to_owned();
                }
            }
        }
    }
    t
}

/// What a lookup found: the song's YouTube address, or none that fits
pub(crate) type Found = (String, Option<String>);

/// A song waited for: being looked up before it can play (entry `index`)
pub(crate) struct SongWait {
    pub(crate) index: usize,
    pub(crate) song: String,
    pub(crate) since: std::time::Instant,
}

/// Look `song` ("Artist - Title …") up on YouTube Music, then if nothing there
/// fits, on YouTube; call on a thread of its own (it waits for yt-dlp)
pub(crate) fn find_song(song: &str) -> Option<String> {
    let exe = crate::online::ytdlp_path()?;
    let (artist, title) = split(song)?;
    let title = search_title(title);
    let query = format!("{artist} {title}");
    let music = format!("https://music.youtube.com/search?q={}#songs", encode(&query));
    if let Some(id) = best(&search(&exe, &music), artist, &title, true) {
        return Some(format!("https://music.youtube.com/watch?v={id}"));
    }
    let any = format!("ytsearch5:{artist} - {title}");
    best(&search(&exe, &any), artist, &title, false).map(|id| format!("https://www.youtube.com/watch?v={id}"))
}

/// The first few results of a search, as yt-dlp lists them (without opening each)
fn search(exe: &Path, what: &str) -> Vec<serde_json::Value> {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["--flat-playlist", "--dump-single-json", "--playlist-end", "5", "--no-warnings", "--encoding", "utf-8", what])
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let Ok(out) = cmd.output() else { return Vec::new() };
    let Ok(j) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else { return Vec::new() };
    j.get("entries").and_then(|e| e.as_array()).cloned().unwrap_or_default()
}

/// The result that is the song: its title has the title's words, and it or its
/// channel / artists the artist's. YouTube Music's own results don't always say
/// who they're by: then its first result that has the title, which is how it
/// ranks the song itself first. (`music`: these are YouTube Music's songs.)
fn best(entries: &[serde_json::Value], artist: &str, title: &str, music: bool) -> Option<String> {
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty() && !["the", "a", "and", "feat", "ft", "of"].contains(w))
            .map(str::to_owned)
            .collect()
    };
    let share = |want: &[String], have: &[String]| -> f32 {
        if want.is_empty() {
            return 1.0;
        }
        want.iter().filter(|w| have.contains(w)).count() as f32 / want.len() as f32
    };
    let (want_title, want_artist) = (words(title), words(artist));
    let text = |e: &serde_json::Value, k: &str| e.get(k).and_then(|v| v.as_str()).unwrap_or("").to_owned();
    let mut pick: Option<(f32, String)> = None;
    for e in entries {
        let Some(id) = e.get("id").and_then(|v| v.as_str()) else { continue };
        let name = text(e, "title");
        let artists = e.get("artists").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" ")).unwrap_or_default();
        let by = format!("{} {} {} {artists}", text(e, "channel"), text(e, "uploader"), text(e, "artist"));
        let t = share(&want_title, &words(&name));
        // (who it's by: from the channel / artists, else from the title, as in
        // "TOTO - Africa (Official Video)")
        let a = if by.trim().is_empty() { share(&want_artist, &words(&name)) } else { share(&want_artist, &words(&format!("{by} {name}"))) };
        let known_by = !by.trim().is_empty() || a > 0.0;
        let fits = t >= 0.75 && (a >= 0.5 || (music && !known_by));
        let score = t + a;
        if fits && pick.as_ref().is_none_or(|(s, _)| score > *s + 0.01) {
            pick = Some((score, id.to_owned()));
        }
    }
    pick.map(|(_, id)| id)
}

/// `s` for a web address's query (letters and digits as they are, spaces as +,
/// everything else %XX)
fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_to_look_for() {
        assert_eq!(search_title("Jump - 2015 Remaster"), "Jump");
        assert_eq!(search_title("(I Can't Get No) Satisfaction - Mono"), "(I Can't Get No) Satisfaction");
        assert_eq!(search_title("Don't Stop Believin' (2022 Remaster)"), "Don't Stop Believin'");
        assert_eq!(search_title("Separate Ways (Worlds Apart) [2023 Remaster]"), "Separate Ways (Worlds Apart)");
        assert_eq!(search_title("The Safety Dance - Extended Dance Version"), "The Safety Dance - Extended Dance Version");
        assert_eq!(search_title("On the Road Again - Live"), "On the Road Again - Live");
        assert_eq!(search_title("Take My Breath Away - Love Theme from \"Top Gun\""), "Take My Breath Away");
        assert_eq!(search_title("Danger Zone - From \"Top Gun\" Original Soundtrack"), "Danger Zone");
        assert_eq!(search_title("Surfin' Safari - Mono/Remastered 2001"), "Surfin' Safari");
        assert_eq!(search_title("Der Kommissar - 7\" Version"), "Der Kommissar");
        assert_eq!(search_title("Tighten Up, Pt. 1"), "Tighten Up, Pt. 1");
        assert_eq!(search_title("Gloria (Stereo Version)"), "Gloria");
    }

    #[test]
    fn splits() {
        assert_eq!(split("TOTO - Africa"), Some(("TOTO", "Africa")));
        assert_eq!(split("? & The Mysterians - 96 Tears - Mono"), Some(("? & The Mysterians", "96 Tears - Mono")));
        assert_eq!(split("Just a line"), None);
    }

    #[test]
    fn picks() {
        let e = |id: &str, title: &str, ch: &str| serde_json::json!({"id": id, "title": title, "channel": ch});
        let r = [e("a", "Africa (Live)", "Someone Else"), e("b", "Africa", "TOTO")];
        assert_eq!(best(&r, "TOTO", "Africa", true), Some("b".into()));
        // YouTube Music without who it's by: the first with the title
        let r = [serde_json::json!({"id": "x", "title": "Maneater"}), serde_json::json!({"id": "y", "title": "Maneater"})];
        assert_eq!(best(&r, "Daryl Hall & John Oates", "Maneater", true), Some("x".into()));
        // YouTube: the artist must be there somewhere
        let r = [e("v", "TOTO - Africa (Official HD Video)", "TOTOVEVO"), e("w", "Africa cover", "Bob")];
        assert_eq!(best(&r, "TOTO", "Africa", false), Some("v".into()));
        let r = [e("w", "Africa cover", "Bob")];
        assert_eq!(best(&r, "TOTO", "Africa", false), None);
    }
}
