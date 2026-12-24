//! The player's font (main menu → Font): Golos Text unless another is picked,
//! either one of the fonts built into the .exe or one installed on this PC.
//!
//! The bars and menus were laid out around Golos, so every other font is fitted
//! to it: sized so its capitals and small letters come out about as tall as
//! Golos's (and no more than a little wider), and given Golos's line height and
//! baseline, so text sits where it always has.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, OnceLock};

use eframe::egui;
use egui::epaint::text::VariationCoords;
use egui::{FontData, FontDefinitions, FontFamily};
use skrifa::instance::{LocationRef, Size};
use skrifa::{MetadataProvider, Tag};

/// The font the player had before there was a choice, and still the default
pub(crate) const DEFAULT: &str = "Golos Text";

/// Golos Text (Paratype). It and the fonts below are free under the SIL Open Font
/// License, whose notice is stored inside each font file (assets/fonts also has
/// the licence texts). The others were cut down from Google Fonts' variable
/// versions to plain regular (400) and semi-bold (600) files, with Latin, Greek
/// and Cyrillic letters (see assets/fonts/README.md).
pub(crate) const GOLOS: &[u8] = include_bytes!("../assets/fonts/GolosText-Regular.ttf");
pub(crate) const GOLOS_SB: &[u8] = include_bytes!("../assets/fonts/GolosText-SemiBold.ttf");

/// The fonts built into the player: (name, regular, semi-bold), in the menu's order
pub(crate) const BUILT_IN: [(&str, &[u8], &[u8]); 7] = [
    (DEFAULT, GOLOS, GOLOS_SB),
    (
        "Bricolage Grotesque",
        include_bytes!("../assets/fonts/BricolageGrotesque-Regular.ttf"),
        include_bytes!("../assets/fonts/BricolageGrotesque-SemiBold.ttf"),
    ),
    ("Inter", include_bytes!("../assets/fonts/Inter-Regular.ttf"), include_bytes!("../assets/fonts/Inter-SemiBold.ttf")),
    ("Figtree", include_bytes!("../assets/fonts/Figtree-Regular.ttf"), include_bytes!("../assets/fonts/Figtree-SemiBold.ttf")),
    ("Manrope", include_bytes!("../assets/fonts/Manrope-Regular.ttf"), include_bytes!("../assets/fonts/Manrope-SemiBold.ttf")),
    (
        "Instrument Sans",
        include_bytes!("../assets/fonts/InstrumentSans-Regular.ttf"),
        include_bytes!("../assets/fonts/InstrumentSans-SemiBold.ttf"),
    ),
    (
        "Schibsted Grotesk",
        include_bytes!("../assets/fonts/SchibstedGrotesk-Regular.ttf"),
        include_bytes!("../assets/fonts/SchibstedGrotesk-SemiBold.ttf"),
    ),
];

// ── Fitting a font to Golos ───────────────────────────────────────────────────
/// Golos Text's proportions, as fractions of the font size: capital height,
/// small-letter height, and the line box above / below the baseline
const GOLOS_CAP: f32 = 0.700;
const GOLOS_X: f32 = 0.530;
const GOLOS_ASCENT: f32 = 0.980;
const GOLOS_DESCENT: f32 = 0.220;

/// Text whose width is compared with Golos's: menu words and the time
const SAMPLE: &str = "Auto-play next file in folder 0:42:17 Picture & Sound";

/// The width of SAMPLE in `font`, as a fraction of the font size
fn sample_width(font: &skrifa::FontRef) -> Option<f32> {
    let upem = font.metrics(Size::unscaled(), LocationRef::default()).units_per_em as f32;
    let cmap = font.charmap();
    let gm = font.glyph_metrics(Size::unscaled(), LocationRef::default());
    let mut w = 0.0;
    for c in SAMPLE.chars() {
        w += gm.advance_width(cmap.map(c)?)?;
    }
    (upem > 0.0).then(|| w / upem)
}

fn golos_width() -> f32 {
    static W: OnceLock<f32> = OnceLock::new();
    *W.get_or_init(|| skrifa::FontRef::new(GOLOS).ok().and_then(|f| sample_width(&f)).unwrap_or(26.0))
}

/// A font file's bytes made ready for the player: sized to Golos (by its
/// capitals and small letters together, then narrowed if it would run more than
/// 8 % wider), with Golos's line height and baseline written into its own
/// tables (the layout takes those from the font). `wght`: the weight to set on
/// a variable font. None if it isn't a font the player can draw.
fn fit(mut bytes: Vec<u8>, index: u32, wght: Option<f32>) -> Option<FontData> {
    let (scale, upem) = {
        let font = skrifa::FontRef::from_index(&bytes, index).ok()?;
        let m = font.metrics(Size::unscaled(), LocationRef::default());
        let upem = m.units_per_em as f32;
        if upem <= 0.0 {
            return None;
        }
        let gm = font.glyph_metrics(Size::unscaled(), LocationRef::default());
        let cmap = font.charmap();
        let ink_top = |c: char| cmap.map(c).and_then(|g| gm.bounds(g)).map(|b| b.y_max).filter(|v| *v > 0.0);
        let cap = m.cap_height.filter(|v| *v > 0.0).or_else(|| ink_top('H')).map(|v| v / upem);
        let x = m.x_height.filter(|v| *v > 0.0).or_else(|| ink_top('x')).map(|v| v / upem);
        let mut s = match (cap, x) {
            (Some(c), Some(x)) => (GOLOS_CAP / c * (GOLOS_X / x)).sqrt(),
            (Some(c), None) => GOLOS_CAP / c,
            (None, Some(x)) => GOLOS_X / x,
            (None, None) => 1.0,
        };
        if let Some(w) = sample_width(&font) {
            let most = golos_width() * 1.08;
            if w * s > most {
                s = most / w;
            }
        }
        (s.clamp(0.7, 1.4), upem)
    };
    let ascent = (GOLOS_ASCENT * upem / scale).round().min(i16::MAX as f32) as i16;
    let descent = (GOLOS_DESCENT * upem / scale).round().min(i16::MAX as f32) as i16;
    set_line_metrics(&mut bytes, index, ascent, -descent);
    let mut data = FontData::from_owned(bytes);
    data.index = index;
    data.tweak.scale = scale;
    if let Some(w) = wght {
        data.tweak.coords = VariationCoords::new([(b"wght", w)]);
    }
    Some(data)
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Where face `index` starts in a font file (a .ttc holds several)
fn face_start(b: &[u8], index: u32) -> Option<usize> {
    if b.get(0..4)? == b"ttcf" {
        (index < be32(b, 8)?).then_some(())?;
        be32(b, 12 + 4 * index as usize).map(|v| v as usize)
    } else {
        (index == 0).then_some(0)
    }
}

/// A face's tables: (tag, where, length)
fn tables(b: &[u8], start: usize) -> Vec<([u8; 4], usize, usize)> {
    let n = be16(b, start + 4).unwrap_or(0) as usize;
    (0..n)
        .filter_map(|i| {
            let r = start + 12 + 16 * i;
            Some((b.get(r..r + 4)?.try_into().ok()?, be32(b, r + 8)? as usize, be32(b, r + 12)? as usize))
        })
        .collect()
}

/// Write the line box (ascent above the baseline, descent below: negative, no
/// extra gap) into every place a font keeps it (hhea; OS/2's typographic and
/// Windows values)
fn set_line_metrics(b: &mut [u8], index: u32, ascent: i16, descent: i16) {
    let Some(start) = face_start(b, index) else { return };
    let put = |b: &mut [u8], at: usize, v: u16| {
        if let Some(s) = b.get_mut(at..at + 2) {
            s.copy_from_slice(&v.to_be_bytes());
        }
    };
    for (tag, at, len) in tables(b, start) {
        match &tag {
            b"hhea" if len >= 10 => {
                put(b, at + 4, ascent as u16);
                put(b, at + 6, descent as u16);
                put(b, at + 8, 0);
            }
            b"OS/2" if len >= 78 => {
                put(b, at + 68, ascent as u16);
                put(b, at + 70, descent as u16);
                put(b, at + 72, 0);
                put(b, at + 74, ascent as u16);
                put(b, at + 76, descent.unsigned_abs());
            }
            _ => {}
        }
    }
}

// ── Fonts ready to use ────────────────────────────────────────────────────────
/// A font's two weights, ready for egui
#[derive(Clone)]
pub(crate) struct Loaded {
    pub(crate) regular: Arc<FontData>,
    pub(crate) semibold: Arc<FontData>,
    /// Memory its files take (both weights; once when they share one)
    bytes: usize,
}

/// One weight of a font on this PC: which file, which face in it, and the
/// weight to set if it's a variable font
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Face {
    pub(crate) path: PathBuf,
    pub(crate) index: u32,
    pub(crate) wght: Option<f32>,
}

/// A font family installed on this PC
#[derive(Clone, Debug)]
pub(crate) struct SysFont {
    pub(crate) name: String,
    pub(crate) regular: Face,
    pub(crate) semibold: Face,
}

/// Read and fit a font on this PC. A variable font's two weights share one
/// copy of its file (SF Pro's is over 10 MB); other files are read once each.
pub(crate) fn load_sys(f: &SysFont) -> Option<Loaded> {
    let bytes = std::fs::read(&f.regular.path).ok()?;
    let size = bytes.len();
    if f.semibold.path == f.regular.path && f.semibold.index == f.regular.index {
        let regular = fit(bytes, f.regular.index, f.regular.wght)?;
        let mut semibold = regular.clone();
        semibold.tweak.coords = f.semibold.wght.map(|w| VariationCoords::new([(b"wght", w)])).unwrap_or_default();
        return Some(Loaded { regular: Arc::new(regular), semibold: Arc::new(semibold), bytes: size });
    }
    let other = if f.semibold.path == f.regular.path { None } else { std::fs::read(&f.semibold.path).ok() };
    let size = size + other.as_ref().map_or(size, Vec::len);
    let regular = Arc::new(fit(bytes.clone(), f.regular.index, f.regular.wght)?);
    let semibold = fit(other.unwrap_or(bytes), f.semibold.index, f.semibold.wght).map_or_else(|| regular.clone(), Arc::new);
    Some(Loaded { regular, semibold, bytes: size })
}

/// Built-in font `i`, fitted (Golos as it is)
fn load_built_in(i: usize) -> Loaded {
    let (name, regular, semibold) = BUILT_IN[i];
    let plain = |b: &'static [u8]| Arc::new(FontData::from_static(b));
    if name == DEFAULT {
        return Loaded { regular: plain(regular), semibold: plain(semibold), bytes: 0 };
    }
    let fitted = |b: &'static [u8]| fit(b.to_vec(), 0, None).map_or_else(|| plain(b), Arc::new);
    Loaded { regular: fitted(regular), semibold: fitted(semibold), bytes: regular.len() + semibold.len() }
}

// ── Finding the fonts on this PC ──────────────────────────────────────────────
/// What one face in a font file is
struct FaceInfo {
    family: String,
    weight: f32,
    upright: bool,
    /// Its weight axis, if it's a variable font: (lightest, heaviest)
    wght: Option<(f32, f32)>,
    face: Face,
}

/// The tables the list needs from each face (not the letters themselves)
const WANTED: [&[u8; 4]; 7] = [b"head", b"name", b"OS/2", b"cmap", b"hhea", b"fvar", b"post"];

/// The faces in a font file, reading only the few tables that say what they are
/// (a whole Windows font folder is hundreds of MB: CJK fonts alone are 10–30 MB
/// each). The rest of the file stays zeros in memory, never looked at.
fn read_faces(path: &Path) -> Vec<FaceInfo> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else { return Vec::new() };
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut read_at = |at: u64, len: usize| -> Option<Vec<u8>> {
        let mut v = vec![0u8; len];
        file.seek(SeekFrom::Start(at)).ok()?;
        file.read_exact(&mut v).ok()?;
        Some(v)
    };
    let Some(head) = read_at(0, 12) else { return Vec::new() };
    // (where each face's table list starts, and the bytes to copy into place)
    let mut parts: Vec<(usize, Vec<u8>)> = vec![(0, head.clone())];
    let starts: Vec<usize> = if &head[0..4] == b"ttcf" {
        let n = be32(&head, 8).unwrap_or(0).min(64) as usize;
        let Some(offsets) = read_at(12, 4 * n) else { return Vec::new() };
        let starts = (0..n).filter_map(|i| be32(&offsets, 4 * i).map(|v| v as usize)).collect();
        parts.push((12, offsets));
        starts
    } else {
        vec![0]
    };
    let mut wanted = Vec::new();
    let mut outlines = HashSet::new();
    for &s in &starts {
        let Some(dir_head) = read_at(s as u64, 12) else { continue };
        let n = be16(&dir_head, 4).unwrap_or(0) as usize;
        let Some(dir) = read_at(s as u64 + 12, 16 * n) else { continue };
        let mut joined = dir_head.clone();
        joined.extend_from_slice(&dir);
        for (tag, at, len) in tables(&joined, 0) {
            if WANTED.contains(&&tag) && len <= 4 << 20 {
                wanted.push((at, len));
            }
            if matches!(&tag, b"glyf" | b"CFF " | b"CFF2") {
                outlines.insert(s);
            }
        }
        parts.push((s, joined));
    }
    wanted.sort_unstable();
    wanted.dedup();
    for (at, len) in wanted {
        if (at + len) as u64 <= file_len {
            if let Some(v) = read_at(at as u64, len) {
                parts.push((at, v));
            }
        }
    }
    let end = parts.iter().map(|(at, v)| at + v.len()).max().unwrap_or(0);
    let mut buf = vec![0u8; end];
    for (at, v) in parts {
        buf[at..at + v.len()].copy_from_slice(&v);
    }

    let mut out = Vec::new();
    for (index, &s) in starts.iter().enumerate() {
        if !outlines.contains(&s) {
            continue; // (bitmap-only)
        }
        let Ok(font) = skrifa::FontRef::from_index(&buf, index as u32) else { continue };
        // Ordinary letters and digits, or it's a symbol / icon font
        let cmap = font.charmap();
        if ['a', 'A', 'z', '0'].iter().any(|c| cmap.map(*c).is_none()) {
            continue;
        }
        let name = |id| font.localized_strings(id).english_or_first().map(|s| s.to_string().trim().to_owned());
        let Some(family) = name(skrifa::string::StringId::TYPOGRAPHIC_FAMILY_NAME)
            .filter(|s| !s.is_empty())
            .or_else(|| name(skrifa::string::StringId::FAMILY_NAME))
            .filter(|s| !s.is_empty() && !s.starts_with('.'))
        else {
            continue;
        };
        let attr = font.attributes();
        let wght = font.axes().get_by_tag(Tag::new(b"wght")).map(|a| (a.min_value(), a.max_value()));
        out.push(FaceInfo {
            family,
            weight: attr.weight.value(),
            upright: attr.style == skrifa::attribute::Style::Normal && attr.stretch == skrifa::attribute::Stretch::NORMAL,
            wght,
            face: Face { path: path.to_owned(), index: index as u32, wght: None },
        });
    }
    out
}

/// Icon and symbol fonts that still have letters in them
fn not_for_text(family: &str) -> bool {
    const SKIP: [&str; 11] = [
        "Segoe MDL2", "Segoe Fluent", "HoloLens", "Segoe UI Emoji", "Segoe UI Symbol", "Marlett", "Webdings",
        "Wingdings", "Symbol", "MT Extra", "Bookshelf Symbol",
    ];
    SKIP.iter().any(|s| family.starts_with(s))
}

/// The fonts installed on this PC (Windows' font folder and the user's own), by
/// family, sorted by name. Takes a second or so: run on another thread.
pub(crate) fn scan_pc() -> Vec<SysFont> {
    let mut dirs = Vec::new();
    let windir = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    dirs.push(windir.join("Fonts"));
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join(r"Microsoft\Windows\Fonts"));
    }
    let mut families: BTreeMap<String, Vec<FaceInfo>> = BTreeMap::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
            if !matches!(ext.as_str(), "ttf" | "otf" | "ttc") {
                continue;
            }
            for f in read_faces(&path) {
                // (a built-in font installed on the PC too is listed once, as built in)
                let built_in = BUILT_IN.iter().any(|(n, _, _)| n.eq_ignore_ascii_case(&f.family));
                if !not_for_text(&f.family) && !built_in {
                    families.entry(f.family.to_lowercase()).or_default().push(f);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (_, faces) in families {
        let upright: Vec<&FaceInfo> = faces.iter().filter(|f| f.upright).collect();
        // The regular weight: the one nearest 400 (the lighter of two as near)
        let Some(regular) = upright
            .iter()
            .min_by(|a, b| ((a.weight - 400.0).abs(), a.weight).partial_cmp(&((b.weight - 400.0).abs(), b.weight)).unwrap())
        else {
            continue;
        };
        let on_axis = |f: &FaceInfo, w: f32| f.wght.map(|(lo, hi)| w.clamp(lo, hi));
        // Semi-bold: a separate face of 550–750 nearest 600, else the variable
        // font's weight axis at 600, else the regular one again
        let semibold = upright
            .iter()
            .filter(|f| (550.0..=750.0).contains(&f.weight))
            .min_by(|a, b| (a.weight - 600.0).abs().partial_cmp(&(b.weight - 600.0).abs()).unwrap())
            .map(|f| Face { wght: on_axis(f, f.weight), ..f.face.clone() })
            .or_else(|| {
                regular
                    .wght
                    .filter(|(_, hi)| *hi >= 550.0)
                    .map(|_| Face { wght: on_axis(regular, 600.0), ..regular.face.clone() })
            })
            .unwrap_or_else(|| Face { wght: on_axis(regular, regular.weight.max(400.0)), ..regular.face.clone() });
        let regular_face = Face { wght: on_axis(regular, 400.0), ..regular.face.clone() };
        out.push(SysFont { name: regular.family.clone(), regular: regular_face, semibold });
    }
    out
}

// ── The choice, remembered in font.txt ────────────────────────────────────────
/// The font picked: a built-in one by name, or one on this PC by its files
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Choice {
    pub(crate) name: String,
    pub(crate) sys: Option<SysFont>,
}

impl Default for Choice {
    fn default() -> Self {
        Choice { name: DEFAULT.to_owned(), sys: None }
    }
}

impl PartialEq for SysFont {
    fn eq(&self, o: &Self) -> bool {
        self.name == o.name && self.regular == o.regular && self.semibold == o.semibold
    }
}

fn choice_path() -> Option<PathBuf> {
    crate::settings::settings_dir().map(|d| d.join("font.txt"))
}

/// font.txt: the font's name; for one on this PC, then a line for each weight:
/// file|face|weight axis (the last empty when not variable)
fn save_choice(c: &Choice) {
    let Some(path) = choice_path() else { return };
    let mut text = format!("{}\n", c.name);
    if let Some(s) = &c.sys {
        for f in [&s.regular, &s.semibold] {
            let w = f.wght.map(|w| w.to_string()).unwrap_or_default();
            text += &format!("{}|{}|{}\n", f.path.display(), f.index, w);
        }
    }
    crate::settings::write_file(&path, text);
}

/// Last time's font, ready to use (None: Golos, which needs nothing more). A
/// font on this PC that's gone, or no longer reads, gives Golos.
fn read_choice() -> (Choice, Option<Loaded>) {
    let text = choice_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let mut lines = text.lines().map(str::trim);
    let name = lines.next().unwrap_or("").to_owned();
    if let Some(i) = BUILT_IN.iter().position(|(n, _, _)| *n == name) {
        let loaded = (i > 0).then(|| load_built_in(i));
        return (Choice { name, sys: None }, loaded);
    }
    let face = |l: Option<&str>| {
        let mut p = l?.split('|');
        let path = PathBuf::from(p.next()?);
        let index = p.next()?.parse().ok()?;
        let wght = p.next().and_then(|w| w.parse().ok());
        Some(Face { path, index, wght })
    };
    if let (Some(regular), Some(semibold)) = (face(lines.next()), face(lines.next())) {
        let sys = SysFont { name: name.clone(), regular, semibold };
        if let Some(loaded) = load_sys(&sys) {
            return (Choice { name, sys: Some(sys) }, Some(loaded));
        }
    }
    (Choice::default(), None)
}

/// Read at startup on the fonts thread (see main): last time's font. With
/// Golos (the default) that's only a look for font.txt: nothing else is read or
/// prepared until the list is opened.
pub(crate) struct StartFonts {
    choice: Choice,
    chosen: Option<Loaded>,
}

pub(crate) fn read_start() -> StartFonts {
    let (choice, chosen) = read_choice();
    StartFonts { choice, chosen }
}

// ── While the player runs ─────────────────────────────────────────────────────
/// The family of Golos and its fallbacks alone
const PLAIN: &str = "plain";

/// The fonts egui has: the fixed ones read at startup (icons, Segoe UI, emoji,
/// Golos), the one picked, the one being tried (the pointer on its name in the
/// list), and the fonts each name in the list is written in
pub(crate) struct FontState {
    base: FontDefinitions,
    caption: bool,
    pub(crate) choice: Choice,
    chosen: Option<Loaded>,
    /// The built-in fonts, prepared when the list is first opened (empty before)
    built_in: Vec<Loaded>,
    /// The name the pointer is on in the list: the whole player shows it
    preview: Option<String>,
    /// Fonts on this PC read while the list is open (dropped when it closes)
    sys_loaded: HashMap<String, Loaded>,
    /// Asked of the reading thread, not back yet
    pending: HashSet<String>,
    /// Files that didn't read as fonts (not asked for again)
    failed: HashSet<String>,
    /// When each font on this PC was last wanted (frames): only the 40 most
    /// recent are kept, however far the list is scrolled
    seen: HashMap<String, u64>,
    frame: u64,
    /// The fonts on this PC, once looked for
    pub(crate) sys: Option<Arc<Vec<SysFont>>>,
    scan: Option<Receiver<Vec<SysFont>>>,
    load_tx: Sender<SysFont>,
    loaded_rx: Receiver<(String, Option<Loaded>)>,
    /// Typed while the list is open: only fonts whose names have it are listed
    pub(crate) search: String,
    /// The list is open
    open: bool,
    /// It shows the fonts on this PC (its second page), not the built-in ones
    pub(crate) on_pc: bool,
    /// Where the mouse was when the page turned, until it moves
    turned_at: Option<egui::Pos2>,
    /// The fonts changed: given to egui before the next frame
    dirty: bool,
    /// The names whose own fonts egui has now (a name is written in the
    /// player's font until then)
    labels_given: HashSet<String>,
}

impl FontState {
    pub(crate) fn new(base: FontDefinitions, caption: bool, start: StartFonts) -> Self {
        let (load_tx, load_rx) = std::sync::mpsc::channel::<SysFont>();
        let (loaded_tx, loaded_rx) = std::sync::mpsc::channel();
        // One thread reads fonts from disk, newest request first (the name the
        // pointer is on now, before ones it has passed)
        let _ = std::thread::Builder::new().name("font reader".into()).spawn(move || {
            while let Ok(first) = load_rx.recv() {
                let mut batch = vec![first];
                batch.extend(load_rx.try_iter());
                for f in batch.into_iter().rev() {
                    if loaded_tx.send((f.name.clone(), load_sys(&f))).is_err() {
                        return;
                    }
                }
            }
        });
        FontState {
            base,
            caption,
            choice: start.choice,
            chosen: start.chosen,
            built_in: Vec::new(),
            preview: None,
            sys_loaded: HashMap::new(),
            pending: HashSet::new(),
            failed: HashSet::new(),
            seen: HashMap::new(),
            frame: 0,
            sys: None,
            scan: None,
            load_tx,
            loaded_rx,
            search: String::new(),
            open: false,
            on_pc: false,
            turned_at: None,
            dirty: false,
            labels_given: HashSet::new(),
        }
    }

    /// The font the player shows now: the one being tried, else the one picked
    fn showing(&self) -> Option<&Loaded> {
        if let Some(name) = &self.preview {
            if let Some(i) = BUILT_IN.iter().position(|(n, _, _)| n == name) {
                return if i == 0 { None } else { self.built_in.get(i).or(self.chosen.as_ref()) };
            }
            if let Some(l) = self.sys_loaded.get(name) {
                return Some(l);
            }
        }
        self.chosen.as_ref()
    }

    /// Everything egui is given. Each font family lists its fallbacks after it
    /// (for letters a font lacks): Golos, Segoe UI, Windows' emoji and symbols.
    pub(crate) fn definitions(&self) -> FontDefinitions {
        let mut defs = self.base.clone();
        let mut prop = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        // (the list's names not yet in their own font: Golos, whatever is tried)
        defs.families.insert(FontFamily::Name(PLAIN.into()), prop.clone());
        let mut semibold: Vec<String> = ["golos_sb", "segoe_sb"]
            .into_iter()
            .filter(|k| defs.font_data.contains_key(*k))
            .map(String::from)
            .collect();
        if let Some(ui) = self.showing() {
            defs.font_data.insert("ui".into(), ui.regular.clone());
            defs.font_data.insert("ui_sb".into(), ui.semibold.clone());
            prop.insert(0, "ui".into());
            semibold.insert(0, "ui_sb".into());
        }
        semibold.extend(prop.iter().cloned());
        defs.families.insert(FontFamily::Name("semibold".into()), semibold);
        if self.caption {
            let caption = std::iter::once("caption".to_owned()).chain(prop.iter().cloned()).collect();
            defs.families.insert(FontFamily::Name("caption".into()), caption);
        }
        // While the list is open: each name in it in its own font
        let labels = BUILT_IN
            .iter()
            .zip(self.built_in.iter().filter(|_| self.open))
            .map(|((n, _, _), l)| (*n, l))
            .chain(self.sys_loaded.iter().map(|(n, l)| (n.as_str(), l)));
        for (name, l) in labels {
            let key = format!("label:{name}");
            defs.font_data.insert(key.clone(), l.regular.clone());
            let family = std::iter::once(key.clone()).chain(prop.iter().cloned()).collect();
            defs.families.insert(FontFamily::Name(key.into()), family);
        }
        defs.families.insert(FontFamily::Proportional, prop);
        defs
    }

    /// Each frame, before anything is drawn: fonts read from disk come in, and
    /// any change is given to egui
    pub(crate) fn update(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.scan {
            if let Ok(list) = rx.try_recv() {
                self.sys = Some(Arc::new(list));
                self.scan = None;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
        }
        self.frame += 1;
        for (name, loaded) in self.loaded_rx.try_iter() {
            self.pending.remove(&name);
            match loaded {
                Some(l) if self.open => {
                    self.sys_loaded.insert(name, l);
                    self.dirty = true;
                }
                Some(_) => {}
                None => {
                    self.failed.insert(name);
                }
            }
        }
        // At most 40 fonts and 150 MB kept (a few Chinese / Japanese fonts are
        // 20–30 MB each): the ones longest out of view go first
        const KEEP: usize = 40;
        const KEEP_BYTES: usize = 150 << 20;
        let total = |m: &HashMap<String, Loaded>| m.values().map(|l| l.bytes).sum::<usize>();
        if self.sys_loaded.len() > KEEP || total(&self.sys_loaded) > KEEP_BYTES {
            let mut by_age: Vec<(u64, String)> = self
                .sys_loaded
                .keys()
                .filter(|n| self.preview.as_ref() != Some(*n))
                .map(|n| (self.seen.get(n).copied().unwrap_or(0), n.clone()))
                .collect();
            by_age.sort_unstable();
            for (_, n) in by_age {
                if self.sys_loaded.len() <= KEEP && total(&self.sys_loaded) <= KEEP_BYTES {
                    break;
                }
                self.sys_loaded.remove(&n);
            }
            self.dirty = true;
        }
        if !self.pending.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
        if std::mem::take(&mut self.dirty) {
            ctx.set_fonts(self.definitions());
            self.labels_given = if self.open {
                BUILT_IN.iter().map(|(n, _, _)| (*n).to_owned()).chain(self.sys_loaded.keys().cloned()).collect()
            } else {
                HashSet::new()
            };
        }
    }

    /// The list opened, at the built-in fonts
    pub(crate) fn opened(&mut self) {
        if self.open {
            return;
        }
        self.open = true;
        self.search.clear();
        if self.built_in.is_empty() {
            self.built_in = (0..BUILT_IN.len()).map(load_built_in).collect();
        }
        self.dirty = true;
    }

    /// To the fonts on this PC, which are looked for now (once a run), or back to the
    /// built-in ones. `pointer`: where the mouse is, on a row it didn't go to.
    pub(crate) fn turn_page(&mut self, pc: bool, pointer: Option<egui::Pos2>) {
        self.on_pc = pc;
        self.search.clear();
        self.try_font(None);
        self.turned_at = pointer;
        if pc && self.sys.is_none() && self.scan.is_none() {
            let (tx, rx) = std::sync::mpsc::channel();
            let _ = std::thread::Builder::new().name("font list".into()).spawn(move || {
                let _ = tx.send(scan_pc());
            });
            self.scan = Some(rx);
        }
    }

    /// Has the mouse stayed put since the page turned? The name under it then isn't
    /// one it went to: not tried, nor picked by the second half of a double-click
    pub(crate) fn just_turned(&mut self, pointer: Option<egui::Pos2>) -> bool {
        if self.turned_at.zip(pointer).is_none_or(|(a, b)| a.distance(b) > 3.0) {
            self.turned_at = None;
        }
        self.turned_at.is_some()
    }

    /// The list closed: back to the font picked, the others' files let go
    pub(crate) fn closed(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        self.on_pc = false;
        self.turned_at = None;
        self.preview = None;
        self.sys_loaded.clear();
        self.pending.clear();
        self.seen.clear();
        self.dirty = true;
    }

    /// The family a name in the list is written in: its own font once read, Golos
    /// until then (not the player's font, which changes as fonts are tried)
    pub(crate) fn label_family(&self, name: &str) -> FontFamily {
        if self.labels_given.contains(name) {
            FontFamily::Name(format!("label:{name}").into())
        } else {
            FontFamily::Name(PLAIN.into())
        }
    }

    /// A font on this PC is wanted (its name is in view, or the pointer is on it)
    pub(crate) fn want(&mut self, f: &SysFont) {
        self.seen.insert(f.name.clone(), self.frame);
        if self.failed.contains(&f.name) {
            return;
        }
        if !self.sys_loaded.contains_key(&f.name) && self.pending.insert(f.name.clone()) {
            let _ = self.load_tx.send(f.clone());
        }
    }

    /// The pointer is on a name in the list (None: it left the list)
    pub(crate) fn try_font(&mut self, name: Option<&str>) {
        if self.preview.as_deref() != name {
            self.preview = name.map(str::to_owned);
            self.dirty = true;
        }
    }

    /// A font picked from the list: kept, and remembered
    pub(crate) fn pick(&mut self, name: &str) {
        if let Some(i) = BUILT_IN.iter().position(|(n, _, _)| *n == name) {
            self.choice = Choice { name: name.to_owned(), sys: None };
            self.chosen = (i > 0).then(|| self.built_in.get(i).cloned().unwrap_or_else(|| load_built_in(i)));
        } else {
            let Some(f) = self.sys.as_ref().and_then(|s| s.iter().find(|f| f.name == name).cloned()) else { return };
            let Some(l) = self.sys_loaded.get(name).cloned().or_else(|| load_sys(&f)) else { return };
            self.choice = Choice { name: name.to_owned(), sys: Some(f) };
            self.chosen = Some(l);
        }
        save_choice(&self.choice);
        self.dirty = true;
    }
}

#[cfg(test)]
impl SysFont {
    /// A font by name only, as if it were on this PC
    pub(crate) fn named(name: &str) -> Self {
        let face = Face { path: PathBuf::new(), index: 0, wght: None };
        SysFont { name: name.to_owned(), regular: face.clone(), semibold: face }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows' font folder is read when its fonts are asked for, not when the menu is
    /// passed over (it took a hard disk a second or more), and once a run
    #[test]
    fn the_pcs_fonts_are_looked_for_when_asked_for() {
        let start = StartFonts { choice: Choice::default(), chosen: None };
        let mut fonts = FontState::new(FontDefinitions::default(), false, start);
        fonts.opened();
        assert!(fonts.scan.is_none() && fonts.sys.is_none());
        fonts.turn_page(true, None);
        assert!(fonts.on_pc && fonts.scan.is_some());
        // (closed and opened again: the built-in ones first)
        fonts.closed();
        fonts.opened();
        assert!(!fonts.on_pc);
        fonts.scan = None;
        fonts.sys = Some(Arc::new(Vec::new()));
        fonts.turn_page(true, None);
        assert!(fonts.scan.is_none());
    }
}
