<div align="center">

<img src="assets/icon.png" width="96" alt="">

# Rust Media Player

**A fast, good-looking video, music and picture player for Windows, built on mpv.**

Plays just about anything: local files, YouTube and other sites, music with a live visualizer,
and pictures with smooth zoom.
No clutter, no history, no telemetry.

[![Build](https://github.com/kbc8090/rust-mediaplayer/actions/workflows/build.yaml/badge.svg)](https://github.com/kbc8090/rust-mediaplayer/actions/workflows/build.yaml)

<!-- HERO: a video playing with the controls showing and the seek-bar thumbnail
     preview up (hover the seek bar). 1280×720-ish window, PNG. -->
<img src="docs/hero.png" width="860" alt="Rust Media Player playing a video, with the seek bar's thumbnail preview">

</div>

---

## Highlights

- **Plays nearly everything.** Videos, music and pictures, through [mpv](https://mpv.io): MP4,
  MKV, AVI, WebM, MP3, FLAC, AAC, Opus, JPG, PNG, GIF, WebP, AVIF, HEIC, JPEG XL, M3U playlists and
  more.
  Even straight out of **.zip, .rar and .7z** archives, without unpacking them.
- **Online video.** Paste a YouTube (or other site) link and it plays, using
  [yt-dlp](https://github.com/yt-dlp/yt-dlp). Pick the quality, codec and audio language, save the
  video, or save just a clip of it. Live streams show as **● Live**.
- **Music made to look at.** Three visualizer styles (Bars, Wave and Circle), an album-art
  screen, and the song's details: title, artist, album, year and the exact format
  (`FLAC · 16-bit · 44.1 kHz`, `MP3 · (VBR) 245 kb/s`).
- **Playlists that keep up.** Open or drop a handful of files and they become a playlist in the
  same order Explorer shows them. A slide-out panel shows each song's progress, with
  shuffle and replay.
- **A proper picture viewer.** Smooth zoom and panning, fit or actual size, rotate, mirror,
  set as wallpaper, and arrows to step through the folder.
- **Looks like it belongs on Windows 11.** A frameless window with your Windows accent colour,
  frosted-glass menus, snapping to screen edges, and controls on the taskbar thumbnail.
  Pick its font from seven built in, or any font on your PC.

---

## Video

<!-- A video in full swing, or the seek bar hovered on a YouTube video so the
     "most replayed" hill shows. -->
<img src="docs/video.png" width="860" alt="Hovering the seek bar of an online video">

- **Seek-bar thumbnails** for local files and online videos, with chapter titles above them
- **YouTube's "most replayed" graph** rises above the seek bar while you hover it
- **Picture & Sound** (`E`): brightness, contrast, colour temperature, sharpening, denoising,
  debanding, deinterlacing, smooth motion and high-quality upscaling
- Frame-by-frame stepping (`D` / `F`), rotating, mirroring and playback speed
- **Quality button** for online videos: switch between the qualities a video comes in while
  it plays, or to just its sound
- **Subtitles button**: a list of the file's subtitle tracks, named by language, with Off
- Hardware decoding when you want it (`H`). It's off by default: software decoding starts files
  faster and avoids some graphics drivers' glitches
- Skipping with `←` / `→` shows how far you jumped right on the seek bar (`+15`), and where
  you are in the top left (`1:02 / 3:21`)
- **Save clip as**: mark a start and end on the seek bar and save just that part of any video,
  local or online

## Music

<!-- Two screenshots side by side work well here: the Circle visualizer with a
     cover inside it, and the Wave. -->
<p align="center">
  <img src="docs/music-circle.png" width="49%" alt="The Circle visualizer with the album cover inside it">
  <img src="docs/music-wave.png" width="49%" alt="The Wave visualizer">
</p>

- **Bars, Wave or Circle** visualizers, drawn from the music itself (low CPU, no GPU-heavy effects)
- **Album art** screen with the cover, or a slowly drifting details card when a song has none
- The song's details from its tags, and its format and bitrate in the title bar
- A **10-band equalizer**, night mode, dialogue boost, crossfeed and more. (Normalize volume
  evens out videos only: songs keep their own loud and quiet parts.)
- **Choose where the sound plays** (speakers, TV, headphones) in Picture & Sound. If that device
  isn't connected, the Windows default plays instead.

## Pictures

<!-- A photo open with the picture toolbar showing at the bottom and the mouse
     over the right-hand arrow, so the arrow shows. -->
<img src="docs/pictures.png" width="860" alt="A photo open, with the picture toolbar and the next-picture arrow">

- A floating toolbar: previous / next, zoom, **fit to window**, **actual size (1:1)**, rotate,
  mirror, set as wallpaper and full screen
- **Smooth zoom** with the mouse wheel, and drag to move around a zoomed picture
- Step through the folder with `←` / `→` or the arrows at the window's sides
- Small pictures open at their own size instead of being blown up; double-click a picture to
  switch between fitting the window and its own size
- The picture's size and file size under its name in the top bar (`4096 × 2519 · 667 KB`)
- **Animated GIFs and WebPs** loop, with play / pause in the toolbar
- Phone photos open whole and the right way up, iPhone HEIC photos included, and turn and
  mirror like any other picture
- **Set as wallpaper** works with any picture the player opens (HEIC, JPEG XL, WebP, AVIF, HDR
  pictures and more). It's set exactly as you see it: turned, mirrored, with HDR brought down to
  normal colours.

## Playlists

<!-- A short clip (MP4 or GIF) of opening several songs from Explorer, the
     playlist sliding out from its tab, and clicking a song. -->
<img src="docs/playlist.png" width="860" alt="Opening several songs, and the playlist sliding out">

- Select several files in Explorer and press **Open**, or drag them in: they play as a playlist,
  in Explorer's order
- Drop a **folder** (or use Explorer's **Send to** on it) to play everything in it, or an **archive** (.zip, .rar, .7z) to play what's
  inside. One with several kinds of files asks which to play.
- `.m3u` playlists, shuffle, "replay when it ends", and a small **Up next** card
- Each entry shows its length, videos and files inside archives included, and the playing
  row fills as it plays

## Drag and drop

<!-- A GIF of dragging a song (or a few) over the window: the blur, the frame
     and "FLAC" / "8 SONGS" in big letters. -->
<img src="docs/drop.png" width="860" alt="Dragging songs over the player">

Drag something over the window and it tells you what it is (**FLAC**, **MP4**, **8 SONGS**)
before you let go, and greys out anything it can't play.

---

## Download

Grab the [**latest build**](https://github.com/kbc8090/rust-mediaplayer/releases/download/latest/RustMediaPlayer-windows.zip)
(always the newest: updated with every change) or a numbered version from the
[**Releases**](https://github.com/kbc8090/rust-mediaplayer/releases) page, unzip it anywhere and
run `RustMediaPlayer.exe`.

Everything it needs comes in the zip: libmpv, yt-dlp, Deno (which yt-dlp uses for YouTube)
and a small FFmpeg for saving clips. Nothing is installed.

**Requires** Windows 10 or 11, 64-bit.

## Keyboard shortcuts

| Key | Action | | Key | Action |
|---|---|---|---|---|
| `Space` | Play / pause | | `Ctrl+O` | Open file |
| `←` `→` | Back / forward 5 seconds | | `Ctrl+U` | Open URL |
| `←` `→` (pictures) | Previous / next picture | | `Ctrl+V` | Play a copied link |
| `↑` `↓` / wheel | Volume (pictures: wheel zooms) | | | |
| `M` | Mute | | `Ctrl+S` | Save video (online videos) |
| `P` / `N` | Previous / next file | | `Ctrl+Shift+S` | Save clip |
| `D` / `F` | Previous / next frame | | `[` `]` | Clip start / end at the playhead |
| `Enter` / double-click | Full screen | | `Z` | Zoom the seek bar around the clip |
| `Esc` | Leave full screen / close menu | | `E` | Picture & Sound |
| `R` | Rotate 90° | | `L` | Playlist |
| Right-click | Main menu (on a song in the playlist: seek it) | | `Tab` | Video info |
| Media keys | Play / pause, next, previous | | `H` | Next decoding method |

## Privacy

- No recent-files list and no watch history: nothing about what you play is saved.
- No telemetry, accounts or ads.
- Settings are plain text files in `%APPDATA%\rust-mediaplayer` (including where the window
  goes, remembered separately for videos, pictures and music, and your font if you picked one). The one other file there is a
  converted wallpaper (`wallpaper-1.jpg` or `-2.jpg`), kept because Windows reads it back.
  Delete the folder and the player starts fresh.
- The only network access is what you ask for: opening an online link (through yt-dlp), and
  fetching a newer yt-dlp when a link fails because the site has changed.

## Building from source

The [build workflow](.github/workflows/build.yaml) is the reference: it fetches the newest
libmpv, builds the player with `cargo build --release`, and bundles yt-dlp, Deno and FFmpeg next
to it. To build locally you need Rust (MSVC toolchain) and `libmpv-2.dll` plus an import
library for it. The workflow shows how to make one.

## Built with

[mpv](https://mpv.io) · [yt-dlp](https://github.com/yt-dlp/yt-dlp) ·
[FFmpeg](https://ffmpeg.org) · [egui](https://github.com/emilk/egui) ·
[Symphonia](https://github.com/pdeljanov/Symphonia) · [Deno](https://deno.com) ·
[Golos Text](https://github.com/googlefonts/golos-text-font) and other
[Google Fonts](https://fonts.google.com) (see `assets/fonts`)

## License

<!-- TODO: pick a license (MIT is the common choice for apps like this). Without one,
     others can look at the code but have no right to use or share it. -->
