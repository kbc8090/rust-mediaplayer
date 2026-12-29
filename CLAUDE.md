# Notes for Claude

Rust Media Player: a Windows video, music and picture player. Rust,
eframe/egui 0.38 (OpenGL, "glow"; winit 0.30) for the window and controls, libmpv
(libmpv2 crate 7.x) for decoding and drawing the video. The owner is Kyle.

## Working with Kyle

- **No programming background assumed.** Explain what a change does and why
  in plain words, not code. Keep answers short and concrete.
- **How changes get to him:** Claude commits straight to `main` and pushes.
  GitHub Actions builds it (about 5 minutes) and publishes the result as the
  `latest` release:
  https://github.com/kbc8090/rust-mediaplayer/releases/download/latest/RustMediaPlayer-windows.zip
  Don't watch the build (it costs usage): tell him it's pushed. If he reports
  a failed build, check it then (`gh run list`, `gh run view --log-failed`). He has no Rust toolchain and little disk space, so
  he never builds locally.
- **Check before pushing:** `cargo check` (it runs on Linux too: the Windows
  calls are declared by hand, so the whole crate checks). `cargo check --target
  x86_64-pc-windows-msvc` also works here (after `rustup target add`), for the
  crates only the Windows build uses.
- **The real player runs here under Wine** (Dec 2026): `apt-get update`, then
  wine64, gcc-mingw-w64-x86-64, xvfb, xdotool, imagemagick, pulseaudio; build for
  `x86_64-pc-windows-gnu` in another target folder (import library: `dlltool`
  from the exports of the libmpv-2.dll in the mpv-dev download), run it with
  `env -i` (Wine crashes with this machine's environment). Links: a stand-in
  yt-dlp.exe that prints JSON, and a local server. Also runs `cargo test`. Always
  look at the real player as well: a note that was never drawn passed every test.
- **Library updates:** Kyle asks every few weeks ("check the libraries"):
  follow `.claude/skills/library-updates`.
- **Mockups first** for anything visual (icons, layout, colours): show
  options and let him pick before building.
- **He tests on:** Windows 10, AMD Radeon RX 570 (OpenGL driver quirks, see
  below), 1080p 144 Hz screen, files on an old hard disk. Processor: a Xeon X5675
  (2010, no AVX / AVX2), so never libmpv's "v3" builds: the player wouldn't start.
- **Don't add:** a log file, a recent-files list or any history (privacy), or
  extra files beside the .exe unless needed. Video comes first; pictures and
  music are second.
- He is tired of chasing bugs: find the real cause (measure, reproduce, read
  logs) rather than sending guesses one after another.

## Layout

- `src/main.rs`: the app (`FluentMediaPlayer`): opening files, the frame loop,
  drawing the video and pictures, window state.
- `src/controls.rs`: top and bottom bars, the picture bar, hand-drawn icons.
- `src/mpv_link.rs`: the mpv thread (every mpv call except drawing).
- `src/taskbar.rs`: Win32: taskbar buttons and badges, full screen, window
  placement, single instance, file-type registration, cursors.
- `src/render.rs`: mpv's drawing calls for the main picture (its render API).
- `src/pace.rs`: smooth motion on a second screen: waiting for its refresh.
- `src/heavy.rs`: 4K60: waiting for the first picture to be drawn (videos with no sound too),
  decoding ahead, late pictures, VP9 links in strips.
- `src/quality.rs`: changing an online video's quality while it plays (mpv's side).
- `src/files.rs`: which files open, folder listing and sorting, playlists,
  picture header checks.
- `src/adjust.rs`: Picture & Sound and equalizer panels, the video filter chain.
- `src/online.rs`: YouTube and other links (yt-dlp, Deno, ffmpeg.exe).
- `src/settings.rs`: settings.txt and the window files in
  `%APPDATA%\rust-mediaplayer`.
- `menus.rs`, `glass.rs` (frosted backgrounds), `thumbs.rs` (seek thumbnails),
  `visualizer.rs`, `splash.rs`.
- `build.rs`: icons (ids 2 = picture, 3 = music) and the libmpv delay-load.
- `.github/workflows/build.yaml`: builds a small ffmpeg.exe (copies and joins;
  see "Links and saving" for its few decoders), downloads the newest libmpv, builds and bundles everything.

## Decisions already made (don't undo without asking)

- **Pictures:** mpv draws the whole picture once into the player's own
  texture; zoom and pan are a GPU copy of that. mpv's own video-zoom is never
  used for pictures (it snaps to whole pixels: jumpy zoom).
- **JPEGs:** opened with `demuxer-lavf-format=jpeg_pipe,frames=1` (only when
  the file starts with FF D8). Newer FFmpeg's `jpeg_mpf` reader cuts off the
  bottom of phone photos (green bar), and phone photos hide a second
  "gain map" picture that mpv would otherwise switch to after a second.
- **Going from picture to picture (Dec 2026, Kyle: no preloading, no other decoder):**
  FFmpeg's first look at a file is skipped (`demuxer-lavf-probe-info=no` in
  `picture_options`): it read each picture twice (open + decode, 12 MP: PNG 334 → 131
  ms, WebP 210 → 110, AVIF 108 → 47, JPEG XL 283 → 75, JPEG 82 → 67). Not for moving
  WebP / PNG (`Look::moves`): without it mpv doesn't know their number of frames. And of
  the three drawings per step only the one shown is made (`Renderer::take`). Measured,
  no gain: threads, `vd-lavc-fast`, direct rendering, reading the file in one go;
  JPEGs at half size (`lowres`): 5%. What's left is mpv's decoding itself. Timing
  steps under Wine: open files by their full path (a short one waits 1.5 s).
- **Pictures opened slower than videos (Dec 2026, Kyle noticed):** true: mpv says how big a
  picture is only after the player has picked it up, and that was done while drawing, so it was
  drawn a redraw later (videos are drawn at once). Now it's picked up at the start of the redraw
  (`pick_up`; mpv answers in about 1 ms) and drawn in that one. Until drawing starts, under
  Wine: from Explorer 118 -> 80 ms (1920 x 1280), 141 -> 122 (12 MP; a small video: 89),
  next / previous 10-40 ms sooner; still one drawing each. Not mpv's `video-latency-hacks`,
  which gives the same: a WebP then ends at once and, as it loops, is opened over and over.
- **A picture at rest costs nothing (Dec 2026):** Kyle saw 15% CPU / 13% GPU on a small
  JPEG. A JPEG has `frames=1`; Denoise came on once its size was known, mpv drew it
  again, took that for the file's end and, with Repeat, opened it over and over (160
  times a second). So Denoise is for videos only (`denoise_suits`, Kyle agrees), and
  a JPEG is never repeated (`wants_loop`). And a still picture (mpv has it "playing"
  for good) and the home screen no longer redraw four times a second: only to hide the
  mouse and the bars (`still_wake`). Measuring this under Wine: count redraws, not
  CPU; any winit window, even an empty one, takes half a core there.
- **Pictures with transparency:** flattened onto the grey background by a
  video filter first. The AMD driver speckled RGBA pictures without it. It's slow (12 MP:
  0.14 s, more than opening a BMP), so since Dec 2026 only for files whose header says
  they may have it (`Look::alpha`: PNG, WebP, JPEG XL, TIFF, BMP; in doubt, yes), and
  in rgb24, not gbrp (0.05 s less, same look). BMP 217 → 77 ms, TIFF 264 → 108, JPEG XL
  265 → 122, RGBA PNG 319 → 265. JPEGs never had it.
- **Grey background** for pictures: #2B2C30.
- **Hardware decoding** is off by default: software starts files faster, the
  RX 570 can't decode AV1, and AMD hardware decoding garbled frames.
- **Smooth motion** (off by default; only under 40 fps): draws at every refresh,
  and mpv must know the rate. Kyle's setup (Dec 2026): 144 Hz monitor + 60 Hz 4K
  TV. With the window on the TV the driver's vsync still ran at 144 (Tab: "60 Hz"
  but 153 redraws/s, "late" = "mistimed", both climbing), so there `pace.rs`
  switches vsync off and waits for that screen's own refresh (D3DKMT); used only
  when another monitor has a different rate, and it gives up (smooth motion off
  there) if Windows doesn't answer. Window changing monitor: a Windows message
  (`take_monitor_changed`), not a timer, as Kyle asked. Windows' "59 Hz" is 59.94
  (`exact_hz`; the fraction is asked from the display settings, `config_rates`). It only helps where the rates don't divide (24 fps on 60 Hz).
  At 4K it drops frames on the 144 Hz monitor, not on the TV (Kyle: leave it as is,
  no switching itself off): each new picture must be drawn within one refresh, 7 ms
  there, 17 ms on the TV. Reading Tab's counters (simulated with libmpv, a clip with
  sound: without sound mpv never counts "mistimed"): late = mistimed with nothing
  dropped is a wrong refresh rate; late > mistimed with some dropped is drawing that
  takes too long (new pictures 8 ms over: 12.8 / 8.5 / 1.5 a second at 144 Hz, none
  at 60 Hz; Kyle's 133 / 81 / 26 fits).
- **Coming out of full screen** shows a one-frame glitch: an OpenGL/Windows
  limit. Tried and reverted: an erase fill, an extra paint on resize.
- **Window placement** is remembered separately for videos, pictures and
  music (`window.txt`, `window-picture.txt`, `window-music.txt`). It switches
  only when a file is *opened* (Explorer, drop, Open), not when stepping
  through a folder that mixes kinds. Opened in full screen: the new kind's place is
  where it goes on leaving that (`place_after_fullscreen`). At startup `place_hidden`
  puts the window in real pixels before it shows: winit counts the saved place in the
  main screen's scaling, not the one the window was on.
- **Not wanted for now:** a second mpv for decoding the next picture ahead;
  decoding JPEGs ourselves (possible later project for faster browsing).
- **Spotify playlists, tried and removed (Nov 2026; Kyle may come back to it):**
  a .txt of "Artist - Title" lines (TuneMyMusic export) played from YouTube
  Music, each song looked up with yt-dlp just before it played (commit
  0a97133, reverted). Too slow per song: two yt-dlp runs each. If revisited:
  find *and* download the next song (AAC, format 140: the visualizer's
  Symphonia can't decode Opus) while one plays, current + next only. Spotify's
  own API needs Premium since Feb 2026 (Kyle has none); DRM rules out its audio.
- **Quality button (Dec 2026, Kyle's pick "B"):** the quality as text, not a cog;
  only for online videos, not live ones; always with the frame rate ("1440p24",
  his wish). For that video only; Save video follows it. The row doesn't move when
  it's changed (the button is as wide as the longest name).
- **Changing the quality (`quality.rs`):** the old one plays on until the new one
  takes over at a key frame ahead (2-6 s after the click), the sound untouched, the
  last picture held about as long as a jump over the network takes (0.15-0.4 s;
  `lead_for`: time to spare only for streams heavier than 1440p30, where a late
  start is slow to catch up). Then white runs through the button's grey text once
  (`sweep`, Kyle wanted a very subtle cue). Not plain `video-add`: mpv reads a stream added while
  playing from the *start of the video* and decodes its way to now (25-30 s for
  Kyle, never for 4K). My tests missed it: the clip was 26 s long. Test links with
  a video of minutes, minutes in, and YouTube's kind of files (fragmented MP4,
  10 MB requests). Nor by opening the link again (4 s of silence), nor mpv's
  `all_formats` (sound gaps).
- **Quality changes, found the hard way (Dec 2026):** `estimated-vf-fps` is the sign
  that a new track has *shown* a picture; `video-params` is there before (its size
  before anything is decoded), so a PC that couldn't keep up looked done with the
  picture frozen. Never `video-reload`: an added stream is read from the video's
  start again (H froze the picture); setting `vd-lavc-threads` restarts the decoder
  by itself. A jump to before the key frame lands on the key frame: until the whole
  stream is there, `jump` remembers where it was going. If the new one doesn't open
  after mpv was switched over: back to the old one (`before`). The tests in
  quality.rs run the real mpv (under Wine, see above), on videos written out in
  their address.
- **GIF / WebP:** always loop (`wants_loop`), also in a playlist (a still
  picture never ends either). The picture bar's play / pause slides in to the
  left (0.3 s; out in 0.16 s), with a highlight sliding over to it (Kyle's
  pick, "C", after the claude.ai chat/code switch). From GIF to GIF it stays
  open until mpv says whether the new one moves (`pic_animated_known`, at most
  1.5 s); any other kind of picture closes it at once. For a still one mpv never gives a
  number of frames (it stayed 1.5 s): "image" on its track says it (`Snapshot::image`).
- **Top bar text (Dec 2026):** the file name, the menu button's lines and, for
  a picture, its "4096 × 2519 · 667 KB" on a line under the name (12.5 px,
  near-white, aligned with the name) have a soft dark glow (`glow_text`,
  `GLOW`), so they read on pale pictures. Tried and reverted: the picture's
  kind / size on the right in an accent tag like a song's "MP3" (Kyle didn't
  like it). Open, Kyle living with it first: no top fade for pictures, with
  the window buttons glowing too (mocked up; he leaned "leave it").
- **Title bar over a picture (Dec 2026, Kyle marked it in a screenshot):** it moves the window
  (usual cursor) only in a strip as high as the window's buttons, right across, and on the
  size line under the name; in full screen only on the name and that line. The rest of the
  64 px shade is the picture's: hand, dragging it (`title_bar_parts`). egui lets nothing
  through what an area takes up, a hover-only `allocate_rect` too. Videos: the whole bar.
- **Asking mpv for its state (Dec 2026, Kyle: not more often than needed):** ten times
  a second while playing (0.2 ms each, 0.2% of a core), twice a second while paused,
  on a still picture or with nothing open; a click, key or mpv's "playing again" is
  read at once. The seek bar runs on by itself in between (next entry).
- **The seek bar in clips of 2-4 s (Dec 2026, Kyle sent two):** 0.1 s is 30-45 px there. It
  jumped 26-73 px after setting off (for 0.4 s after opening it counted by itself, a leftover of
  the rule that keeps the volume slider still, then was put where mpv is), and stopped at 96%
  (the last picture's time; the file's length is a bit longer). Now `bar_time` (main.rs): after
  opening or jumping it waits until mpv says it plays from there (`Jump`: mpv's restart event,
  which comes for every jump, also paused; tested), then only ever *runs*: up to twice as fast
  while behind, half as fast while ahead, evenly in between. mpv's time is that of the picture
  that's up, so being up to one picture ahead of it is right: correcting that made it uneven
  (+-15%, now within 4%). By time, not by redraws (500 Hz screens). At the end it goes on to the
  full length if that's under 1 s away; on Repeat too, before starting over. No extra readings.
- **F made the seek bar jump ahead and back (Dec 2026, short clips):** mpv's `frame-step` plays
  for a moment and pauses again; the bar took that for playing (up to 3 pictures too far, then
  back). Now `Snapshot::stepping`: paused for the player until mpv has paused again (a second at
  most; not in songs, where F does nothing to mpv). D is a jump for mpv and was right. After
  either the player redraws until the new place has been read (`Step`): paused, nothing else does.
- **"+15" in the seek bar's knob (Dec 2026, Kyle, after YouTube's new one):** the arrow keys turn
  the knob into a pill with the seconds for 1.5 s (`draw_skip`; presses that quick add up), and
  the pop-up in the top left has only "1:02 / 3:21" now, 2 px bigger. Kyle: nothing about when the
  controls show or hide was to change (I'd begun on a seek bar by itself for when they're hidden).
  In a window any key brings them up; in full screen the arrows don't, so there only the time shows.
- **No raw mouse reports (Dec 2026):** winit asks Windows for every report a mouse sends
  (Kyle's: 1000 a second; he may get an 8000 Hz one), which only games need:
  `stop_raw_mouse` takes that back at startup. Moving the mouse still redraws (hover,
  the bars), at most once per screen refresh: 3.6% CPU / 6% GPU on his PC, normal.
  Under Wine 8000 Hz stops the drawing either way (not known if Windows does).
  Testing drags there: delete window.txt before each run (the window's place is
  remembered), and hold the button 0.15 s before moving.
- **No crash.log:** the panic message box only (the no-log-file rule). The release
  build must *unwind* (`panic = "abort"` is gone, Dec 2026): Symphonia can panic on a
  damaged song, which `visualizer::guarded` catches (no box then); any other panic
  shows the box and closes the player, whichever thread it was on.
- **Out of mpv's way (Dec 2026 review, Kyle: hard disk, old PC):** files are read 8 s
  ahead (`read_ahead`; mpv's own is 1 s with `cache=no`, however many MB are allowed).
  Playlists, folders and dragged folders are read on other threads (`open_list`,
  `peek_folder`). A playlist's titles / lengths: half a second after its
  first video has opened (`Start::settled`; 2 s for 4K60, however long opening took), in Windows'
  background mode, resting in between, and only until anything else is opened
  (`drop_playlist`). The playlist panel draws only the rows in view (5000 took 15 ms a
  frame). Kyle: leave the reading of the neighbouring pictures as it is.
- **4K60 stuttering at its start (Dec 2026, Kyle: 10-12 pictures, 20-40 in a playlist):**
  in a playlist, reading the other files' lengths started a decoder for each (80 ms of
  every core). Now they're read at mpv's `on_preloaded` hook, before any decoder (1 ms,
  same values for every kind of file). Alone: the clock started before the slow first
  drawing. `heavy.rs` (local videos from 300 million pixels a second: 4K from 48 fps;
  Kyle: everything else opens as before) keeps mpv paused until that's drawn, unseen by
  the player (`Snapshot::paused`), and decodes 12 pictures ahead (`vd-queue`, software
  decoding only). Measured with libmpv and a made-up slow drawing: 6-49 dropped before,
  0-1 after, moving 0.1-0.2 s later. Wine here has no graphics card: 0.5 s per 4K
  drawing, so dropped pictures can't be judged in the real player.
- **Kyle's 4K60 clip dropping 67 when picked from the playlist, sometimes (Dec 2026):** six
  pictures of 400-900 KB in its first second (the rest 20), and it moved with next to nothing
  decoded ahead. Not tuned to his PC (his wish: faster ones and 500 Hz screens too); all of it
  only for heavy videos: they wait until the 12 pictures ahead are there (`Reserve`; 0.15 s on
  a slow PC, nothing on a fast one); without sound none is left out (`framedrop=no`), unless
  the PC is so slow that it'd be slow motion (`follow`); the seek bar's thumbnails open one
  only on hover (once used in a session, their mpv opened every new video 1.2 s in: that was
  the "sometimes"); and no redraws of the controls between its pictures (`video_heavy`).
  47 / 23 / 20 dropped before, 0 after; with sound 25 / 8 / 16 -> 8 / 2 / 3.
  How it was measured, as Wine has no graphics card: a copy of the player that goes through a
  playlist by itself, mpv's drawing replaced by so many ms of work (`take`), the swap by a wait
  for a made-up screen's refresh, GL_RASTERIZER_DISCARD on, everything at half speed for a PC
  twice as fast, and `ao=null` (the stand-in sound plays 20% slow, which hides drops).
- **Online 4K60 stuttering with the processor at 25% (Dec 2026; Kyle's link:
  youtu.be/ZZYuIgDB32o, 37 Mb/s):** his card decodes no VP9 (Tab: Method "Hardware", Decoder
  "Software"), and much of YouTube's VP9 (`frame_parallel_decoding_mode` 0; his gta6 clip has
  1) lets a picture be read only after the one before it: FFmpeg's threads, one picture each,
  keep 2.5 cores busy however many there are (50 pictures a second at most on a heavy 4K60
  clip). So VP9 links are decoded in strips (`in_strips`, `thread_type=slice`; from 8 threads
  on, 12 pictures ahead): 48 -> 57 with the 4 cores here, 72 worked out for 6 from the timing of
  each strip. Changed under a decoder at work, mpv stands still for 3 s: set as the link opens,
  and when a quality is picked with no decoder in between (`switch_to`). The first picture comes
  sooner too (1440p60: 77 ms instead of 340, 4 cores). Not for files: his gta6 is the other kind,
  which loses by it (73 -> 53 with 4 cores). AV1 for that video was much worse on his PC, although
  a test clip of mine said otherwise: don't suggest it. After a quality change Tab's "Buffered" is
  only the sound's.
- **That link still dropping whole stretches (Dec 2026; Kyle: "when a lot is going on"):** there
  it has 71 Mb/s, twice its average, for seconds. 8 strips is all a 4K VP9 picture has, and each
  waits for the slowest, so half the processor is about the most it can use (his question). Once
  a picture is late, mpv throws away all but ten a second *already decoded* ones, so a PC a few
  percent short showed 11 of 60 and never got out of it, also in calm parts after. For heavy
  videos now (links too, `heavy.rs`): up to a second of pictures kept ready instead of 12
  (`stock`: a quarter of the free memory, 768 MB at most; `Pace::grow`: ten more a second, as
  filling it at once cost his GTA clip 7 pictures at its start), and with none ready the late
  ones show (`Late`). In the player, busy bursts: 329-712 of 1200 dropped -> 31-45, level
  with the sound; far too heavy: 584 of 1000 -> 65, 11 shown a second -> 40-67, up to 2 s
  behind the sound (3 before). With pictures waiting, or drawing that takes long, mpv's way stays (a
  slow graphics card would show it in slow motion: seen here, 5 s behind after 6). FFmpeg's VP9
  can't skip work when late (no `skip_frame`, no `skip_loop_filter`). This machine's speed
  drifts 5-10%: compare in turns, with bursts well over what it can do.
- **After a review of heavy.rs (Dec 2026, 16 findings).** Fixed: with the decoding method on
  Hardware and a format the card doesn't know (Kyle's setup), heavy files had nothing decoded
  ahead. The card's decoder has its one thread from `hwdec-threads` now (more garbled AMD);
  `vd-lavc-threads` stays 0, so mpv needn't start its decoder a second time when the processor
  takes over. As mpv closes a video it has its last picture drawn again, 10 ms before the new
  one's first: the frame's "redraw" flag tells them apart (`Renderer::again`; mpv's restart
  event can come later than the picture). Going between a link's qualities that are decoded in
  different ways, mpv shows black for a moment: `between` hides it, up to the first picture
  *after* the black (one of the old ones can still be waiting). A stream joined in at a key
  frame is "rawvideo" to mpv: `KeyFrame::vp9` says what it is. dav1d works on few pictures at
  once (`at_once`). A `.ts` doesn't start at 0.
- **Weighed in that review, right as it was (measured in turns):** late pictures show from
  50 ms on (from the first one left out, 10 ms: no more showed in the busy parts, 0.3-0.6 s
  behind instead of 0.06-0.15). Going back and forth between showing them and mpv's way, on a
  60 Hz screen, is how it catches up (0.6 s in 2.5 s; mpv's way until in step: 8-10 pictures a
  second meanwhile). New: from 0.2 s behind `framedrop=decoder`: H.264 / HEVC skip pictures
  (far too heavy HEVC: 0.5 s behind instead of 1.1, 28 shown a second instead of 35). VP9 and
  AV1 can't, so there a PC far too slow gets ever later; jumping doesn't help either (mpv
  starts from an *earlier* key frame). Only a lower quality would: Kyle saw mockups (a dot
  on the quality button, a small question, changing by itself) and wants none of them.
  Measuring: no builds at the same time (one made a run look like a bug).
- **Every picture of a video drew the window twice (Dec 2026; the same link, "still pretty
  bad", worse with Tab open):** egui does two redraws for each `request_repaint()`, and the
  needless one can hold up the next picture (mpv drops one that's 10 ms late, with A/V at 0 and
  the processor half idle, as in Kyle's screenshot). Now one while a video plays
  (`redraw_for_mpv`; paused and for pictures still two): 57 needless redraws a second -> 0 on
  any 60 fps video, 156 -> 83 dropped over four runs in turns (4K60 that's easy to decode, 6 ms
  of drawing, 144 Hz, Tab open). Tab's "redraws/s" averages speeds: uneven redraws read too
  high, so it's no count. Also tried for that link: Google's decoder (`vd=libvpx-vp9`), 21 a
  second in the player against 29; the missing AVX costs FFmpeg's nothing here (57 / 56 ms a
  picture). On his PC that section went from about 800 dropped to 300; he watches it in 1440p60
  now (his choice). Should it come up again: Tab's A/V climbing means decoding, at 0 the drawing.
- **A clip stuttering only when opened cold (Dec 2026):** its sound starts 1.3 s after its
  picture (saved before 476a179). With sound, starting that hides a slow first drawing; here,
  or with no sound at all, the clock runs at once and a player just started drops 9 (0.15 s
  drawing). So these wait like 4K60 (`sound_is_late`: how far mpv has read the sound;
  `audio-pts` isn't there yet for normal videos either). Not every video: normal ones would
  start 0.2 s later. This machine's own libmpv freezes 0.8 s on such files, the player's
  doesn't: measure with the player's (under Wine).
- **Cold launches (Dec 2026; Kyle: "a beat slower"?):** they weren't: five versions of three
  days, stamped inside the player and launched in turns, were all the same. The 1-2 pictures
  most videos drop at their start: the first drawing takes too long (at 30 fps here: some from
  70 ms on). In it mpv works out its dither pattern (15 ms, processor): 32 x 32 now, not 64 x 64
  (`small_dither`; no difference in how close a dark 10-bit ramp comes to its true shades).
  And Explorer is asked what's selected (40 ms) while the window is being made
  (`Startup::asking`), not after. Together 57 ms sooner, a picture dropped in 1 of 25
  launches instead of 12. The rest of opening: 40 ms is mpv finding the sound device.
  Timing versions with one target folder: cargo takes an unpacked old version for built
  already (its files' dates are older), so `touch` them and look that the .exe differs.
- **A file that doesn't open** is reported like a link (`Snapshot::failed`): a note
  names it, and a playlist (or a folder playing on by itself) goes on. mpv never says so
  of a damaged one: it's just "at its end", a video at its full length, a GIF / AVIF with
  its size known. So what counts is whether anything was *decoded* (`played`: sound, or
  `estimated-vf-fps`), never the time or size. mpv is paused then, so `next_wake` keeps
  the player looking until a picture has shown. A JPEG XL that's cut short keeps mpv
  decoding for good, a whole core busy: stopped after 10 s (`ENDLESS`).
- **After a review of mpv_link.rs (Dec 2026).** A reading during which mpv went on to another
  file is thrown away and done again (it had the old one's place under the new one's
  name). F / D also count while a heavy video is still opening (`Start::step`). H: the
  stock of ready pictures is worked out afresh (`decoding_method`). Sound whose device
  went away is selected again when the devices change, or after 3, 6, 12 s...
  (`keep_audio_track`), for that file only (`file-local-options/aid`: mpv keeps a track number
  for the files after it). A subtitle file beside a video: mpv's title is only what's left of its
  name ("srt"), so its language or its own file name shows. Looked into, not a bug: a failed
  file's answer landing on the next one (90 tries with the gap widened to 20 ms; mpv isn't
  idle then).
- **After a review of files.rs (Dec 2026; Kyle: nothing may slow the start from Explorer).**
  A picture is what its first bytes say, not its name (`look_at`: one reading of the file
  for everything, where there were up to three; web pictures often have the wrong ending).
  Names are sorted by Windows' own `StrCmpLogicalW` (in `guarded`: Rust's sorting panics if
  a comparison contradicts itself; then `natural_cmp`). Wine puts digits before signs,
  Windows after: no test of that order here. A folder's few pictures beside videos are left
  out, as an archive's are (`COVERS`). Archives are read for as long as they're wanted (no
  20 s limit). Most password zips still list their files: only the note about one that
  doesn't open says so. An .m3u8 with `#EXT-X-` lines is one video (HLS), mpv plays it as it
  is. `is_url` is for yt-dlp's links; `is_address` also has rtsp:// and udp://.
  Photo details of a JPEG XL made by cjxl from a JPEG are packed with Brotli ("brob"): not
  read, it would take another library.
  Launches timed in turns with the version before (start to picture, medians of 5-9): video
  234 / 233 ms, JPEG 872 / 857, PNG 358 / 349, WebP 425 / 406, HEIC 292 / 268: no slower.
- **Still pictures ignore steps and jumps** (`is_still`): with `frames=1` mpv lets go
  of a JPEG (black at the next drawing). H opens it again (`picture_again`).
- **Holding a key repeats it** (Enter, M, H...): known, Kyle said to leave it.
- **Font (Dec 2026, Kyle's pick "A" from a mockup):** main menu → Font: a list of
  the 7 built-in fonts (Golos default; Bricolage Grotesque, Inter, Figtree,
  Manrope, Instrument Sans, Schibsted Grotesk, cut to regular + semi-bold by
  `assets/fonts/make-fonts.py`), and a last row, "Windows fonts…", that turns the
  list to a second page (Kyle's pick, "C"): the PC's fonts, 11 in view, typing
  searches, the top row or Esc goes back. Kyle: **nothing is read from Windows until
  that row is clicked** (not on hover). Each name in its own font; hovering one shows it
  everywhere. `fonts.rs` fits every font to Golos (size by capital + small-letter
  height, Golos's line box written into the font's tables), so layouts don't
  move. Kyle: **zero effect on startup** with the default font (nothing
  prepared until the list opens); the pick is in `font.txt`.

## egui 0.37 / 0.38: kept looking and behaving as under 0.27 (moved Nov 2026)

- 0.38 (Dec 2026) needed only a rename (`font_image_resolution`). It no longer
  redraws when the window is moved (the position is read on the next frame:
  saving it still works); single-line TextEdits are centred and pixel-snapped.
- 0.38 sets small text lower in its line box than 0.27 (Golos SemiBold 10.5 px:
  1.1 px lower, measured with both versions). Capitals in an outline ("MP3")
  are centred by their letters (`controls::ink_centred`), not the line box.

- `crate::white_alpha` / `crate::rgba_unmultiplied` instead of
  `Color32::from_white_alpha` / `from_rgba_unmultiplied`: 0.37's are far
  fainter, and every shade in the player was tuned to 0.27's.
- Text options: no font hinting, no subpixel binning, coverage gamma 0.55.
- Tessellation: rects and line segments not rounded to pixels.
- Areas `.constrain(false)`; strokes `StrokeKind::Middle`.
- Mouse wheel via `crate::raw_scroll` (0.27's raw_scroll_delta).
- `App::logic` asks for frames while minimized (0.37 skips them; the player's
  per-frame work, e.g. the playlist moving on, needs them).
- The winit drop shadow is turned off on the first frame (it costs a dark
  1 px line along the window's top).

## Reviews already weighed (Dec 2026)

An outside review listed many problems; checked against the code, most were
wrong or deliberate, so don't redo them: the hwdec / denoise index panics
(values are clamped on load), DRAG re-entrancy (nothing re-enters), the
`&'static Mpv` transmute (libmpv's API is thread-safe and the Arc lives for the
whole run), 8-bit shown for 10-bit (mpv's format names have no "le"), the +1 px
full-screen height (stops an exclusive-fullscreen blink), painting while
minimized, the 7 ms seek-bar redraws, TerminateProcess on exit, missing Drops
for things that live as long as the process. Fixed from it: short-clip and
early-boot panics, Space after seeking at the end, the full-screen seek drag,
settings read once at startup, fonts read on their own thread (`Startup`).
Left unless Kyle notices: settings `sync_all` on the UI thread, glass textures
remade when two frosted panels of different sizes show together.

One of picture loading: only the transparency step (above) was worth doing. Wrong or no
gain: scale / dscale "not separate" (dscale is hermite, High Quality doesn't touch it),
the repeat setting while an arrow is held (harmless, tried both ways), headers read twice
(0.1 ms), the neighbours' reading (Kyle keeps it; it's what makes the hard disk bearable).

One of JPEG loading: nothing worth doing. Measured (12 MP, 72 ms in all, 7 of them before
decoding starts): the file's size and first two bytes take under 0.5 ms together, and the
first bytes must be read: a WebP, PNG, HEIC or BMP named .jpg shows nothing without that.
FFmpeg's `idct=simple` is the same code as its default on 64-bit PCs, `int` is slower, `xvid`
0-2 ms quicker (within the noise). libjpeg-turbo decodes 10 ms quicker, progressive ones 40 ms slower.

One of cold launches (each tried in a test copy, in turns): Explorer's answer was done
already; the fonts are now waited for after mpv has started (20 ms, only when they're read
later than the window is made). No gain: yt-dlp's script only for links (1 ms), opening the
file before the window's first frame, no `gl.finish()` on the first picture (it's needed),
reading the folder later (none with 5000 videos in it; mpv lists that folder itself, for
subtitles, and next / previous would come late), the shader folder's removal (0.04 ms).

## Files from Explorer, and the window (Dec 2026, after a review of taskbar.rs)

- **Several files opened together** start the player once per file. The later ones wait
  for the first one's window as long as it's alive (its mutex, 20 s at most), not a set
  time. While on its way each holds a named object (`OnItsWay`): the playlist isn't made
  while one is there (`more_arriving`), else files that came before it were left out.
- **No file in two players:** a file handed over is "offered" (a named event per launch);
  the running player takes it, or the launch takes it back after 3 s.
- **100 files at once** from Explorer instead of 15: `MultiSelectModel` = "Player" on
  each file type. (That stamp in `register_file_types` must change when it writes more.)
- **Asking Explorer what's selected:** first how many (`may_hold`), names only if that
  window can hold the file; 0.3 s at most for one file. Not testable under Wine.
- **Windows' dialogs** (`around_dialog`): they change the player's current folder (which
  locks it) and programs started from them join the player's job (closed with it); both
  are put right. The player's current folder is its own, not the opened file's.
- **Names of picked files:** room for 2 million letters. With 65,536 too many gave
  nothing (Wine even crashes, once with winit's "event handler is re-entrant").
- **Moving to a screen with another scaling**, winit resizes the window: `move_to` puts it
  there again. A place saved in full screen whose screen is gone: `onto_a_screen`.
- **Trying it under Wine:** two screens: `xrandr --setmonitor`; a taskbar: `_NET_WORKAREA`;
  a refresh rate: `xrandr --newmode`. Without openbox running, dialogs get no keys.

## Links and saving (Dec 2026, after a review of online.rs)

- **Why a link failed:** mpv's yt-dlp script throws yt-dlp's answer away as the
  file ends, so `mpv_link.rs` has a hook of its own (`on_load_fail`, priority 20,
  after the script's 10) that reads it first. Without it every private video set
  off a yt-dlp update. Its test runs the real mpv.
- **YouTube without Deno, tried and taken out the same day (Dec 2026):** yt-dlp asks YouTube
  twice, as a Samsung TV and as a headset (`visionos`). Only the TV's answer needs Deno, which
  works through YouTube's whole player script each time: 6.2 s on Kyle's PC with it, 2.9 without
  (`extractor-args=youtube:player_client=default,-tv_samsung`; 1.4 s is yt-dlp starting). The
  headset's list has the same streams, but YouTube refuses to *send* some of them: of the first
  two videos Kyle opened, one played without sound, one failed. (With both devices yt-dlp takes
  the TV's addresses, so the normal way works.) My tests only compared the lists. Before trying
  any other device: the streams themselves, picture and sound, must play on Kyle's PC, on several
  videos; this machine can't (turned away as a bot, and googlevideo.com is closed to it). A
  refused sound stream alone is silent in mpv: nothing in the player notices it. Not built, only
  talked about: starting yt-dlp while the link box opens (1.4 s sooner; the same addresses as now).
- **A link found by yt-dlp whose video the site then refuses** (403) sat there black, at its end:
  mpv has the length from yt-dlp and opens the streams only once it plays. Now it counts as not
  opened (`Snapshot::played`: some of it was decoded), so the yt-dlp update, the try after it
  and the note work for it too.
- **A link isn't always what mpv plays:** a YouTube playlist's link turns into
  those of its videos. `Snapshot::plays` says whether mpv is on what was opened,
  `link_now` is the address it's on (what gets saved, and whose thumbnails show).
- **A playlist (.m3u)** skips links that don't open, with a note naming them, and
  stops once none of them does (`dead_links`).
- **Saving** happens in a `saving-…` folder inside the one picked, and the finished
  file moves out of it, "Title (2)" if the name is taken: yt-dlp takes a file that's
  there under that name for the finished download. One save at a time ("Still
  saving"); live streams can't be saved; `--playlist-items 1`, or a page with
  several videos is downloaded whole.
- **Choosing streams:** `+hasaud` stands before the sound codec (else YouTube's
  360p file with its own sound won, whatever sound was picked); for clips WebM
  comes first only among streams of the same size.
- **Clips are cut twice** (Dec 2026): a copy's picture can only start at a key frame,
  and straight from the source picture and sound started seconds apart (online: the
  sound late, measured 2.3-5.7 s; .ts / .m2ts / .mpg: the picture late). So 12 s more
  than picked is fetched (`CLIP_LEAD`), and the clip is the last part of that
  (`Stretch::Last`). It still starts up to one key frame early (YouTube: 2-5 s):
  exactly the times picked would need re-encoding.
- **ffmpeg.exe's decoders** (4.8 MB instead of 2.9): vp9, or an .mp4 clip with VP9 in it
  can't be opened (Kyle saves Instagram videos with Video DownloadHelper: often that). .ts / HLS, .mpg, .flv and .aac
  keep the picture's size and the sound's rate inside the video and sound
  themselves, and without them no .mp4 / .mkv can be written. The build's test
  tries it. FLAC, AIFF, WavPack and APE clips are written as new FLACs (a copied
  one says it's as long as the whole song).

## Wallpaper

- "Set as wallpaper": a JPG (not turned / mirrored) goes to Windows untouched.
  Anything else: on the next drawing, mpv draws the picture at full size into
  an off-screen texture through the render API, exactly as it's shown (turned,
  mirrored, HDR toned down, Picture & Sound's colours); it's read back
  (`grab_for_wallpaper`) and written as a JPEG (quality 95, 4:4:4) to
  `wallpaper-1.jpg` / `wallpaper-2.jpg` in the settings folder, used in turn.
  Not the temp folder: Windows goes back to the file.
- Measured with Kyle (Dec 2026): Windows 10 shows a 23 MB PNG (12 MP) as a
  black wallpaper, even set from Explorer; the same picture as a 7 MB JPEG,
  or the PNG shrunk to 6 MB, works. (Not the PNG's pHYs 0:1, also tested.)
- mpv's `screenshot-to-file` can't do it: with the render API its GPU
  screenshot only runs with MPV_RENDER_PARAM_ADVANCED_CONTROL (not used: it
  changes how mpv and the drawing wait on each other), so it always falls back
  to the decoder's copy: no video-rotate / file turns, HDR left in PQ values
  (an HDR JPEG XL came out washed out). The bundled ffmpeg.exe can't either
  (no picture decoders or filters for it).

## HEIC / AVIF grid photos (every iPhone photo)

- The main picture is a grid of tiles. mpv joins them (an xstack graph) but
  ignores the grid's turn (FFmpeg puts it on the stream group, mpv only reads
  streams), and video-rotate is lost in the join. So for these the player
  reads the turn from the file (`files::heif_grid_turn`) and does it, and R's
  turns, in the video filters (`transpose`, after `hflip`), with video-rotate 0.
  Should mpv ever turn them itself (RESTART reports a turn), the player stops.
