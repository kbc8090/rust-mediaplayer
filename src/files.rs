//! Files: which ones the player opens, folder listing and sorting for previous / next, playlists.

use super::*;

// ── Folder navigation ─────────────────────────────────────────────────────────
/// Video files in the same folder as `path`, in Explorer-like (natural) order
/// (only files of the same kind: a video steps through videos, a picture through
/// pictures, a song through music)
pub(crate) fn scan_folder(path: &Path, by: SortBy, desc: bool) -> Vec<PathBuf> {
    let Some(dir) = path.parent() else { return vec![path.to_owned()] };
    scan_dir(dir, media_kind(&path.to_string_lossy()), by, desc)
}

/// The files in folder `dir` that play, of `kind` (any kind: None), sorted
pub(crate) fn scan_dir(dir: &Path, kind: Option<MediaKind>, by: SortBy, desc: bool) -> Vec<PathBuf> {
    // Windows hands over each file's type, size and dates with the folder listing
    // itself, so no file is opened one by one here (that took a while for a big
    // folder on an old hard drive). Other files are skipped by name first.
    let files: Vec<(PathBuf, std::fs::Metadata)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| {
                    let p = e.path();
                    let s = p.to_string_lossy();
                    let k = media_kind(&s);
                    if k.is_none() || (kind.is_some() && k != kind) || a_macs_own(&s) {
                        return None;
                    }
                    let md = match e.metadata() {
                        Ok(m) if !m.file_type().is_symlink() => Some(m),
                        // (a link: what it points to)
                        _ => std::fs::metadata(&p).ok(),
                    };
                    md.filter(|m| m.is_file()).map(|m| (p, m))
                })
                .collect()
        })
        .unwrap_or_default();
    sort_files(files, by, desc)
}

/// What a Mac leaves beside a file, with that file's name and ending but nothing in it
/// that plays: "._Song.mp3" (on USB sticks and network drives), in a zip under __MACOSX
fn a_macs_own(path: &str) -> bool {
    let mut parts = path.rsplit(['/', '\\']);
    parts.next().is_some_and(|name| name.starts_with("._")) || parts.any(|folder| folder == "__MACOSX")
}

/// What a folder dropped on the window plays: a playlist file in it (the first
/// by name, if several), else its songs, else whatever in it plays (videos,
/// pictures), in the order previous / next go (`by`, `desc`). Not its subfolders.
pub(crate) enum FolderPlan {
    Playlist(PathBuf),
    Files(Vec<PathBuf>),
    Nothing,
}

pub(crate) fn folder_plan(dir: &Path, by: SortBy, desc: bool) -> FolderPlan {
    let is_list = |p: &Path| is_playlist_file(&p.to_string_lossy()) && !a_macs_own(&p.to_string_lossy());
    let lists: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| is_list(p) && p.is_file()).collect())
        .unwrap_or_default();
    if let Some(list) = sort_by_name(lists).into_iter().next() {
        return FolderPlan::Playlist(list);
    }
    let files = folder_files(dir, by, desc);
    if files.is_empty() { FolderPlan::Nothing } else { FolderPlan::Files(files) }
}

/// What opening a playlist file or a folder plays: what to call it (its playlist
/// file, or the folder), and the entries. Nothing in it: none.
pub(crate) type FoundList = (PathBuf, Vec<PlaylistEntry>);

/// Read a playlist file, or a folder: its playlist file (else, or when nothing in
/// that is there any more, its songs, else whatever in it plays). For another
/// thread: a long playlist asks the disk about each of its files.
pub(crate) fn read_list(path: &Path, by: SortBy, desc: bool) -> FoundList {
    if !path.is_dir() {
        return (path.to_path_buf(), read_playlist(path));
    }
    let files = match folder_plan(path, by, desc) {
        FolderPlan::Playlist(list) => {
            let entries = read_playlist(&list);
            if !entries.is_empty() {
                return (list, entries);
            }
            folder_files(path, by, desc)
        }
        FolderPlan::Files(files) => files,
        FolderPlan::Nothing => Vec::new(),
    };
    (path.to_path_buf(), files.into_iter().map(|path| PlaylistEntry { path, title: None, secs: None }).collect())
}

/// Up to this many pictures next to songs or videos are covers, posters and scans
/// (cover.jpg, back.jpg…), not something to play
const COVERS: usize = 5;

/// A folder's songs, else whatever in it plays
fn folder_files(dir: &Path, by: SortBy, desc: bool) -> Vec<PathBuf> {
    let songs = scan_dir(dir, Some(MediaKind::Music), by, desc);
    if !songs.is_empty() {
        return songs;
    }
    let mut files = scan_dir(dir, None, by, desc);
    // (a picture never ends: the videos after a poster never came)
    let picture = |p: &PathBuf| media_kind(&p.to_string_lossy()) == Some(MediaKind::Image);
    let pictures = files.iter().filter(|p| picture(p)).count();
    if pictures <= COVERS && pictures < files.len() {
        files.retain(|p| !picture(p));
    }
    files
}

/// Where the file that's open (`path`) is among its folder's `files`. Windows opens a
/// file whatever capitals its name is given in (typed, or by another program): then
/// it's not the same name letter for letter, and previous / next were gone.
pub(crate) fn place_of(files: &[PathBuf], path: &str) -> Option<usize> {
    let open = Path::new(path);
    files.iter().position(|p| p == open).or_else(|| {
        let plain = |p: &str| p.replace('/', "\\").to_lowercase();
        let open = plain(path);
        files.iter().position(|p| plain(&p.to_string_lossy()) == open)
    })
}

/// Sort like Explorer: by name (natural order), date or size; ties go by name
fn sort_files(files: Vec<(PathBuf, std::fs::Metadata)>, by: SortBy, desc: bool) -> Vec<PathBuf> {
    let name = |p: &Path| p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let since = |t: std::io::Result<std::time::SystemTime>| {
        t.ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos())
    };
    let key = |md: &std::fs::Metadata| -> u128 {
        match by {
            SortBy::Name => 0,
            SortBy::Modified => since(md.modified()),
            SortBy::Created => since(md.created()),
            SortBy::Size => md.len() as u128,
        }
    };
    let mut out: Vec<PathBuf> = in_order(files, |(p, md)| (key(md), name(p))).into_iter().map(|(p, _)| p).collect();
    if desc {
        out.reverse();
    }
    out
}

/// Files in the order Explorer shows their names in
pub(crate) fn sort_by_name(files: Vec<PathBuf>) -> Vec<PathBuf> {
    in_order(files, |p| (0, p.file_name().unwrap_or_default().to_string_lossy().into_owned()))
}

/// `items` in Explorer's order: by the number `key` gives (a date, a size; the same one
/// for all: none), then by the name. By Windows' own comparison, which knows where
/// "_" and "é" go. (Kept from closing the player: Rust's sorting panics if a comparison
/// contradicts itself, and Windows' has been known to, with hyphens. Then by ours.)
fn in_order<T>(items: impl IntoIterator<Item = T>, key: impl Fn(&T) -> (u128, String)) -> Vec<T> {
    // (each name worked out once, not again on every comparison)
    let mut keyed: Vec<(u128, String, Vec<u16>, T)> = items
        .into_iter()
        .map(|t| {
            let (number, name) = key(&t);
            let wide = taskbar::wide(&name);
            (number, name, wide, t)
        })
        .collect();
    let windows = |a: &[u16], b: &[u16]| unsafe { StrCmpLogicalW(a.as_ptr(), b.as_ptr()) }.cmp(&0);
    let sorted = visualizer::guarded(|| keyed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| windows(&a.2, &b.2))));
    if sorted.is_none() {
        keyed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| natural_cmp(&a.1, &b.1)));
    }
    keyed.into_iter().map(|(_, _, _, t)| t).collect()
}

#[link(name = "shlwapi")]
unsafe extern "system" {
    fn StrCmpLogicalW(a: *const u16, b: *const u16) -> i32;
}

/// Case-insensitive compare where digit runs compare by value ("2" < "10"),
/// nearly like Windows Explorer (see `in_order`)
fn natural_cmp(sa: &str, sb: &str) -> Ordering {
    let (a, b) = (sa.as_bytes(), sb.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            // Numbers by value, read in place: leading zeros skipped, then the
            // longer number is bigger, then digit by digit
            let (si, sj) = (i, j);
            while i < a.len() && a[i].is_ascii_digit() { i += 1; }
            while j < b.len() && b[j].is_ascii_digit() { j += 1; }
            let da = &a[si..i];
            let db = &b[sj..j];
            let da = &da[da.iter().take_while(|&&c| c == b'0').count()..];
            let db = &db[db.iter().take_while(|&&c| c == b'0').count()..];
            let o = da.len().cmp(&db.len()).then_with(|| da.cmp(db));
            if o != Ordering::Equal {
                return o;
            }
        } else if a[i].is_ascii() && b[j].is_ascii() {
            let o = a[i].to_ascii_lowercase().cmp(&b[j].to_ascii_lowercase());
            if o != Ordering::Equal {
                return o;
            }
            i += 1;
            j += 1;
        } else {
            // (a character outside ASCII on either side: compared as characters,
            // lower-cased, as before)
            let x = sa.get(i..).and_then(|s| s.chars().next());
            let y = sb.get(j..).and_then(|s| s.chars().next());
            let (Some(x), Some(y)) = (x, y) else { return a[i..].cmp(&b[j..]) };
            let o = x.to_lowercase().cmp(y.to_lowercase());
            if o != Ordering::Equal {
                return o;
            }
            i += x.len_utf8();
            j += y.len_utf8();
        }
    }
    (a.len() - i).cmp(&(b.len() - j)).then(Ordering::Equal)
}

// ── File types ────────────────────────────────────────────────────────────────
/// Files mpv plays, by kind (drag-and-drop, the Open dialog, previous / next)
pub(crate) const VIDEO_EXTS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "ts", "m2ts", "mts", "mpg", "mpeg", "3gp", "ogv",
];

pub(crate) const MUSIC_EXTS: &[&str] = &[
    "mp3", "flac", "wav", "m4a", "aac", "ogg", "oga", "opus", "wma", "alac", "aiff", "aif", "ape", "wv", "mka",
];

pub(crate) const IMAGE_EXTS: &[&str] = &[
    "jpg", "jpeg", "jfif", "jpe", "png", "gif", "webp", "avif", "bmp", "tif", "tiff", "jxl", "heic", "heif", "hif",
];

pub(crate) const PLAYLIST_EXTS: &[&str] = &["m3u", "m3u8"];

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MediaKind {
    Video,
    Music,
    Image,
}

pub(crate) fn media_kind(path: &str) -> Option<MediaKind> {
    if has_ext(path, VIDEO_EXTS) {
        Some(MediaKind::Video)
    } else if has_ext(path, MUSIC_EXTS) {
        Some(MediaKind::Music)
    } else if has_ext(path, IMAGE_EXTS) {
        Some(MediaKind::Image)
    } else {
        None
    }
}

pub(crate) fn is_playlist_file(path: &str) -> bool {
    has_ext(path, PLAYLIST_EXTS)
}

/// The entries of an .m3u / .m3u8 playlist that exist (or are web addresses),
/// in order. Relative paths are relative to the playlist's folder.
/// An .m3u8 can also be one video in pieces of a few seconds, or in several qualities
/// (HLS): mpv plays that by itself, so the file is its own only entry.
pub(crate) fn read_playlist(path: &Path) -> Vec<PlaylistEntry> {
    let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
    let text = playlist_text(&bytes);
    if text.lines().any(|l| l.starts_with("#EXT-X-TARGETDURATION") || l.starts_with("#EXT-X-STREAM-INF")) {
        return vec![PlaylistEntry { path: path.to_path_buf(), title: None, secs: None }];
    }
    let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
    // (a file that's there, from the playlist's folder)
    let there = |name: &str| {
        let p = base.join(name.replace('/', "\\"));
        (p.is_file() && !is_playlist_file(name)).then_some(p)
    };
    let mut out = Vec::new();
    // "#EXTINF:243,Artist - Title" describes the entry on the next line
    let mut info: (Option<f64>, Option<String>) = (None, None);
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let (secs, title) = rest.split_once(',').unwrap_or((rest, ""));
            let secs = secs.split_whitespace().next().and_then(|s| s.parse::<f64>().ok()).filter(|s| *s > 0.0);
            let title = title.trim();
            info = (secs, (!title.is_empty()).then(|| title.to_owned()));
            continue;
        }
        let found = if line.starts_with('#') {
            // (a comment, unless it's a song called that: "#41.mp3")
            match is_media_file(line).then(|| there(line)).flatten() {
                Some(song) => Some(song),
                None => continue,
            }
        } else if let Some(file) = file_address(line) {
            there(&file)
        } else if line.contains("://") {
            Some(PathBuf::from(line)) // web address: mpv streams it
        } else {
            // (VLC writes names as in an address: "My%20Song.mp3")
            there(line).or_else(|| line.contains('%').then(|| there(&percent_decode(line))).flatten())
        };
        let (secs, title) = std::mem::take(&mut info);
        out.extend(found.map(|path| PlaylistEntry { path, title, secs }));
    }
    out
}

/// The file a "file://" address is about: on this PC ("file:///C:/a.mp3", also with
/// "localhost" before the third slash), or on another one ("file://nas/music/a.mp3",
/// or with that after more slashes: "\\nas\music\a.mp3"). None: not such an address.
fn file_address(line: &str) -> Option<String> {
    let rest = line.get(..7).filter(|s| s.eq_ignore_ascii_case("file://")).map(|_| &line[7..])?;
    let rest = match rest.get(..10) {
        Some(host) if host.eq_ignore_ascii_case("localhost/") => &rest[9..],
        _ => rest,
    };
    let path = rest.trim_start_matches('/');
    // (one slash more: this PC. A drive's letter straight away: that too)
    let here = rest.len() - path.len() == 1 || path.as_bytes().get(1) == Some(&b':');
    let path = percent_decode(path).replace('/', "\\");
    Some(if here { path } else { format!("\\\\{path}") })
}

/// An entry of a playlist, with what the playlist says about it
pub(crate) struct PlaylistEntry {
    pub(crate) path: PathBuf,
    /// From "#EXTINF:" (often "Artist - Title")
    pub(crate) title: Option<String>,
    pub(crate) secs: Option<f64>,
}

/// .m3u8 (and modern .m3u) files are UTF-8; older .m3u files use the Windows
/// language's code page. (Notepad's "Unicode" is UTF-16, which says so itself.)
pub(crate) fn playlist_text(bytes: &[u8]) -> String {
    let utf_16 = |two: fn([u8; 2]) -> u16| String::from_utf16_lossy(&bytes[2..].chunks_exact(2).map(|b| two([b[0], b[1]])).collect::<Vec<_>>());
    match bytes {
        [0xFF, 0xFE, ..] => return utf_16(u16::from_le_bytes),
        [0xFE, 0xFF, ..] => return utf_16(u16::from_be_bytes),
        _ => {}
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_owned();
    }
    unsafe {
        let n = MultiByteToWideChar(0 /* CP_ACP */, 0, bytes.as_ptr(), bytes.len() as i32, std::ptr::null_mut(), 0);
        if n > 0 {
            let mut wide = vec![0u16; n as usize];
            MultiByteToWideChar(0, 0, bytes.as_ptr(), bytes.len() as i32, wide.as_mut_ptr(), n);
            return String::from_utf16_lossy(&wide);
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// "My%20Song.mp3" → "My Song.mp3" (for file:// entries)
pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    // (byte by byte: a '%' that isn't followed by two hex digits stays as it is)
    let hex = |c: Option<&u8>| c.and_then(|&c| (c as char).to_digit(16));
    while i < b.len() {
        if let (b'%', Some(h), Some(l)) = (b[i], hex(b.get(i + 1)), hex(b.get(i + 2))) {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn has_ext(path: &str, exts: &[&str]) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// How a HEIC / AVIF grid photo asks to be shown: mirrored left-right first
/// (`mirror`), then turned `turn` degrees clockwise (0, 90, 180, 270)
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) struct GridView {
    pub(crate) turn: i64,
    pub(crate) mirror: bool,
}

/// A HEIC / HEIF / AVIF whose main picture is a grid of tiles (every iPhone
/// photo: 4032×3024 as 48 tiles of 512×512): how it asks to be turned and
/// mirrored (its "irot" / "imir"). None for any other file.
///
/// mpv puts such a grid back together itself, but doesn't turn it: FFmpeg
/// hands over the turn with the grid as a whole, where mpv doesn't look, so an
/// upright photo showed on its side. Nor does mpv's own turning (video-rotate)
/// reach it: that turns each tile, and the step joining them drops it. So for
/// these the player turns the joined picture in the video filters (see
/// Adjust::vf_chain), like mirroring.
fn heif_grid_turn(f: &mut std::fs::File) -> Option<GridView> {
    heif_meta_grid_turn(&heif_meta(f)?)
}

/// The top-level boxes of an MP4-like file (HEIC, AVIF, JPEG XL): the first one called
/// `name`, where its contents start and how long they are
fn find_box(f: &mut std::fs::File, name: &[u8; 4]) -> Option<(u64, u64)> {
    use std::io::{Read, Seek, SeekFrom};
    let len = f.metadata().ok()?.len();
    let mut at = 0u64;
    loop {
        if at + 8 > len {
            return None;
        }
        f.seek(SeekFrom::Start(at)).ok()?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let mut size = u32::from_be_bytes(h[..4].try_into().ok()?) as u64;
        let mut head = 8;
        if size == 1 {
            f.read_exact(&mut h[8..16]).ok()?;
            size = u64::from_be_bytes(h[8..16].try_into().ok()?);
            head = 16;
        } else if size == 0 {
            size = len - at;
        }
        if size < head || size > len - at {
            return None;
        }
        if &h[4..8] == name {
            return Some((at + head, size - head));
        }
        at += size;
    }
}

/// A HEIC's or AVIF's "meta" box: what's in the file (at its start in phone photos; a
/// few kB in practice, anything huge isn't what's wanted)
fn heif_meta(f: &mut std::fs::File) -> Option<Vec<u8>> {
    let (at, len) = find_box(f, b"meta")?;
    if len > 4 << 20 {
        return None;
    }
    read_at(f, at, len as usize)
}

/// `len` bytes of the file from `at` on
fn read_at(f: &mut std::fs::File, at: u64, len: usize) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    f.seek(SeekFrom::Start(at)).ok()?;
    let mut b = vec![0u8; len];
    f.read_exact(&mut b).ok()?;
    Some(b)
}

type Boxes = Vec<([u8; 4], std::ops::Range<usize>)>;

/// The boxes in `b` (each: type, where its contents are)
fn boxes(b: &[u8]) -> Boxes {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 8 <= b.len() {
        let size = u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
        if size < 8 || i + size > b.len() {
            break;
        }
        out.push(([b[i + 4], b[i + 5], b[i + 6], b[i + 7]], i + 8..i + size));
        i += size;
    }
    out
}

/// The items a "meta" box lists: each one's number and type
fn heif_items(iinf: &[u8]) -> Option<Vec<(u32, [u8; 4])>> {
    let list = iinf.get(if iinf.first()? == &0 { 6 } else { 8 }..)?;
    let item = |e: &[u8]| {
        let (id, ty_at) = match e.first()? {
            2 => (u16::from_be_bytes(e.get(4..6)?.try_into().ok()?) as u32, 8),
            3 => (u32::from_be_bytes(e.get(4..8)?.try_into().ok()?), 10),
            _ => return None,
        };
        Some((id, e.get(ty_at..ty_at + 4)?.try_into().ok()?))
    };
    Some(boxes(list).into_iter().filter(|(t, _)| t == b"infe").filter_map(|(_, r)| item(&list[r])).collect())
}

/// heif_grid_turn, from the "meta" box's contents
fn heif_meta_grid_turn(meta: &[u8]) -> Option<GridView> {
    let be16 = |b: &[u8], i: usize| -> Option<u32> { Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?) as u32) };
    let be32 = |b: &[u8], i: usize| -> Option<u32> { Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?)) };
    // (meta is a "full box": 4 bytes of version and flags first)
    let top = boxes(meta.get(4..)?);
    let find = |list: &Boxes, name: &[u8; 4]| list.iter().find(|(t, _)| t == name).map(|(_, r)| r.clone());
    let off = |r: std::ops::Range<usize>| r.start + 4..r.end + 4;

    // The main picture's item number
    let pitm = &meta[off(find(&top, b"pitm")?)];
    let primary = if pitm.first()? == &0 { be16(pitm, 4)? } else { be32(pitm, 4)? };

    // Its type, from the item list: a grid (or overlay) of tiles?
    let items = heif_items(&meta[off(find(&top, b"iinf")?)])?;
    let kind = items.iter().find(|(id, _)| *id == primary).map(|(_, kind)| kind);
    if !matches!(kind, Some(b"grid" | b"iovl")) {
        return None;
    }

    // Its properties, in the order they apply: "irot" turns it (anticlockwise
    // quarters), "imir" mirrors it (axis 1: left-right, 0: top-bottom, as FFmpeg
    // and libheif read it). Kept as "mirror first, then turn clockwise".
    let iprp_r = off(find(&top, b"iprp")?);
    let iprp = &meta[iprp_r.clone()];
    let inner = boxes(iprp);
    let ipco = find(&inner, b"ipco")?;
    let props = boxes(&iprp[ipco.clone()]);
    let mut view = GridView::default();
    for (t, r) in &inner {
        if t != b"ipma" {
            continue;
        }
        let m = &iprp[r.clone()];
        let (version, flags) = (*m.first()?, be32(m, 0)? & 0xFF_FFFF);
        let count = be32(m, 4)?;
        let mut i = 8;
        for _ in 0..count {
            let id = if version < 1 { be16(m, i)? } else { be32(m, i)? };
            i += if version < 1 { 2 } else { 4 };
            let n = *m.get(i)? as usize;
            i += 1;
            for _ in 0..n {
                let index = if flags & 1 != 0 { be16(m, i)? & 0x7FFF } else { (*m.get(i)? & 0x7F) as u32 };
                i += if flags & 1 != 0 { 2 } else { 1 };
                if id == primary && index > 0 {
                    if let Some((t, r)) = props.get(index as usize - 1) {
                        let first = *iprp[ipco.clone()].get(r.start)?;
                        if t == b"irot" {
                            let quarters = (first & 3) as i64;
                            view.turn = (view.turn + 360 - quarters * 90) % 360;
                        } else if t == b"imir" {
                            // (a mirror after a turn: mirrored first, the turn
                            // the other way; top-bottom is left-right and a half turn)
                            let back = (360 - view.turn) % 360;
                            view.turn = if first & 1 == 1 { back } else { (back + 180) % 360 };
                            view.mirror = !view.mirror;
                        }
                    }
                }
            }
        }
    }
    Some(view)
}

/// What a picture is
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) enum Format {
    Jpeg,
    Png,
    WebP,
    Gif,
    Bmp,
    Tiff,
    Jxl,
    /// HEIC, AVIF, or not known
    #[default]
    Other,
}

/// What the player goes by when it opens a picture (see `look_at`)
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) struct Look {
    /// By its first bytes, not its name: a picture from the web is often something else
    /// than its name says, and a WebP called ".jpg" stood still, a see-through PNG
    /// called that wasn't laid onto grey
    pub(crate) format: Format,
    /// Those bytes said so (else it's only its name's ending)
    pub(crate) sure: bool,
    /// Whether it reaches mpv's drawing with a transparency channel. Not whether it looks
    /// see-through: an all-solid RGBA PNG has the channel all the same, and mpv turns
    /// palette pictures and lossless WebPs into a format with one. In doubt: it may.
    pub(crate) alpha: bool,
    /// A moving WebP or PNG; in doubt: it may be. (Not said of a GIF: mpv knows its
    /// frames either way.)
    pub(crate) moves: bool,
    /// A HEIC / AVIF grid photo's turn (see `heif_grid_turn`)
    pub(crate) grid: Option<GridView>,
}

/// Look at the picture at `path` as it's opened: its first bytes, with one reading of
/// the file for all there is to know. (This is on the way to the first picture on
/// screen: a JPEG costs 32 bytes, one that may be see-through or move 64 KB.) One inside
/// an archive or online isn't read: its name says what it is.
pub(crate) fn look_at(path: &str) -> Look {
    let named = [
        (Format::Jpeg, &JPEG_EXTS[..]),
        (Format::Png, &["png"]),
        (Format::WebP, &["webp"]),
        (Format::Gif, &["gif"]),
        (Format::Bmp, &["bmp"]),
        (Format::Tiff, &["tif", "tiff"]),
        (Format::Jxl, &["jxl"]),
    ]
    .into_iter()
    .find(|(_, exts)| has_ext(path, exts))
    .map_or(Format::Other, |(f, _)| f);
    let by_name = Look {
        format: named,
        alpha: !matches!(named, Format::Jpeg | Format::Other),
        moves: matches!(named, Format::Png | Format::WebP),
        ..Look::default()
    };
    if on_disk(path) { look_inside(path).unwrap_or(by_name) } else { by_name }
}

/// `look_at`, by the file itself. None: can't be read, or it isn't one of these.
fn look_inside(path: &str) -> Option<Look> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = Vec::new();
    (&mut f).take(32).read_to_end(&mut head).ok()?;
    let mut look = Look { sure: true, ..Look::default() };
    if head.get(4..8) == Some(b"ftyp") {
        look.grid = heif_grid_turn(&mut f);
        // (what its name says, if that's something else: not all of these are pictures)
        return look.grid.map(|_| look);
    }
    look.format = match &head[..] {
        [0xFF, 0xD8, ..] => Format::Jpeg,
        [b'G', b'I', b'F', b'8', ..] => Format::Gif,
        [b'B', b'M', ..] => Format::Bmp,
        [b'I', b'I', b'*', 0, ..] | [b'M', b'M', 0, b'*', ..] => Format::Tiff,
        [0xFF, 0x0A, ..] | [_, _, _, _, b'J', b'X', b'L', b' ', ..] => Format::Jxl,
        h if h.starts_with(b"\x89PNG\r\n\x1a\n") => Format::Png,
        h if h.starts_with(b"RIFF") && h.get(8..12) == Some(b"WEBP") => Format::WebP,
        _ => return None,
    };
    if matches!(look.format, Format::Png | Format::WebP | Format::Jxl) {
        head.reserve(64 * 1024);
        (&mut f).take(64 * 1024 - 32).read_to_end(&mut head).ok()?;
    }
    (look.alpha, look.moves) = match look.format {
        Format::Jpeg | Format::Other => (false, false),
        Format::Gif => (true, false),
        Format::Bmp => (bmp_alpha(&head).unwrap_or(true), false),
        Format::Tiff => (tiff_alpha(&mut f).unwrap_or(true), false),
        Format::Jxl => (jxl_alpha(&head).unwrap_or(true), false),
        Format::Png => (png_alpha(&head).unwrap_or(true), png_moves(&head).unwrap_or(true)),
        Format::WebP => (webp_alpha(&head).unwrap_or(true), webp_moves(&head).unwrap_or(true)),
    };
    Some(look)
}

/// A moving PNG has an acTL chunk somewhere before its picture data. None: not a PNG,
/// or that starts further in than `b` reaches.
fn png_moves(b: &[u8]) -> Option<bool> {
    if b.get(..8)? != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut i = 8;
    loop {
        let len = u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize;
        match b.get(i + 4..i + 8)? {
            b"acTL" => return Some(true),
            b"IDAT" => return Some(false),
            _ => i = i.checked_add(12 + len)?,
        }
    }
}

/// A moving WebP says so in its first chunk (VP8X); the plain kinds can't move. None:
/// not a WebP.
fn webp_moves(b: &[u8]) -> Option<bool> {
    if b.get(..4)? != b"RIFF" || b.get(8..12)? != b"WEBP" {
        return None;
    }
    Some(b.get(12..16)? == b"VP8X" && b.get(20)? & 0x02 != 0)
}

/// A PNG's chunks up to its picture data: IHDR's colour type 3, 4 or 6
/// (palette, grey or colour with alpha), or a tRNS chunk (a transparent
/// colour). Only grey (0) and colour (2) without one have no channel. None:
/// not a PNG, or its picture data starts further in than `b` reaches.
fn png_alpha(b: &[u8]) -> Option<bool> {
    if b.len() < 33 || &b[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut i = 8;
    while i + 8 <= b.len() {
        let len = u32::from_be_bytes(b[i..i + 4].try_into().ok()?) as usize;
        match &b[i + 4..i + 8] {
            b"IHDR" => {
                if matches!(*b.get(i + 8 + 9)?, 3 | 4 | 6) {
                    return Some(true);
                }
            }
            b"tRNS" => return Some(true),
            b"IDAT" => return Some(false),
            _ => {}
        }
        i = i.checked_add(12 + len)?;
    }
    None
}

/// A WebP's chunks: only a plain lossy picture ("VP8 ") without an alpha chunk
/// arrives without the channel; lossless ("VP8L") always arrives with one, and
/// so does an animation, or anything flagged as having alpha. None: not
/// understood.
fn webp_alpha(b: &[u8]) -> Option<bool> {
    if b.len() < 20 || &b[0..4] != b"RIFF" || &b[8..12] != b"WEBP" {
        return None;
    }
    let mut i = 12;
    while i + 8 <= b.len() {
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().ok()?) as usize;
        match &b[i..i + 4] {
            b"VP8X" if *b.get(i + 8)? & 0x12 != 0 => return Some(true), // alpha, or animation
            b"VP8 " => return Some(false),
            b"VP8L" | b"ALPH" | b"ANIM" | b"ANMF" => return Some(true),
            _ => {}
        }
        // (chunks are padded to an even length)
        i = i.checked_add(8 + len + (len & 1))?;
    }
    None
}

/// A BMP: 24 or 16 bits per dot have no room for it. (32 can; fewer are a palette.)
/// None: not a BMP.
fn bmp_alpha(b: &[u8]) -> Option<bool> {
    if b.get(..2)? != b"BM" {
        return None;
    }
    // (after the header's own size: 12 in OS/2's old kind, whose numbers are shorter)
    let bits = if b.get(14..18)? == [12, 0, 0, 0] { 24 } else { 28 };
    Some(!matches!(*b.get(bits)?, 16 | 24))
}

/// A TIFF's first picture, by its tags: three colours (or one grey) per dot and
/// nothing more. They can stand anywhere in the file, often after the picture.
/// None: not a TIFF (or a BigTIFF).
fn tiff_alpha(f: &mut std::fs::File) -> Option<bool> {
    use std::io::{Read, Seek, SeekFrom};
    f.seek(SeekFrom::Start(0)).ok()?;
    let mut head = [0u8; 8];
    f.read_exact(&mut head).ok()?;
    let big = match &head[..4] {
        b"II*\0" => false,
        b"MM\0*" => true,
        _ => return None,
    };
    let two = |b: &[u8]| if big { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) };
    let four = |b: &[u8]| {
        let b = [b[0], b[1], b[2], b[3]];
        if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }
    };
    f.seek(SeekFrom::Start(four(&head[4..]) as u64)).ok()?;
    let mut count = [0u8; 2];
    f.read_exact(&mut count).ok()?;
    let mut tags = vec![0u8; two(&count) as usize * 12];
    f.read_exact(&mut tags).ok()?;
    let tag = |id: u16| {
        let t = tags.chunks_exact(12).find(|t| two(t) == id)?;
        // (a short number stands in the first half of its four bytes)
        Some(if two(&t[2..]) == 3 { two(&t[8..]) as u32 } else { four(&t[8..]) })
    };
    let (bits, colours, per_dot) = (tag(258), tag(262)?, tag(277).unwrap_or(1));
    // (2: RGB, 6: like a JPEG's; 0 and 1: grey, which in fewer than 8 bits is read as a
    // palette)
    let plain = matches!((colours, per_dot), (2 | 6, 3)) || matches!((colours, per_dot, bits), (0 | 1, 1, Some(8 | 16)));
    Some(!plain)
}

/// A JPEG XL: whether it has channels besides its colours, which its header counts.
/// None: not a JPEG XL, or one with a small preview in it (rare; not read).
fn jxl_alpha(b: &[u8]) -> Option<bool> {
    // Bare, or in boxes like an MP4's: the picture is in "jxlc", or in parts ("jxlp",
    // each with its number first)
    let picture = if b.starts_with(&[0xFF, 0x0A]) {
        b
    } else {
        if b.get(4..8)? != b"JXL " {
            return None;
        }
        let mut i = 0usize;
        loop {
            let size = u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize;
            match b.get(i + 4..i + 8)? {
                b"jxlc" => break b.get(i + 8..)?,
                b"jxlp" => break b.get(i + 12..)?,
                // (0: to the end of the file; 1: a size too big for these bytes)
                _ if size < 8 => return None,
                _ => i = i.checked_add(size)?,
            }
        }
    };
    if !picture.starts_with(&[0xFF, 0x0A]) {
        return None;
    }
    // Its header is counted in bits, the lowest of each byte first
    let mut at = 16;
    let mut bits = |n: usize| -> Option<u32> {
        let mut v = 0;
        for i in 0..n {
            v |= ((*picture.get(at / 8)? >> (at % 8) & 1) as u32) << i;
            at += 1;
        }
        Some(v)
    };
    // (a number stored in one of four ways: this many bits, after two that say which)
    fn one_of(bits: &mut impl FnMut(usize) -> Option<u32>, ways: [usize; 4]) -> Option<(usize, u32)> {
        let way = bits(2)? as usize;
        Some((way, bits(ways[way])?))
    }
    fn skip_size(bits: &mut impl FnMut(usize) -> Option<u32>) -> Option<()> {
        let small = bits(1)? == 1;
        let side = |bits: &mut dyn FnMut(usize) -> Option<u32>| {
            let n = if small { 5 } else { [9, 13, 18, 30][bits(2)? as usize] };
            bits(n)
        };
        side(bits)?;
        // (its shape, or its other side)
        if bits(3)? == 0 {
            side(bits)?;
        }
        Some(())
    }
    skip_size(&mut bits)?;
    if bits(1)? == 1 {
        return Some(false); // (all as usual: 8 bits, colours only)
    }
    if bits(1)? == 1 {
        bits(3)?; // (its turn)
        if bits(1)? == 1 {
            skip_size(&mut bits)?; // (the size to show it at)
        }
        if bits(1)? == 1 {
            return None; // (a preview)
        }
        if bits(1)? == 1 {
            // (it moves: its speed, how many times, and whether it has time codes)
            one_of(&mut bits, [0, 0, 10, 30])?;
            one_of(&mut bits, [0, 0, 8, 10])?;
            one_of(&mut bits, [0, 3, 16, 32])?;
            bits(1)?;
        }
    }
    let float = bits(1)? == 1;
    one_of(&mut bits, [0, 0, 0, 6])?; // (bits per colour)
    if float {
        bits(4)?;
    }
    bits(1)?;
    // How many more channels: 0, 1, or more
    let (way, _) = one_of(&mut bits, [0, 0, 4, 12])?;
    Some(way != 0)
}

pub(crate) fn is_media_file(path: &str) -> bool {
    media_kind(path).is_some()
}

/// A folder, whatever it's called ("Film.2019.mp4", as downloads often are)
pub(crate) fn is_folder(path: &str) -> bool {
    Path::new(path).is_dir()
}

// ── Archives (.zip, .rar, .7z) ────────────────────────────────────────────────
// mpv plays the files inside an archive without unpacking it to disk, from
// "archive://<the archive's path, %-escaped>|/<path inside>". Seeking is instant
// in files stored as they are (usual for big videos in a RAR); in compressed
// ones mpv has to unpack from the start up to the point, so long jumps there
// take a moment.

pub(crate) const ARCHIVE_EXTS: &[&str] = &["zip", "rar", "7z"];

pub(crate) fn is_archive_file(path: &str) -> bool {
    has_ext(path, ARCHIVE_EXTS) && !is_archive_entry(path)
}

/// A file on this PC's disks: not online, nor inside an archive
pub(crate) fn on_disk(path: &str) -> bool {
    !path.contains("://")
}

/// The address of something on a network, whichever kind: also a camera's or a TV
/// channel's (rtsp://, udp://), which `is_url` leaves to mpv
pub(crate) fn is_address(path: &str) -> bool {
    !on_disk(path) && !is_archive_entry(path)
}

/// The kind a file counts as when opened, for which window placement it gets:
/// a link is a video (whatever its address ends in), anything else by its type
pub(crate) fn opened_kind(path: &str) -> Option<MediaKind> {
    if is_url(path) { Some(MediaKind::Video) } else { media_kind(path) }
}

/// A file inside an archive ("archive://…|/…")
pub(crate) fn is_archive_entry(path: &str) -> bool {
    path.starts_with("archive://")
}

/// The archive a file inside one is in ("C:\…\Album.zip")
pub(crate) fn archive_of(entry: &str) -> Option<String> {
    let escaped = entry.strip_prefix("archive://")?.split('|').next()?;
    // (%XX → that byte; the bytes are UTF-8)
    let b = escaped.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Where a file is inside its archive ("Season 1/Episode 2.mkv")
fn inside_of(entry: &str) -> &str {
    entry.split_once("|/").map_or("", |(_, inside)| inside)
}

/// Each kind of file in an archive, with its files
pub(crate) type KindFiles = Vec<(MediaKind, Vec<String>)>;

/// What's in an archive, as far as playing goes
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Inside {
    /// Still being read (while dragged over the window)
    Looking,
    /// The files to play, in the same order as a folder's: all of one kind
    /// (an album's songs, not also its cover picture)
    Media(Vec<String>),
    /// Several kinds worth playing (305 pictures, 160 videos): each kind's
    /// files, the kind there's most of first. Which plays is asked.
    Mixed(KindFiles),
    /// Nothing the player plays
    Nothing,
    /// Not readable as an archive (damaged, not one, or even its files' names have a
    /// password. Mostly only the files do: then each says so when it doesn't open)
    Unreadable,
}

/// The files in an archive that mpv plays, as mpv names them. None if mpv
/// can't open it as an archive, or it's no longer `wanted` (asked now and then).
fn archive_entries(archive: &str, wanted: impl Fn() -> bool) -> Option<Vec<String>> {
    // mpv itself lists it, so the names are exactly the ones it will look for
    // again when one is played (names that aren't plain ASCII go through a
    // character conversion in mpv that's easier asked than copied). A separate
    // mpv that plays nothing: it starts in a few milliseconds and is gone again.
    let mpv = quiet_mpv()?;
    mpv.command("loadfile", &[archive]).ok()?;
    // Opening an archive turns it into a list of what's in it, and that
    // "file" ends. (An error instead: it didn't open as an archive.)
    // However long that takes: a RAR has no list of its files, the disk goes from one
    // to the next, and one with thousands on an old hard drive was called damaged after
    // 20 seconds.
    while wanted() {
        match mpv.wait_event(0.5) {
            Some(Ok(libmpv2::events::Event::EndFile(_))) => return Some(listed(&mpv)),
            Some(Err(_)) | Some(Ok(libmpv2::events::Event::Shutdown)) => return None,
            _ => {}
        }
    }
    None
}

/// The archive's files, which `mpv` has as its playlist now
fn listed(mpv: &libmpv2::Mpv) -> Vec<String> {
    let count = mpv.get_property::<i64>("playlist-count").unwrap_or(0);
    (0..count.min(100_000))
        .filter_map(|i| mpv.get_property::<String>(&format!("playlist/{i}/filename")).ok())
        .filter(|f| is_archive_entry(f))
        .collect()
}

/// A separate mpv that shows and plays nothing, for looking into files (an
/// archive's list, a playlist entry's length)
fn quiet_mpv() -> Option<libmpv2::Mpv> {
    libmpv2::Mpv::with_initializer(|init| {
        for (k, v) in [
            ("config", "no"),
            ("terminal", "no"),
            ("pause", "yes"),
            ("vo", "null"),
            ("ao", "null"),
            ("vid", "no"),
            ("aid", "no"),
            ("sid", "no"),
            ("ytdl", "no"),
            ("load-scripts", "no"),
            ("osc", "no"),
            ("load-stats-overlay", "no"),
            ("load-osd-console", "no"),
            ("load-auto-profiles", "no"),
            ("load-select", "no"),
            ("load-positioning", "no"),
            ("load-commands", "no"),
            ("load-context-menu", "no"),
            // (no nested archives or playlists inside it)
            ("directory-filter-types", "video,audio,image"),
            // (stays open between files)
            ("idle", "yes"),
            // (not looking beside the file for subtitles, sound or covers)
            ("sub-auto", "no"),
            ("audio-file-auto", "no"),
            ("cover-art-auto", "no"),
        ] {
            let _ = init.set_property(k, v);
        }
        Ok(())
    })
    .ok()
}

/// The quiet mpv for `media_length`
pub(crate) fn length_mpv() -> Option<libmpv2::Mpv> {
    let mpv = quiet_mpv()?;
    crate::mpv_link::add_hook(&mpv, crate::mpv_link::ON_PRELOADED, 0);
    Some(mpv)
}

/// A file's length (and, with `title`, its title tag), as `mpv` (from `length_mpv`)
/// finds them when it opens the file: for the playlist panel's videos, and
/// anything inside an archive (Symphonia reads songs on disk). Gives up after
/// 3 s: a compressed video in a zip with its index at the end means unpacking
/// all of it.
pub(crate) fn media_length(mpv: &libmpv2::Mpv, path: &str, title: bool) -> (Option<String>, Option<f64>) {
    use crate::mpv_link::{hook_reached, leave_hook};
    use libmpv2::events::Event;
    // One before it that took too long, and didn't stop in time either (on a drive
    // waking up): done with first, or what mpv says about that one would be taken for
    // this one's, and so on down the list. Still not done: this one goes without.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let idle = mpv.get_property::<bool>("idle-active").unwrap_or(false);
        // (idle, and nothing left that it said before that)
        match mpv.wait_event(if idle { 0.0 } else { 0.01 }) {
            Some(Ok(event)) => {
                if let Some((_, id)) = hook_reached(&event) {
                    leave_hook(mpv, id);
                }
            }
            Some(Err(_)) => {}
            None if idle => break,
            None if std::time::Instant::now() > until => return (None, None),
            None => {}
        }
    }
    if mpv.command("loadfile", &[path]).is_err() {
        return (None, None);
    }
    // Read where mpv has opened the file and is about to start its decoders. With no
    // picture or sound chosen it starts none, and the file ends there. (Waiting until
    // it counts as opened takes a decoder: for a 4K video, 80 ms of every core, and the
    // video playing dropped frames.)
    let mut found = (None, None);
    let mut until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut stopped = false;
    loop {
        let left = until.saturating_duration_since(std::time::Instant::now()).as_secs_f64();
        if left <= 0.0 {
            if stopped {
                break;
            }
            // Too slow: stopped, and its "ended" waited for
            let _ = mpv.command("stop", &[]);
            until = std::time::Instant::now() + std::time::Duration::from_secs(2);
            stopped = true;
            continue;
        }
        match mpv.wait_event(left.min(0.5)) {
            Some(Ok(Event::EndFile(_))) | Some(Ok(Event::Shutdown)) | Some(Err(_)) => break,
            Some(Ok(event)) => {
                let Some((_, id)) = hook_reached(&event) else { continue };
                let secs = mpv.get_property::<f64>("duration").ok().filter(|s| s.is_finite() && *s > 0.0);
                let name = title
                    .then(|| mpv.get_property::<String>("metadata/by-key/title").ok())
                    .flatten()
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty());
                found = (name, secs);
                leave_hook(mpv, id);
            }
            None => {}
        }
    }
    found
}

/// What there is to play in an archive (reads it: run it on another thread, for as
/// long as it's `wanted`)
pub(crate) fn archive_media(archive: &str, wanted: impl Fn() -> bool) -> Inside {
    let Some(entries) = archive_entries(archive, wanted) else { return Inside::Unreadable };
    let mut kinds: KindFiles = [MediaKind::Video, MediaKind::Music, MediaKind::Image]
        .into_iter()
        .map(|k| {
            let files = entries.iter().filter(|e| media_kind(e) == Some(k) && !a_macs_own(inside_of(e))).cloned();
            // (in the same order as a folder's files)
            (k, in_order(files, |e| (0, inside_of(e).to_owned())))
        })
        .filter(|(_, files)| !files.is_empty())
        .collect();
    // (a few pictures next to songs or videos: not something to choose to play)
    if kinds.iter().any(|(k, _)| *k != MediaKind::Image) {
        kinds.retain(|(k, files)| *k != MediaKind::Image || files.len() > COVERS);
    }
    kinds.sort_by_key(|(_, files)| std::cmp::Reverse(files.len()));
    match kinds.len() {
        0 => Inside::Nothing,
        1 => Inside::Media(kinds.remove(0).1),
        _ => Inside::Mixed(kinds),
    }
}

/// A file in the temporary folder (where Explorer copies a file out of a zip
/// it shows, when it's double-clicked or dragged out): its name there
pub(crate) fn temp_copy_name(path: &str) -> Option<String> {
    let temp = std::env::temp_dir().to_string_lossy().trim_end_matches('\\').to_lowercase();
    let lower = path.to_lowercase();
    // (TEMP itself, or any …\Temp\ folder: the path may be the short 8.3 form)
    let in_temp = lower.strip_prefix(&temp).is_some_and(|r| r.starts_with('\\')) || lower.contains("\\temp\\");
    let name = path.rsplit('\\').next().filter(|n| !n.is_empty())?;
    in_temp.then(|| name.to_owned())
}

/// The path with every letter shown as x and every digit as 9 (for error
/// messages: its shape, without the names)
pub(crate) fn path_shape(path: &str) -> String {
    let temp = std::env::temp_dir().to_string_lossy().trim_end_matches('\\').to_owned();
    let (head, rest) = match path.get(..temp.len()) {
        Some(h) if h.eq_ignore_ascii_case(&temp) => ("%TEMP%", &path[temp.len()..]),
        _ => ("", path),
    };
    let rest: String = rest
        .chars()
        .map(|c| if c.is_alphabetic() { 'x' } else if c.is_numeric() { '9' } else { c })
        .collect();
    format!("{head}{rest}")
}

/// The same file name, give or take letter case, from Explorer and from mpv
/// (whose names show "?" for letters it couldn't convert)
/// (Both lower-cased already: see lower_chars.)
fn same_name_lowered(a: &[char], b: &[char]) -> bool {
    a == b || (a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y || *y == '?'))
}

/// A name's characters, lower-cased (see same_name_lowered)
fn lower_chars(name: &str) -> Vec<char> {
    name.chars().flat_map(char::to_lowercase).collect()
}

/// A file Explorer copied out of a zip (see `temp_copy_name`) and the rest
/// of that folder of the zip, as a playlist: the files of the same kind, by
/// name, the copy itself (which plays at once, and seeks fastest) in its
/// place among them. Err: why the zip or its Explorer window couldn't be
/// found. (Asks Explorer and reads the zip: run it on another thread.)
pub(crate) fn explorer_zip_playlist(copy: &str, wanted: impl Fn() -> bool) -> Result<(String, Vec<String>, usize), String> {
    // (only the file's name is used from the copy: how Windows names the
    // folder it copies to varies, and it may leave out the folders of the zip)
    let name = temp_copy_name(copy).ok_or_else(|| format!("not in the temporary folder: {}", path_shape(copy)))?;
    let (clicked, items) = taskbar::explorer_zip_folder(name)?;
    // "C:\Downloads\Videos.zip\Season 1\Ep 2.mkv" → the zip, "C:\Downloads\Videos.zip"
    // (the first "….zip" along it that's a file: a folder could have such a name)
    let chars: Vec<char> = clicked.chars().collect();
    let keep = (4..chars.len())
        .filter(|&k| chars[k] == '\\' && chars[k - 4..k].iter().collect::<String>().eq_ignore_ascii_case(".zip"))
        .find(|&k| Path::new(&chars[..k].iter().collect::<String>()).is_file())
        .ok_or_else(|| format!("couldn't find the zip along {}", path_shape(&clicked)))?;
    let archive: String = chars[..keep].iter().collect();
    let zip = Path::new(&archive).file_name().map_or_else(|| archive.clone(), |n| n.to_string_lossy().into_owned());
    let kind = media_kind(copy).ok_or("not a media file")?;
    let listed = archive_entries(&archive, wanted).ok_or_else(|| format!("mpv couldn't read {}", path_shape(&archive)))?;
    // (each with its name, to sort by: Explorer hands a zip's files over in the
    // zip's own order, not the one it shows)
    let mut found: Vec<(String, String)> = Vec::new();
    // (mpv's names lower-cased once, and looked up by name: comparing every
    // file in the window with every file in the zip, lower-casing both each
    // time, took a big zip a second or more)
    let lowered: Vec<Vec<char>> = listed.iter().map(|e| lower_chars(inside_of(e))).collect();
    let by_name: std::collections::HashMap<&[char], usize> = lowered.iter().enumerate().rev().map(|(i, n)| (n.as_slice(), i)).collect();
    for item in &items {
        // (only what's in that zip's folder: its path inside the zip, / between folders)
        if item.chars().count() <= keep + 1 || media_kind(item) != Some(kind) {
            continue;
        }
        let rel: String = item.chars().skip(keep + 1).collect::<String>().replace('\\', "/");
        if *item == clicked {
            found.push((rel, copy.to_owned()));
        } else {
            let want = lower_chars(&rel);
            let hit = by_name.get(want.as_slice()).copied().or_else(|| lowered.iter().position(|n| same_name_lowered(&want, n)));
            if let Some(i) = hit {
                found.push((rel, listed[i].clone()));
            }
        }
    }
    // By name, in natural order (Ep 2 before Ep 10), as a zip's files usually are
    let found = in_order(found, |f| (0, f.0.clone()));
    let at = found.iter().position(|(_, f)| f == copy).ok_or("lost the clicked file")?;
    let files: Vec<String> = found.into_iter().map(|(_, f)| f).collect();
    if files.len() > 1 {
        Ok((zip, files, at))
    } else {
        Err(format!(
            "only the clicked file matched: {} in the window, mpv listed {} (first: {})",
            items.len(),
            listed.len(),
            listed.first().map_or_else(|| "none".to_owned(), |e| path_shape(inside_of(e)))
        ))
    }
}

// ── Photo details (EXIF) ──────────────────────────────────────────────────────
/// What a photo's EXIF says about how it was taken (the Tab overlay)
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PhotoDetails {
    pub(crate) camera: Option<String>,
    pub(crate) lens: Option<String>,
    /// "1 May 2024, 14:03"
    pub(crate) taken: Option<String>,
    /// "1/120 s · f/1.8 · ISO 64"
    pub(crate) exposure: Option<String>,
    /// "6.9 mm (26 mm equiv.)"
    pub(crate) focal: Option<String>,
    /// Where it was taken is saved in it (GPS)
    pub(crate) gps: bool,
}

impl PhotoDetails {
    pub(crate) fn is_empty(&self) -> bool {
        *self == PhotoDetails::default()
    }
}

/// A photo's EXIF details, a little TIFF file inside it: where that is depends on what
/// kind of file it is. Reads only as much as it takes.
pub(crate) fn photo_details(path: &str) -> Option<PhotoDetails> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = Vec::new();
    (&mut f).take(12).read_to_end(&mut head).ok()?;
    if is_tiff(&head) {
        // (a TIFF's own, which mostly stand after the picture: where its start says)
        return Some(parse_exif(from_file(f, 0)));
    }
    let boxed = match (&head[..], head.get(4..8)) {
        ([0xFF, 0x0A, ..], _) => return None, // (a bare JPEG XL has no room for them)
        (_, Some(b"JXL ")) => Some(find_box(&mut f, b"Exif")?),
        (_, Some(b"ftyp")) => Some(heif_exif(&mut f)?),
        _ => None,
    };
    if let Some((at, len)) = boxed {
        // (a few bytes that say how much further the TIFF starts, sometimes "Exif\0\0")
        let start = read_at(&mut f, at, len.min(64) as usize)?;
        let skip = (0..start.len()).find(|&i| is_tiff(&start[i..]))?;
        return Some(parse_exif(from_file(f, at + skip as u64)));
    }
    f.seek(SeekFrom::Start(0)).ok()?;
    let mut data = Vec::new();
    let mut chunk = vec![0_u8; 1 << 20];
    // (in 1 MB steps, up to 32 MB: a PNG can keep it after the picture)
    while data.len() < 32 << 20 {
        let n = f.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        // (only what's new is searched, from a little before it, for a marker
        // split between two reads: searching it all again each time read the
        // first megabytes over and over, in a file without EXIF up to 32 times)
        let from = data.len().saturating_sub(16);
        data.extend_from_slice(&chunk[..n]);
        if let Some(at) = find_tiff(&data, from) {
            return Some(parse_exif(from_file(f, at as u64)));
        }
    }
    None
}

fn is_tiff(b: &[u8]) -> bool {
    b.starts_with(b"II*\0") || b.starts_with(b"MM\0*")
}

/// Bytes of the TIFF that starts at `start` in the file, by their place in it: read
/// 64 KB at a time (its tags stand together, seldom all in one place)
fn from_file(mut f: std::fs::File, start: u64) -> impl FnMut(usize, usize) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    const PART: usize = 64 << 10;
    let (mut from, mut part) = (0, Vec::new());
    move |at, len| {
        if len > PART {
            return None; // (no camera's name is that long)
        }
        if at < from || at + len > from + part.len() {
            (from, part) = (at, Vec::new());
            f.seek(SeekFrom::Start(start + at as u64)).ok()?;
            (&mut f).take(PART as u64).read_to_end(&mut part).ok()?;
        }
        part.get(at - from..at - from + len).map(<[u8]>::to_vec)
    }
}

/// Where a HEIC or AVIF has its photo details, and how long they are: an item of its
/// own, in the list of where each one is ("iloc")
fn heif_exif(f: &mut std::fs::File) -> Option<(u64, u64)> {
    let meta = heif_meta(f)?;
    let meta = meta.get(4..)?;
    let top = boxes(meta);
    let find = |name: &[u8; 4]| top.iter().find(|(t, _)| t == name).map(|(_, r)| &meta[r.clone()]);
    let exif = heif_items(find(b"iinf")?)?.into_iter().find(|(_, kind)| kind == b"Exif")?.0;
    let iloc = find(b"iloc")?;
    let mut i = 4;
    // (numbers of 0 to 8 bytes: how many, its start says)
    let mut number = |n: usize| -> Option<u64> {
        let b = iloc.get(i..i + n)?;
        i += n;
        Some(b.iter().fold(0, |v, b| v << 8 | *b as u64))
    };
    let version = *iloc.first()?;
    let sizes = number(2)? as usize;
    let (offset, length, base, index) = (sizes >> 12, sizes >> 8 & 15, sizes >> 4 & 15, if version == 0 { 0 } else { sizes & 15 });
    for _ in 0..number(if version < 2 { 2 } else { 4 })? {
        let id = number(if version < 2 { 2 } else { 4 })? as u32;
        // (0: a place in the file. The other ways aren't used for these)
        let way = if version == 0 { 0 } else { number(2)? & 15 };
        number(2)?;
        let start = number(base)?;
        for part in 0..number(2)? {
            number(index)?;
            let (at, len) = (number(offset)?, number(length)?);
            if id == exif && part == 0 {
                return (way == 0).then_some((start.checked_add(at)?, len));
            }
        }
    }
    None
}

/// Where the EXIF (a little TIFF file) starts: after "Exif\0\0" (JPEG); in a PNG's
/// eXIf or a WebP's EXIF chunk
fn find_tiff(d: &[u8], start: usize) -> Option<usize> {
    let tiff = |at: usize| d.get(at..).is_some_and(is_tiff);
    // (WebP's "EXIF" chunk: its 4-byte size, then the TIFF, sometimes after "Exif\0\0")
    for (marker, skip) in [(&b"Exif\0\0"[..], 0), (&b"eXIf"[..], 0), (&b"EXIF"[..], 4)] {
        let mut from = start;
        while let Some(i) = d[from..].windows(marker.len()).position(|w| w == marker) {
            let at = from + i + marker.len() + skip;
            if tiff(at) {
                return Some(at);
            }
            from = from + i + 1;
        }
    }
    None
}

/// The details out of EXIF (a TIFF structure: directories of tagged values), whose
/// bytes `read` gives (from where, how many)
fn parse_exif(read: impl FnMut(usize, usize) -> Option<Vec<u8>>) -> PhotoDetails {
    let read = RefCell::new(read);
    let bytes = |at: usize, len: usize| (read.borrow_mut())(at, len);
    let le = bytes(0, 2).is_some_and(|b| b == b"II");
    let u16_at = |o: usize| bytes(o, 2).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    let u32_at = |o: usize| {
        bytes(o, 4).map(|b| {
            let b = [b[0], b[1], b[2], b[3]];
            if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }
        })
    };
    // A directory's entries: tag → (type, count, where its value is)
    let dir = |at: usize| -> Vec<(u16, u16, u32, usize)> {
        let Some(n) = u16_at(at) else { return Vec::new() };
        (0..n.min(512) as usize)
            .filter_map(|i| {
                let e = at + 2 + i * 12;
                let (tag, kind, count) = (u16_at(e)?, u16_at(e + 2)?, u32_at(e + 4)?);
                let size = match kind {
                    3 | 8 => 2,
                    4 | 9 | 11 => 4,
                    5 | 10 | 12 => 8,
                    _ => 1,
                } * count as usize;
                // (4 bytes or less: right there; more: where the entry points)
                let value = if size <= 4 { e + 8 } else { u32_at(e + 8)? as usize };
                Some((tag, kind, count, value))
            })
            .collect()
    };
    let find = |d: &[(u16, u16, u32, usize)], tag: u16| d.iter().find(|e| e.0 == tag).copied();
    let text = |e: Option<(u16, u16, u32, usize)>| {
        let (_, _, count, at) = e?;
        let raw = bytes(at, count as usize)?;
        let s = String::from_utf8_lossy(&raw).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_owned();
        (!s.is_empty()).then_some(s)
    };
    let number = |e: Option<(u16, u16, u32, usize)>| -> Option<f64> {
        let (_, kind, _, at) = e?;
        match kind {
            3 => u16_at(at).map(f64::from),
            4 => u32_at(at).map(f64::from),
            5 | 10 => {
                let (n, d) = (u32_at(at)?, u32_at(at + 4)?);
                let (n, d) = if kind == 10 { (n as i32 as f64, d as i32 as f64) } else { (n as f64, d as f64) };
                (d != 0.0).then(|| n / d)
            }
            _ => None,
        }
    };
    let Some(first) = u32_at(4) else { return PhotoDetails::default() };
    let ifd0 = dir(first as usize);
    let exif = find(&ifd0, 0x8769).and_then(|e| u32_at(e.3)).map_or_else(Vec::new, |o| dir(o as usize));
    // (its latitude and longitude: many cameras write only this part's version number,
    // and 0/0 for a place they don't know)
    let place = find(&ifd0, 0x8825).and_then(|e| u32_at(e.3)).map_or_else(Vec::new, |o| dir(o as usize));
    let gps = [2, 4].iter().all(|&tag| number(find(&place, tag)).is_some());

    // Camera: make and model ("Apple iPhone 15 Pro"; the make once, if the model has it)
    // ("NIKON CORPORATION" + "NIKON D850" → "NIKON D850")
    let camera = match (text(find(&ifd0, 0x010F)), text(find(&ifd0, 0x0110))) {
        (Some(make), Some(model)) => {
            let brand = make.split_whitespace().next().unwrap_or("").to_lowercase();
            Some(if !brand.is_empty() && model.to_lowercase().starts_with(&brand) { model } else { format!("{make} {model}") })
        }
        (make, model) => make.or(model),
    };
    // Taken: "2024:05:01 14:03:22" → "1 May 2024, 14:03". (Or scanned. Not the date 0x0132:
    // that's when it was last saved, by a photo editor for one)
    let taken = text(find(&exif, 0x9003)).or_else(|| text(find(&exif, 0x9004))).map(|s| {
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let n: Vec<u32> = s.split([':', ' ']).filter_map(|p| p.parse().ok()).collect();
        match n.as_slice() {
            [y, mo, d, h, mi, ..] if (1..=12).contains(mo) => format!("{d} {} {y}, {h:02}:{mi:02}", MONTHS[*mo as usize - 1]),
            _ => s,
        }
    });
    // Exposure: "1/120 s · f/1.8 · ISO 64"
    let trim = |x: f64, places: usize| {
        let s = format!("{x:.places$}");
        if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_owned() } else { s }
    };
    let mut parts = Vec::new();
    if let Some(t) = number(find(&exif, 0x829A)).filter(|t| *t > 0.0) {
        parts.push(if t < 0.5 { format!("1/{:.0} s", 1.0 / t) } else { format!("{} s", trim(t, 1)) });
    }
    if let Some(f) = number(find(&exif, 0x829D)).filter(|f| *f > 0.0) {
        parts.push(format!("f/{}", trim(f, 1)));
    }
    if let Some(iso) = number(find(&exif, 0x8827)).filter(|i| *i > 0.0) {
        parts.push(format!("ISO {iso:.0}"));
    }
    let exposure = (!parts.is_empty()).then(|| parts.join("  \u{b7}  "));
    // Focal length: "6.9 mm (26 mm equiv.)"
    let focal = number(find(&exif, 0x920A)).filter(|f| *f > 0.0).map(|f| {
        match number(find(&exif, 0xA405)).filter(|e| *e > 0.0 && (*e - f).abs() > 0.5) {
            Some(e) => format!("{} mm ({e:.0} mm equiv.)", trim(f, 1)),
            None => format!("{} mm", trim(f, 1)),
        }
    });
    PhotoDetails { camera, lens: text(find(&exif, 0xA434)), taken, exposure, focal, gps }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file's length and title, without a decoder being started for them: for a 4K
    /// video those took the processor from the one playing. (The real mpv, by its log.)
    #[test]
    fn a_length_needs_no_decoder() {
        // (2 seconds of silence, called "Quiet")
        let mut wav = b"RIFF\xA2\x3E\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1F\0\0\x40\x1F\0\0\x01\0\x08\0".to_vec();
        wav.extend_from_slice(b"LIST\x12\0\0\0INFOINAM\x06\0\0\0Quiet\0data\x80\x3E\0\0");
        wav.resize(wav.len() + 16000, 0x80);
        let temp = |name: &str| std::env::temp_dir().join(format!("rmp-length-{}-{name}", std::process::id())).to_string_lossy().into_owned();
        let (song, gone, log) = (temp("a.wav"), temp("gone.wav"), temp("log.txt"));
        std::fs::write(&song, wav).unwrap();
        let mpv = length_mpv().unwrap();
        mpv.set_property("log-file", log.as_str()).unwrap();
        for _ in 0..3 {
            assert_eq!(media_length(&mpv, &song, true), (Some("Quiet".to_owned()), Some(2.0)));
            assert_eq!(media_length(&mpv, &gone, true), (None, None));
        }
        assert_eq!(media_length(&mpv, &song, false), (None, Some(2.0)));
        drop(mpv);
        let said = std::fs::read_to_string(&log).unwrap();
        assert!(said.contains("a.wav"), "mpv's log is empty");
        assert!(!said.contains("Opening decoder"), "a decoder was started");
        for file in [song, log] {
            let _ = std::fs::remove_file(file);
        }
    }

    /// A picture that can't be see-through isn't laid onto grey first (twice as long to
    /// open): known from its first bytes. When in doubt, it may be.
    #[test]
    fn which_pictures_may_be_see_through() {
        let may = |name: &str, bytes: &[u8]| {
            let file = std::env::temp_dir().join(format!("rmp-alpha-{}-{name}", std::process::id()));
            std::fs::write(&file, bytes).unwrap();
            let may = look_at(&file.to_string_lossy()).alpha;
            let _ = std::fs::remove_file(&file);
            may
        };
        let bmp = |bits: u8| {
            let mut b = b"BM".to_vec();
            b.resize(54, 0);
            (b[14], b[28]) = (40, bits);
            b
        };
        for (bits, want) in [(24, false), (16, false), (32, true), (8, true), (4, true)] {
            assert_eq!(may("a.bmp", &bmp(bits)), want, "BMP, {bits} bits");
        }
        // (OS/2's older header has it elsewhere)
        let mut old = b"BM".to_vec();
        old.resize(26, 0);
        (old[14], old[24]) = (12, 24);
        assert!(!may("a.bmp", &old));
        assert!(may("a.bmp", b"BM") && may("a.bmp", b"not a picture, but a long enough file for one"));

        // A TIFF's list of tags stands anywhere, often after the picture
        let tiff = |big: bool, tags: &[(u16, u32)]| {
            let two = |v: u16| if big { v.to_be_bytes() } else { v.to_le_bytes() };
            let four = |v: u32| if big { v.to_be_bytes() } else { v.to_le_bytes() };
            let mut b = if big { b"MM".to_vec() } else { b"II".to_vec() };
            b.extend(two(42));
            b.extend(four(100_000));
            b.resize(100_000, 7);
            b.extend(two(tags.len() as u16));
            for (tag, value) in tags {
                b.extend(two(*tag));
                b.extend(two(3));
                b.extend(four(1));
                b.extend(two(*value as u16));
                b.extend([0, 0]);
            }
            b
        };
        // (258: bits, 262: what the colours are, 277: how many per dot)
        for (tags, want) in [
            (&[(258, 8), (262, 2), (277, 3)][..], false),
            (&[(258, 8), (262, 6), (277, 3)], false),
            (&[(258, 8), (262, 2), (277, 4), (338, 2)], true),
            (&[(258, 8), (262, 1)], false),
            (&[(258, 16), (262, 0), (277, 1)], false),
            (&[(258, 8), (262, 1), (277, 2)], true),
            (&[(258, 8), (262, 3), (277, 1)], true),
            (&[(258, 1), (262, 0)], true),
            (&[], true),
        ] {
            assert_eq!(may("a.tif", &tiff(false, tags)), want, "{tags:?}");
            assert_eq!(may("a.tiff", &tiff(true, tags)), want, "{tags:?}");
        }
        assert!(may("a.tif", b"II*\0\xFF\xFF\xFF\x7F") && may("a.tif", b"II"));

        // JPEG XL (as cjxl writes them): plain, in a container, and one made from a JPEG
        let jxl = |hex: &str| may("a.jxl", &hex.split(' ').map(|b| u8::from_str_radix(b, 16).unwrap()).collect::<Vec<_>>());
        let boxed = "00 00 00 0C 4A 58 4C 20 0D 0A 87 0A 00 00 00 14 66 74 79 70 6A 78 6C 20 00 00 00 00 6A 78 6C 20";
        for (what, hex, want) in [
            ("colour", "FF 0A 09 41 42 71 21 00 12 08 01 00 24 04".to_owned(), false),
            ("grey", "FF 0A 09 41 52 5C 08 00 12 08 01 00 60 02".to_owned(), false),
            ("16 bits", "FF 0A 09 F1 93 50 5C 08 00 12 08 01 00 24".to_owned(), false),
            ("1033 x 777", "FF 0A 42 18 08 81 80 84 E2 42 00 12 08 01".to_owned(), false),
            ("300 x 300", "FF 0A 58 19 90 50 5C 08 00 12 08 01 00 64".to_owned(), false),
            ("with alpha", "FF 0A 09 C1 86 E2 42 00 48 80 10 00 48 05".to_owned(), true),
            ("grey with alpha", "FF 0A 09 C1 A6 B8 10 00 48 80 10 00 94 03".to_owned(), true),
            ("moving, with alpha", "FF 0A 09 05 01 58 50 5C 12 08 08 A0 02 00".to_owned(), true),
            ("boxed", format!("{boxed} 00 00 00 90 6A 78 6C 63 FF 0A 09 41 40 71 21 08 02 01 00 EC"), false),
            ("boxed, with alpha", format!("{boxed} 00 00 00 B8 6A 78 6C 63 FF 0A 09 C1 82 E2 42 08 08 10 00 8C"), true),
            ("from a JPEG", format!("{boxed} 00 00 00 11 6A 78 6C 70 00 00 00 00 FF 0A 09 41 24 00 00 00"), false),
            ("cut short", "FF 0A 09".to_owned(), true),
        ] {
            assert_eq!(jxl(&hex), want, "JPEG XL, {what}");
        }
    }


    /// A picture is what its first bytes say, whatever its name's ending
    #[test]
    fn a_picture_is_known_by_its_bytes() {
        let dir = TempFolder::new("look");
        let png = |kind: u8, more: &[u8]| [b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01\x08", &[kind][..], b"\0\0\0crc_\0\0\0\0", more, b"crc_\0\0\0\0IDAT"].concat();
        let webp = |flags: u8| [&b"RIFF\x20\0\0\0WEBPVP8X\x0a\0\0\0"[..], &[flags], &[0; 40]].concat();
        // (format, see-through, moves)
        for (bytes, want) in [
            (b"\xFF\xD8\xFF\xE0\0\0\0\0\0\0".to_vec(), (Format::Jpeg, false, false)),
            (png(6, b"gAMA"), (Format::Png, true, false)),
            (png(2, b"gAMA"), (Format::Png, false, false)),
            (png(2, b"acTL"), (Format::Png, false, true)),
            (webp(0x02), (Format::WebP, true, true)),
            (b"GIF89a\0\0".to_vec(), (Format::Gif, true, false)),
            (b"\xFF\x0A\x09\x41\x42\x71\x21\0\x12\x08\x01\0\x24\x04".to_vec(), (Format::Jxl, false, false)),
        ] {
            for name in ["a.jpg", "a.png", "a.webp", "a.gif", "a.heic", "a.tif"] {
                let look = look_at(&dir.put(name, &bytes));
                assert_eq!((look.format, look.alpha, look.moves, look.sure), (want.0, want.1, want.2, true), "{want:?} called {name}");
            }
        }
        // (one that can't be read, or isn't known: its name, and in doubt it may be both)
        let gone = |name: &str| { let l = look_at(name); (l.format, l.alpha, l.moves, l.sure) };
        for name in ["gone", "archive://C%3A/a.zip|/a", "https://a.example/a"] {
            assert_eq!(gone(&format!("{name}.jpg")), (Format::Jpeg, false, false, false));
            assert_eq!(gone(&format!("{name}.png")), (Format::Png, true, true, false));
            assert_eq!(gone(&format!("{name}.gif")), (Format::Gif, true, false, false));
            assert_eq!(gone(&format!("{name}.heic")), (Format::Other, false, false, false));
        }
        assert_eq!(gone(&dir.put("a.png", "")), (Format::Png, true, true, false));
    }

    /// What a dropped folder or an opened playlist plays
    #[test]
    fn what_a_folder_plays() {
        let dir = std::env::temp_dir().join(format!("rmp-list-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let put = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        let read = |path: &Path| {
            let (name, entries) = read_list(path, SortBy::Name, false);
            let files: Vec<String> = entries.iter().map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
            (name, files.join(" "))
        };
        assert_eq!(read(&dir), (dir.clone(), String::new()));
        put("10.mp4", "");
        put("a.txt", "");
        assert_eq!(read(&dir), (dir.clone(), "10.mp4".to_owned()));
        put("10.mp3", "");
        put("9.mp3", "");
        assert_eq!(read(&dir), (dir.clone(), "9.mp3 10.mp3".to_owned()));
        // (a playlist whose files are gone: the folder itself)
        put("list.m3u", "gone.mp3\n");
        assert_eq!(read(&dir), (dir.clone(), "9.mp3 10.mp3".to_owned()));
        put("list.m3u", "#EXTM3U\n#EXTINF:12,A song\n10.mp3\ngone.mp3\n10.mp4\n");
        let list = dir.join("list.m3u");
        assert_eq!(read(&dir), (list.clone(), "10.mp3 10.mp4".to_owned()));
        assert_eq!(read(&list), (list.clone(), "10.mp3 10.mp4".to_owned()));
        let first = &read_list(&list, SortBy::Name, false).1[0];
        assert_eq!((first.title.as_deref(), first.secs), (Some("A song"), Some(12.0)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder of its own for a test's files, emptied afterwards
    struct TempFolder(PathBuf);
    impl TempFolder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rmp-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            TempFolder(dir)
        }
        fn put(&self, name: &str, bytes: impl AsRef<[u8]>) -> String {
            let p = self.0.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, bytes).unwrap();
            p.to_string_lossy().into_owned()
        }
        /// The names of what the playlist `text` plays
        fn plays(&self, text: impl AsRef<[u8]>) -> Vec<String> {
            let list = self.put("list.m3u", text);
            read_playlist(Path::new(&list)).iter().map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned()).collect()
        }
    }
    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A zip holding these (empty) files, stored as they are
    fn zip_of(names: &[&str]) -> Vec<u8> {
        let (mut files, mut list) = (Vec::new(), Vec::new());
        for name in names {
            // (version, flags, method, time, date, checksum, two sizes, name's length, extra)
            let mut about = b"\x14\0\0\0\0\0\0\0\x21\0".to_vec();
            about.extend([0; 12]);
            about.extend((name.len() as u16).to_le_bytes());
            about.extend([0; 2]);
            list.extend(b"PK\x01\x02\x14\0");
            list.extend(&about);
            list.extend([0; 10]);
            list.extend((files.len() as u32).to_le_bytes());
            list.extend(name.as_bytes());
            files.extend(b"PK\x03\x04");
            files.extend(&about);
            files.extend(name.as_bytes());
        }
        let (at, n) = (files.len() as u32, (names.len() as u16).to_le_bytes());
        files.extend(&list);
        files.extend(b"PK\x05\x06\0\0\0\0");
        files.extend(n);
        files.extend(n);
        files.extend((list.len() as u32).to_le_bytes());
        files.extend(at.to_le_bytes());
        files.extend([0; 2]);
        files
    }

    /// What a Mac leaves beside its files ("._Song.mp3", in a zip under __MACOSX) isn't
    /// played: none of it opens
    #[test]
    fn a_macs_own_files_are_left_out() {
        let dir = TempFolder::new("mac");
        let zip = dir.put("a.zip", zip_of(&["Album/01.mp3", "__MACOSX/Album/._01.mp3", "Album/02.mp3", "Album/._02.mp3", "__MACOSX/03.mp3"]));
        let Inside::Media(files) = archive_media(&zip, || true) else { panic!("not songs only") };
        assert_eq!(files.iter().map(|f| inside_of(f)).collect::<Vec<_>>(), ["Album/01.mp3", "Album/02.mp3"]);
        dir.put("f/._1.mp4", "");
        dir.put("f/1.mp4", "");
        dir.put("f/._list.m3u", "gone.mp4");
        let (_, entries) = read_list(&dir.0.join("f"), SortBy::Name, false);
        assert_eq!(entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>(), [dir.0.join("f").join("1.mp4")]);
        assert_eq!(scan_folder(&dir.0.join("f").join("1.mp4"), SortBy::Name, false).len(), 1);
    }

    /// A poster among a folder's videos isn't played: a picture never ends, and the
    /// videos after it never came. Many pictures are there to be looked at.
    #[test]
    fn a_folders_few_pictures_are_left_out() {
        let dir = TempFolder::new("poster");
        let count = || folder_files(&dir.0, SortBy::Name, false).len();
        dir.put("poster.jpg", "");
        dir.put("back.png", "");
        assert_eq!(count(), 2, "only pictures: those");
        dir.put("1.mp4", "");
        dir.put("2.mp4", "");
        assert_eq!(count(), 2, "the videos");
        for i in 0..4 {
            dir.put(&format!("{i}.jpg"), "");
        }
        assert_eq!(count(), 8, "six pictures: everything");
    }

    /// The ways programs write a playlist's entries
    #[test]
    fn how_playlists_name_their_files() {
        let dir = TempFolder::new("names");
        for name in ["My Song.mp3", "100%.mp3", "a%20b.mp3", "#41.mp3", "b.mp3", "sub/c.mp3"] {
            dir.put(name, "");
        }
        assert_eq!(dir.plays("My%20Song.mp3\n100%.mp3\na%20b.mp3\nsub\\c.mp3\nsub/c.mp3\ngone.mp3\n"), ["My Song.mp3", "100%.mp3", "a%20b.mp3", "c.mp3", "c.mp3"]);
        // (a song's own "#", and a comment)
        assert_eq!(dir.plays("#EXTM3U\n#EXTINF:4,Number 41\n#41.mp3\n#b.mp3\n# My favourites\nb.mp3\n"), ["#41.mp3", "b.mp3"]);
        // file:// addresses
        let here = dir.0.to_string_lossy().replace('\\', "/").replace(' ', "%20");
        for start in ["file:///", "FILE:///", "file://localhost/", "file://"] {
            assert_eq!(dir.plays(format!("{start}{here}/My%20Song.mp3")), ["My Song.mp3"], "{start}");
        }
        for (line, want) in [
            ("file://nas/music/a%20b.mp3", r"\\nas\music\a b.mp3"),
            ("file:////nas/music/a.mp3", r"\\nas\music\a.mp3"),
            ("file://///nas/music/a.mp3", r"\\nas\music\a.mp3"),
            ("file:///C:/a.mp3", r"C:\a.mp3"),
        ] {
            assert_eq!(file_address(line).as_deref(), Some(want), "{line}");
        }
        assert_eq!((file_address("http://a/b.mp3"), file_address("a.mp3")), (None, None));
    }

    /// A playlist saved as "Unicode" (UTF-16)
    #[test]
    fn a_playlist_in_utf_16() {
        let dir = TempFolder::new("utf16");
        dir.put("a.mp3", "");
        dir.put("Über.mp3", "");
        let text = "\u{FEFF}#EXTM3U\r\na.mp3\r\nÜber.mp3\r\n";
        let little: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let big: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        for bytes in [little, big, text.as_bytes().to_vec()] {
            assert_eq!(dir.plays(bytes), ["a.mp3", "Über.mp3"]);
        }
    }

    /// An .m3u8 that is one video in pieces (HLS) is played as that, not as a playlist
    /// of its pieces
    #[test]
    fn a_stream_in_pieces_is_one_video() {
        let dir = TempFolder::new("hls");
        for text in [
            "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6.0,\nhttps://a.example/0.ts\n#EXTINF:6.0,\nhttps://a.example/1.ts\n",
            "#EXTM3U\r\n#EXT-X-STREAM-INF:BANDWIDTH=1\r\nhttps://a.example/low.m3u8\r\n#EXT-X-STREAM-INF:BANDWIDTH=2\r\nhttps://a.example/high.m3u8\r\n",
        ] {
            assert_eq!(dir.plays(text), ["list.m3u"]);
        }
        assert_eq!(dir.plays("#EXTM3U\n#EXTINF:6,A\nhttps://a.example/0.mp3\n"), ["0.mp3"]);
    }

    /// A camera's or TV channel's address isn't a file on this PC
    #[test]
    fn what_is_on_disk() {
        for (path, want) in [
            (r"C:\a.mp4", true),
            (r"\\nas\a.mp4", true),
            ("https://a.example/a.mp4", false),
            ("rtsp://192.168.0.2/stream", false),
            ("udp://239.0.0.1:1234", false),
            ("archive://C%3A/a.zip|/a.mp4", false),
        ] {
            assert_eq!(on_disk(path), want, "{path}");
        }
    }

    /// Pictures under the endings browsers and cameras also give them
    #[test]
    fn endings_of_pictures() {
        for name in ["a.jfif", "a.JPE", "a.hif", "a.jpg"] {
            assert_eq!(media_kind(name), Some(MediaKind::Image), "{name}");
        }
        for ending in IMAGE_EXTS {
            assert!(taskbar::OPEN_FILTER.contains(&format!("*.{ending};")) || taskbar::OPEN_FILTER.contains(&format!("*.{ending}\0")), "{ending} isn't in the Open dialog");
        }
    }

    /// Something left over from the file before (one that took too long, and didn't stop
    /// in time) isn't taken for this one's
    #[test]
    fn a_length_is_the_files_own() {
        let dir = TempFolder::new("late");
        let wav = |secs: usize| {
            let mut b = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1F\0\0\x40\x1F\0\0\x01\0\x08\0data".to_vec();
            b.extend((secs as u32 * 8000).to_le_bytes());
            b.resize(b.len() + secs * 8000, 0x80);
            b
        };
        let (one, two, three) = (dir.put("1.wav", wav(1)), dir.put("2.wav", wav(2)), dir.put("3.wav", wav(3)));
        let mpv = length_mpv().unwrap();
        for _ in 0..5 {
            // (opened, and nobody waited for it)
            mpv.command("loadfile", &[&one]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(30));
            assert_eq!(media_length(&mpv, &two, false).1, Some(2.0));
            assert_eq!(media_length(&mpv, &three, false).1, Some(3.0));
        }
    }

    /// The order Explorer shows names in: Windows' own comparison
    #[test]
    fn names_are_sorted_as_windows_does() {
        let dir = TempFolder::new("order");
        for name in ["Zoo.mp4", "Émile.mp4", "Eli.mp4", "Fox.mp4", "_intro.mp4", "10.mp4", "9.mp4", "[x] a.mp4", "a-b.mp4", "ab.mp4"] {
            dir.put(name, "");
        }
        let names = |desc| -> Vec<String> {
            scan_dir(&dir.0, None, SortBy::Name, desc).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
        };
        let up = names(false);
        let place = |n: &str| up.iter().position(|x| x == n).unwrap();
        assert!(place("9.mp4") < place("10.mp4"));
        assert!(place("Eli.mp4") < place("Émile.mp4") && place("Émile.mp4") < place("Fox.mp4"), "{up:?}");
        let mut down = names(true);
        down.reverse();
        assert_eq!(up, down);
    }

    /// Where the file that's open is among its folder's, also if it was opened by a name
    /// in other capitals than its own
    #[test]
    fn a_file_is_found_whatever_its_capitals() {
        let files = [r"C:\V\Ab.mp4", r"C:\V\ab.mkv", r"C:\V\É 2.mp4"].map(PathBuf::from);
        for (path, want) in [
            (r"C:\V\ab.mkv", Some(1)),
            (r"c:\v\AB.MP4", Some(0)),
            ("C:/V/É 2.MP4", Some(2)),
            (r"C:\V\é 2.mp4", Some(2)),
            (r"C:\V\gone.mp4", None),
        ] {
            assert_eq!(place_of(&files, path), want, "{path}");
        }
        // (the very same name first)
        assert_eq!(place_of(&[PathBuf::from("A.mp4"), PathBuf::from("a.mp4")], "a.mp4"), Some(1));
    }

    /// A little TIFF: `main` tags in its first directory at `at`, more in its photo
    /// (0x8769) and place (0x8825) ones. Each: tag, kind, count, value or its bytes.
    fn tiff_with(at: usize, main: &[(u16, &str)], photo: &[(u16, &str)], place: &[(u16, u16, u32, &[u8])]) -> Vec<u8> {
        let mut b = b"II*\0".to_vec();
        b.extend((at as u32).to_le_bytes());
        b.resize(at, 7);
        let texts = |b: &mut Vec<u8>, tags: &[(u16, &str)], more: &[(u16, u32)]| -> Vec<usize> {
            let n = tags.len() + more.len();
            let mut data = b.len() + 2 + n * 12 + 4;
            let mut tail = Vec::new();
            b.extend((n as u16).to_le_bytes());
            for (tag, text) in tags {
                let len = text.len().max(5);
                for part in [&tag.to_le_bytes()[..], &2u16.to_le_bytes(), &(len as u32).to_le_bytes(), &(data as u32).to_le_bytes()] {
                    b.extend(part);
                }
                let mut t = text.as_bytes().to_vec();
                t.resize(len, 0);
                data += len;
                tail.extend(t);
            }
            let mut places = Vec::new();
            for (tag, value) in more {
                for part in [&tag.to_le_bytes()[..], &4u16.to_le_bytes(), &1u32.to_le_bytes()] {
                    b.extend(part);
                }
                places.push(b.len());
                b.extend(value.to_le_bytes());
            }
            b.extend([0; 4]);
            b.extend(tail);
            places
        };
        let places = texts(&mut b, main, &[(0x8769, 0), (0x8825, 0)]);
        let here = (b.len() as u32).to_le_bytes();
        b[places[0]..places[0] + 4].copy_from_slice(&here);
        texts(&mut b, photo, &[]);
        let here = (b.len() as u32).to_le_bytes();
        b[places[1]..places[1] + 4].copy_from_slice(&here);
        b.extend((place.len() as u16).to_le_bytes());
        let mut data = b.len() + place.len() * 12 + 4;
        let mut tail: Vec<u8> = Vec::new();
        for (tag, kind, count, bytes) in place {
            for part in [&tag.to_le_bytes()[..], &kind.to_le_bytes(), &count.to_le_bytes()] {
                b.extend(part);
            }
            if bytes.len() <= 4 {
                b.extend(*bytes);
            } else {
                b.extend((data as u32).to_le_bytes());
                data += bytes.len();
                tail.extend(*bytes);
            }
        }
        b.extend([0; 4]);
        b.extend(tail);
        b
    }

    fn boxed(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
        let body = parts.concat();
        let mut b = (body.len() as u32 + 8).to_be_bytes().to_vec();
        b.extend(kind);
        b.extend(body);
        b
    }

    /// A photo's details, wherever its kind of file keeps them: a TIFF's own, often
    /// after the picture; an AVIF's or HEIC's as an item of its own; a JPEG XL's in a box
    #[test]
    fn where_photo_details_are() {
        let dir = TempFolder::new("exif");
        let camera = |name: &str, bytes: &[u8]| photo_details(&dir.put(name, bytes)).and_then(|d| d.camera);
        let cam = |at: usize| tiff_with(at, &[(0x0110, "Cam X1")], &[(0x9003, "2024:05:01 14:03:22")], &[]);
        let want = Some("Cam X1".to_owned());
        assert_eq!(camera("near.tif", &cam(8)), want);
        assert_eq!(camera("far.tif", &cam(3_000_000)), want);
        assert_eq!(camera("cut.tif", &cam(3_000_000)[..2_000_000]), None);
        assert_eq!(camera("a.jpg", &[b"\xFF\xD8\xFF\xE1\x01\0Exif\0\0", &cam(8)[..]].concat()), want);

        // (the item list, where items are, and the picture's data after them)
        let heif = |version: u8, before: &[u8]| {
            let exif = [before, &cam(8)[..]].concat();
            let make = |at: u32| {
                let entry = |id: u8, kind: &[u8; 4]| boxed(b"infe", &[&[2, 0, 0, 0, 0, id, 0, 0], kind, &[0]]);
                let items = boxed(b"iinf", &[&[0, 0, 0, 0, 0, 2], &entry(1, b"av01"), &entry(2, b"Exif")]);
                let one = |id: u8, at: u32, len: u32| {
                    let method: &[u8] = if version == 0 { &[] } else { &[0, 0] };
                    [&[0, id], method, &[0, 0, 0, 1], &at.to_be_bytes(), &len.to_be_bytes()].concat()
                };
                let places = boxed(b"iloc", &[&[version, 0, 0, 0, 0x44, 0, 0, 2], &one(1, 0, 4), &one(2, at, exif.len() as u32)]);
                [boxed(b"ftyp", &[b"avif\0\0\0\0"]), boxed(b"meta", &[&[0; 4], &items, &places])].concat()
            };
            let at = make(0).len() + 8;
            [make(at as u32), boxed(b"mdat", &[&exif])].concat()
        };
        assert_eq!(camera("a.avif", &heif(0, b"\0\0\0\0")), want, "as avifenc writes it");
        assert_eq!(camera("b.avif", &heif(1, b"\0\0\0\0")), want);
        assert_eq!(camera("a.heic", &heif(0, b"\0\0\0\x06Exif\0\0")), want, "as an iPhone does");

        let jxl = |inside: &[u8]| [boxed(b"JXL ", &[b"\x0D\x0A\x87\x0A"]), boxed(b"ftyp", &[b"jxl \0\0\0\0"]), boxed(b"jxlc", &[&[7; 5000]]), boxed(b"Exif", &[inside])].concat();
        assert_eq!(camera("a.jxl", &jxl(&[b"\0\0\0\0", &cam(8)[..]].concat())), want);
        assert_eq!(camera("b.jxl", &jxl(&cam(8))), want, "without the 4 bytes, as some write it");
        assert_eq!(camera("c.jxl", b"\xFF\x0A\0\0"), None);
    }

    /// "Taken" is when the photo was taken (or scanned), not when it was last saved; and
    /// the place is saved in it only if there is one
    #[test]
    fn when_and_where_a_photo_was_taken() {
        let dir = TempFolder::new("when");
        let details = |main: &[(u16, &str)], photo: &[(u16, &str)], place: &[(u16, u16, u32, &[u8])]| {
            photo_details(&dir.put("a.jpg", [b"\xFF\xD8\xFF\xE1\x01\0Exif\0\0", &tiff_with(8, main, photo, place)[..]].concat())).unwrap()
        };
        let saved = (0x0132, "2026:12:03 10:12:00");
        assert_eq!(details(&[saved], &[], &[]).taken, None);
        assert_eq!(details(&[saved], &[(0x9004, "2019:06:01 08:00:00")], &[]).taken.as_deref(), Some("1 Jun 2019, 08:00"));
        assert_eq!(details(&[saved], &[(0x9004, "2019:06:01 08:00:00"), (0x9003, "2018:01:02 03:04:05")], &[]).taken.as_deref(), Some("2 Jan 2018, 03:04"));

        let degrees = [51u32, 1, 30, 1, 0, 1].map(u32::to_le_bytes).concat();
        let version = (0u16, 1u16, 4u32, &[2, 3, 0, 0][..]);
        let (lat, long) = ((2, 5, 3, &degrees[..]), (4, 5, 3, &degrees[..]));
        assert!(!details(&[], &[], &[version]).gps, "only a version number");
        assert!(!details(&[], &[], &[version, lat]).gps);
        assert!(!details(&[], &[], &[(2, 5, 3, &[0; 24]), (4, 5, 3, &[0; 24])]).gps, "0/0: not known");
        assert!(details(&[], &[], &[version, lat, long]).gps);
    }
}
