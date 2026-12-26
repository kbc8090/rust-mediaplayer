---
name: library-updates
description: Check the player's libraries for updates (the Rust crates, plus libmpv, yt-dlp, Deno and the ffmpeg pin), tell Kyle in plain words what changed, apply the safe updates, check they build for Windows, and push so GitHub Actions makes a new release. Use when Kyle asks to check or update the libraries / dependencies / "the stuff we use" (he means to every few weeks).
---

# Library updates

Kyle has no programming background: the report is plain words, short, one
line per change that matters to him. He never builds locally; pushing to
`main` is what makes his new build.

## 1. What could be updated

**Compatible updates** (bug-fix and minor versions, applied by `cargo update`):

```bash
rustup target add x86_64-pc-windows-msvc   # once per machine; check only, no MSVC needed
cargo tree --target x86_64-pc-windows-msvc -e normal,build --prefix none | awk '{print $1" "$2}' | sort -u > before.txt
cargo update
cargo tree --target x86_64-pc-windows-msvc -e normal,build --prefix none | awk '{print $1" "$2}' | sort -u > after.txt
join -a1 -a2 -e - -o 0,1.2,2.2 before.txt after.txt | awk '$2!=$3'
```

Only what's in the Windows build matters: `cargo update` also moves Android,
Linux and Wayland crates that never reach Kyle's .exe; leave those out of the
report. (A crate listed twice in the join with versions swapped is two
versions present both before and after: not a change.) Put the before / after
files in the scratchpad, not the repository.

**New major versions** of the direct dependencies in `Cargo.toml` (egui 0.39,
libmpv2 8, symphonia 0.7…), which `cargo update` never takes: ask crates.io,
with a generic User-Agent, for each one's newest stable version:

```bash
curl -s -A "cargo-version-check" https://crates.io/api/v1/crates/<name> | python3 -c "import sys,json;print(json.load(sys.stdin)['crate']['max_stable_version'])"
```

Don't apply these. Report them, say what they'd bring and how much work they'd
be, and let Kyle decide. A new egui is a real job: see the "egui 0.37 / 0.38"
notes in CLAUDE.md for what had to be kept looking as it did.

**Fetched by the build itself, nothing to do:** libmpv (the newest weekly
build on SourceForge, the mpv-player-windows project's libmpv folder: say how
recent the newest one is), yt-dlp and Deno (latest releases, and yt-dlp updates
itself). The small ffmpeg.exe is pinned on purpose (`FFMPEG_VERSION` in
`.github/workflows/build.yaml`): it only copies and joins, so a newer FFmpeg
changes nothing for it.

One thing to look at for yt-dlp: which devices it asks YouTube as. The player leaves
out the one that needs Deno (`QUICK_WAY` in `src/online.rs`: `default,-tv_samsung`),
which makes links open in half the time. In the newest yt-dlp (PyPI),
`yt_dlp/extractor/youtube/_video.py`: `_DEFAULT_CLIENTS` should still have that one
and another that's also in `_DEFAULT_JSLESS_CLIENTS`. If the names changed, links
still open, only slowly again: change the name.

## 2. What changed

For each crate that changes, read what changed between the two versions:
- After `cargo check` both versions are under `~/.cargo/registry/src/*/<crate>-<version>/`.
  Read its CHANGELOG.md (or CHANGES.md / RELEASES.md) entries in between.
- No changelog: compare the code (`diff -ru <old>/src <new>/src`). Skip
  comment-only changes.

Look hardest at what the player uses directly: eframe / egui / epaint /
egui_glow / egui-winit / winit (window, drawing, text), libmpv2, symphonia
(the visualizer's songs), serde_json (yt-dlp's answers), jpeg-encoder
(wallpaper), realfft, and clipboard-win / webbrowser (copy-paste, links).
Check a change against what the player really does before calling it a
change Kyle will notice. For example, the player turns font hinting off, so a
hinting fix changes nothing for it.

## 3. Check, then push

```bash
cargo check
cargo check --target x86_64-pc-windows-msvc
```

Both must pass with no new warnings. If one fails, find the cause (read the
error and the crate's changes). Don't push a guess. If an update can't be
made to work, pin that crate back (`cargo update -p <crate> --precise <old>`)
and say so.

Commit `Cargo.lock` with a message like `Library updates: egui 0.38.1, serde_json 1.0.157, …`
(the ones that matter, then "and N helper libraries"), and push to `main`.
Don't watch the build: say it's pushed (about 5 minutes).

## 4. The report to Kyle

1. **What changed for him.** One line each, in plain words. Usually most of it
   is "nothing you'll notice": say so plainly rather than padding it.
2. **The rest,** grouped: "internal fixes in N helper libraries".
3. **Bigger updates waiting** (new major versions), with a recommendation.
4. **The things the build fetches itself:** how recent libmpv is, and that
   yt-dlp and Deno are always the newest.
5. Pushed: the new build is ready in about 5 minutes.
