#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontFamily, FontId, Pos2, Rect, Sense, Stroke};
use libmpv2::Mpv;
use egui_glow::glow::{self, HasContext};
mod adjust;
mod glass;
mod heavy;
mod mpv_link;
mod splash;
mod taskbar;
mod thumbs;
mod settings;
mod files;
mod controls;
mod menus;
mod online;
mod visualizer;
mod fonts;
mod pace;
mod quality;
mod render;
use settings::*;
use files::*;
use controls::*;
use menus::*;
use online::*;

use mpv_link::{yn, InfoRow, MpvLink, VideoKind};
use render::Renderer;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::{Arc, Mutex};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

unsafe extern "system" {
    fn wglGetProcAddress(lpszProc: *const std::os::raw::c_char) -> *mut std::ffi::c_void;
    fn GetModuleHandleA(lpModuleName: *const std::os::raw::c_char) -> *mut std::ffi::c_void;
    fn GetProcAddress(hModule: *mut std::ffi::c_void, lpProcName: *const std::os::raw::c_char) -> *mut std::ffi::c_void;
}

// (Windows calls the player shares with taskbar.rs, declared there)
use taskbar::{wide, GetCurrentProcess, IsZoomed, RegGetValueW, ShowWindow};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn TerminateProcess(process: isize, exit_code: u32) -> i32;
    fn K32GetProcessMemoryInfo(process: isize, counters: *mut MemCounters, size: u32) -> i32;
    fn GetProcessTimes(process: isize, created: *mut u64, exited: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn MultiByteToWideChar(code_page: u32, flags: u32, src: *const u8, src_len: i32, dst: *mut u16, dst_len: i32) -> i32;
    fn LoadLibraryW(name: *const u16) -> isize;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
    fn IsWindowVisible(hwnd: isize) -> i32;
}

thread_local! {
    /// How long mpv's last render calls took (smoothed), shown in the info overlay
    static RENDER_MS: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
    static TLS_RENDER_CTX: RefCell<Option<Renderer>> = const { RefCell::new(None) };
    /// The last video frame mpv drew, kept so it can be shown again without asking
    /// mpv to redraw it (see `paint_video`)
    static VIDEO_TARGET: RefCell<Option<VideoTarget>> = const { RefCell::new(None) };
}

/// The home screen's artwork, kept as a picture (see `draw_splash`): its texture,
/// and what it was drawn for (width, height in pixels, accent colour)
struct SplashPicture {
    t: VideoTarget,
    key: (i32, i32, Color32),
}

thread_local! {
    static SPLASH: RefCell<Option<SplashPicture>> = const { RefCell::new(None) };
}

/// Off-screen texture the video is drawn into. Allocated a little larger than the
/// window, so it isn't remade on every step of a resize.
struct VideoTarget {
    fbo: glow::NativeFramebuffer,
    tex: glow::NativeTexture,
    w: i32,
    h: i32,
}

impl VideoTarget {
    /// Give its graphics memory back
    unsafe fn free(&self, gl: &glow::Context) {
        gl.delete_framebuffer(self.fbo);
        gl.delete_texture(self.tex);
    }
}

/// Show the video in the window's (x, y, w, h) pixels.
///
/// mpv only draws a new picture when it has one: a new frame while playing, or a
/// redraw it asks for (a picture setting changed while paused, say). Every other
/// repaint of the window (the pointer moving over a paused video, menus, the
/// controls fading) copies the last picture, which costs the GPU next to nothing.
/// Before, every one of those repaints ran mpv's whole scaling pipeline again,
/// which with a fast mouse meant hundreds of full redraws a second.
///
/// Pictures are drawn differently, see PIC_FRAME.
unsafe fn paint_video(gl: &glow::Context, rc: &Renderer, x: i32, y: i32, w: i32, h: i32) -> bool {
    if w <= 0 || h <= 0 {
        return false;
    }
    // Acknowledge mpv's update (its docs ask for this after every update callback);
    // it says whether mpv has a new picture for us
    let mut new_frame = rc.new_frame();
    // (only what it showed last, to be drawn again)
    let again = new_frame && rc.again();
    if new_frame && heavy::between(again) {
        // (going from one quality to another: the last picture stays)
        rc.take();
        new_frame = false;
    }
    if new_frame {
        PIC_NEW.with(|p| p.set(true));
    }
    grab_for_wallpaper(gl, rc);
    let frame = PIC_FRAME.with(|p| p.get());
    if let PicFrame::View(v) = frame {
        if let Some(drew) = paint_picture(gl, rc, (x, y, w, h), v) {
            return drew;
        }
        // (no texture for it on this PC: drawn by mpv like a video frame)
    }
    // A picture is opening: mpv has the one just left drawn once more as it closes it,
    // then the new one, and neither shows from here (the last one stays up, and the
    // new one is drawn into its own texture). Taken without drawing them, for speed.
    if matches!(frame, PicFrame::Keep(true) | PicFrame::Blank) {
        if new_frame {
            take_unseen(rc);
        }
        if (matches!(frame, PicFrame::Keep(_)) || WIN_STALE.with(|s| s.get())) && draw_last_picture(gl, (x, y, w, h)) {
            return false;
        }
        if matches!(frame, PicFrame::Blank) {
            let (r, g, b) = PICTURE_GREY;
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(x, y, w, h);
            gl.clear_color(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.disable(glow::SCISSOR_TEST);
            return false;
        }
    }
    VIDEO_TARGET.with(|t| {
        let mut t = t.borrow_mut();
        let mut fresh = false;
        let fits = t.as_ref().is_some_and(|v| v.w >= w && v.h >= h && v.w <= w + 512 && v.h <= h + 512);
        if !fits {
            if let Some(old) = t.take() {
                old.free(gl);
            }
            if let Some(v) = make_target(gl, (w + 255) / 256 * 256, (h + 255) / 256 * 256) {
                *t = Some(v);
                fresh = true;
            }
        }
        // egui clips with the scissor test; it mustn't cut into mpv's drawing
        // (egui switches it back on after this callback)
        gl.disable(glow::SCISSOR_TEST);
        let Some(v) = t.as_ref() else {
            // No off-screen texture on this PC: draw straight into the window, as
            // before. mpv draws from the window's corner, so only what fills the
            // window from there (the video), not a song's cover in the middle.
            if x != 0 || y != 0 {
                return false;
            }
            rc.draw(0, w, h);
            return true;
        };
        // The size is part of the picture too: a resize always redraws
        let size_changed = VIDEO_SIZE.with(|s| s.replace((w, h)) != (w, h));
        let drew = fresh || new_frame || size_changed || WIN_MISSED.with(|m| m.get());
        if drew {
            // (some videos wait for their first picture, see heavy.rs: on the graphics card
            // for good, not just handed to the driver. Not the drawing before there is one.)
            let first = (new_frame && heavy::waiting(again)).then(heavy::drawing);
            rc.draw(v.fbo.0.get() as i32, w, h);
            if first.is_some() {
                gl.finish();
            }
            drop(first);
            if new_frame {
                WIN_FRAMES.with(|f| f.set(f.get().wrapping_add(1)));
            }
            WIN_STALE.with(|s| s.set(false));
            WIN_MISSED.with(|m| m.set(false));
        }
        if new_frame {
            VIDEO_STALE.with(|s| s.set(false));
        }
        // The picture just left stays as it was until the next file shows
        // (see PicFrame::Keep), and so does a picture whose texture is newer
        // than what's here
        if (matches!(frame, PicFrame::Keep(_)) || WIN_STALE.with(|s| s.get())) && draw_last_picture(gl, (x, y, w, h)) {
            return drew;
        }
        // (the picture's texture is done with: its memory back)
        PIC_TARGET.with(|p| {
            if let Some(old) = p.borrow_mut().take() {
                old.t.free(gl);
            }
        });
        if VIDEO_STALE.with(|s| s.get()) {
            // (the previous file's picture: leave the window black)
            return drew;
        }
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(v.fbo));
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
        gl.blit_framebuffer(0, 0, w, h, x, y, x + w, y + h, glow::COLOR_BUFFER_BIT, glow::NEAREST);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        drew
    })
}

/// A picture in picture mode (see PIC_FRAME): mpv draws the whole picture into
/// a texture of its own, at the zoom's size (at most its own size, or for a
/// small picture about the window's area), and only again when that size or the
/// picture changes. Zooming in further and moving it about just copy that texture
/// to the window, stretched. (mpv's own zoom cuts the picture to the window in
/// whole pixels of the picture: zoomed far in, it moved in visible jumps, and
/// every step drew everything again.) None: no texture could be made.
unsafe fn paint_picture(gl: &glow::Context, rc: &Renderer, area: (i32, i32, i32, i32), v: PicView) -> Option<bool> {
    let (_, _, w, h) = area;
    let (pw, ph) = (v.size.0.max(1.0), v.size.1.max(1.0));
    let max = MAX_TEX.with(|m| {
        if m.get() == 0 {
            m.set(gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE).clamp(2048, 16384));
        }
        m.get()
    }) as f32;
    // Drawn by mpv: up to its own size, or a small picture up to the window's area;
    // never more than the graphics card takes, nor 50 million pixels
    let most = ((w as f32 * h as f32) / (pw * ph)).sqrt().max(1.0).min(max / pw).min(max / ph).min((50.0e6 / (pw * ph)).sqrt());
    let size = |s: f32| (((pw * s).round() as i32).max(1), ((ph * s).round() as i32).max(1));
    let need = v.scale.min(most);
    PIC_TARGET.with(|pt| {
        let mut pt = pt.borrow_mut();
        let pending = PIC_NEW.with(|p| p.get());
        let changed = pt.as_ref().is_none_or(|p| p.size != v.size);
        // While it glides to a new zoom, mpv draws it once, at the larger of
        // where it started and where it's going, and that is shrunk as it goes
        // (drawing it anew every frame at every size was slow for big photos);
        // still, it's drawn at exactly its size
        let s = match pt.as_ref() {
            Some(p) if v.moving && !pending && !changed && p.scale >= need * 0.999 && p.scale <= need * 3.0 => p.scale,
            _ if v.moving => v.goal.min(most).max(need),
            _ => need,
        };
        let (tw, th) = size(s);
        // A new size without a new picture from mpv (turned with R, say): mpv
        // hasn't got there yet, so what it has would be drawn wrongly sized. The
        // last one stays as it was meanwhile (but not for long).
        if changed && !pending && pt.as_ref().is_some_and(|p| p.shown.is_some()) {
            let since = PIC_WAIT.with(|t| {
                let since = t.get().unwrap_or_else(std::time::Instant::now);
                t.set(Some(since));
                since
            });
            if since.elapsed().as_secs_f32() < 0.15 {
                drop(pt);
                draw_last_picture(gl, area);
                return Some(false);
            }
        }
        // (the texture as big as now needed, rounded up, and made bigger when
        // zooming in needs it: made at the most it might need, a big photo
        // only ever seen fitted to the window took ten times the graphics
        // memory it used)
        let max = max as i32;
        let (cw, ch) = (((tw + 255) / 256 * 256).min(max), ((th + 255) / 256 * 256).min(max));
        let fits = pt.as_ref().is_some_and(|p| {
            p.t.w >= tw && p.t.h >= th && (p.t.w as i64 * p.t.h as i64) <= 4 * (cw as i64 * ch as i64).max(1 << 20)
        });
        if !fits {
            if let Some(old) = pt.take() {
                old.t.free(gl);
            }
            *pt = Some(PicTarget { t: make_target(gl, cw.max(tw), ch.max(th))?, drawn: (0, 0), scale: 0.0, size: (0.0, 0.0), shown: None });
        }
        let p = pt.as_mut()?;
        let drew = pending || changed || p.drawn != (tw, th);
        if drew {
            gl.disable(glow::SCISSOR_TEST);
            rc.draw(p.t.fbo.0.get() as i32, tw, th);
            p.drawn = (tw, th);
            p.scale = s;
            p.size = v.size;
            PIC_NEW.with(|n| n.set(false));
            WIN_MISSED.with(|m| m.set(false));
            PIC_WAIT.with(|t| t.set(None));
        }
        // (drawn at the zoom's own size: copied pixel for pixel)
        let exact = (v.scale - p.scale).abs() < 1e-4;
        blit_picture(gl, p, area, v.rect, exact);
        WIN_STALE.with(|s| s.set(true));
        Some(drew)
    })
}

/// The picture's texture shown where it was last, if it's what's on screen
unsafe fn draw_last_picture(gl: &glow::Context, area: (i32, i32, i32, i32)) -> bool {
    PIC_TARGET.with(|pt| match pt.borrow_mut().as_mut() {
        Some(p) => match p.shown {
            Some((rect, exact)) => {
                blit_picture(gl, p, area, rect, exact);
                true
            }
            None => false,
        },
        None => false,
    })
}

/// Grey all round, and the picture's texture into `rect` (pixels from the top
/// left of `area`): copied as it is when `exact`, else stretched to fit
unsafe fn blit_picture(gl: &glow::Context, p: &mut PicTarget, area: (i32, i32, i32, i32), rect: [f32; 4], exact: bool) {
    let (x, y, w, h) = area;
    let (dw, dh) = p.drawn;
    let x0 = x + rect[0].round() as i32;
    let top = rect[1].round() as i32;
    let (x1, bottom) = if exact { (x0 + dw, top + dh) } else { (x + rect[2].round() as i32, rect[3].round() as i32) };
    let (y0, y1) = (y + h - bottom, y + h - top);
    gl.enable(glow::SCISSOR_TEST);
    gl.scissor(x, y, w, h);
    let (r, g, b) = PICTURE_GREY;
    gl.clear_color(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0);
    gl.clear(glow::COLOR_BUFFER_BIT);
    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(p.t.fbo));
    gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
    let filter = if x1 - x0 == dw && y1 - y0 == dh { glow::NEAREST } else { glow::LINEAR };
    gl.blit_framebuffer(0, 0, dw, dh, x0, y0, x1, y1, glow::COLOR_BUFFER_BIT, filter);
    gl.bind_framebuffer(glow::FRAMEBUFFER, None);
    gl.disable(glow::SCISSOR_TEST);
    p.shown = Some((rect, exact));
}

/// An off-screen texture to draw into, `tw` × `th`
unsafe fn make_target(gl: &glow::Context, tw: i32, th: i32) -> Option<VideoTarget> {
    let tex = gl.create_texture().ok()?;
    let Ok(fbo) = gl.create_framebuffer() else {
        gl.delete_texture(tex);
        return None;
    };
    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
    gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, tw, th, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
    gl.bind_texture(glow::TEXTURE_2D, None);
    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
    gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
    let ok = gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
    if ok {
        // (a new texture holds whatever was in that graphics memory before:
        // cleared, so nothing of that can ever show)
        gl.disable(glow::SCISSOR_TEST);
        gl.viewport(0, 0, tw, th);
        let (r, g, b) = PICTURE_GREY;
        gl.clear_color(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0);
        gl.clear(glow::COLOR_BUFFER_BIT);
    }
    gl.bind_framebuffer(glow::FRAMEBUFFER, None);
    if ok {
        Some(VideoTarget { fbo, tex, w: tw, h: th })
    } else {
        gl.delete_framebuffer(fbo);
        gl.delete_texture(tex);
        None
    }
}

/// Draws mpv's picture into `rect`
fn video_callback(rect: Rect) -> egui::PaintCallback {
    egui::PaintCallback {
        rect,
        callback: Arc::new(egui_glow::CallbackFn::new(move |info, painter| {
            // Render at the real pixel size so HiDPI scaling stays correct
            let vp = info.viewport_in_pixels();
            let started = std::time::Instant::now();
            let drew = TLS_RENDER_CTX.with(|c| match c.borrow().as_ref() {
                Some(rc) => unsafe { paint_video(painter.gl(), rc, vp.left_px, vp.from_bottom_px, vp.width_px, vp.height_px) },
                None => false,
            });
            // (timings only count real mpv draws, not copies of the last picture)
            if drew {
                let ms = started.elapsed().as_secs_f32() * 1000.0;
                RENDER_MS.with(|r| {
                    r.set(r.get() * 0.8 + ms * 0.2);
                    heavy::drew(r.get());
                });
            }
        })),
    }
}

/// How a picture is shown this frame (see PIC_FRAME)
#[derive(Clone, Copy)]
enum PicFrame {
    /// As mpv draws it, like a video frame (videos; a picture whose size isn't known yet)
    Off,
    /// The picture just left, as it was, while the next file opens (true: another
    /// picture)
    Keep(bool),
    /// The picture, from its own texture
    View(PicView),
    /// Just the grey background: a picture opening whose size isn't known yet
    /// (mpv would draw it stretched to the window for a moment)
    Blank,
}

/// A picture to show: its size (as turned), where it goes (pixels from the
/// window's top left: left, top, right, bottom), window pixels per picture
/// pixel, and whether it's gliding to a new zoom (and the larger of the zooms
/// it glides from and to, as window pixels per picture pixel)
#[derive(Clone, Copy)]
struct PicView {
    size: (f32, f32),
    rect: [f32; 4],
    scale: f32,
    moving: bool,
    goal: f32,
}

/// A picture's own texture: the size mpv drew it at, the picture size it was
/// drawn for, and where it's showing (and whether pixel for pixel), if it is
struct PicTarget {
    t: VideoTarget,
    drawn: (i32, i32),
    scale: f32,
    size: (f32, f32),
    shown: Option<([f32; 4], bool)>,
}

thread_local! {
    /// The size the cached video picture was drawn at
    static VIDEO_SIZE: std::cell::Cell<(i32, i32)> = const { std::cell::Cell::new((0, 0)) };
    /// A new file was opened and mpv hasn't drawn its first picture yet: the kept
    /// picture is the previous file's (its last frame, or a song's cover), so
    /// nothing is shown until mpv has a new one. (mpv is still asked to draw
    /// every frame meanwhile: if it isn't, it waits up to 0.2 s for each one,
    /// which made new videos start a beat late.)
    static VIDEO_STALE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// How a picture is shown this frame, set by `update`. Pictures aren't
    /// zoomed by mpv (see paint_picture), so mpv draws each one the same until
    /// the next: the picture just left stays as it was (Keep) until the next
    /// file shows, instead of mpv's redraw of it, fitted again.
    static PIC_FRAME: std::cell::Cell<PicFrame> = const { std::cell::Cell::new(PicFrame::Off) };
    static PIC_TARGET: std::cell::RefCell<Option<PicTarget>> = const { std::cell::RefCell::new(None) };
    /// mpv has something new the picture's texture hasn't got yet
    static PIC_NEW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Since when a new picture size is waiting on mpv (see paint_picture)
    static PIC_WAIT: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    /// The video texture is older than the picture shown since
    static WIN_STALE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// mpv has given a frame that wasn't drawn for the window (see `paint_video`)
    static WIN_MISSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// How many new frames from mpv the video texture has had
    static WIN_FRAMES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// The graphics card's largest texture (0: not asked yet)
    static MAX_TEX: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
}

/// A picture drawn at full size for "Set as wallpaper", asked for by
/// set_wallpaper and done by paint_video on the next drawing: mpv draws it there
/// as it's shown (turned, mirrored, HDR toned down, Picture & Sound's colours).
/// (mpv's own screenshot command can't: with the render API it only draws one
/// with "advanced control" on, which the player doesn't use, so it saved the
/// decoder's copy instead, without mpv's turns or HDR toning.)
struct WallpaperGrab {
    /// The picture's pixels (RGBA, top row first) and size, or None if it
    /// couldn't be drawn
    reply: std::sync::mpsc::Sender<Option<(Vec<u8>, u16, u16)>>,
}

static WALLPAPER_GRAB: Mutex<Option<WallpaperGrab>> = Mutex::new(None);
/// A wallpaper is being made (a second click meanwhile is ignored)
static WALLPAPER_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A video is playing (not a picture, not a GIF)
static VIDEO_PLAYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// mpv has something new to draw: have the window redrawn. Once for a video that plays:
/// egui draws it twice for every "now" (to be safe), and both can wait for the screen, so
/// the next picture came late, and mpv leaves out one that's some 10 ms late. A 60 fps video
/// had 57 needless redraws a second; without them half as many pictures were dropped (4K60,
/// 6 ms of drawing at 144 Hz). "In a moment" is drawn once. (Paused, or a picture: twice, as
/// some of what a new picture brings is only seen to at the redraw after it.)
fn redraw_for_mpv(ctx: &egui::Context, video_plays: bool) {
    if video_plays {
        ctx.request_repaint_after(std::time::Duration::from_nanos(1));
    } else {
        ctx.request_repaint();
    }
}

/// Pick up the picture being opened, if mpv has it, and wait for the ms or so until mpv
/// says how big it is: it only does once the picture has been picked up. Whether there
/// was one.
fn pick_up(rc: &Renderer) -> bool {
    let told = mpv_link::PLAYBACK_RESTARTS.load(std::sync::atomic::Ordering::Relaxed);
    let new = rc.new_frame() && !rc.again();
    if new {
        take_unseen(rc);
        mpv_link::wait_till_told(told);
    }
    new
}

/// Take mpv's new frame without drawing it; what draws next draws it
fn take_unseen(rc: &Renderer) {
    rc.take();
    PIC_NEW.with(|p| p.set(true));
    WIN_MISSED.with(|m| m.set(true));
}

/// Draw the picture for a wallpaper, if one was asked for (see WallpaperGrab).
/// Only once the picture is showing as it is now (PicFrame::View): just after R
/// or mirroring, mpv is still making the new one, and its old frame drawn in the
/// new shape came out squashed; the request waits for it meanwhile.
unsafe fn grab_for_wallpaper(gl: &glow::Context, rc: &Renderer) {
    let PicFrame::View(v) = PIC_FRAME.with(|p| p.get()) else { return };
    let Some(req) = WALLPAPER_GRAB.lock().ok().and_then(|mut g| g.take()) else { return };
    // Its own size as shown; smaller only past what the graphics card takes, or
    // 50 megapixels
    let (pw, ph) = (v.size.0.max(1.0), v.size.1.max(1.0));
    let max = MAX_TEX.with(|m| m.get()).max(4096) as f32;
    let s = (max / pw).min(max / ph).min((50.0e6 / (pw * ph)).sqrt()).min(1.0);
    let (w, h) = (((pw * s).round() as i32).max(1), ((ph * s).round() as i32).max(1));
    if w > u16::MAX as i32 || h > u16::MAX as i32 {
        let _ = req.reply.send(None);
        return;
    }
    let pixels = make_target(gl, w, h).map(|t| {
        // (drawn as the picture's own texture is, see paint_picture: then the
        // texture's first row is the picture's bottom row)
        gl.disable(glow::SCISSOR_TEST);
        rc.draw(t.fbo.0.get() as i32, w, h);
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(t.fbo));
        gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
        let mut buf = vec![0u8; w as usize * h as usize * 4];
        gl.read_pixels(0, 0, w, h, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut buf)));
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        t.free(gl);
        // top row first
        let row = w as usize * 4;
        let mut top_down = Vec::with_capacity(buf.len());
        for r in buf.chunks_exact(row).rev() {
            top_down.extend_from_slice(r);
        }
        (top_down, w as u16, h as u16)
    });
    let _ = req.reply.send(pixels);
}

/// End the process immediately, without running any DLL or runtime shutdown code.
/// `std::process::exit` crashed while a video was open: it ran libmpv's DLL shutdown
/// while mpv's decoder/audio threads and the GL context were still alive.
fn terminate_now() -> ! {
    unsafe { TerminateProcess(GetCurrentProcess(), 0); }
    std::process::exit(0)
}

// ── Memory readout for the info overlay ──────────────────────────────────────
#[repr(C)]
#[derive(Default)]
struct MemCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged_pool: usize,
    quota_paged_pool: usize,
    quota_peak_non_paged_pool: usize,
    quota_non_paged_pool: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

/// (working set, private bytes) of this process in MB
fn process_memory_mb() -> Option<(f64, f64)> {
    let mut c = MemCounters { cb: std::mem::size_of::<MemCounters>() as u32, ..Default::default() };
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0;
    ok.then(|| (c.working_set as f64 / 1048576.0, c.private_usage as f64 / 1048576.0))
}

/// This process's CPU time so far (kernel + user), in 100 ns units
fn process_cpu_time() -> Option<u64> {
    let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) } != 0;
    ok.then_some(k + u)
}

// ── Palette ───────────────────────────────────────────────────────────────────
const KNOB_RING:  Color32 = Color32::from_rgb(186, 186, 188); // muted light ring around the knob
const TRACK:      Color32 = Color32::from_rgb(190, 184, 180); // unplayed seek track
const VOL_TRACK:  Color32 = Color32::from_rgb(160, 158, 155); // unplayed volume track

// ── Layout (points) ───────────────────────────────────────────────────────────
const TOP_H: f32 = 64.0;              // title strip + gradient height
const BOTTOM_H: f32 = 104.0;          // control area + gradient height
const PIC_BOTTOM_H: f32 = 74.0;       // full screen, a picture: where its bar comes up
const SIDE: f32 = 20.0;               // left/right margin of the seek bar (and the button row)
const SEEK_FROM_BOTTOM: f32 = 52.0;   // seek bar centre line
const ROW_FROM_BOTTOM: f32 = 27.0;    // button row centre line
/// Control-row buttons: hover highlight size and centre-to-centre spacing
const BTN_BOX: f32 = 28.0;
const BTN_STEP: f32 = 32.0;
/// Volume slider track length
const VOL_W: f32 = 90.0;
/// Space between the volume button and the start of the slider
const VOL_GAP: f32 = 7.0;
const WIN_BTN_W: f32 = 46.0;
const WIN_BTN_H: f32 = 34.0;
/// Resize strip along the top edge over the window buttons, like Windows' own
/// windows. Thin, and none beside Close, so a quick move to the top-right corner
/// still lands on Close (it used to start a resize there instead). The buttons
/// work everywhere else. (Not when maximised: then the buttons reach the edge.)
const BTN_EDGE: f32 = 3.0;
/// How wide the strip along the window's edges is that resizes it (see hit_edge)
const RESIZE_EDGE: f32 = 6.0;
/// What the Deinterlace switch sets: mpv's "auto" deinterlaces only frames the file
/// marks as interlaced. "yes" ran a CPU deinterlacer on every frame of every video,
/// progressive ones included, doubling the frame count. (mpv doesn't make "auto" its
/// own default because a few files mark progressive frames as interlaced; with the
/// switch on, those get deinterlaced as before.)
const DEINTERLACE_ON: &str = "auto";

/// Playback speeds in the speed menu
const SPEEDS: [(f64, &str); 7] = [
    (0.25, "0.25\u{d7}"),
    (0.5, "0.5\u{d7}"),
    (0.75, "0.75\u{d7}"),
    (1.0, "Normal"),
    (1.25, "1.25\u{d7}"),
    (1.5, "1.5\u{d7}"),
    (2.0, "2\u{d7}"),
];
/// Menu button (top left): centre. Its highlight sits 8 px from the left, 7 px from the top.
const MENU_X: f32 = 8.0 + BTN_BOX / 2.0;
const MENU_Y: f32 = 7.0 + BTN_BOX / 2.0;
/// Where the filename starts (right of the menu button)
const TITLE_X: f32 = MENU_X + BTN_BOX / 2.0 + 8.0;

/// The pop-up in the top left after seeking with the arrow keys (the amount,
/// adding up quick repeats). Seeking with the mouse doesn't show it: the seek bar's
/// time preview and thumbnail already show where you are.
#[derive(Clone, Copy)]
enum SeekOsd {
    Step(f64),
}
/// Controls hide this long after the mouse stops (while playing), in seconds
const HIDE_AFTER: f32 = 2.5;
/// … and the mouse pointer, where they're hidden already
const CURSOR_AFTER: f32 = 2.0;
/// (see `picture_options`)
const JPEG_EXTS: [&str; 4] = ["jpg", "jpeg", "jpe", "jfif"];
/// Time for a fullscreen switch to settle, during which the overlays are held
const FS_SETTLE: f32 = 0.45;
/// Volume / seek pop-up position (top left, below the menu button and lined up with
/// the filename)
const OSD_LEFT: f32 = TITLE_X;
const OSD_TOP: f32 = MENU_Y + BTN_BOX / 2.0 + 11.0;
/// Picture quality. Since mpv 0.37 its defaults are already its old "high quality"
/// settings (good downscaling, dithering, gamma-correct scaling); the remaining
/// difference in its "high-quality" profile is the upscaler used when the video
/// is smaller than the window: a sharper, cleaner one that costs more GPU time.
const HQ_SCALE: &str = "ewa_lanczossharp";
const NORMAL_SCALE: &str = "lanczos";
/// Decoding methods H cycles through: mpv's hwdec value, and its name on screen.
/// - Hardware: mpv picks the best "copy" method for the GPU (decoded on the GPU,
///   each frame copied back before drawing). The "direct" D3D11 / DXVA2 methods
///   can't work in this app: libmpv only hands Windows GPU-decoded frames straight
///   to OpenGL through ANGLE, which eframe doesn't use.
/// - NVIDIA direct: NVIDIA's own decoder can hand frames to OpenGL directly (on
///   other GPUs mpv falls back to software).
///
/// Settings store the mpv value, so the order here can change freely.
const HW_MODES: [(&str, &str); 3] = [
    ("no", "Software (CPU)"),
    ("auto-copy", "Hardware (GPU)"),
    ("nvdec", "NVIDIA direct (GPU)"),
];
/// Highest volume (percent). mpv allows up to 130 by default.
const VOL_MAX: f64 = 130.0;

/// A background folder scan's result, shared with its thread: (scan number, files)
type ScanResult = Arc<Mutex<Option<(u64, Vec<PathBuf>)>>>;

/// A photo's details, read on another thread: the picture, and its details
type PhotoSlot = Latest<(String, Option<PhotoDetails>)>;

/// A file's size for people: "2.4 MB", "830 KB"
pub(crate) fn file_size_text(len: u64) -> String {
    let mb = len as f64 / (1024.0 * 1024.0);
    if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{:.0} KB", len as f64 / 1024.0)
    }
}

/// The dark grey around a picture (mpv's background-color, and the window's)
const PICTURE_BACKDROP: &str = "#2B2C30";
pub(crate) const PICTURE_GREY: (u8, u8, u8) = (0x2B, 0x2C, 0x30);

/// A picture's own settings as it's opened: taken for what its first bytes say.
/// (mpv's check of a file's format wants more certainty than a JPEG gives it, so
/// it read on and checked again, 2 KB, 4 KB, 8 KB... up to the whole file: half a
/// second for a 5 MB photo before decoding even started.)
/// A JPEG (by its first bytes, not just its name) is read as a plain JPEG and shows
/// only its first picture. Phones (Pixel, Samsung, newer iPhones) put more pictures
/// after the photo, such as the half-size grey "gain map" for HDR screens:
/// - newer FFmpeg reads such files with its new "jpeg_mpf" reader, which cuts the
///   photo's last few rows off (a green bar across the bottom), so the plain JPEG
///   reader is named instead (which also skips mpv's format check);
/// - that reader takes the file for a short video, and went on to the grey
///   picture a second later, so only the first frame is shown.
///
/// FFmpeg's first look at a file is skipped (probe-info=no): it reads a picture
/// through, and for most kinds decodes it, only to do it all again to show it. Not for
/// a WebP or PNG that moves: it's how mpv knows how many frames they have, and the
/// player that they move (see `pic_animated`).
fn picture_options(look: &files::Look) -> &'static str {
    if look.format == Format::Jpeg && look.sure {
        "demuxer-lavf-format=jpeg_pipe,frames=1,demuxer-lavf-probe-info=no"
    } else if look.moves {
        "demuxer-lavf-probescore=25"
    } else {
        "demuxer-lavf-probescore=25,demuxer-lavf-probe-info=no"
    }
}

/// Whether the file starts over at its end (`look`: what it is, if it's a picture):
/// Repeat is on, or it's a GIF or WebP (animated ones always loop, like in a browser; a
/// still one never ends anyway).
/// Not in a playlist: that plays on (its button is the Playlist button then).
/// Never a JPEG: only its first frame may show (see `picture_options`), and when mpv
/// has to draw it again (a filter changed), it takes that for the file's end. Told to
/// repeat, it then opened the picture over and over, a hundred times a second.
fn wants_loop(look: &files::Look, repeat: bool, playlist: bool) -> bool {
    (repeat && !playlist && look.format != Format::Jpeg) || gif_like(look)
}

/// A GIF or WebP: made to move, over and over
pub(crate) fn gif_like(look: &files::Look) -> bool {
    matches!(look.format, Format::Gif | Format::WebP)
}

/// Whether the picture `look` and `snap` are about is animated: it has more than
/// one frame, or it's a GIF / WebP that mpv doesn't take for a still picture (it gives no
/// number of frames for a very short one). None: not known yet.
fn picture_moves(look: &files::Look, snap: &mpv_link::Snapshot) -> Option<bool> {
    match snap.image {
        _ if snap.frames > 1 => Some(true),
        Some(false) if gif_like(look) => Some(true),
        Some(true) => Some(false),
        _ => None,
    }
}

/// Whether Denoise is used on something of this many pixels (0: not known yet): on
/// videos up to 1080p, as it runs on the processor. Not on pictures: it's made for a
/// video's grain, and only takes detail out of a photo.
fn denoise_suits(picture: bool, pixels: i64) -> bool {
    !picture && pixels > 0 && pixels <= 1920 * 1088
}

/// How long until the player has something to do while a still picture shows and the
/// mouse has been still for `idle` seconds: hiding the mouse, then the bars. After
/// that, None: nothing moves, so nothing is drawn until something happens.
fn still_wake(idle: f32) -> Option<f32> {
    // (a little late rather than early: then that moment has surely passed)
    [CURSOR_AFTER, HIDE_AFTER].into_iter().find(|t| idle <= *t).map(|t| t - idle + 0.02)
}

/// How long until the next frame while nothing asks for one sooner. `still`: a still
/// picture is up; `playing`: something plays; `awaited`: a picture was asked for
/// and hasn't shown yet; `covers`: a file fills the screen, in
/// full screen; `idle`: how long the mouse has been still.
fn next_wake(still: bool, playing: bool, awaited: bool, covers: bool, idle: f32) -> Option<f32> {
    if playing && !still || awaited {
        Some(0.25)
    } else if still || covers {
        // (paused in full screen: nothing moves, but the mouse still has to hide)
        still_wake(idle)
    } else {
        None
    }
}

/// The picture's zoom (a power of two, 0: fitted to the window) after `steps` of
/// 10 % from `goal`. `fit`: how much larger than its own size it is when fitted.
/// From an eighth of fitting the window (a small picture: from half its own size,
/// which can be less) up to 32 times its own size.
fn zoom_after(goal: f64, steps: f64, fit: f64) -> f64 {
    let least = (-3.0_f64).min(-fit.log2() - 1.0);
    (goal + steps * 1.1_f64.log2()).clamp(least, (32.0 / fit).log2().max(0.0))
}

/// Whether `file` has only now played to its end (`ended`: mpv says it's there).
/// `seen`: the file whose end was seen last ("" once it isn't there any more). By
/// name: the next one can end straight away, and its end was taken for the same one.
fn just_ended(seen: &mut String, file: &str, ended: bool) -> bool {
    if !ended {
        seen.clear();
        return false;
    }
    let new = seen != file;
    if new {
        *seen = file.to_owned();
    }
    new
}

/// What a playlist holds: "songs", "videos", or "files" if it's a mix. (Looks at
/// every entry: once per playlist, not every frame.)
fn noun_of(files: &[PathBuf]) -> &'static str {
    let one = files.len() == 1;
    let all = |k: MediaKind| files.iter().all(|f| media_kind(&f.to_string_lossy()) == Some(k));
    match (all(MediaKind::Music), all(MediaKind::Video)) {
        (true, _) => if one { "song" } else { "songs" },
        (_, true) => if one { "video" } else { "videos" },
        _ => if one { "file" } else { "files" },
    }
}

/// Something about the current file that's read on another thread. Each file has a
/// thread of its own, and going through files quickly, a slow one can finish after
/// a later one: only what was asked for last is kept.
pub(crate) struct Latest<T>(Arc<Mutex<(u64, Option<T>)>>);

impl<T> Latest<T> {
    fn new() -> Self {
        Latest(Arc::new(Mutex::new((0, None))))
    }

    /// Asked for another file: what the thread reading it is to call with what it finds
    fn ask(&self) -> impl FnOnce(T) + Send + use<T>
    where
        T: Send,
    {
        let slot = self.0.clone();
        let asked = {
            let mut s = self.get();
            s.0 += 1;
            s.0
        };
        move |found| {
            let mut s = slot.lock().unwrap_or_else(|e| e.into_inner());
            if s.0 == asked {
                s.1 = Some(found);
            }
        }
    }

    fn get(&self) -> std::sync::MutexGuard<'_, (u64, Option<T>)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// mpv's read-ahead for the file or link opened next. A file on disk: the next 8
/// seconds (at most 32 MB): mpv's own 1 second ran out whenever something else kept a
/// hard disk busy for longer, and the picture stopped. A link gets mpv's network
/// cache: it reads well ahead and pauses to catch up if the connection stalls.
/// (Without it a link had about one second of read-ahead too, and going back a few
/// seconds downloaded it again.)
fn read_ahead(link: bool) -> [(&'static str, &'static str); 4] {
    if link {
        [("cache", "yes"), ("demuxer-readahead-secs", "1"), ("demuxer-max-bytes", "64MiB"), ("demuxer-max-back-bytes", "16MiB")]
    } else {
        [("cache", "no"), ("demuxer-readahead-secs", "8"), ("demuxer-max-bytes", "32MiB"), ("demuxer-max-back-bytes", "8MiB")]
    }
}

/// The files, folders and links the player was started with. (A folder too: Send to
/// on one plays what's in it, as dropping it does.) Short paths, as typed in a
/// command window ("film.mp4"), are made full ones: a player already running, which
/// they're handed to, is in another folder.
fn files_given(args: impl Iterator<Item = std::ffi::OsString>) -> Vec<String> {
    args.map(PathBuf::from)
        .filter_map(|p| {
            if is_url(&p.to_string_lossy()) {
                return Some(p);
            }
            (p.is_file() || p.is_dir()).then(|| std::path::absolute(&p).unwrap_or(p))
        })
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// Keeping the picture just left on screen (see PicFrame::Keep): since when, how
/// many times playback had (re)started by then (see PLAYBACK_RESTARTS), and since
/// when the next file has been showing (and how many frames mpv had drawn then)
#[derive(Clone, Copy)]
struct Holding {
    since: std::time::Instant,
    restarts: u64,
    ready: Option<(std::time::Instant, u32)>,
    /// Only once this very picture is showing (see cancel_step)
    strict: bool,
}

impl Holding {
    /// From now, until playback has (re)started more than `restarts` times (now's
    /// count if None)
    fn new(restarts: Option<u64>, strict: bool) -> Self {
        let restarts = restarts.unwrap_or_else(|| mpv_link::PLAYBACK_RESTARTS.load(std::sync::atomic::Ordering::Relaxed));
        Holding { since: std::time::Instant::now(), restarts, ready: None, strict }
    }
}

/// The next / previous picture being opened ahead, while the button for it is
/// held down (see step_press): which file, which way, which button, and how many
/// times playback had (re)started then
struct Preload {
    path: String,
    delta: isize,
    source: egui::Id,
    restarts: u64,
}

/// A picture gliding to a new zoom over a moment (the wheel, the zoom buttons,
/// fit / 1:1): from where it was to where it's going, about the spot under
/// the pointer (that spot stays put all the way), or straight across (None)
struct ZoomGlide {
    from_zoom: f64,
    to_zoom: f64,
    from_pan: (f64, f64),
    to_pan: (f64, f64),
    about: Option<(f64, f64)>,
    start: std::time::Instant,
}

/// A file Explorer copied out of a zip, and that folder of the zip as a
/// playlist (see `files::explorer_zip_playlist`)
struct ZipFound {
    gen: u64,
    copy: String,
    files: Vec<String>,
    at: usize,
}

struct FluentMediaPlayer {
    /// Only used (briefly, at startup) to create the render context; everything
    /// else goes through `link`, which talks to mpv on its own thread
    mpv: Arc<Mutex<Mpv>>,
    link: MpvLink,
    /// After a user action, keep our own values for a moment instead of the
    /// (slightly older) snapshot, so the buttons don't flicker back (the seek bar has
    /// `jump` for that)
    hold_until: std::time::Instant,
    /// Going from one video or song to the next: the time and length the bar
    /// still shows (and since when) until mpv knows the new one's length, so
    /// it changes once, to "0:00 / its length" (mpv drops the old length at
    /// once, and the new one comes a moment later: it went old, 0:00, new)
    pub(crate) time_kept: Option<(f64, f64, std::time::Instant)>,
    /// A seek mpv may not have finished yet, or a file it's still opening: until it has,
    /// the bar stays at the new place rather than jumping back to the old one in
    /// between (a file on a slow or sleeping drive can take a second or two)
    jump: Option<Jump>,
    /// A step of one picture (F / D) whose new place hasn't been read yet
    step: Option<Step>,
    /// mpv sits on the last frame of a finished video
    eof: bool,
    /// Decoder / video lines from the mpv thread for the info overlay
    mpv_info: Arc<Vec<InfoRow>>,
    render_ctx_initialized: bool,
    current_file: String,
    is_playing: bool,
    is_fullscreen: bool,
    time_pos: f64,
    duration: f64,
    volume: f64,
    muted: bool,
    repeat: bool,
    on_top: bool,
    speed: f64,
    show_controls: bool,
    /// Fraction of the seek bar while the user is dragging it
    drag_frac: Option<f32>,
    /// The next file loaded starts this far through (0…1)
    start_at: Option<f32>,
    /// Files being dragged over the window: what they are (kept for the moment
    /// they're dropped); then the short animation after the drop (and when it
    /// started)
    pub(crate) drop_seen: Option<controls::DropPreview>,
    /// What the files being dragged over the window were worked out to be, kept
    /// while the same files are dragged (a folder is looked through on disk)
    pub(crate) drop_cache: Option<(Vec<String>, Option<controls::DropPreview>)>,
    /// The files being dragged over it, and whether a folder is among them
    pub(crate) drag_folder: RefCell<(Vec<String>, bool)>,
    /// A folder being dragged over it, looked through on another thread: which,
    /// since when, and what comes of it
    pub(crate) folder_peek: Option<(String, std::time::Instant, std::sync::mpsc::Receiver<controls::DropPreview>)>,
    pub(crate) drop_anim: Option<(controls::DropPreview, std::time::Instant)>,
    /// What the time shown is running on for between mpv's readings (its path; "":
    /// nothing moves), see bar_time
    bar_on: String,
    /// The drag along the seek bar has seeked to keyframes only (an exact seek
    /// follows when it ends)
    pub(crate) drag_rough: bool,
    /// Another file opened during a drag along the seek bar (dragged to the end, the
    /// next one starts): that drag is over, though the button is still down. Else
    /// letting go sent the new file to the same place, its own end.
    pub(crate) drag_over: bool,
    /// The volume slider was held on the last frame it was drawn
    pub(crate) vol_drag: bool,
    /// Wall-clock instant of last user activity, used for auto-hide
    last_mouse_move: std::time::Instant,
    has_file: bool,
    /// Wakeup sender so mpv can ask for repaints from its own thread
    repaint_tx: std::sync::mpsc::SyncSender<()>,
    /// Video files in the current file's folder, in Explorer-style order
    folder_files: Vec<PathBuf>,
    folder_index: Option<usize>,
    /// The .m3u being played, if any: then `folder_files` holds its entries
    /// instead of the folder's files, and it always plays on to the next entry
    playlist: Option<PathBuf>,
    /// The playlist's entries as the panel lists them (titles, lengths), filled in
    /// on another thread from the songs' tags
    playlist_rows: Vec<adjust::PlaylistRow>,
    /// What it holds (see `noun_of`)
    pub(crate) playlist_noun: &'static str,
    playlist_found: Arc<Mutex<Vec<PlaylistFound>>>,
    playlist_gen: Arc<std::sync::atomic::AtomicU64>,
    /// At the end of a playlist, start it again (right-click the Playlist button,
    /// or the switch in its panel); and the "Up next" card (playlist panel)
    playlist_replay: bool,
    playlist_summary: bool,
    /// The playlist is files dropped together (not an .m3u): "Selected playlist",
    /// and it can be shuffled
    playlist_selected: bool,
    playlist_shuffle: bool,
    /// The shuffled order (entry numbers); empty = the list's own order
    play_order: Vec<usize>,
    /// Whether the window showed a video last frame (a new video then keeps
    /// showing the last picture until its own first one: no black flicker)
    video_shown: bool,
    /// Accumulated mouse-wheel scroll (points) not yet converted into volume steps
    scroll_accum: f32,
    /// Windows accent colour (re-read every couple of seconds so changes follow live)
    accent: Color32,
    /// The accent as Windows draws title bars / window borders (not boosted)
    border_color: Color32,
    accent_checked: std::time::Instant,
    /// When the volume was last changed by wheel/keys — drives the volume pop-up
    volume_osd: Option<std::time::Instant>,
    /// Technical info overlay (toggle with I)
    show_info: bool,
    info_rows: Vec<InfoRow>,
    /// Hardware decoding mode, index into HW_MODES (cycle with H)
    hw_decode: usize,
    /// File given on the command line (drop on the .exe / "Open with"), played once ready
    startup_file: Option<String>,
    /// That file, and Explorer being asked whether it's one of several selected
    startup_asking: Option<(String, taskbar::Asking)>,
    /// Files arriving from Explorer together (see open_arriving), and when the
    /// last one came
    arriving: Vec<String>,
    arriving_last: Option<std::time::Instant>,
    /// A playlist started straight from Explorer's selection when the first of
    /// several opened files arrived (the rest are on their way), and when
    explorer_plan: Option<(Vec<String>, std::time::Instant)>,
    /// That playlist still to be checked against the files that really came
    plan_unchecked: bool,
    /// The window was maximized when last closed: re-apply it at startup
    start_max: bool,
    start_max_done: bool,
    start_time: std::time::Instant,
    /// Fullscreen transition under way: overlays are held steady (no fade) until it settles
    fs_settle: Option<std::time::Instant>,
    /// In fullscreen the overlays only appear once the mouse has left the screen edges
    fs_armed: bool,
    /// The top bar (filename, menu) is shown. Windowed it goes with the controls;
    /// in fullscreen only while the pointer is over the top of the screen.
    show_top: bool,
    /// Icon font used for the window buttons
    caption_font: CaptionFont,
    /// The player's font (main menu → Font), and the list's fonts
    fonts: fonts::FontState,
    /// Window size last frame, and the end of the current live-resize (if any)
    last_size: egui::Vec2,
    resize_until: Option<std::time::Instant>,
    /// The size keeps changing (an edge being dragged, not one jump such as
    /// maximizing): smooth motion pauses meanwhile, see `update_smooth`
    resizing: bool,
    /// The live-resize settings are switched on
    resize_mode: bool,
    /// When the last frame was drawn (for ui_fps)
    last_frame: std::time::Instant,
    /// Window redraws per second (smoothed), for the info overlay
    ui_fps: f32,
    /// CPU time and clock at the last CPU reading, and the result (percent of the
    /// whole CPU), for the info overlay
    cpu_mark: Option<(u64, std::time::Instant)>,
    cpu_pct: f32,
    /// Native window handle and the taskbar integration built on it
    hwnd: isize,
    taskbar: Option<taskbar::Taskbar>,
    taskbar_tried: bool,
    /// The settings: last seen, last written, and when they last changed
    settings_last: Settings,
    settings_saved: Settings,
    settings_changed: std::time::Instant,
    /// Online video panel choices (formats asked of yt-dlp)
    online: Online,
    /// The Open URL box, while it's open
    url_box: Option<UrlBox>,
    /// A link being opened (spinner until it plays)
    url_load: Option<UrlLoad>,
    /// One that's open, until some of it has played: the site can still refuse the video
    url_opened: Option<UrlLoad>,
    /// A link's video title, once mpv has it (shown instead of the link)
    media_title: String,
    /// A link that couldn't be opened: when, and the message (heading, why)
    link_error: Option<(std::time::Instant, &'static str, String)>,
    /// A link that failed, being tried again once yt-dlp has updated
    link_retry: Option<LinkRetry>,
    /// Which YouTube links are looked up the quick way
    quick_links: QuickLinks,
    /// How many entries in a row a playlist has skipped because they didn't open
    dead_links: usize,
    /// The way the last step went (-1: to the one before), and whether it was taken
    /// by itself, as the file before it ended
    step_way: isize,
    by_itself: bool,
    /// How many files hadn't opened (`Snapshot::failed`) when this one was opened
    failures_seen: u32,
    /// For a link: the address mpv is on ("" until it is). Not always the link: a
    /// YouTube playlist's turns into those of its videos.
    link_now: String,
    /// The address whose preview stream the thumbnails are using
    link_thumbs: Option<String>,
    /// YouTube's "most replayed" graph for the playing link (drawn over the seek
    /// bar while hovering it)
    pub(crate) heatmap: Option<Arc<online::Heatmap>>,
    /// The qualities of the online video playing, for the quality button (None:
    /// a file, a live stream, or not known yet)
    pub(crate) quality: Option<online::Quality>,
    /// What the current file's picture is (a song without one, with a cover, a
    /// video); songs get the visualizer / album-art screen
    video_kind: VideoKind,
    /// A song's title (or file name), artist and album, for the album-art screen
    song_title: String,
    song_artist: String,
    song_album: String,
    song_year: String,
    /// This song's tags have been read (mpv has opened it), and how many lines
    /// the last song's details took
    song_meta_ready: bool,
    song_lines: usize,
    song_codec: String,
    song_rate: i64,
    /// A variable-bitrate song's bitrate as it plays (kb/s), and when it was last
    /// taken: shown afresh every second (about as often as mpv works it out)
    song_kbps_live: Option<u32>,
    song_kbps_at: std::time::Instant,
    /// The top bar's song details: their widest so far for this song (and which
    /// length of them), so a changing bitrate doesn't shift the "FLAC" tag about
    pub(crate) format_w: (String, usize, f32),
    /// The playing song's own details (bit depth, average bitrate...), read on
    /// another thread when it starts: (its path, the details)
    song_info: Latest<(String, visualizer::SongInfo)>,
    /// The cover's width / height
    cover_aspect: f32,
    /// The music visualizer: the second decoder, the bars, and when they last moved
    scope: visualizer::Scope,
    bars: visualizer::Bars,
    bars_tick: std::time::Instant,
    /// The link playing is a live stream (yt-dlp says so): the seek bar is full and
    /// still, and the time shows "● Live" beside it
    pub(crate) live: bool,
    /// Save video as… / Save clip as…: what to save, waiting for a folder
    save_pending: Option<SavePending>,
    /// Save clip as…: the clip being set up (panel at the top, ends on the seek bar)
    clip: Option<ClipUi>,
    /// The window's title as Windows has it (taskbar thumbnail, Alt+Tab)
    os_title: String,
    /// A right-button press that will open the main menu where it's let go
    right_press: bool,
    /// The pointer is over a blank part of the window (the video, or a bar away
    /// from its buttons and seek bar): this frame so far, and last frame. Only
    /// there does a right-click open the menu.
    pub(crate) blank_hover: bool,
    blank_hover_prev: bool,
    /// A link being saved (or just saved): the card in the top right
    save: Option<SaveJob>,
    /// Current and last-written window geometry, for the kind of file opened
    /// (videos, pictures and music each remember their own; see `window_for`)
    win_kind: MediaKind,
    win_state: WinState,
    /// When to tell the player again where the mouse is (see toggle_fullscreen)
    mouse_recheck: Vec<std::time::Instant>,
    /// The home screen's size and colour, and since when (see draw_splash)
    splash_key: ((i32, i32, Color32), std::time::Instant),
    /// The window's drop shadow has been turned off (see `update`)
    #[cfg_attr(not(windows), allow(dead_code))]
    shadow_off: bool,
    win_saved: WinState,
    win_changed: std::time::Instant,
    /// Seek pop-up (top left), and when it was last refreshed
    seek_osd: Option<(std::time::Instant, SeekOsd)>,
    /// Chapters of the current file (start time, title)
    chapters: Arc<Vec<(f64, String)>>,
    /// Seek-bar thumbnails (a second, hidden mpv)
    thumbs: thumbs::Thumbs,
    /// Play the next file in the folder when one ends
    autoplay: bool,
    /// mpv's end-of-file flag last frame (to notice the moment a video ends)
    snap_eof: String,
    /// The top-left menu is open (where its button is: menu_anchor)
    main_menu: bool,
    /// The keyboard shortcuts panel is open
    show_keys: bool,
    /// The playback speed menu is open, and where its button is
    speed_menu: bool,
    speed_anchor: Rect,
    /// The subtitles or quality menu is open, where their buttons are, where the
    /// menu is (to keep the mouse wheel from changing the volume over it), and
    /// "just opened" (the row chosen is scrolled into view)
    list_menu: Option<ListMenu>,
    subs_anchor: Rect,
    quality_anchor: Rect,
    list_rect: Rect,
    /// The main menu's font list, while it's open (the wheel scrolls it)
    font_list: Rect,
    list_fresh: bool,
    /// Open submenu of the main menu (and its row), and the row hovered (since when)
    menu_sub: Option<(&'static str, Rect)>,
    menu_hover: Option<(&'static str, std::time::Instant)>,
    /// Where the pointer last was on the "Sort folder by" row (for heading into its submenu)
    menu_aim: Option<Pos2>,
    menu_anchor: Rect,
    /// Previous frame, for moving the time display on smoothly
    last_tick: std::time::Instant,
    /// Background folder scan: its number, and its result (number, files)
    scan_gen: u64,
    scan_result: ScanResult,
    /// Archives (.zip / .rar / .7z) being read on another thread, numbered so
    /// that only the latest one opened counts: one being opened (its number,
    /// path, contents); one being dragged over the window (path, contents); a
    /// file Explorer copied out of a zip, with that folder of the zip as a
    /// playlist (number, the copy, the zip's name, files, where the copy is)
    archive_gen: Arc<std::sync::atomic::AtomicU64>,
    /// A playlist or folder being read to be opened (counted by `archive_gen` too:
    /// opening anything else calls it off)
    list_opening: Option<(u64, std::sync::mpsc::Receiver<FoundList>)>,
    archive_result: Arc<Mutex<Option<(u64, String, Inside)>>>,
    pub(crate) archive_peek: Arc<Mutex<Option<(String, Inside)>>>,
    zip_found: Arc<Mutex<Option<ZipFound>>>,
    /// Previous / next go through a folder of a zip (a file double-clicked in
    /// it in Explorer), not the folder the file is in: don't scan that again
    zip_folder: bool,
    /// An archive with several kinds in it, asking which to play (its path,
    /// each kind's files)
    archive_choice: Option<(String, KindFiles)>,
    egui_ctx: egui::Context,
    /// Order of previous / next in a folder
    sort_by: SortBy,
    sort_desc: bool,
    /// Picture turned clockwise by this many degrees (0 / 90 / 180 / 270), and
    /// mirrored left-right. Both go back to normal for the next file.
    rotation: i32,
    mirror: bool,
    /// A picture's zoom, as mpv's video-zoom (a power of 2: 0 fits the window,
    /// 1 is twice that), and where it's moved to (video-pan, in parts of its
    /// shown size). Back to fitting for each new picture.
    pic_zoom: f64,
    pic_pan: (f64, f64),
    /// The picture's size in pixels, and the turn the file itself asks for
    pic_size: (f64, f64),
    pic_turn: i64,
    /// A HEIC / AVIF grid photo opened (or opening): its path, and the turn and
    /// mirroring it asks for. Its turning and mirroring, the file's and the
    /// player's, are done in the video filters (see files::heif_grid_turn).
    heif: Option<(String, GridView)>,
    /// What the picture that's open (or opening ahead, see `step_press`) is, by its
    /// first bytes; nothing for a video or song
    pub(crate) look: files::Look,
    /// When this file was opened
    pic_since: std::time::Instant,
    /// A picture's file size in bytes (a file on disk only), for the top bar
    pic_bytes: Option<u64>,
    /// The picture is animated (a GIF / WebP with more than one frame): the
    /// picture bar has a play / pause button
    pub(crate) pic_animated: bool,
    /// Whether mpv has said yet if this picture is animated (until then the
    /// picture bar keeps its play / pause button as it was for the last picture,
    /// so going from GIF to GIF it doesn't close and open again)
    pub(crate) pic_animated_known: bool,
    /// Whether the sound filters last sent include Normalize volume (it's left
    /// out for songs, see normalize_now)
    af_normalize: bool,
    /// Being dragged around (zoomed in past the window)
    pic_drag: bool,
    /// Gliding to a new zoom
    pic_glide: Option<ZoomGlide>,
    /// A picture opens at its own size if that's smaller than fitting the
    /// window (and at fitting otherwise), and stays that way as the window
    /// changes size, until it's zoomed or moved (see `opening_view`); the zoom
    /// last set for it
    pic_opening: bool,
    pic_opening_zoom: f64,
    /// Keeping the picture just left on screen (see PicFrame::Keep)
    hold: Option<Holding>,
    /// The next / previous picture opened ahead while its button is held (see step_press)
    preload: Option<Preload>,
    /// The window's icon now: 1 video, 2 picture, 3 music (see taskbar::set_window_icon)
    window_icon: u16,
    /// A photo's details for the Tab overlay (read on another thread): the
    /// picture they're for, and them (None: none in it); and which was asked for
    photo: PhotoSlot,
    photo_asked: String,
    /// Maximized last time: the window was sized to the screen while still
    /// hidden; once shown it's maximized for real, keeping this normal place
    /// to restore to
    start_place: Option<taskbar::WindowPlacement>,
    /// The pictures either side already read ahead for this one (its path, and
    /// how many files the folder had then)
    pic_prefetch: (String, usize),
    /// Setting the wallpaper (on another thread): what came of it
    wallpaper_result: Arc<Mutex<Option<Result<(), String>>>>,
    /// Window edges snap to the screen edges
    snap: bool,
    /// Multiple player windows allowed (takes effect for the next file opened from Explorer)
    multi: bool,
    /// Volume normalizer on
    normalize: bool,
    /// Windows' "Show accent colour on title bars and window borders" setting
    accent_borders: bool,
    /// Accent-colour window border (menu)
    border: bool,
    /// Picture & sound adjustments, the last saved copy, and when they last changed
    adjust: adjust::Adjust,
    adjust_saved: adjust::Adjust,
    adjust_changed: std::time::Instant,
    adjust_ui: adjust::AdjustUi,
    /// The sound devices to choose from in Picture & Sound (mpv's name, short
    /// name), listed while its Sound tab is open
    audio_devices: std::sync::Arc<Vec<(String, String)>>,
    /// Filter chains last sent to mpv
    last_vf: Option<String>,
    /// Settings of the GPU picture shader in use (see `apply_shader`)
    last_shader: Option<String>,
    /// The current video's frame rate, and whether smooth motion is active for it
    video_fps: f64,
    smooth_on: bool,
    /// It is a heavy one (see heavy.rs): the controls aren't redrawn between its pictures
    video_heavy: bool,
    /// The refresh rate mpv was last told for it (see `follow_monitor`)
    smooth_hz: f64,
    /// Drawing in step with this monitor turned out not to work: smooth motion is
    /// left off here (until another monitor or video)
    smooth_failed: bool,
    /// The current video is small enough for Denoise (1080p or less); false while
    /// its size isn't known yet, so a 4K video never starts out denoised
    denoise_ok: bool,
    /// The file is a picture laid onto grey first (see `prepare_filters`)
    flatten: bool,
    last_af: Option<String>,
    /// High-quality upscaling (menu)
    hq: bool,
    /// Frosted-glass menus (menu)
    glass: bool,
    /// A right-click on the video opens the main menu (menu)
    right_click_menu: bool,
    /// Where the main menu was opened by a right-click (None: from its button)
    menu_at: Option<Pos2>,
    /// The window has just come back to the front with Tab still held (Alt+Tab):
    /// Tab does nothing until it's let go
    tab_blocked: bool,
    /// Windows 11: Windows draws our rounded corners and border; the colour last
    /// sent to it
    win11_frame: bool,
    border_sent: Option<u32>,
}

/// Buttons fire when the mouse button is released anywhere over them, like Windows'
/// own buttons. (egui's "click" also needs the pointer to have stayed nearly still.)
trait Activated {
    fn activated(&self) -> bool;
}

impl Activated for egui::Response {
    fn activated(&self) -> bool {
        adjust::activated(self)
    }
}

/// OpenGL function lookup for mpv's render contexts
fn gl_proc_address(_ctx: &*mut std::ffi::c_void, name: &str) -> *mut std::ffi::c_void {
    unsafe {
        let c_name = std::ffi::CString::new(name).unwrap();
        let addr = wglGetProcAddress(c_name.as_ptr());
        if !addr.is_null() && (addr as usize) > 3 && (addr as usize) != usize::MAX {
            return addr;
        }
        let h_mod = GetModuleHandleA(c"opengl32.dll".as_ptr());
        GetProcAddress(h_mod, c_name.as_ptr())
    }
}

impl FluentMediaPlayer {
    fn new(cc: &eframe::CreationContext<'_>, startup: Startup) -> Self {
        // (as egui 0.27 drew: shapes where they're put. Newer egui moves rectangles
        // and straight lines onto whole pixels, which would shift the player's
        // carefully placed 1 px edges by half a pixel and blur them)
        cc.egui_ctx.tessellation_options_mut(|o| {
            o.round_rects_to_pixels = false;
            o.round_line_segments_to_pixels = false;
        });
        // egui's own Ctrl + and Ctrl - (everything on screen larger / smaller): off. The
        // player has no use for them, and enlarged far enough, the seek bar's
        // thumbnail no longer fitted across the window, which crashed the player.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        // Text drawn as egui 0.27 drew it: newer egui "hints" letters (snaps their
        // strokes to whole pixels: harder, sharper edges), places them at quarter
        // pixels, and shades their edges differently. Off, off, and 0.27's shading.
        cc.egui_ctx.all_styles_mut(|s| {
            let t = &mut s.visuals.text_options;
            t.font_hinting = false;
            t.subpixel_binning = false;
            t.color_transfer_function = egui::epaint::FontColorTransferFunction::Gamma(0.55);
        });
        // Videos, music and pictures registered with Windows, each kind with its
        // own icon (see register_file_types; a moment after starting, out of its way)
        let _ = std::thread::Builder::new().name("file types".into()).spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(3));
            taskbar::register_file_types(VIDEO_EXTS, MUSIC_EXTS, IMAGE_EXTS);
        });
        let st = startup.settings;
        taskbar::set_snap(st.snap);
        let saved = startup.window.unwrap_or(WinState::DEFAULT);
        // The window, still hidden: exactly where it was (`main` could only ask for
        // that counted in the main screen's scaling, not the one it was on)
        let hidden = cc.window_handle().ok().and_then(|h| match h.as_raw() {
            RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
            _ => None,
        });
        if let (Some(hwnd), Some(w)) = (hidden, startup.window) {
            taskbar::place_hidden(hwnd, w.pixels());
        }
        // Maximized last time: it takes the screen's size now, so it's drawn at
        // that size before it first appears
        let start_place = hidden.filter(|_| saved.maximized).and_then(taskbar::prepare_maximized);
        let (volume, muted) = (st.volume as f64, st.muted);
        // A file passed on the command line: drag a video onto the .exe, double-click an
        // associated file, or "Open with". (Explorer passes the path as the first argument.)
        let startup_files = startup.files;
        let startup_file = startup_files.first().cloned();
        let win_kind = start_kind(&startup_files);

        // video-timing-offset = 0 stops mpv from blocking the UI thread inside
        // render() while it waits for each frame's display time (the default 50 ms
        // wait made window moves/resizes follow the video's frame rate).
        let mpv = Mpv::with_initializer(|init| {
            // Draw video ONLY through our render context, never in a window of mpv's
            // own. Older libmpv builds happened to pick this automatically; newer
            // ones default to their own video output (a separate "mpv" window).
            let _ = init.set_property("vo", "libmpv");
            let _ = init.set_property("video-timing-offset", 0.0_f64);
            render::small_dither(&init);
            // Decoding: software by default (mpv's own default, and the newer mpv's
            // hardware decoder garbled frames on one AMD setup). H cycles through the
            // hardware decoding methods; the choice is remembered.
            let _ = init.set_property("hwdec", HW_MODES[st.hwdec].0);
            // Don't decode straight into GPU-mapped buffers (another known source of
            // garbled frames on some drivers).
            let _ = init.set_property("vd-lavc-dr", "no");
            // One thread for a hardware decoder. mpv 0.36 did this itself; newer mpv runs
            // it multithreaded, which produced garbled blocks with copy-back decoding on
            // AMD. (Decoding on the processor has all threads, also when it takes over
            // because the graphics card doesn't know a video's format.)
            let _ = init.set_property("hwdec-threads", 1_i64);
            // Subtitles start off; the captions button turns them on
            let _ = init.set_property("sid", "no");
            let _ = init.set_property("volume-max", VOL_MAX);
            // Pictures stay on screen until you move on (mpv's default is 1 second)
            let _ = init.set_property("image-display-duration", "inf");
            // Memory: mpv's defaults keep up to 150 MiB of read-ahead plus 50 MiB of
            // already-played packets. For local files a few seconds is plenty.
            for (k, v) in read_ahead(false) {
                let _ = init.set_property(k, v);
            }
            // Startup: mpv starts each of its built-in Lua scripts (stats page,
            // console, menus, …) on its own thread while initializing. The player
            // uses none of them, only the yt-dlp hook for links, which stays on.
            // (Options an older mpv doesn't know are just refused, harmlessly.)
            for k in [
                "load-stats-overlay",
                "load-osd-console",
                "load-auto-profiles",
                "load-select",
                "load-positioning",
                "load-commands",
                "load-context-menu",
            ] {
                let _ = init.set_property(k, "no");
            }
            Ok(())
        })
        .expect("Failed to initialize libmpv!");
        let _ = mpv.set_property("osc", "no");
        let _ = mpv.set_property("keep-open", "yes");
        if st.hq {
            let _ = mpv.set_property("scale", HQ_SCALE);
        }
        let _ = mpv.set_property("volume", volume);
        let _ = mpv.set_property("mute", muted);
        if st.repeat {
            let _ = mpv.set_property("loop-file", "inf");
        }
        // Frame pacing: mpv's default (video timed to the audio), or timed to the
        // display when Smooth motion is on for a film (see `update_smooth`).
        // Repaints: mpv signals us through a channel when a new frame is ready.

        let mpv = Arc::new(Mutex::new(mpv));
        let link = MpvLink::start(mpv.clone());

        // Channel: mpv render thread → egui repaint
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        let ctx_clone = cc.egui_ctx.clone();
        // Spawn a thread that wakes egui whenever mpv signals a new frame
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                redraw_for_mpv(&ctx_clone, VIDEO_PLAYS.load(std::sync::atomic::Ordering::Relaxed));
            }
        });

        let adjust = adjust::Adjust::load(&adjust_path());
        // The fonts were read from disk while the window and mpv were being made (see
        // main). Waited for only now: nothing before this needs them, and a slow disk
        // (the first launch after Windows starts) would hold up mpv as well.
        let (base_fonts, caption_font, start_fonts) = startup.fonts.join().unwrap_or_else(|_| read_fonts());
        let fonts = fonts::FontState::new(base_fonts, caption_font != CaptionFont::None, start_fonts);
        cc.egui_ctx.set_fonts(fonts.definitions());
        let mut app = Self {
            mpv: mpv.clone(),
            link,
            hold_until: std::time::Instant::now(),
            time_kept: None,
            jump: None,
            step: None,
            eof: false,
            mpv_info: Arc::default(),
            render_ctx_initialized: false,
            current_file: String::new(),
            is_playing: false,
            is_fullscreen: false,
            time_pos: 0.0,
            duration: 0.0,
            volume,
            muted,
            repeat: st.repeat,
            on_top: st.on_top,
            speed: 1.0,
            show_controls: true,
            drag_frac: None,
            start_at: None,
            drop_seen: None,
            drop_cache: None,
            drag_folder: RefCell::default(),
            folder_peek: None,
            drop_anim: None,
            bar_on: String::new(),
            drag_rough: false,
            drag_over: false,
            vol_drag: false,
            last_mouse_move: std::time::Instant::now(),
            has_file: false,
            repaint_tx: tx,
            folder_files: Vec::new(),
            folder_index: None,
            playlist: None,
            playlist_rows: Vec::new(),
            playlist_noun: "files",
            playlist_found: Arc::new(Mutex::new(Vec::new())),
            playlist_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            playlist_replay: st.playlist_replay,
            playlist_summary: st.playlist_summary,
            playlist_selected: false,
            playlist_shuffle: false,
            play_order: Vec::new(),
            video_shown: false,
            scroll_accum: 0.0,
            accent: system_accent(border_accent()),
            border_color: border_accent(),
            accent_checked: std::time::Instant::now(),
            volume_osd: None,
            show_info: false,
            info_rows: Vec::new(),
            hw_decode: st.hwdec,
            // (the file the player was started with counts as the first to arrive)
            // (several on the command line: a playlist of them too)
            arriving_last: startup_file.as_ref().map(|_| std::time::Instant::now()),
            arriving: startup_files,
            explorer_plan: None,
            plan_unchecked: false,
            startup_file,
            startup_asking: startup.asking,
            start_max: saved.maximized,
            start_max_done: false,
            start_time: std::time::Instant::now(),
            fs_settle: None,
            fs_armed: true,
            show_top: true,
            caption_font,
            fonts,
            last_size: egui::Vec2::ZERO,
            resize_until: None,
            resizing: false,
            resize_mode: false,
            last_frame: std::time::Instant::now(),
            ui_fps: 0.0,
            cpu_mark: None,
            cpu_pct: 0.0,
            hwnd: 0,
            taskbar: None,
            taskbar_tried: false,
            settings_last: st,
            settings_saved: st,
            settings_changed: std::time::Instant::now(),
            online: st.online,
            url_box: None,
            url_load: None,
            url_opened: None,
            media_title: String::new(),
            link_error: None,
            link_retry: None,
            quick_links: QuickLinks::default(),
            dead_links: 0,
            step_way: 1,
            by_itself: false,
            failures_seen: 0,
            link_now: String::new(),
            link_thumbs: None,
            heatmap: None,
            quality: None,
            video_kind: VideoKind::Unknown,
            song_title: String::new(),
            song_artist: String::new(),
            song_album: String::new(),
            song_year: String::new(),
            song_meta_ready: false,
            song_lines: 0,
            song_codec: String::new(),
            song_rate: 0,
            song_kbps_live: None,
            song_kbps_at: std::time::Instant::now(),
            format_w: (String::new(), 0, 0.0),
            song_info: Latest::new(),
            cover_aspect: 1.0,
            scope: visualizer::Scope::new(),
            bars: visualizer::Bars::new(),
            bars_tick: std::time::Instant::now(),
            live: false,
            save_pending: None,
            clip: None,
            os_title: String::new(),
            right_press: false,
            blank_hover: false,
            blank_hover_prev: false,
            save: None,
            win_kind,
            shadow_off: false,
            mouse_recheck: Vec::new(),
            splash_key: ((0, 0, Color32::TRANSPARENT), std::time::Instant::now()),
            win_state: saved,
            win_saved: saved,
            win_changed: std::time::Instant::now(),
            seek_osd: None,
            chapters: Arc::new(Vec::new()),
            thumbs: thumbs::Thumbs::new(),
            autoplay: st.autoplay,
            snap_eof: String::new(),
            main_menu: false,
            show_keys: false,
            menu_sub: None,
            speed_menu: false,
            speed_anchor: Rect::NOTHING,
            list_menu: None,
            subs_anchor: Rect::NOTHING,
            quality_anchor: Rect::NOTHING,
            list_rect: Rect::NOTHING,
            font_list: Rect::NOTHING,
            list_fresh: false,
            menu_hover: None,
            menu_aim: None,
            menu_anchor: Rect::NOTHING,
            last_tick: std::time::Instant::now(),
            scan_gen: 0,
            scan_result: Arc::new(Mutex::new(None)),
            archive_gen: Arc::default(),
            list_opening: None,
            archive_result: Arc::new(Mutex::new(None)),
            archive_peek: Arc::new(Mutex::new(None)),
            zip_found: Arc::new(Mutex::new(None)),
            zip_folder: false,
            archive_choice: None,
            egui_ctx: cc.egui_ctx.clone(),
            sort_by: st.sort_by,
            sort_desc: st.sort_desc,
            rotation: 0,
            mirror: false,
            pic_zoom: 0.0,
            pic_pan: (0.0, 0.0),
            pic_size: (0.0, 0.0),
            pic_turn: 0,
            heif: None,
            look: files::Look::default(),
            pic_since: std::time::Instant::now(),
            pic_bytes: None,
            pic_animated: false,
            pic_animated_known: true,
            af_normalize: false,
            pic_drag: false,
            pic_glide: None,
            pic_opening: false,
            pic_opening_zoom: f64::NAN,
            hold: None,
            preload: None,
            window_icon: 1,
            photo: Latest::new(),
            photo_asked: String::new(),
            start_place,
            pic_prefetch: (String::new(), 0),
            wallpaper_result: Arc::new(Mutex::new(None)),
            snap: st.snap,
            multi: st.multi,
            normalize: st.normalize,
            accent_borders: accent_borders_on(),
            border: st.border,
            hq: st.hq,
            glass: st.glass,
            right_click_menu: st.right_click_menu,
            menu_at: None,
            tab_blocked: false,
            win11_frame: false,
            border_sent: None,
            adjust: adjust.clone(),
            adjust_saved: adjust,
            adjust_changed: std::time::Instant::now(),
            adjust_ui: adjust::AdjustUi::new(),
            audio_devices: Default::default(),
            last_vf: None,
            last_shader: None,
            video_fps: 0.0,
            video_heavy: false,
            smooth_on: false,
            smooth_hz: 0.0,
            smooth_failed: false,
            denoise_ok: false,
            flatten: false,
            last_af: None,
        };
        app.apply_adjust_all();
        // Links: mpv's built-in yt-dlp support, using the yt-dlp.exe shipped beside
        // the player (otherwise mpv looks for one on the PATH)
        app.link.set("ytdl", "yes");
        if let Some(p) = ytdlp_path() {
            app.link.command("change-list", &["script-opts", "append", &format!("ytdl_hook-ytdl_path={}", p.display())]);
        }
        app.apply_online(false);
        app
    }

    /// A file of another kind opened (not just stepped to: a folder can mix
    /// pictures and videos): the window goes to where it was last left for
    /// that kind, maximized or not, and from now on that's what's remembered
    fn window_for(&mut self, kind: Option<MediaKind>) {
        let Some(kind) = kind else { return };
        if kind == self.win_kind {
            return;
        }
        if self.win_state != self.win_saved {
            save_window_state(self.win_kind, &self.win_state);
        }
        self.win_kind = kind;
        // (none saved for it yet: it stays as it is, and is remembered from now)
        let Some(w) = load_window_state(kind) else { return };
        if self.hwnd == 0 {
            return;
        }
        self.win_state = w;
        self.win_saved = w;
        if self.is_fullscreen {
            // (it stays in full screen, and goes there when that's left: it went back
            // to the other kind's place, which was then saved as this one's)
            taskbar::place_after_fullscreen(self.hwnd, w.pixels(), w.maximized);
        } else {
            taskbar::place_window(self.hwnd, w.pixels(), w.maximized);
        }
    }

    /// Open a file the user picked (drop, Open dialog, command line). For a playlist,
    /// previous / next go through its entries; otherwise through the files of the
    /// same kind (videos / music / pictures) in the file's folder.
    fn open_file(&mut self, path: &str) {
        self.window_for(opened_kind(path));
        self.zip_folder = false;
        if is_url(path) {
            self.open_url(path);
        } else if is_playlist_file(path) {
            self.open_list(Path::new(path));
        } else if is_archive_file(path) {
            self.open_archive(path);
        } else {
            self.drop_playlist();
            // Previous / next become available once the folder has been read (in the
            // background: a huge folder sorted by date would otherwise freeze the
            // window for a moment)
            self.folder_files = vec![PathBuf::from(path)];
            self.folder_index = Some(0);
            self.start_folder_scan(path);
            self.load_entry(path);
            // A file Explorer copied out of a zip (double-clicked in it): it plays
            // at once, and previous / next go through the rest of that folder of
            // the zip as soon as it's been found (Explorer is asked which zip)
            if temp_copy_name(path).is_some() {
                let (wanted, slot, ctx, copy) = (self.archive_wanted(), self.zip_found.clone(), self.egui_ctx.clone(), path.to_owned());
                let gen = self.archive_now();
                let _ = std::thread::Builder::new().name("zip".into()).spawn(move || {
                    if let Ok((_, files, at)) = explorer_zip_playlist(&copy, wanted) {
                        if let Ok(mut s) = slot.lock() {
                            *s = Some(ZipFound { gen, copy, files, at });
                        }
                        ctx.request_repaint();
                    }
                });
            }
        }
    }

    /// Open a playlist file, or a folder dropped on the window (its playlist file if
    /// it has one, else its songs, else whatever in it plays, in the folder's order).
    /// Read on another thread: a long playlist asks the disk about each of its files,
    /// and the video playing meanwhile stood still until the disk had answered.
    fn open_list(&mut self, path: &Path) {
        self.ask_archive(); // (anything else still being read to be opened: not wanted now)
        let (tx, rx) = std::sync::mpsc::channel();
        let (path, by, desc, ctx) = (path.to_path_buf(), self.sort_by, self.sort_desc, self.egui_ctx.clone());
        let _ = std::thread::Builder::new().name("list".into()).spawn(move || {
            let _ = tx.send(read_list(&path, by, desc));
            ctx.request_repaint();
        });
        // (nothing playing: most are read in a moment, so wait for it rather than
        // have the home screen flash up first, when the player is started with one)
        let wait = if self.has_file { 0 } else { 400 };
        match rx.recv_timeout(std::time::Duration::from_millis(wait)) {
            Ok(found) => self.list_read(found),
            Err(_) => self.list_opening = Some((self.archive_now(), rx)),
        }
    }

    /// The playlist or folder being opened has been read: it plays
    fn list_read(&mut self, (name, entries): FoundList) {
        self.zip_folder = false;
        match &entries[..] {
            [] => {
                let called = name.file_name().unwrap_or(name.as_os_str()).to_string_lossy().into_owned();
                let why = if is_playlist_file(&called) { "None of its files are there any more." } else { "There's nothing in it that the player plays." };
                self.show_link_error("Nothing to play", format!("{called}: {why}"));
            }
            // (an .m3u8 that's one video in pieces, not a list: see read_playlist)
            [one] if one.path == name => {
                self.window_for(Some(MediaKind::Video));
                self.play_alone(&name.to_string_lossy());
            }
            _ => self.start_playlist(name, entries, false),
        }
    }

    /// Play a file with no others around it to go to
    fn play_alone(&mut self, file: &str) {
        self.drop_playlist();
        self.scan_gen += 1;
        self.folder_files = vec![PathBuf::from(file)];
        self.folder_index = Some(0);
        self.load_entry(file);
    }

    /// No playlist any more: a file by itself, or a link
    pub(crate) fn drop_playlist(&mut self) {
        self.playlist = None;
        self.playlist_rows.clear();
        self.play_order.clear();
        self.adjust_ui.playlist_open = false;
        // (its songs' tags and lengths needn't be read on, see start_playlist_rows)
        self.playlist_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Something else is being opened: an archive, playlist or folder still being read to
    /// be opened isn't wanted any more
    fn ask_archive(&self) {
        self.archive_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// The number of what's being opened now
    fn archive_now(&self) -> u64 {
        self.archive_gen.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// For the thread that reads it: whether that's still what is being opened
    fn archive_wanted(&self) -> impl Fn() -> bool + Send + use<> {
        let (gen, now) = (self.archive_gen.clone(), self.archive_now());
        move || gen.load(std::sync::atomic::Ordering::SeqCst) == now
    }

    /// Open an archive: what's in it plays as a playlist (one file: just that)
    fn open_archive(&mut self, path: &str) {
        // (looked inside already, while it was dragged over the window; read
        // again next time, in case it changes)
        let peeked = self.archive_peek.lock().ok().and_then(|mut s| s.take()).filter(|(p, _)| p == path).map(|(_, i)| i);
        if let Some(inside) = peeked.filter(|i| *i != Inside::Looking) {
            self.archive_opened(path, inside);
            return;
        }
        self.ask_archive();
        let (gen, wanted) = (self.archive_now(), self.archive_wanted());
        let (slot, ctx, path) = (self.archive_result.clone(), self.egui_ctx.clone(), path.to_owned());
        let _ = std::thread::Builder::new().name("archive".into()).spawn(move || {
            let inside = archive_media(&path, wanted);
            if let Ok(mut s) = slot.lock() {
                *s = Some((gen, path, inside));
            }
            ctx.request_repaint();
        });
    }

    fn archive_opened(&mut self, path: &str, inside: Inside) {
        match inside {
            Inside::Media(files) if !files.is_empty() => self.play_archive_files(path, files),
            // (several kinds: the drop box asks which, see update)
            Inside::Mixed(kinds) => self.archive_choice = Some((path.to_owned(), kinds)),
            Inside::Looking => {}
            other => {
                let detail = if other == Inside::Nothing {
                    "There's nothing in it that the player plays."
                } else {
                    "It couldn't be read. It may be damaged or password-protected."
                };
                self.link_error = Some((std::time::Instant::now(), "Couldn't play this archive", detail.to_owned()));
            }
        }
    }

    /// Play files from an archive: a playlist of them (one file: just that)
    fn play_archive_files(&mut self, path: &str, files: Vec<String>) {
        if files.len() > 1 {
            let entries = files.into_iter().map(|f| PlaylistEntry { path: PathBuf::from(f), title: None, secs: None }).collect();
            self.start_playlist(PathBuf::from(path), entries, false);
        } else if let Some(file) = files.first() {
            self.play_alone(file);
        }
    }

    /// Nothing is dragged over the window any more: an archive that was, and is still being
    /// read, needn't be
    pub(crate) fn forget_peek(&self) {
        if let Ok(mut slot) = self.archive_peek.lock() {
            if matches!(*slot, Some((_, Inside::Looking))) {
                *slot = None;
            }
        }
    }

    /// What's in an archive being dragged over the window: read on another
    /// thread the first time it's asked, Looking until then
    pub(crate) fn peek_archive(&mut self, path: &str) -> Inside {
        let Ok(mut slot) = self.archive_peek.lock() else { return Inside::Looking };
        if let Some((p, inside)) = slot.as_ref() {
            if p == path {
                return inside.clone();
            }
        }
        *slot = Some((path.to_owned(), Inside::Looking));
        let (peek, ctx, path) = (self.archive_peek.clone(), self.egui_ctx.clone(), path.to_owned());
        let _ = std::thread::Builder::new().name("archive peek".into()).spawn(move || {
            // (until something else is dragged over it, or that's dropped)
            let wanted = || peek.lock().is_ok_and(|s| s.as_ref().is_some_and(|(p, _)| *p == path));
            let inside = archive_media(&path, wanted);
            if let Ok(mut s) = peek.lock() {
                if s.as_ref().is_some_and(|(p, _)| *p == path) {
                    *s = Some((path, inside));
                }
            }
            ctx.request_repaint();
        });
        Inside::Looking
    }

    /// Play a playlist (an .m3u's entries, or files dropped together) from its start
    /// (`selected`: files dropped together, which can be shuffled)
    fn start_playlist(&mut self, name: PathBuf, entries: Vec<PlaylistEntry>, selected: bool) {
        self.start_playlist_at(name, entries, selected, 0);
    }

    /// The same, from its entry `at`
    fn start_playlist_at(&mut self, name: PathBuf, entries: Vec<PlaylistEntry>, selected: bool, at: usize) {
        let Some(first) = entries.get(at).map(|e| e.path.to_string_lossy().into_owned()) else { return };
        self.window_for(opened_kind(&first));
        self.playlist = Some(name);
        self.playlist_selected = selected;
        self.playlist_shuffle = false;
        self.play_order.clear();
        // (show what's in it straight away)
        self.adjust_ui.playlist_open = true;
        self.adjust_ui.playlist_scroll = true;
        // (already playing the first one, e.g. the first of several opened from
        // Explorer: carry on, don't start it again)
        let playing_it = self.has_file && self.current_file == first;
        self.start_playlist_rows(&entries, &first);
        self.folder_files = entries.into_iter().map(|e| e.path).collect();
        self.playlist_noun = noun_of(&self.folder_files);
        self.folder_index = Some(at);
        if !playing_it {
            self.load_entry(&first);
        } else {
            // (it was opened alone, maybe looping for Repeat: a playlist plays on)
            self.link.set("loop-file", if self.wants_loop() { "inf" } else { "no" });
        }
        self.scan_gen += 1; // a folder scan still running is no longer wanted
    }

    /// The playlist panel's rows: what the playlist itself says (or the file
    /// names) at once, then the songs' own title tags and lengths, and the
    /// videos' lengths, read on another thread. (`playing`: the entry that plays)
    fn start_playlist_rows(&mut self, entries: &[files::PlaylistEntry], playing: &str) {
        use std::sync::atomic::Ordering;
        self.playlist_rows = entries
            .iter()
            .map(|e| adjust::PlaylistRow {
                title: e.title.clone().unwrap_or_else(|| {
                    let p = e.path.to_string_lossy();
                    if is_address(&p) { p.into_owned() } else { e.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default() }
                }),
                secs: e.secs,
                picture: media_kind(&e.path.to_string_lossy()) == Some(MediaKind::Image),
            })
            .collect();
        let gen = self.playlist_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let (live, found, ctx) = (self.playlist_gen.clone(), self.playlist_found.clone(), self.egui_ctx.clone());
        let paths: Vec<String> = entries.iter().map(|e| e.path.to_string_lossy().into_owned()).collect();
        let (playing, opening) = (playing.to_owned(), self.link.opening());
        let _ = std::thread::Builder::new().name("playlist".into()).spawn(move || {
            // Out of the way of what's playing, from the same disk perhaps: a video
            // gets a head start, songs are read in Windows' background mode, and the
            // quiet mpv, whose own threads that doesn't cover, rests in between
            // (stuttered on a hard disk)
            let asked = std::time::Instant::now();
            std::thread::sleep(std::time::Duration::from_millis(300));
            let video = media_kind(&playing) == Some(MediaKind::Video);
            while video && !opening.settled(&playing, asked.elapsed()) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            // (made when the first video / file in an archive needs it)
            let mut probe: Option<Option<libmpv2::Mpv>> = None;
            for (i, p) in paths.iter().enumerate() {
                if live.load(Ordering::SeqCst) != gen {
                    return; // (something else was opened)
                }
                let kind = media_kind(p);
                // (links and streams: not looked into; pictures: no length)
                if is_address(p) || kind == Some(MediaKind::Image) {
                    continue;
                }
                // Songs on disk: Symphonia (quick, and the tags as the visualizer
                // reads them); videos, and anything inside an archive: a quiet mpv
                let (title, secs) = if on_disk(p) && kind == Some(MediaKind::Music) {
                    let visualizer::SongInfo { title, secs, .. } = taskbar::in_background(|| visualizer::song_info(p));
                    (title, secs)
                } else {
                    let Some(mpv) = probe.get_or_insert_with(files::length_mpv) else { continue };
                    let since = std::time::Instant::now();
                    let got = files::media_length(mpv, p, kind == Some(MediaKind::Music));
                    std::thread::sleep(since.elapsed().min(std::time::Duration::from_millis(500)));
                    got
                };
                if title.is_some() || secs.is_some() {
                    if let Ok(mut f) = found.lock() {
                        f.push((gen, i, title, secs));
                    }
                    if i % 8 == 7 {
                        ctx.request_repaint();
                    }
                }
            }
            ctx.request_repaint();
        });
    }

    /// Play the playlist's (or folder's) entry `i`
    fn play_index(&mut self, i: usize) {
        let Some(path) = self.folder_files.get(i).map(|p| p.to_string_lossy().into_owned()) else { return };
        self.folder_index = Some(i);
        self.load_entry(&path);
    }

    /// Read and sort the file's folder on another thread; `update` picks up the result
    fn start_folder_scan(&mut self, path: &str) {
        self.scan_gen += 1;
        let (gen, slot, ctx) = (self.scan_gen, self.scan_result.clone(), self.egui_ctx.clone());
        let (path, by, desc) = (PathBuf::from(path), self.sort_by, self.sort_desc);
        std::thread::spawn(move || {
            let files = scan_folder(&path, by, desc);
            if let Ok(mut s) = slot.lock() {
                *s = Some((gen, files));
            }
            ctx.request_repaint();
        });
    }

    /// Another file is on: a drag along the seek bar was for the one before it
    fn end_seek_drag(&mut self) {
        if self.drag_frac.take().is_some() {
            self.drag_rough = false;
            self.drag_over = true;
        }
    }

    /// Start playing `path` (keeps the current previous / next list)
    fn load_entry(&mut self, path: &str) {
        self.ask_archive(); // (an archive still being read for another file: not wanted now)
        self.archive_choice = None;
        let from_picture = self.is_picture();
        // Leaving a picture: it stays on screen as it is until the next file
        // shows (see PicFrame::Keep). (Already leaving one, quickly: the first
        // file to show after it will do, so going through quickly shows them.)
        // (opened ahead already, while its button was held: mpv has it, or is on it)
        let preloaded = self.preload.take().filter(|p| p.path == path);
        if self.is_picture() && (self.hold.is_none() || preloaded.is_some()) {
            self.hold = Some(Holding::new(preloaded.as_ref().map(|p| p.restarts), false));
        }
        self.current_file = path.to_owned();
        self.has_file = true;
        (self.step_way, self.by_itself) = (1, false);
        // (opened ahead: whether that failed counts for it)
        if preloaded.is_none() {
            self.failures_seen = self.link.snapshot().failed.0;
        }
        self.media_title.clear();
        // (a link that failed before this one: no longer of interest)
        self.link_error = None;
        self.link_retry = None;
        self.dead_links = 0;
        self.link_now.clear();
        self.url_load = None;
        self.url_opened = None;
        if is_url(path) {
            self.prepare_link();
        }
        // (each picture starts fitted to the window, set with the file below so
        // the one showing until then stays as it is; its size comes from mpv)
        self.pic_size = (0.0, 0.0);
        self.pic_turn = 0;
        self.pic_since = std::time::Instant::now();
        // (a picture on disk: its file size, once, for the top bar. Not inside an
        // archive, nor online.)
        self.pic_animated = false;
        // (after a video or song nothing to keep: decided, not animated until mpv says)
        self.pic_animated_known = !from_picture;
        self.pic_bytes = (media_kind(path) == Some(MediaKind::Image) && on_disk(path))
            .then(|| std::fs::metadata(path).ok().map(|m| m.len()))
            .flatten();
        self.pic_drag = false;
        self.reset_picture_view();
        if self.rotation != 0 || self.mirror {
            self.rotation = 0;
            self.mirror = false;
            // (not apply_view: the file is being opened anyway)
            self.link.set("video-rotate", 0);
            self.apply_vf();
            self.thumbs.set_view(0, false);
        }
        // Back to "subtitles off" for every new file, even if they were switched on
        // for the previous one
        self.link.set("sid", "no");
        self.prepare_filters(path);
        self.link.set("loop-file", if self.wants_loop() { "inf" } else { "no" });
        // (these apply to the file opened next)
        for (k, v) in read_ahead(is_address(path) || is_playlist_file(path)) {
            self.link.set(k, v);
        }
        // A picture kept from something that wasn't a video (a song's cover) mustn't
        // show while this file opens; after a video, its last frame stays up until
        // the new one's first, so going from video to video doesn't flicker
        VIDEO_STALE.with(|s| s.set(!self.video_shown));
        // Around a picture a dark grey (black around pictures looks harsh;
        // videos keep black bars). (Set for good rather than for the file
        // only: mpv undoes a file's own settings as it ends, and redrew the
        // picture on black for a moment then.)
        let picture = media_kind(path) == Some(MediaKind::Image);
        self.link.set("background-color", if picture { PICTURE_BACKDROP } else { "#000000" });
        // Started part way through if right-clicked along its row in the playlist
        let mut options = Vec::new();
        if picture {
            options.push(picture_options(&self.look).to_owned());
        }
        if let Some(f) = self.start_at.take() {
            options.push(format!("start={:.2}%", f * 100.0));
        }
        if preloaded.is_none() {
            self.link.command("loadfile", &[path, "replace", "-1", &options.join(",")]);
        }
        self.link.set("pause", "no");
        self.is_playing = true;
        let bar_showed_time = self.has_file && !from_picture && self.duration > 0.0 && !self.live;
        self.time_kept = (bar_showed_time && !picture && !is_url(path))
            .then(|| (self.time_pos, self.duration, std::time::Instant::now()));
        self.time_pos = 0.0;
        self.jump = Some(Jump::new(None));
        self.end_seek_drag();
        self.song_kbps_live = None;
        self.song_meta_ready = false;
        self.eof = false;
        self.chapters = Arc::new(Vec::new());
        self.link_thumbs = None;
        self.heatmap = None;
        self.quality = None;
        self.live = false;
        self.video_kind = VideoKind::Unknown;
        if media_kind(path) == Some(MediaKind::Music) && on_disk(path) {
            let (answer, p, ctx) = (self.song_info.ask(), path.to_owned(), self.egui_ctx.clone());
            let _ = std::thread::Builder::new().name("song info".into()).spawn(move || {
                let info = visualizer::song_info(&p);
                answer((p, info));
                ctx.request_repaint();
            });
        }
        // (the bars carry on from the last song and settle by themselves: no
        // jump to nothing between songs)
        self.bars.soften();
        self.clip = None;
        if is_url(path) {
            self.thumbs.forget();
        } else {
            self.thumbs.load(path);
        }
        self.touch();
    }

    /// Open a file handed to us from outside (open dialog, a second launch)
    /// A file opened from outside (Explorer, a later launch). The first one plays
    /// at once; more arriving right after it are collected, and become a playlist
    /// once they stop coming (Explorer's "Open" on several selected files starts
    /// the player once per file, a moment apart).
    fn open_arriving(&mut self, path: String) {
        // A folder (Send to): what's in it, as when it's dropped on the window;
        // not collected with files arriving around it
        if Path::new(&path).is_dir() {
            self.arriving.clear();
            self.arriving_last = None;
            if self.render_ctx_initialized {
                self.open_first_arrival(path);
            } else {
                self.startup_file = Some(path);
            }
            return;
        }
        if !Path::new(&path).is_file() && !is_url(&path) {
            return; // ("": just come to the front)
        }
        // (with others that came just before, and aren't a playlist yet)
        let together = self.arriving_last.replace(std::time::Instant::now()).is_some();
        if together {
            if !self.arriving.contains(&path) {
                self.arriving.push(path);
            }
            return;
        }
        // (one of a playlist just started from Explorer's selection, only
        // arriving late: already in it)
        let lower = path.to_lowercase();
        if self.explorer_plan.as_ref().is_some_and(|(files, at)| at.elapsed() < std::time::Duration::from_secs(10) && files.iter().any(|f| f.to_lowercase() == lower)) {
            return;
        }
        self.arriving = vec![path.clone()];
        if self.render_ctx_initialized {
            self.open_first_arrival(path);
        } else {
            self.startup_file = Some(path);
        }
    }

    /// The first file opened from outside. When it's one of several selected
    /// in Explorer (its "Open" starts the player once per file, a moment
    /// apart), the playlist of them all starts at once, from the first in
    /// Explorer's order: rather than this file playing for a moment and then
    /// the playlist starting over from its first.
    fn open_first_arrival(&mut self, path: String) {
        if Path::new(&path).is_dir() {
            self.explorer_plan = None;
            self.plan_unchecked = false;
            self.open_list(Path::new(&path));
            return;
        }
        if !is_url(&path) {
            // (the file the player was started with: asked since then, see main)
            let selection = match self.startup_asking.take() {
                Some((file, asking)) if file == path => asking.answer(),
                _ => taskbar::explorer_selection_with(vec![path.clone()]),
            };
            if let Some(selection) = selection {
                let media: Vec<String> = selection.into_iter().filter(|s| is_media_file(s)).collect();
                if media.len() > 1 {
                    let entries: Vec<PlaylistEntry> = media.iter().map(|p| PlaylistEntry { path: PathBuf::from(p), title: None, secs: None }).collect();
                    self.start_playlist(PathBuf::from("Selected files"), entries, true);
                    self.explorer_plan = Some((media, std::time::Instant::now()));
                    self.plan_unchecked = true;
                    return;
                }
            }
        }
        self.explorer_plan = None;
        self.plan_unchecked = false;
        self.open_external(path);
    }

    fn open_external(&mut self, path: String) {
        if !Path::new(&path).is_file() && !is_url(&path) {
            return;
        }
        if self.render_ctx_initialized {
            self.open_file(&path);
        } else {
            self.startup_file = Some(path);
        }
    }

    /// New previous / next order (menu): re-sort the current folder right away
    fn set_sort(&mut self, by: SortBy, desc: bool) {
        self.sort_by = by;
        self.sort_desc = desc;
        if self.playlist.is_none() && self.has_file && !self.zip_folder && on_disk(&self.current_file) {
            let current = self.current_file.clone();
            self.start_folder_scan(&current);
        }
    }

    /// One frame forward / back (pauses, like mpv's own frame stepping)
    fn frame_step(&mut self, forward: bool) {
        if !self.has_file || self.is_still() {
            return;
        }
        let restarts = mpv_link::PLAYBACK_RESTARTS.load(std::sync::atomic::Ordering::Relaxed);
        self.step = Some(Step { back_from: (!forward).then_some(restarts), since: std::time::Instant::now() });
        self.link.command(if forward { "frame-step" } else { "frame-back-step" }, &[]);
        self.is_playing = false;
        // (no touch() here: it holds our own values for a moment, and holding the key
        // down kept renewing that)
    }

    // ── Picture & sound adjustments ─────────────────────────────────────────
    /// Send every adjustment to mpv (at startup)
    fn apply_adjust_all(&mut self) {
        let a = self.adjust.clone();
        for (name, v) in a.gpu_colour() {
            if v != 0 {
                self.link.set(name, v);
            }
        }
        if a.deband {
            self.link.set("deband", "yes");
        }
        if a.deinterlace {
            self.link.set("deinterlace", DEINTERLACE_ON);
        }
        if a.delay_ms != 0 {
            self.link.set("audio-delay", a.delay_ms as f64 / 1000.0);
        }
        if !a.keep_pitch {
            self.link.set("audio-pitch-correction", "no");
        }
        if !a.audio_device.is_empty() {
            self.link.audio_device(&a.audio_device);
        }
        // (Smooth motion is switched on per video, see `update_smooth`.)
        // Shader files from earlier runs aren't needed any more
        if let Some(dir) = shader_dir() {
            let _ = std::fs::remove_dir_all(dir);
        }
        self.apply_shader();
        self.apply_vf();
        self.apply_af(true);
    }

    /// Send what changed between `old` and the current adjustments to mpv
    fn apply_adjust_changes(&mut self, old: &adjust::Adjust, old_normalize: bool) {
        let a = self.adjust.clone();
        // mpv's own colour controls
        for ((name, before), (_, now)) in old.gpu_colour().into_iter().zip(a.gpu_colour()) {
            if before != now {
                self.link.set(name, now);
            }
        }
        if old.deband != a.deband {
            self.link.set("deband", yn(a.deband));
        }
        if old.deinterlace != a.deinterlace {
            self.link.set("deinterlace", if a.deinterlace { DEINTERLACE_ON } else { "no" });
        }
        if old.delay_ms != a.delay_ms {
            self.link.set("audio-delay", a.delay_ms as f64 / 1000.0);
        }
        if old.keep_pitch != a.keep_pitch {
            self.link.set("audio-pitch-correction", yn(a.keep_pitch));
        }
        if old.audio_device != a.audio_device {
            self.link.audio_device(&a.audio_device);
        }
        // (Smooth motion follows on the next frame, see `update_smooth`)
        self.apply_shader();
        self.apply_vf();
        // Only the equalizer's gains changed: send them to the running filters
        // (no rebuild, so dragging a slider doesn't make the sound drop out)
        let music = self.is_music();
        let same_shape = old.af_chain(old_normalize && !music, false) == a.af_chain(self.normalize_now(), false);
        if same_shape && a.eq_on {
            if old.eq != a.eq {
                self.link.command("af-command", &["eq", "gain_entry", &a.eq_entries()]);
            }
            if old.preamp != a.preamp {
                self.link.command("af-command", &["eqpre", "volume", &format!("{}dB", a.preamp)]);
            }
            // (kept in step so a later rebuild has the same values)
            self.last_af = a.af_chain(self.normalize_now(), true);
            self.af_normalize = self.normalize_now();
        } else {
            self.apply_af(false);
        }
    }

    /// Picture filters plus mirroring, as one filter chain
    fn apply_vf(&mut self) {
        // (a grid photo: the file's own mirroring and turn as well as the player's)
        let grid = self.heif.as_ref().map(|(_, v)| *v);
        let turn = grid.map_or(0, |v| v.turn + self.rotation as i64);
        let mirror = self.mirror != grid.is_some_and(|v| v.mirror);
        let chain = self.adjust.vf_chain(mirror, self.denoise_ok, self.flatten, turn);
        send_chain(&self.link, "vf", chain, &mut self.last_vf, false);
    }

    /// Color temperature, Vibrance and Sharpen: an mpv user shader on the GPU.
    /// Each combination of settings gets its own file (mpv keeps a shader file it
    /// has read for as long as it runs, so a changed file under the same name
    /// wouldn't be read again); they're deleted at the next start.
    fn apply_shader(&mut self) {
        let key = self.adjust.shader_key();
        if key == self.last_shader {
            return;
        }
        self.last_shader = key.clone();
        self.link.command("change-list", &["glsl-shaders", "clr", ""]);
        if let (Some(key), Some(src), Some(dir)) = (key, self.adjust.shader(), shader_dir()) {
            let path = dir.join(format!("picture-{key}.glsl"));
            let _ = std::fs::create_dir_all(&dir);
            if path.exists() || std::fs::write(&path, src).is_ok() {
                self.link.command("change-list", &["glsl-shaders", "append", &path.to_string_lossy()]);
            }
        }
    }

    /// Smooth motion on or off for the current video: only for videos under 40 fps
    /// (films, TV), where the uneven frame timing is visible. 50 / 60 fps video
    /// doesn't need it, and there it costs a lot: every frame then has to be
    /// finished within one refresh of the monitor (7 ms at 144 Hz) rather than one
    /// frame of the video, which 4K video can't always manage.
    fn update_smooth(&mut self) {
        let suits = self.adjust.smooth && self.video_fps > 0.0 && self.video_fps < 40.0;
        let monitor_changed = taskbar::take_monitor_changed();
        if monitor_changed || !suits {
            self.smooth_failed = false;
        } else if pace::take_broken() {
            self.smooth_failed = true;
        }
        // (While an edge of the window is dragged it pauses: mpv keeps the pictures
        // it blends at the window's size, so every new size threw them away, and
        // the resize's own drawings took refreshes it needed. Measured with libmpv:
        // 86 frames dropped in 5 s of resizing at 144 Hz, 2 with it paused; only
        // stopping the blending wasn't enough, 54.)
        let want = suits && !self.smooth_failed && !self.resizing;
        if want != self.smooth_on {
            self.smooth_on = want;
            self.apply_smooth();
        } else if want && monitor_changed {
            self.follow_monitor();
        }
    }

    /// Tell mpv the refresh rate of the monitor the window is on (an embedded
    /// player has to), if it isn't the one mpv has: when smooth motion starts, and
    /// when Windows says the window moved to another monitor or a monitor's
    /// settings changed, during a video. (Measured with libmpv: a 30 fps
    /// video on a 60 Hz screen, mpv still told 144, lost 10-15 frames a second;
    /// the other way round, sound and picture were 90 ms apart. Told the right
    /// rate, both stop within a second.) And draw at that rate: see pace.rs.
    fn follow_monitor(&mut self) {
        let Some(screen) = taskbar::screen_of(self.hwnd) else { return };
        if screen.own_pace {
            pace::start(screen.device, screen.hz);
        } else {
            pace::stop();
        }
        if screen.hz != self.smooth_hz {
            self.smooth_hz = screen.hz;
            self.link.set("display-fps-override", screen.hz);
            self.link.set("display-fps", screen.hz); // (older mpv's name)
        }
    }

    /// Normalize volume, if on, is used for videos only: on a song it flattens
    /// the loud and quiet parts the music was mixed to have
    fn normalize_now(&self) -> bool {
        self.normalize && !self.is_music()
    }

    /// Sound filters (equalizer, night mode, normalizer, …) as one filter chain
    fn apply_af(&mut self, force: bool) {
        self.af_normalize = self.normalize_now();
        let chain = self.adjust.af_chain(self.af_normalize, true);
        send_chain(&self.link, "af", chain, &mut self.last_af, force);
    }

    /// Smooth motion: show frames in step with the monitor's refresh, blending
    /// between them where needed
    ///
    /// (It used to also tell mpv when each frame reached the screen, but once mpv
    /// gets those reports it relies on them for good, so turning smooth motion off
    /// again left playback juddering and slow.)
    fn apply_smooth(&mut self) {
        if self.smooth_on {
            self.follow_monitor();
            self.link.set("video-sync", "display-resample");
            self.link.set("interpolation", "yes");
        } else {
            // Everything back to mpv's defaults
            self.link.set("interpolation", "no");
            self.link.set("video-sync", "audio");
            self.link.set("display-fps-override", 0);
            self.link.set("display-fps", 0);
            self.smooth_hz = 0.0;
            pace::stop();
        }
    }

    /// Turn the picture another 90° clockwise
    fn rotate_90(&mut self) {
        self.rotate_by(90);
    }

    /// Turn the picture a quarter turn: clockwise (90) or anticlockwise (-90)
    pub(crate) fn rotate_by(&mut self, degrees: i32) {
        if !self.has_file {
            return;
        }
        self.rotation = (self.rotation + degrees).rem_euclid(360);
        if self.is_picture() {
            // Back to the view it opened at (its own size if that's smaller than
            // fitting the window, else fitting), worked out once mpv has the turned
            // picture's size (see opening_view)
            self.reset_picture_view();
        }
        self.apply_view();
    }

    /// Mirror the picture left-right (a left-handed golf swing becomes right-handed)
    fn toggle_mirror(&mut self) {
        if !self.has_file {
            return;
        }
        self.mirror = !self.mirror;
        self.apply_view();
    }

    // ── Pictures ──────────────────────────────────────────────────────────────
    /// A picture is showing (picture mode: zoom tools in place of the controls)
    /// The time and length the bottom bar shows: as they are, or the last
    /// file's while the next one opens (see time_kept)
    pub(crate) fn shown_time(&self) -> (f64, f64) {
        self.time_kept.map_or((self.time_pos, self.duration), |(t, d, _)| (t, d))
    }

    /// The seek bar moves by itself: something plays, or it has the last bit to go
    pub(crate) fn bar_moves(&self) -> bool {
        self.duration > 0.0 && !self.live && if self.eof { nearly_through(self.duration - self.time_pos) } else { self.is_playing }
    }

    pub(crate) fn is_picture(&self) -> bool {
        self.has_file && media_kind(&self.current_file) == Some(MediaKind::Image)
    }

    /// A picture that doesn't move: there's nothing in it to step or jump to, and a
    /// JPEG doesn't survive the try (mpv shows only its first frame, see
    /// picture_options: anywhere else is its end, it lets go of it, and the next
    /// drawing is black)
    fn is_still(&self) -> bool {
        self.is_picture() && !self.pic_animated
    }

    /// The turn a HEIC / AVIF grid photo at `path` asks for, done in the video
    /// filters (0 for anything else: mpv turns those itself, see pic_turn)
    fn heif_turn_of(&self, path: &str) -> i64 {
        self.heif.as_ref().filter(|(p, _)| p == path).map_or(0, |(_, v)| v.turn)
    }

    /// Back to the view a picture opens at: no zoom or pan, and its opening view
    /// (fitted, or its own size if smaller) worked out again (see opening_view)
    fn reset_picture_view(&mut self) {
        self.pic_glide = None;
        self.pic_zoom = 0.0;
        self.pic_pan = (0.0, 0.0);
        self.pic_opening = true;
        self.pic_opening_zoom = f64::NAN;
    }

    /// The picture's size as shown, turned by the file's own rotation and by R
    pub(crate) fn picture_size(&self) -> Option<(f64, f64)> {
        let (w, h) = self.pic_size;
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let turn = (self.pic_turn + self.rotation as i64).rem_euclid(360);
        Some(if turn % 180 == 90 { (h, w) } else { (w, h) })
    }

    /// The window's size in pixels (what mpv draws into)
    fn window_px(&self) -> (f64, f64) {
        let (r, ppp) = (self.egui_ctx.viewport_rect(), self.egui_ctx.pixels_per_point() as f64);
        (r.width() as f64 * ppp, r.height() as f64 * ppp)
    }

    /// How much fitting the window scales the picture (1 = its own size)
    fn fit_scale(&self) -> Option<f64> {
        let (w, h) = self.picture_size()?;
        let (ww, wh) = self.window_px();
        Some((ww / w).min(wh / h)).filter(|s| *s > 0.0)
    }

    /// A picture's file size, for the top bar (see pic_bytes)
    pub(crate) fn picture_bytes(&self) -> Option<u64> {
        self.pic_bytes
    }

    /// The zoom in percent of the picture's own size ("62%"), once its size is known
    pub(crate) fn picture_percent(&self) -> Option<f64> {
        Some(self.fit_scale()? * self.pic_zoom.exp2() * 100.0)
    }

    /// Shown at its own size, pixel for pixel
    pub(crate) fn picture_is_actual(&self) -> bool {
        self.picture_percent().is_some_and(|p| (p - 100.0).abs() < 0.5)
    }

    /// Where the picture is in the window, in points
    pub(crate) fn picture_rect(&self) -> Option<Rect> {
        let (w, h) = self.picture_size()?;
        let s = self.fit_scale()? * self.pic_zoom.exp2();
        let ppp = self.egui_ctx.pixels_per_point() as f64;
        let (sw, sh) = (w * s / ppp, h * s / ppp);
        let mid = self.egui_ctx.viewport_rect().center();
        let c = pos2(mid.x + (self.pic_pan.0 * sw) as f32, mid.y + (self.pic_pan.1 * sh) as f32);
        Some(Rect::from_center_size(c, vec2(sw as f32, sh as f32)))
    }

    /// mpv has said this file is showing (see mpv_link::RESTART)
    fn restarted_here(&self) -> bool {
        mpv_link::RESTART.lock().unwrap_or_else(|e| e.into_inner()).0 == self.current_file
    }

    /// How the picture shows this frame (see PicFrame): the one just left while
    /// the next file opens; this one from its own texture once mpv has it showing
    /// and its size is known; until then as mpv draws it (`area`: where the video
    /// goes)
    fn pic_frame(&self, area: Rect) -> PicFrame {
        if self.hold.is_some() || self.preload.is_some() {
            return PicFrame::Keep(self.preload.is_some() || self.is_picture());
        }
        // (mpv says when it's showing a file; and in case it never says, after a moment)
        let showing = self.restarted_here() || self.pic_since.elapsed().as_secs_f32() > 0.5;
        if !self.is_picture() {
            return PicFrame::Off;
        }
        // (until its size is known, grey; if it never is, as mpv draws it)
        let waiting = if self.pic_since.elapsed().as_secs_f32() < 1.5 { PicFrame::Blank } else { PicFrame::Off };
        if !showing {
            return waiting;
        }
        let (Some((w, h)), Some(r), Some(fit)) = (self.picture_size(), self.picture_rect(), self.fit_scale()) else {
            return waiting;
        };
        let ppp = self.egui_ctx.pixels_per_point();
        let o = area.min;
        PicFrame::View(PicView {
            size: (w as f32, h as f32),
            rect: [(r.min.x - o.x) * ppp, (r.min.y - o.y) * ppp, (r.max.x - o.x) * ppp, (r.max.y - o.y) * ppp],
            scale: (fit * self.pic_zoom.exp2()) as f32,
            moving: self.pic_glide.is_some(),
            goal: (fit * self.pic_glide.as_ref().map_or(self.pic_zoom, |g| g.from_zoom.max(g.to_zoom)).exp2()) as f32,
        })
    }

    /// The view a picture opens at (see `pic_opening`): kept up with the
    /// window's size, until something else zooms or moves it
    fn opening_view(&mut self) {
        if !self.pic_opening {
            return;
        }
        let changed = !self.pic_opening_zoom.is_nan() && (self.pic_zoom - self.pic_opening_zoom).abs() > 1e-9;
        if self.pic_glide.is_some() || self.pic_pan != (0.0, 0.0) || changed {
            self.pic_opening = false;
            return;
        }
        if let Some(fit) = self.fit_scale() {
            // (zoom counts from fitting: a small picture's own size is below it)
            let zoom = (-fit.log2()).min(0.0);
            self.pic_zoom = zoom;
            self.pic_opening_zoom = zoom;
        }
    }

    /// Set the zoom and where the picture sits. It can be moved anywhere, as
    /// long as a little of it (64 px, or all of a smaller one) stays in the window.
    fn set_picture_view(&mut self, zoom: f64, pan: (f64, f64)) {
        let mut pan = pan;
        if let (Some((w, h)), Some(fit)) = (self.picture_size(), self.fit_scale()) {
            let s = fit * zoom.exp2();
            let (ww, wh) = self.window_px();
            let ppp = self.egui_ctx.pixels_per_point() as f64;
            let keep = |p: f64, shown: f64, room: f64| {
                let stay = shown.min(64.0 * ppp);
                let most = (((room + shown) / 2.0 - stay) / shown).max(0.0);
                p.clamp(-most, most)
            };
            pan = (keep(pan.0, w * s, ww), keep(pan.1, h * s, wh));
        }
        // (drawn by the player, from the picture's texture: see paint_picture)
        if zoom != self.pic_zoom || pan != self.pic_pan {
            self.egui_ctx.request_repaint();
        }
        self.pic_zoom = zoom;
        self.pic_pan = pan;
    }

    /// Zoom in (steps > 0) or out by 10 % a step, gliding there, the spot under
    /// the pointer staying where it is (`at`; None: the middle of the window).
    /// Steps while it glides add up: it glides on to the new zoom from where it is.
    pub(crate) fn picture_zoom_by(&mut self, steps: f64, at: Option<Pos2>) {
        let Some(fit) = self.fit_scale() else { return };
        let goal = self.pic_glide.as_ref().map_or(self.pic_zoom, |g| g.to_zoom);
        let to = zoom_after(goal, steps, fit);
        if to == goal {
            return;
        }
        let ppp = self.egui_ctx.pixels_per_point();
        let mid = self.egui_ctx.viewport_rect().center();
        // (the pointer beside the picture, on the grey: about the nearest spot
        // on the picture's edge, so the picture grows from there instead of
        // sliding off across the window)
        let at = at.map(|p| self.picture_rect().map_or(p, |r| p.clamp(r.min, r.max)));
        let about = at.map_or((0.0, 0.0), |p| (((p.x - mid.x) * ppp) as f64, ((p.y - mid.y) * ppp) as f64));
        self.pic_glide = Some(ZoomGlide {
            from_zoom: self.pic_zoom,
            to_zoom: to,
            from_pan: self.pic_pan,
            to_pan: self.pic_pan,
            about: Some(about),
            start: std::time::Instant::now(),
        });
        self.egui_ctx.request_repaint();
    }

    /// Glide to `zoom` and `pan`, straight across
    fn glide_picture_to(&mut self, zoom: f64, pan: (f64, f64)) {
        self.pic_glide = Some(ZoomGlide {
            from_zoom: self.pic_zoom,
            to_zoom: zoom,
            from_pan: self.pic_pan,
            to_pan: pan,
            about: None,
            start: std::time::Instant::now(),
        });
        self.egui_ctx.request_repaint();
    }

    /// The zoom glide's next step (each frame)
    fn glide_picture(&mut self) {
        const SECS: f32 = 0.16;
        let Some(g) = self.pic_glide.as_ref() else { return };
        let (Some((w, h)), Some(fit)) = (self.picture_size(), self.fit_scale()) else {
            self.pic_glide = None;
            return;
        };
        let k = (g.start.elapsed().as_secs_f32() / SECS).min(1.0);
        let e = 1.0 - (1.0 - k as f64).powi(3); // (eased out)
        let zoom = g.from_zoom + (g.to_zoom - g.from_zoom) * e;
        let pan = match g.about {
            // The spot `about` (from the window's middle, in pixels), as a part
            // of the picture's shown size, stays under it: pan = c / size now −
            // c / size at the start + pan at the start
            Some((cx, cy)) => {
                let (w0, h0) = (w * fit * g.from_zoom.exp2(), h * fit * g.from_zoom.exp2());
                let (w1, h1) = (w * fit * zoom.exp2(), h * fit * zoom.exp2());
                (cx / w1 - cx / w0 + g.from_pan.0, cy / h1 - cy / h0 + g.from_pan.1)
            }
            None => (g.from_pan.0 + (g.to_pan.0 - g.from_pan.0) * e, g.from_pan.1 + (g.to_pan.1 - g.from_pan.1) * e),
        };
        self.set_picture_view(zoom, pan);
        if k >= 1.0 {
            self.pic_glide = None;
        } else {
            self.egui_ctx.request_repaint();
        }
    }

    /// Move a zoomed picture by a drag of `dx`, `dy` points
    fn picture_pan_by(&mut self, dx: f32, dy: f32) {
        let (Some((w, h)), Some(fit)) = (self.picture_size(), self.fit_scale()) else { return };
        let s = fit * self.pic_zoom.exp2();
        let ppp = self.egui_ctx.pixels_per_point() as f64;
        let pan = (self.pic_pan.0 + dx as f64 * ppp / (w * s), self.pic_pan.1 + dy as f64 * ppp / (h * s));
        self.pic_glide = None;
        self.set_picture_view(self.pic_zoom, pan);
    }

    /// The whole picture in the window
    pub(crate) fn picture_fit(&mut self) {
        self.glide_picture_to(0.0, (0.0, 0.0));
    }

    /// The picture at its own size, pixel for pixel (centred)
    pub(crate) fn picture_actual(&mut self) {
        if let Some(fit) = self.fit_scale() {
            self.glide_picture_to(-fit.log2(), (0.0, 0.0));
        }
    }

    /// Double-click on the picture. Smaller than the window: back to its own
    /// size, always (fitting it is the mouse wheel's job). Bigger: between
    /// fitting the window and its own size (centred); zoomed or moved, back to
    /// fitting.
    pub(crate) fn picture_fit_or_actual(&mut self) {
        let Some(fit) = self.fit_scale() else { return };
        let (zoom, pan) = self.pic_glide.as_ref().map_or((self.pic_zoom, self.pic_pan), |g| (g.to_zoom, g.to_pan));
        let fitted = zoom.abs() < 1e-6 && pan == (0.0, 0.0);
        if fit > 1.0 || fitted {
            self.picture_actual();
        } else {
            self.picture_fit();
        }
    }

    /// Make the picture the desktop wallpaper, at full quality. A JPG goes to
    /// Windows as it is; anything else (or turned / mirrored) is drawn by mpv at
    /// full size as it's shown and saved as a JPEG in the settings folder. (Not
    /// by the bundled ffmpeg.exe: it's built without decoders, see build.yaml.)
    pub(crate) fn set_wallpaper(&mut self) {
        // (one at a time: a second click while one is being made is ignored)
        if WALLPAPER_BUSY.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let path = self.current_file.clone();
        // (a phone photo held upright: turned by the file itself, which Windows
        // doesn't do for a wallpaper)
        let file_turn = {
            let r = mpv_link::RESTART.lock().unwrap_or_else(|e| e.into_inner());
            if r.0 == path { r.3 } else { 0 }
        };
        // Picture & Sound changes how the picture looks: the wallpaper is made as
        // shown then, a JPG too
        let a = &self.adjust;
        let adjusted = a.gpu_colour().iter().any(|(_, v)| *v != 0) || a.shader_key().is_some() || a.deband || (a.denoise > 0 && self.denoise_ok);
        // A JPG as it is: handed to Windows untouched. Anything else (PNG, WebP,
        // AVIF, JXL, HEIC, GIF, ...), or turned, mirrored or adjusted: mpv draws
        // the picture at its full size as it's shown (see WallpaperGrab), and
        // that's saved as a JPEG for Windows. (A 12-megapixel photo as a PNG is
        // over 20 MB, and Windows 10 shows a PNG that big as a black wallpaper; as
        // a JPEG it takes it. It saves every wallpaper as a JPEG of its own anyway.)
        let as_is = has_ext(&path, &JPEG_EXTS) && self.look.format == Format::Jpeg && self.rotation == 0 && !self.mirror && file_turn == 0 && !adjusted;
        let (slot, ctx) = (self.wallpaper_result.clone(), self.egui_ctx.clone());
        let grab = (!as_is).then(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            if let Ok(mut g) = WALLPAPER_GRAB.lock() {
                *g = Some(WallpaperGrab { reply: tx });
            }
            ctx.request_repaint();
            rx
        });
        let started = std::thread::Builder::new().name("wallpaper".into()).spawn(move || {
            let result = match grab {
                None => {
                    if taskbar::set_wallpaper(&path) { Ok(()) } else { Err("Windows didn't take it.".to_owned()) }
                }
                Some(rx) => match rx.recv_timeout(std::time::Duration::from_secs(10)) {
                    Ok(Some((rgba, w, h))) => match wallpaper_path() {
                        None => Err("No settings folder to save it in.".to_owned()),
                        Some(jpg) => {
                            let saved = jpeg_encoder::Encoder::new_file(&jpg, 95).and_then(|mut enc| {
                                enc.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
                                enc.encode(&rgba, w, h, jpeg_encoder::ColorType::Rgba)
                            });
                            // (one not taken is deleted: else the next would go under
                            // the name of the one Windows is showing, see wallpaper_path)
                            if saved.is_err() {
                                let _ = std::fs::remove_file(&jpg);
                                Err("The picture couldn't be saved for the wallpaper.".to_owned())
                            } else if taskbar::set_wallpaper(&jpg.to_string_lossy()) {
                                // (the one set before, and older names: gone)
                                if let Some(dir) = jpg.parent() {
                                    for old in ["wallpaper-1.jpg", "wallpaper-2.jpg", "wallpaper-1.png", "wallpaper-2.png", "wallpaper.png", "wallpaper-saving.png"] {
                                        let f = dir.join(old);
                                        if f != jpg {
                                            let _ = std::fs::remove_file(f);
                                        }
                                    }
                                }
                                Ok(())
                            } else {
                                let _ = std::fs::remove_file(&jpg);
                                Err("Windows didn't take it.".to_owned())
                            }
                        }
                    },
                    _ => {
                        // (not drawn after all: nothing left waiting for the next drawing)
                        if let Ok(mut g) = WALLPAPER_GRAB.lock() {
                            *g = None;
                        }
                        Err("The picture couldn't be drawn for the wallpaper.".to_owned())
                    }
                },
            };
            if let Ok(mut s) = slot.lock() {
                *s = Some(result);
            }
            WALLPAPER_BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
            ctx.request_repaint();
        });
        if started.is_err() {
            if let Ok(mut g) = WALLPAPER_GRAB.lock() {
                *g = None;
            }
            WALLPAPER_BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Send rotation / mirroring to mpv (and the thumbnail player, so previews match)
    fn apply_view(&mut self) {
        // video-rotate adds to any rotation the file itself asks for (phone videos).
        // (A HEIC / AVIF grid photo: turned in the video filters instead.)
        self.link.set("video-rotate", if self.heif.is_some() { 0 } else { self.rotation });
        self.apply_vf();
        self.thumbs.set_view(self.rotation, self.mirror);
        self.picture_again();
    }

    /// mpv is about to decode the picture that's showing again (it's being turned or
    /// mirrored, or decoded another way)
    fn picture_again(&mut self) {
        if !self.is_picture() {
            return;
        }
        // The picture as it was stays up until mpv has drawn the new one and said
        // its size (it starts "playing" it again): else for a moment the new picture
        // was drawn in the old one's shape
        self.hold = Some(Holding::new(None, true));
        // A JPEG shows only its first frame (see picture_options), which rules out
        // decoding it again: it's opened again instead
        let path = self.current_file.clone();
        let options = picture_options(&self.look);
        if options.contains("frames=1") {
            self.link.command("loadfile", &[&path, "replace", "-1", options]);
        }
    }

    /// Windows' "Open" dialog, starting in the current video's folder
    fn show_open_dialog(&mut self) {
        // (a file inside an archive: the archive's folder)
        let file = archive_of(&self.current_file).unwrap_or_else(|| self.current_file.clone());
        let dir = Path::new(&file)
            .parent()
            .map(|d| d.to_string_lossy().into_owned())
            .filter(|d| !d.is_empty() && !is_url(&self.current_file));
        taskbar::open_file_dialog(self.hwnd, dir);
    }

    fn toggle_play_pause(&mut self) {
        // Finished playing (mpv sits on the last frame): Play / Space starts it over
        if self.has_file && self.eof && !self.is_still() {
            self.link.command("seek", &["0", "absolute"]);
            self.link.set("pause", "no");
            self.jump = Some(Jump::new(Some(0.0)));
            self.time_pos = 0.0;
            self.is_playing = true;
            self.eof = false;
            self.touch();
            return;
        }

        self.is_playing = !self.is_playing;
        self.link.set("pause", yn(!self.is_playing));
        self.touch();
    }

    /// Next hardware decoding method (H). Different GPUs / drivers glitch with
    /// different methods; the info overlay opens to show whether it took.
    fn toggle_hw_decode(&mut self) {
        self.hw_decode = (self.hw_decode + 1) % HW_MODES.len();
        self.link.set("hwdec", HW_MODES[self.hw_decode].0);
        self.picture_again();
        self.show_info = true;
    }

    /// Live-resize settings on/off (applied by the mpv thread, see mpv_link.rs)
    fn set_resize_mode(&mut self, on: bool) {
        if self.resize_mode != on {
            self.resize_mode = on;
            self.link.resize_mode(on);
        }
    }

    /// Keep our own (just changed) values for a moment, see `hold_until`
    fn touch(&mut self) {
        self.hold_until = std::time::Instant::now() + std::time::Duration::from_millis(400);
    }

    fn current_settings(&self) -> Settings {
        Settings {
            volume: self.volume.round() as i32,
            muted: self.muted,
            repeat: self.repeat,
            on_top: self.on_top,
            hwdec: self.hw_decode,
            autoplay: self.autoplay,
            sort_by: self.sort_by,
            sort_desc: self.sort_desc,
            snap: self.snap,
            multi: self.multi,
            normalize: self.normalize,
            border: self.border,
            hq: self.hq,
            glass: self.glass,
            right_click_menu: self.right_click_menu,
            playlist_replay: self.playlist_replay,
            playlist_summary: self.playlist_summary,
            online: self.online,
        }
    }

    /// The playlist panel and the "Up next" card
    fn draw_playlist(&mut self, ctx: &egui::Context) {
        // Titles / lengths found since the last frame
        let gen = self.playlist_gen.load(std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut f) = self.playlist_found.try_lock() {
            for (g, i, title, secs) in f.drain(..) {
                if let Some(row) = self.playlist_rows.get_mut(i).filter(|_| g == gen) {
                    if let Some(t) = title {
                        row.title = t;
                    }
                    if secs.is_some() {
                        row.secs = secs;
                    }
                }
            }
        }
        if self.playlist.is_none() || self.playlist_rows.is_empty() {
            self.adjust_ui.playlist_open = false;
            self.adjust_ui.playlist_rect = Rect::NOTHING;
            self.adjust_ui.playlist_tab = Rect::NOTHING;
            self.adjust_ui.summary_rect = Rect::NOTHING;
            return;
        }
        let current = self.folder_index.unwrap_or(0);
        let playing = self.is_playing && !self.eof;
        // The playing entry's three-bar mark: the visualizer's bass / middle /
        // treble when it's showing, else a gentle made-up bounce
        let mut mark = [0.35, 0.8, 0.25];
        if playing && self.adjust_ui.playlist_open {
            let lv = self.bars.levels();
            let third = visualizer::BARS / 3;
            let avg = |a: usize, b: usize| lv[a..b].iter().sum::<f32>() / (b - a) as f32;
            let real = [avg(0, third), avg(third, 2 * third), avg(2 * third, visualizer::BARS)];
            if real.iter().any(|v| *v > 0.02) {
                mark = real.map(|v| (v * 1.4).min(1.0));
            } else {
                let t = ctx.input(|i| i.time) as f32;
                mark = [0, 1, 2].map(|k| 0.5 + 0.45 * (t * (6.0 + 1.9 * k as f32) + k as f32 * 1.3).sin());
                ctx.request_repaint_after(std::time::Duration::from_millis(40));
            }
        }
        let (mut replay, mut summary, mut shuffle) = (self.playlist_replay, self.playlist_summary, self.playlist_shuffle);
        let progress = if self.duration > 0.0 { (self.time_pos / self.duration) as f32 } else { 0.0 };
        if playing && self.adjust_ui.playlist_open {
            // (the playing row's progress fill moves on)
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        // (the tab on the right edge: full strength with the controls, faint
        // while they're hidden, so it doesn't sit bright over a video)
        let controls = ctx.animate_bool_with_time(egui::Id::unique("overlay_vis"), self.show_controls, 0.2);
        let tab_alpha = 0.45 + 0.55 * controls;
        // (a picture: the tab stays above the right-hand arrow, which keeps the middle)
        let tab_above = self.is_picture().then(|| picture_arrow_rect(ctx.viewport_rect(), false).top());
        let mut action = adjust::draw_playlist(ctx, &mut self.adjust_ui, &self.playlist_rows, current, mark, progress, &mut replay, &mut summary, self.playlist_selected, &mut shuffle, self.accent, tab_alpha, tab_above);
        if summary && !self.adjust_ui.playlist_open {
            let noun = self.playlist_noun;
            // the next two in playing order
            let mut next = Vec::new();
            for d in 1..=2 {
                match self.step_index(d) {
                    Some(k) if k != current && !next.contains(&k) => next.push(k),
                    _ => break,
                }
            }
            let a = adjust::draw_playlist_summary(ctx, &mut self.adjust_ui, &self.playlist_rows, current, &next, noun, self.accent);
            if !matches!(a, adjust::PlaylistAction::None) {
                action = a;
            }
        } else {
            self.adjust_ui.summary_rect = Rect::NOTHING;
        }
        self.playlist_replay = replay;
        self.playlist_summary = summary;
        if shuffle != self.playlist_shuffle {
            self.set_shuffle(shuffle);
        }
        match action {
            adjust::PlaylistAction::Play(i) => self.play_index(i),
            adjust::PlaylistAction::PlayFrom(i, f) => {
                if Some(i) == self.folder_index && self.duration > 0.0 {
                    self.seek_to(self.duration * f as f64);
                } else {
                    self.start_at = Some(f);
                    self.play_index(i);
                }
            }
            adjust::PlaylistAction::Open => self.toggle_playlist_panel(),
            adjust::PlaylistAction::None => {}
        }
    }

    /// A song is playing (no picture, or just its cover): the visualizer /
    /// album-art screen, and no rotate, mirror or subtitle buttons. While a new
    /// file opens, its extension decides (so going from song to song doesn't
    /// flash anything in between).
    pub(crate) fn is_music(&self) -> bool {
        self.has_file
            && match self.video_kind {
                VideoKind::None | VideoKind::Cover => true,
                VideoKind::Video => false,
                VideoKind::Unknown => media_kind(&self.current_file) == Some(MediaKind::Music),
            }
    }

    /// What previous / next go to: "song", "video", "picture" (or "file")
    pub(crate) fn item_noun(&self) -> &'static str {
        if self.playlist.is_some() {
            let n = self.playlist_noun;
            return n.strip_suffix('s').unwrap_or(n);
        }
        match media_kind(&self.current_file) {
            Some(MediaKind::Music) => "song",
            Some(MediaKind::Video) => "video",
            Some(MediaKind::Image) => "picture",
            None => "file",
        }
    }

    /// "3 of 12" while a playlist plays
    fn playlist_position(&self) -> Option<String> {
        self.playlist.as_ref()?;
        Some(format!("{} of {}", self.folder_index? + 1, self.folder_files.len()))
    }

    /// A song is playing: the visualizer, or the album-art screen
    /// (Picture & Sound → Sound → Show)
    fn draw_music(&mut self, ui: &egui::Ui, rect: Rect) {
        use adjust::MusicShow;
        let now = std::time::Instant::now();
        let dt = now.saturating_duration_since(self.bars_tick).as_secs_f32();
        self.bars_tick = now;

        // The song's details: its title tag (else the file name), artist, album
        let title = if self.song_title.is_empty() { self.file_name() } else { self.song_title.clone() };
        let position = self.playlist_position();
        // (until this song's tags are read, room for as many lines as the last
        // song had: songs from one album keep the same layout throughout)
        let min_lines = if self.song_meta_ready { 0 } else { self.song_lines };
        let name = visualizer::SongName { song: &title, artist: &self.song_artist, album: &self.song_album, year: &self.song_year, playlist: position.as_deref(), min_lines };
        let lines = name.lines();
        if self.song_meta_ready {
            self.song_lines = lines;
        }
        let p = ui.painter();
        let playing = self.is_playing && !self.eof;

        if self.adjust.music == MusicShow::AlbumArt {
            // Album art: the cover with the song's details under it; nothing
            // moves, so nothing more to decode or redraw
            self.scope.stop();
            let has_cover = self.video_kind == VideoKind::Cover && self.render_ctx_initialized;
            if let Some(c) = visualizer::Bars::cover_rect(rect, self.cover_aspect, name.lines()).filter(|_| has_cover) {
                self.bars.draw_cover_back(p, rect, c, self.accent);
                p.add(video_callback(c));
                self.bars.draw_cover_front(p, rect, name);
            } else {
                // No cover (or no room for one): the details drift round in their box
                if self.bars.draw_floating(p, rect, name, self.accent, playing, dt) {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
                }
            }
            return;
        }

        self.scope.follow(&self.current_file, self.time_pos);
        let moving = self.bars.update(&self.scope, &self.current_file, self.time_pos, playing, dt);
        if self.bars.state == visualizer::State::Unsupported {
            // (a file the bars can't read: WMA, a link...): the drifting box
            if self.bars.draw_floating(p, rect, name, self.accent, playing, dt) {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
            }
            return;
        }
        let style = self.adjust.vis_style;
        let mut drawn = false;
        if style == adjust::VisStyle::Circle {
            // (the cover inside the ring, drawn by mpv like on the album-art screen)
            let has_cover = self.video_kind == VideoKind::Cover && self.render_ctx_initialized;
            if let Some(cover) = self.bars.draw_circle(p, rect, name, self.accent, has_cover.then_some(self.cover_aspect)) {
                if let Some(c) = cover {
                    p.add(video_callback(c));
                }
                drawn = true;
            }
        }
        if !drawn {
            // (a window too small for the circle gets the bars)
            let name = visualizer::SongName { song: &title, artist: &self.song_artist, album: &self.song_album, year: &self.song_year, playlist: position.as_deref(), min_lines };
            self.bars.draw_visualizer(p, rect, name, self.accent, style == adjust::VisStyle::Wave);
        }
        // Keep the bars moving (at the screen's refresh rate; the 6 ms is only a
        // limit in case vsync is off). Paused, they settle and the redrawing stops.
        if moving {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(6));
        }
    }

    /// The playing song's format for the top bar: "FLAC", then its details
    /// (longest first, shorter ones for less room)
    pub(crate) fn song_format(&self) -> Option<(String, Vec<String>)> {
        if !self.is_music() {
            return None;
        }
        let info = self.song_info.get().1.as_ref().filter(|(p, _)| *p == self.current_file).map(|(_, i)| i.clone());
        visualizer::song_format(&self.current_file, &self.song_codec, u32::try_from(self.song_rate).ok(), info.as_ref(), self.song_kbps_live)
    }

    /// Save what's unsaved (window, settings, Picture & Sound), then end the
    /// process at once
    fn quit(&mut self) -> ! {
        if self.win_state != self.win_saved {
            save_window_state(self.win_kind, &self.win_state);
        }
        let cur = self.current_settings();
        if cur != self.settings_saved {
            save_settings(&cur);
        }
        if self.adjust != self.adjust_saved {
            self.adjust.save(&adjust_path());
        }
        // A save still running is cancelled (and its half-downloaded pieces left
        // for yt-dlp to carry on from if the same video is saved there again)
        self.save = None;
        terminate_now()
    }

    fn seek_to(&mut self, secs: f64) {
        if self.is_still() {
            return;
        }
        self.jump = Some(Jump::new(Some(secs)));
        self.link.set("time-pos", secs);
        self.time_pos = secs;
        // (sent back from the end: no longer finished, so Space plays on from
        // here rather than starting over, even before mpv says so)
        if secs < self.duration - 0.05 {
            self.eof = false;
        }
        self.touch();
    }

    /// A quick seek to the keyframe nearest `secs` (while dragging along the seek
    /// bar; an exact seek follows when the drag ends)
    pub(crate) fn seek_keyframe(&mut self, secs: f64) {
        // (it lands on a keyframe, not exactly there: the drag's own time for a moment)
        self.jump = Some(Jump { least: 0.4, ..Jump::new(None) });
        self.link.command("seek", &[&format!("{secs:.3}"), "absolute+keyframes"]);
        self.time_pos = secs;
        self.touch();
    }

    fn set_volume(&mut self, vol: f64) {
        self.volume = vol.clamp(0.0, VOL_MAX);
        self.link.set("volume", self.volume);
        self.touch();
    }

    /// Change the volume by `delta` percent and show the volume pop-up
    fn nudge_volume(&mut self, delta: f64) {
        self.set_volume(self.volume + delta);
        if delta > 0.0 && self.muted { self.set_mute(false); }
        self.volume_osd = Some(std::time::Instant::now());
        self.seek_osd = None;
    }

    /// Gather the details for the info overlay (Tab)
    fn refresh_info(&mut self) {
        // A picture: about the picture, and how the photo was taken
        if self.is_picture() {
            self.info_rows = self.picture_info();
            return;
        }
        let mut rows = Vec::new();
        for row in self.mpv_info.iter().cloned() {
            let after_decoder = matches!(row, InfoRow::Item("Decoder", _));
            rows.push(row);
            if after_decoder {
                rows.push(InfoRow::Item("Method", HW_MODES[self.hw_decode].1.to_owned()));
            }
        }
        rows.push(InfoRow::Section("Performance"));
        let render_ms = RENDER_MS.with(|r| r.get());
        rows.push(InfoRow::Item(
            "Render",
            format!(
                "{render_ms:.1} ms per frame  \u{b7}  {:.0} redraws/s{}",
                self.ui_fps,
                if self.resize_mode { "  \u{b7}  resizing" } else { "" }
            ),
        ));
        // CPU use of the whole player, as a share of all cores (100 % = every core busy)
        if let Some(cpu) = process_cpu_time() {
            let now = std::time::Instant::now();
            if let Some((c0, t0)) = self.cpu_mark {
                let secs = now.duration_since(t0).as_secs_f64();
                if secs >= 0.5 {
                    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
                    self.cpu_pct = ((cpu.saturating_sub(c0)) as f64 / 1e7 / secs / cores * 100.0) as f32;
                    self.cpu_mark = Some((cpu, now));
                }
            } else {
                self.cpu_mark = Some((cpu, now));
            }
            rows.push(InfoRow::Item("CPU", format!("{:.0} % of all cores", self.cpu_pct)));
        }
        if let Some((ws, private)) = process_memory_mb() {
            rows.push(InfoRow::Item("Memory", format!("{ws:.0} MB  \u{b7}  {private:.0} MB private")));
        }
        self.info_rows = rows;
    }

    /// The Tab overlay for a picture: its name, format, size, file size, and
    /// (from its EXIF) the camera, lens, when it was taken, the exposure, the
    /// focal length, and whether where it was taken is saved in it
    fn picture_info(&mut self) -> Vec<InfoRow> {
        let path = self.current_file.clone();
        let local = on_disk(&path);
        // (the photo's details: read once per picture, on another thread)
        if self.photo_asked != path {
            self.photo_asked = path.clone();
            if local {
                let (answer, ctx, p) = (self.photo.ask(), self.egui_ctx.clone(), path.clone());
                let _ = std::thread::Builder::new().name("photo details".into()).spawn(move || {
                    let details = visualizer::guarded(|| photo_details(&p)).flatten().filter(|d| !d.is_empty());
                    answer((p, details));
                    ctx.request_repaint();
                });
            }
        }
        let mut rows = vec![InfoRow::Section("Picture")];
        let name = Path::new(&path).file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
        rows.push(InfoRow::Item("Name", name));
        let ext = Path::new(&path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let format = match ext.as_str() {
            "jpg" | "jpeg" | "jfif" | "jpe" => "JPEG".to_owned(),
            "webp" => "WebP".to_owned(),
            "jxl" => "JPEG XL".to_owned(),
            "tif" | "tiff" => "TIFF".to_owned(),
            other => other.to_uppercase(),
        };
        rows.push(InfoRow::Item("Format", format));
        if let Some((w, h)) = self.picture_size() {
            rows.push(InfoRow::Item("Size", format!("{w:.0} \u{d7} {h:.0}  \u{b7}  {:.1} MP", w * h / 1e6)));
        }
        // (read once when it was opened: not from the disk every frame)
        if let Some(len) = self.pic_bytes {
            rows.push(InfoRow::Item("File size", file_size_text(len)));
        }
        let details = self.photo.get().1.as_ref().filter(|(p, _)| *p == path).and_then(|(_, d)| d.clone());
        if let Some(d) = details {
            rows.push(InfoRow::Section("Photo"));
            for (label, value) in [("Camera", d.camera), ("Lens", d.lens), ("Taken", d.taken), ("Exposure", d.exposure), ("Focal length", d.focal)] {
                if let Some(v) = value {
                    rows.push(InfoRow::Item(label, v));
                }
            }
            if d.gps {
                rows.push(InfoRow::Item("Location", "Saved in the photo (GPS)".to_owned()));
            }
        }
        rows
    }

    /// The picture can be made the wallpaper: a file here (not a link, or a
    /// file inside an archive)
    pub(crate) fn can_set_wallpaper(&self) -> bool {
        self.is_picture() && on_disk(&self.current_file)
    }

    fn set_mute(&mut self, mute: bool) {
        self.muted = mute;
        self.link.set("mute", yn(mute));
        self.touch();
    }

    /// Open / close the playlist panel (at the playing entry)
    pub(crate) fn toggle_playlist_panel(&mut self) {
        self.adjust_ui.playlist_open = !self.adjust_ui.playlist_open;
        self.adjust_ui.playlist_scroll = self.adjust_ui.playlist_open;
    }

    fn toggle_repeat(&mut self) {
        self.repeat = !self.repeat;
        self.link.set("loop-file", if self.wants_loop() { "inf" } else { "no" });
    }

    fn wants_loop(&self) -> bool {
        wants_loop(&self.look, self.repeat, self.playlist.is_some())
    }

    /// The subtitles / quality button: opens / closes its list
    pub(crate) fn toggle_list_menu(&mut self, which: ListMenu) {
        self.list_menu = (self.list_menu != Some(which)).then_some(which);
        self.list_fresh = self.list_menu.is_some();
        if self.list_menu.is_some() {
            self.speed_menu = false;
        }
    }

    fn set_speed(&mut self, speed: f64) {
        self.speed = speed;
        self.link.set("speed", speed);
    }

    /// A playlist set to replay goes round: next after the last is the first
    fn wraps(&self) -> bool {
        self.playlist.is_some() && self.playlist_replay && self.folder_files.len() > 1
    }

    fn has_prev(&self) -> bool {
        self.step_index(-1).is_some()
    }

    fn has_next(&self) -> bool {
        self.step_index(1).is_some()
    }

    /// The entry `delta` steps from the playing one: in the shuffled order when
    /// shuffle is on, going round when the playlist replays
    pub(crate) fn step_index(&self, delta: isize) -> Option<usize> {
        let i = self.folder_index?;
        let n = self.folder_files.len() as isize;
        let shuffled = self.play_order.len() == n as usize;
        let pos = if shuffled { self.play_order.iter().position(|&k| k == i)? as isize } else { i as isize };
        let mut target = pos + delta;
        if self.wraps() {
            target = target.rem_euclid(n);
        }
        if target < 0 || target >= n {
            return None;
        }
        Some(if shuffled { self.play_order[target as usize] } else { target as usize })
    }

    /// Shuffle on: a random order, starting from the playing entry. Off: the
    /// list's own order.
    fn set_shuffle(&mut self, on: bool) {
        self.playlist_shuffle = on;
        self.play_order.clear();
        if !on {
            return;
        }
        let n = self.folder_files.len();
        let cur = self.folder_index.unwrap_or(0);
        let mut rest: Vec<usize> = (0..n).filter(|&k| k != cur).collect();
        // (xorshift seeded from the clock: no need for a random-number library)
        let mut x = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0x9E37_79B9, |d| d.as_nanos() as u64) | 1;
        for k in (1..rest.len()).rev() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            rest.swap(k, (x % (k as u64 + 1)) as usize);
        }
        self.play_order = std::iter::once(cur).chain(rest).collect();
    }

    /// Open the previous (-1) or next (+1) entry: of the playlist when one is
    /// playing, else of the current file's folder
    fn play_adjacent(&mut self, delta: isize) {
        if let Some(target) = self.step_index(delta) {
            self.play_index(target);
            self.step_way = delta.signum();
        }
    }

    /// mpv couldn't play the file that's open: say so. In a playlist, on to the next
    /// entry; so too in a folder, if it was playing on by itself. (Not when the file
    /// was picked: what was asked for stays, and previous / next go on from it.)
    /// Before, playback just stopped there, on black.
    fn track_file_failure(&mut self, snap: &mpv_link::Snapshot) {
        let (count, path) = &snap.failed;
        if *count == self.failures_seen || *path != self.current_file || is_url(path) || !self.has_file {
            return;
        }
        self.failures_seen = *count;
        let gone = on_disk(path) && !Path::new(path).exists();
        let why = if gone {
            "It isn't there any more."
        } else if is_archive_entry(path) {
            "It may be damaged, or the archive has a password."
        } else if is_address(path) {
            "Nothing answered there, or it's of a kind the player can't read."
        } else {
            "It may be damaged, or of a kind the player can't read."
        };
        let note = format!("{}: {why}", self.file_name());
        if !((self.playlist.is_some() || self.by_itself) && self.skip_dead()) {
            self.hold = None;
            self.link.set("pause", "yes");
            self.is_playing = false;
        }
        self.show_link_error("Couldn't open this file", note);
    }

    /// This entry didn't open: on to the one after it (going backwards: before it),
    /// unless none of them opens
    pub(crate) fn skip_dead(&mut self) -> bool {
        let (dead, way, by_itself) = (self.dead_links + 1, self.step_way, self.by_itself);
        let Some(next) = self.step_index(way).filter(|_| dead < self.folder_files.len()) else { return false };
        self.play_index(next);
        (self.dead_links, self.step_way, self.by_itself) = (dead, way, by_itself);
        true
    }

    /// The previous / next picture button (`source`) pressed: mpv starts opening
    /// that picture straight away, unseen (the one showing stays, and nothing
    /// else changes), so it's ready sooner once the button is let go
    /// (step_release). Only from a picture to a picture.
    pub(crate) fn step_press(&mut self, delta: isize, source: egui::Id) {
        if !self.is_picture() || self.preload.is_some() {
            return;
        }
        let Some(path) = self.step_index(delta).and_then(|i| self.folder_files.get(i)).map(|p| p.to_string_lossy().into_owned()) else {
            return;
        };
        if media_kind(&path) != Some(MediaKind::Image) || is_url(&path) {
            return;
        }
        let restarts = mpv_link::PLAYBACK_RESTARTS.load(std::sync::atomic::Ordering::Relaxed);
        // (its filters and turn as it will have them, see load_entry: not turned
        // or mirrored like the one showing. A JPEG can't be turned again once
        // opened, see apply_view.)
        let (rotation, mirror) = (std::mem::take(&mut self.rotation), std::mem::take(&mut self.mirror));
        self.prepare_filters(&path);
        (self.rotation, self.mirror) = (rotation, mirror);
        self.link.set("video-rotate", 0);
        self.load_picture(&path);
        self.preload = Some(Preload { path, delta, source, restarts });
        // (this frame too: the picture was already set to be drawn from mpv)
        PIC_FRAME.with(|p| p.set(PicFrame::Keep(true)));
    }

    /// Whether the button `source` has a picture opening ahead (see step_press)
    pub(crate) fn step_pressed(&self, source: egui::Id) -> bool {
        self.preload.as_ref().is_some_and(|p| p.source == source)
    }

    /// Its button let go: on the button, that picture (already opening);
    /// elsewhere, never mind
    pub(crate) fn step_release(&mut self, over: bool) {
        match self.preload.as_ref().map(|p| p.delta) {
            Some(delta) if over => self.play_adjacent(delta),
            Some(_) => self.cancel_step(),
            None => {}
        }
    }

    /// The picture opened ahead isn't wanted after all: mpv back on the one
    /// showing, which stays on screen as it is meanwhile
    fn cancel_step(&mut self) {
        if self.preload.take().is_none() {
            return;
        }
        self.hold = Some(Holding::new(None, true));
        let path = self.current_file.clone();
        self.prepare_filters(&path);
        // (its own turn back, see step_press)
        self.link.set("video-rotate", if self.heif.is_some() { 0 } else { self.rotation });
        self.load_picture(&path);
    }

    /// The video filters as the file at `path` will have them, set before it's
    /// opened so its first drawing is already right: denoise off until its size is
    /// known (see update), a HEIC / AVIF grid photo turned, and a picture with a
    /// transparency channel laid onto the backdrop's grey (not one that says it has none:
    /// the filter can take longer than opening the picture; HEIC and AVIF are stored like
    /// JPEG's colours, and rarely see-through). The picture is looked at here, once.
    fn prepare_filters(&mut self, path: &str) {
        self.denoise_ok = false;
        self.look = if media_kind(path) == Some(MediaKind::Image) { files::look_at(path) } else { files::Look::default() };
        self.flatten = self.look.alpha;
        self.heif = self.look.grid.map(|t| (path.to_owned(), t));
        self.apply_vf();
    }

    /// Open the picture at `path` in mpv, in place of what it has (after `prepare_filters`)
    fn load_picture(&self, path: &str) {
        self.link.command("loadfile", &[path, "replace", "-1", picture_options(&self.look)]);
    }

    /// Skip with the keys / taskbar buttons, and show "+5 sec" (adding up quick repeats
    /// in the same direction)
    fn step(&mut self, secs: f64) {
        if !self.has_file || self.is_still() {
            return;
        }
        // Count only what the jump really moved: near the start or end of the
        // video a 5 sec step can be shorter, and at the very start / end nothing
        let from = self.time_pos;
        // (no end to stop at when the length isn't known, or on a live stream,
        // whose "length" is only what has been buffered so far)
        let end = if self.live || self.duration <= 0.0 { f64::INFINITY } else { self.duration };
        let to = (from + secs).clamp(0.0, end);
        let moved = to - from;
        // Pressed at (or within a moment of) the start / end: go there, but don't
        // add the tiny distance to the pop-up. (The video keeps playing between
        // presses, so each press at the start moved back a fraction of a second,
        // which slowly added up to "−1 sec", "−2 sec"…)
        let clamped = (to - (from + secs)).abs() > 1e-9;
        if moved.abs() < 0.05 || (clamped && moved.abs() < 1.0) {
            if moved.abs() >= 0.05 {
                self.seek_to(to);
            }
            if let Some((t0, _)) = self.seek_osd.as_mut() {
                *t0 = std::time::Instant::now(); // keep the pop-up up a moment longer
            }
            return;
        }
        self.seek_to(to);
        let total = match self.seek_osd {
            Some((t0, SeekOsd::Step(prev))) if t0.elapsed().as_secs_f32() < 1.5 && prev.signum() == moved.signum() => prev + moved,
            _ => moved,
        };
        self.seek_osd = Some((std::time::Instant::now(), SeekOsd::Step(total)));
        self.volume_osd = None;
    }

    /// The home screen. Its artwork is tens of thousands of small shapes, and each
    /// frame (every mouse move, for the buttons' hover) rebuilt and drew them all
    /// again: CPU and graphics card busy just for the mouse moving. Now, once the
    /// window has kept its size for a moment, the artwork as drawn is copied into
    /// a texture, and frames after that copy it back instead (one quick copy),
    /// until the size or the accent colour changes. While the window is being
    /// resized it's drawn as before, so resizing is as smooth as it was.
    fn draw_splash(&mut self, ui: &egui::Ui, rect: Rect) {
        let ppp = ui.ctx().pixels_per_point();
        let key = ((rect.width() * ppp).round() as i32, (rect.height() * ppp).round() as i32, self.accent);
        if key != self.splash_key.0 {
            self.splash_key = (key, std::time::Instant::now());
        }
        let kept = SPLASH.with(|s| s.borrow().as_ref().is_some_and(|p| p.key == key));
        let p = ui.painter().with_clip_rect(rect);
        if kept {
            p.add(egui::PaintCallback {
                rect,
                callback: Arc::new(egui_glow::CallbackFn::new(move |info, painter| unsafe {
                    let gl = painter.gl();
                    let v = info.viewport_in_pixels();
                    SPLASH.with(|s| {
                        if let Some(sp) = s.borrow().as_ref() {
                            let (w, h) = (sp.t.w.min(v.width_px), sp.t.h.min(v.height_px));
                            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(sp.t.fbo));
                            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
                            let (x, y) = (v.left_px, v.from_bottom_px);
                            gl.blit_framebuffer(0, 0, w, h, x, y, x + w, y + h, glow::COLOR_BUFFER_BIT, glow::NEAREST);
                            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                        }
                    });
                })),
            });
        } else {
            splash::art(&p, rect, self.accent);
            // (the same size for a moment: not being resized. Copied as drawn.)
            if self.splash_key.1.elapsed() > std::time::Duration::from_millis(250) {
                p.add(egui::PaintCallback {
                    rect,
                    callback: Arc::new(egui_glow::CallbackFn::new(move |info, painter| unsafe {
                        let gl = painter.gl();
                        let v = info.viewport_in_pixels();
                        let (w, h) = (v.width_px, v.height_px);
                        if w <= 0 || h <= 0 {
                            return;
                        }
                        SPLASH.with(|s| {
                            let mut s = s.borrow_mut();
                            if s.as_ref().is_none_or(|sp| sp.t.w != w || sp.t.h != h) {
                                if let Some(old) = s.take() {
                                    old.t.free(gl);
                                }
                                let Some(t) = make_target(gl, w, h) else { return };
                                *s = Some(SplashPicture { t, key: (0, 0, Color32::TRANSPARENT) });
                            }
                            let Some(sp) = s.as_mut() else { return };
                            gl.disable(glow::SCISSOR_TEST);
                            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
                            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(sp.t.fbo));
                            let (x, y) = (v.left_px, v.from_bottom_px);
                            gl.blit_framebuffer(x, y, x + w, y + h, 0, 0, w, h, glow::COLOR_BUFFER_BIT, glow::NEAREST);
                            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                            sp.key = key;
                        });
                    })),
                });
                ui.ctx().request_repaint();
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(260));
            }
        }
        splash::text(&p, rect);
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        if self.is_fullscreen {
            self.exit_fullscreen(ctx);
        } else {
            self.enter_fullscreen(ctx);
        }
        // Windows says where the mouse is only when it moves over the window. Flung
        // to a corner while the window was still growing, it came to rest outside
        // it, and the window then grew under it: the player still had the mouse
        // where it last saw it, so nothing showed there, and a click there landed
        // at the old place. Once the window has its new size (a few moments after,
        // to be sure), Windows is made to tell us where the mouse is.
        let now = std::time::Instant::now();
        self.mouse_recheck = [60, 200, 500].map(|ms| now + std::time::Duration::from_millis(ms)).to_vec();
    }

    /// Our window has no frame, so "fullscreen" is just: cover the whole monitor in one
    /// single resize. The OS fullscreen mode switch (several style + size changes in a
    /// row) is what made the picture flicker and lag. Windows hides the taskbar by
    /// itself for a frameless window that covers its monitor.
    fn enter_fullscreen(&mut self, ctx: &egui::Context) {
        // Everything hides at once (like most players); the controls come back when
        // the pointer goes to the bottom of the screen, the filename / menu at the top
        self.fs_settle = Some(std::time::Instant::now());
        self.fs_armed = false;
        self.show_controls = false;
        self.show_top = false;
        self.is_fullscreen = true;
        if self.hwnd != 0 {
            // Posted, so the resize happens between two frames (see taskbar.rs)
            taskbar::post_fullscreen(self.hwnd, true);
            ctx.request_repaint();
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
        }
    }

    fn exit_fullscreen(&mut self, ctx: &egui::Context) {
        self.fs_settle = Some(std::time::Instant::now());
        self.show_controls = true;
        self.is_fullscreen = false;
        if self.hwnd != 0 {
            taskbar::post_fullscreen(self.hwnd, false);
            ctx.request_repaint();
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
    }

    pub(crate) fn toggle_maximize(&mut self, ctx: &egui::Context) {
        let maximized = self.is_maximized(ctx);
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }

    /// The window is maximized: Windows' word for it (egui's own flag is
    /// unreliable for a window without a frame, e.g. once Windows maximized it at
    /// startup, see start_place)
    pub(crate) fn is_maximized(&self, ctx: &egui::Context) -> bool {
        if self.hwnd != 0 {
            unsafe { IsZoomed(self.hwnd) != 0 }
        } else {
            ctx.input(|i| i.viewport().maximized.unwrap_or(false))
        }
    }

    fn toggle_on_top(&mut self, ctx: &egui::Context) {
        self.on_top = !self.on_top;
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if self.on_top {
            egui::WindowLevel::AlwaysOnTop
        } else {
            egui::WindowLevel::Normal
        }));
    }

    fn file_name(&self) -> String {
        if is_url(&self.current_file) {
            return if self.media_title.is_empty() { short_url(&self.current_file) } else { self.media_title.clone() };
        }
        std::path::Path::new(&self.current_file)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned()
    }
}

impl eframe::App for FluentMediaPlayer {
    /// Runs before each frame, and also while the window is minimized (or fully
    /// covered), when egui runs no frame at all. The player's own work each frame
    /// (mpv's events, the playlist moving on, the taskbar) is in `update`, so
    /// frames are asked for then too, as egui 0.27 always ran them.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // (a font changed: egui gets it before anything is laid out this frame)
        self.fonts.update(ctx);
        if ctx.input(|i| i.viewport().visible() == Some(false)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.update(&ctx, ui, frame);
    }

    /// Reached when the window is closed some way other than our own close button
    /// (Alt+F4, taskbar). Normal teardown of mpv / GL / audio is slow and crashed
    /// while a video was open, so save the window position and end the process.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.quit();
    }
}

impl FluentMediaPlayer {
    /// Each frame. `root`: the window's whole area, for the video panel.
    fn update(&mut self, ctx: &egui::Context, root: &mut egui::Ui, frame: &mut eframe::Frame) {
        // (smooth motion on a second screen: this drawing waits for its refresh)
        pace::add_wait(ctx);
        // No drop shadow round the window, as before egui 0.37: newer egui asks
        // Windows for one, and to get it the window's top pixel row is left to
        // Windows, a thin dark line across the top (in full screen too)
        #[cfg(windows)]
        if !self.shadow_off {
            use winit::platform::windows::WindowExtWindows as _;
            if let Some(w) = frame.winit_window() {
                w.set_undecorated_shadow(false);
                self.shadow_off = true;
            }
        }
        if !self.mouse_recheck.is_empty() {
            let now = std::time::Instant::now();
            if self.mouse_recheck.first().is_some_and(|t| now >= *t) {
                self.mouse_recheck.remove(0);
                taskbar::tell_mouse_place(self.hwnd);
            }
            if let Some(t) = self.mouse_recheck.first() {
                ctx.request_repaint_after(t.saturating_duration_since(now));
            }
        }
        self.opening_view();
        // The window's icon follows what's open: a picture's, music's, or the
        // player's own (videos, and nothing open)
        let icon = match self.has_file.then(|| media_kind(&self.current_file)).flatten() {
            Some(MediaKind::Image) => 2,
            Some(MediaKind::Music) => 3,
            _ => 1,
        };
        if icon != self.window_icon && self.hwnd != 0 {
            self.window_icon = icon;
            taskbar::set_window_icon(self.hwnd, icon);
        }
        // A picture opened ahead whose button was let go without anything
        // seeing it (the button went away): not wanted
        if self.preload.is_some() && ctx.input(|i| !i.pointer.primary_down() && !i.pointer.primary_released()) {
            self.cancel_step();
        }
        self.blank_hover_prev = std::mem::take(&mut self.blank_hover);
        // No button ever keeps keyboard focus. egui moves focus between buttons with
        // Tab (our info key), and a focused button also "clicks" on Space / Enter,
        // so Tab then Space would have paused *and* pressed some button.
        // (The Open URL box's text field, and a clip time being typed, are the
        // exceptions while they're open.)
        let typing = if self.url_box.is_some() {
            Some(egui::Id::unique(URL_FIELD))
        } else if self.clip.as_ref().is_some_and(|c| c.editing.is_some()) {
            Some(egui::Id::unique(CLIP_FIELD))
        } else {
            None
        };
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                if Some(id) != typing {
                    m.surrender_focus(id);
                }
            }
        });
        // ── Pictures: zoom glides, the ones either side read ahead, wallpaper ──
        self.glide_picture();
        // The picture just left (see PicFrame::Keep) gives way once mpv has the
        // next file showing (it says so: playback started) and has drawn a frame
        // since, or a moment after (the frame drawn already). In any case after 1.5 s.
        // (A picture that's here is picked up now: it's drawn in this very redraw then.
        // Left to paint_video, its size was only known for the next one, 15-40 ms later.)
        if self.is_picture() && self.preload.is_none() && (self.hold.is_some() || !self.restarted_here()) {
            TLS_RENDER_CTX.with(|c| c.borrow().as_ref().is_some_and(pick_up));
        }
        // A picture's size as mpv said it when it showed it (see mpv_link::RESTART):
        // the size and the file together, never another picture's size for a
        // moment as the regular readings can have it
        if self.is_picture() {
            // (compared under the lock, so the path isn't copied every frame)
            let (here, w, h, turn) = {
                let r = mpv_link::RESTART.lock().unwrap_or_else(|e| e.into_inner());
                (r.0 == self.current_file, r.1, r.2, r.3)
            };
            if here && w > 0 && h > 0 {
                // (a grid photo whose turn mpv now does itself, should a newer mpv
                // learn to: not turned a second time here)
                if turn != 0 && self.heif.as_ref().is_some_and(|(p, v)| *p == self.current_file && v.turn != 0) {
                    self.heif = Some((self.current_file.clone(), GridView::default()));
                    self.apply_vf();
                }
                self.pic_size = (w as f64, h as f64);
                self.pic_turn = turn + self.heif_turn_of(&self.current_file);
            }
        }
        if let Some(mut h) = self.hold {
            let frames = WIN_FRAMES.with(|f| f.get());
            if h.ready.is_none() && mpv_link::PLAYBACK_RESTARTS.load(std::sync::atomic::Ordering::Relaxed) > h.restarts {
                h.ready = Some((std::time::Instant::now(), frames));
            }
            // (going to another picture: as soon as mpv says it's showing it,
            // with its size, since it's drawn from mpv straight away then)
            let picture_ready = self.is_picture() && h.ready.is_some() && self.restarted_here() && self.pic_size != (0.0, 0.0);
            let done = picture_ready
                || (!h.strict && h.ready.is_some_and(|(r, at)| frames > at || r.elapsed().as_secs_f32() > 0.06))
                || h.since.elapsed().as_secs_f32() > 1.5;
            if done {
                self.hold = None;
            } else {
                self.hold = Some(h);
                ctx.request_repaint();
            }
        }
        // (so the next / previous one opens without waiting on the disk; just
        // read through, which leaves them in Windows' file cache)
        if self.is_picture() {
            let key = (self.current_file.clone(), self.folder_files.len());
            if self.pic_prefetch != key {
                self.pic_prefetch = key;
                let near: Vec<PathBuf> = [1, -1, 2]
                    .iter()
                    .filter_map(|&d| self.step_index(d))
                    .filter_map(|i| self.folder_files.get(i).cloned())
                    .filter(|p| {
                        let s = p.to_string_lossy();
                        on_disk(&s)
                    })
                    .collect();
                // (each picture's read-ahead stops as soon as there's a newer one:
                // going through quickly started one per picture, all reading at
                // once, and on a hard disk they held up the picture being opened)
                static READ_AHEAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let gen = READ_AHEAD.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if !near.is_empty() {
                    let _ = std::thread::Builder::new().name("read ahead".into()).spawn(move || {
                        use std::io::Read;
                        let current = || READ_AHEAD.load(std::sync::atomic::Ordering::Relaxed) == gen;
                        // (a moment's pause first: mpv opens the picture shown, unhurried)
                        std::thread::sleep(std::time::Duration::from_millis(150));
                        let mut buf = vec![0_u8; 1 << 20];
                        for p in near {
                            // (not huge files: a 300 MB TIFF isn't worth it)
                            if !current() || !std::fs::metadata(&p).is_ok_and(|m| m.len() < 256 << 20) {
                                continue;
                            }
                            if let Ok(mut f) = std::fs::File::open(&p) {
                                while current() && f.read(&mut buf).is_ok_and(|n| n > 0) {}
                            }
                        }
                    });
                }
            }
        }
        let wallpaper = self.wallpaper_result.lock().ok().and_then(|mut s| s.take());
        if let Some(Err(why)) = wallpaper {
            self.link_error = Some((std::time::Instant::now(), "Couldn't set the wallpaper", why));
        }

        // ── Playlists, folders and archives read in the background ────────────
        if let Some((gen, rx)) = &self.list_opening {
            use std::sync::mpsc::TryRecvError;
            let (wanted, got) = (*gen == self.archive_now(), rx.try_recv());
            if !matches!(got, Err(TryRecvError::Empty)) {
                self.list_opening = None;
            }
            if let (true, Ok(found)) = (wanted, got) {
                self.list_read(found);
            }
        }
        let opened = self.archive_result.lock().ok().and_then(|mut s| s.take());
        if let Some((gen, path, inside)) = opened {
            if gen == self.archive_now() {
                self.archive_opened(&path, inside);
            }
        }
        let zip = self.zip_found.lock().ok().and_then(|mut s| s.take());
        if let Some(z) = zip {
            // (still on the file Explorer copied out, and nothing else opened since)
            // Like a folder, not a playlist: previous / next go through it
            if z.gen == self.archive_now() && self.current_file == z.copy && self.playlist.is_none() {
                self.scan_gen += 1; // (the temporary folder's own scan: not wanted)
                self.folder_files = z.files.into_iter().map(PathBuf::from).collect();
                self.folder_index = Some(z.at);
                self.zip_folder = true;
            }
        }

        // ── Folder list from the background scan ──────────────────────────────
        let scanned = self.scan_result.lock().ok().and_then(|mut s| s.take());
        if let Some((gen, files)) = scanned {
            if gen == self.scan_gen && self.playlist.is_none() {
                // (not among them, e.g. of a kind the player doesn't list: it stays by itself)
                if let Some(at) = files::place_of(&files, &self.current_file) {
                    self.folder_index = Some(at);
                    self.folder_files = files;
                }
            }
        }

        // ── Player state from the mpv thread (never waits for mpv) ────────────
        let snap = self.link.snapshot();
        // (the sound device list: only while the Sound tab shows it)
        self.link.want_devices(self.adjust_ui.open && self.adjust_ui.tab == adjust::Tab::Sound);
        if snap.valid {
            self.audio_devices = snap.audio_devices.clone();
        }
        let now = std::time::Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64().min(0.25);
        self.last_tick = now;
        if snap.valid {
            self.track_url_load(ctx, &snap);
            self.track_file_failure(&snap);
            let is_link = is_url(&self.current_file);
            let on = if is_link && snap.plays(&self.current_file) { snap.path.as_str() } else { "" };
            if self.link_now != on {
                // (a playlist's link moves on to its next video by itself)
                self.end_seek_drag();
                self.jump = None;
                on.clone_into(&mut self.link_now);
            }
            // What yt-dlp said about it (not a failed answer: opening the same link
            // again after it failed, the old one can still be around for a frame or two)
            let link_info = snap.link_info.as_ref().filter(|li| is_link && li.url == self.link_now && li.error.is_none());
            // A link's thumbnails: from the small preview stream yt-dlp found
            if self.link_thumbs.as_deref() != Some(self.link_now.as_str()) {
                if let Some(li) = link_info {
                    // (YouTube's storyboard when there is one: quicker and surer
                    // than seeking in a video stream over the internet)
                    if let Some(sb) = &li.storyboard {
                        self.thumbs.load_storyboard(sb.clone());
                    } else if let Some(pv) = &li.preview {
                        self.thumbs.load_stream(&pv.url, pv.user_agent.clone(), pv.headers.clone());
                    }
                    self.link_thumbs = Some(self.link_now.clone());
                }
            }
            self.live = link_info.is_some_and(|li| li.live);
            self.heatmap = link_info.and_then(|li| li.heatmap.clone());
            if !self.link_now.is_empty() && !snap.media_title.is_empty() {
                self.media_title = snap.media_title.clone();
            }
            self.follow_quality(ctx, &snap);
            self.duration = snap.duration;
            self.video_fps = snap.fps;
            self.video_heavy = heavy::is_heavy(snap.width, snap.height, snap.fps);
            if self.is_picture() && snap.path == self.current_file {
                if let Some(moves) = picture_moves(&self.look, &snap) {
                    (self.pic_animated, self.pic_animated_known) = (moves, true);
                }
            }
            // (While a link opens the screen stays black, see url_load.)
            let same_file = snap.plays(&self.current_file);
            if same_file {
                self.video_kind = snap.video_kind;
                for (mine, theirs) in [
                    (&mut self.song_title, &snap.media_title),
                    (&mut self.song_artist, &snap.artist),
                    (&mut self.song_album, &snap.album),
                    (&mut self.song_year, &snap.year),
                ] {
                    if mine != theirs {
                        mine.clone_from(theirs);
                    }
                }
                if snap.duration > 0.0 || snap.eof {
                    self.song_meta_ready = true;
                }
                if self.song_codec != snap.audio_codec {
                    self.song_codec.clone_from(&snap.audio_codec);
                }
                self.song_rate = snap.audio_rate;
                if snap.audio_bitrate > 0.0 && !snap.paused {
                    let due = now.saturating_duration_since(self.song_kbps_at) >= std::time::Duration::from_millis(1000);
                    if self.song_kbps_live.is_none() || due {
                        self.song_kbps_live = Some((snap.audio_bitrate / 1000.0).round() as u32);
                        self.song_kbps_at = now;
                    }
                }
                if snap.dwidth > 0 && snap.dheight > 0 {
                    self.cover_aspect = snap.dwidth as f32 / snap.dheight as f32;
                }
            }
            self.update_smooth();
            // (a song after a video or the other way round: Normalize volume
            // off or back on. Only then: the chain isn't rebuilt every frame.)
            if self.normalize_now() != self.af_normalize {
                self.apply_af(false);
            }
            // Denoise only up to 1080p, counted in pixels (so a 1080x1920 phone
            // video counts too); larger videos play without it. (Sizes still
            // from the previous file, just after switching, don't count.)
            if self.time_kept.is_some_and(|(.., since)| (same_file && snap.duration > 0.0) || since.elapsed().as_secs_f64() > 1.0) {
                self.time_kept = None;
            }
            // (a picture's size comes only with mpv's word that it's showing, see
            // update: these readings can still have the previous picture's size
            // for a moment after the file changed, the new name already; only if
            // that word never came, after half a second, from here. Only
            // pictures use it.)
            let late = self.pic_size == (0.0, 0.0) && self.pic_since.elapsed().as_secs_f32() > 0.5;
            if same_file && snap.width > 0 && snap.height > 0 && self.is_picture() && late {
                self.pic_size = (snap.width as f64, snap.height as f64);
                self.pic_turn = snap.rotate + self.heif_turn_of(&snap.path);
            }
            let pixels = if same_file { snap.dwidth.max(0) * snap.dheight.max(0) } else { 0 };
            let ok = denoise_suits(self.is_picture(), pixels);
            if ok != self.denoise_ok {
                self.denoise_ok = ok;
                self.apply_vf();
            }
            self.adjust_ui.denoise_skipped = self.adjust.denoise > 0 && pixels > 1920 * 1088 && !self.is_picture();
            // The time: mpv's thread reads it only ~10x a second, and in between the seek
            // bar runs on by itself (see bar_time), once mpv plays from where it was sent
            if self.jump.is_some_and(|j| j.arrived(&snap, now, self.speed)) {
                self.jump = None;
            }
            // (after a step nothing else has the window redrawn once its place is known: the
            // new picture can be drawn before that)
            if self.step.is_some_and(|step| step.done(&snap, now)) {
                self.step = None;
            } else if self.step.is_some() {
                ctx.request_repaint_after(std::time::Duration::from_millis(25));
            }
            let playing = !snap.paused && !snap.eof && snap.moves(&self.current_file) && self.jump.is_none();
            let went_on = playing && self.bar_on == snap.path;
            if !playing {
                self.bar_on.clear();
            } else if !went_on {
                self.bar_on.clone_from(&snap.path);
            }
            if !self.has_file {
                self.time_pos = 0.0;
            } else if self.jump.is_none() && same_file {
                let age = snap.taken.map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f64());
                let mpv = Playhead {
                    at: if playing { snap.time_pos + age * self.speed } else { snap.time_pos },
                    playing,
                    went_on,
                    paused: snap.paused,
                    stepping: snap.stepping,
                    ended: snap.eof,
                    repeats: self.wants_loop(),
                    picture: if snap.fps > 0.0 { (1.0 / snap.fps).min(0.25) } else { 0.0 },
                    length: if self.live { 0.0 } else { self.duration },
                };
                self.time_pos = bar_time(self.time_pos, dt * self.speed, mpv);
            }
            // (a live stream's "duration" is only what's buffered so far, and
            // moves: the time isn't held to it)
            if self.duration > 0.0 && !self.live {
                self.time_pos = self.time_pos.clamp(0.0, self.duration);
            }
            if now >= self.hold_until {
                self.volume = snap.volume;
                self.is_playing = !snap.paused;
                self.muted = snap.muted;
                self.eof = snap.eof;
            }
            self.mpv_info = snap.info.clone();
            self.chapters = snap.chapters.clone();
            // A video just ended: go on to the next one in the folder if wanted
            // (a playlist always plays on)
            let play_on = self.autoplay || self.playlist.is_some();
            // (a picture never ends: mpv says so of a damaged one, which is passed over
            // with a word, see track_file_failure)
            let ended = snap.ended(&self.current_file) && !self.is_picture();
            if just_ended(&mut self.snap_eof, &self.current_file, ended) && self.has_file && play_on && !self.wants_loop() && self.clip.is_none() {
                if self.has_next() {
                    self.play_adjacent(1);
                    self.by_itself = true;
                } else if self.playlist.is_some() && self.playlist_replay {
                    self.play_index(0); // (the playlist again from the start)
                }
            }
        }
        // Setting up a clip with "Play the clip on repeat": back to its start each
        // time playback runs past its end (not when sent past it on purpose)
        if let Some((start, end)) = self.clip.as_ref().filter(|c| c.repeat && c.dragging.is_none()).map(|c| (c.start, c.end)) {
            let ran_past = self.is_playing && self.time_pos >= end && self.time_pos < end + 1.5;
            let ended = self.eof && end >= self.duration - 0.5;
            if self.has_file && (ran_past || ended) {
                self.seek_to(start);
                if ended {
                    self.link.set("pause", "no");
                    self.is_playing = true;
                    self.eof = false;
                }
            }
        }
        self.link.want_info(self.show_info);
        VIDEO_PLAYS.store(self.has_file && self.is_playing && !self.eof && !self.is_picture(), std::sync::atomic::Ordering::Relaxed);

        // ── Native window handle → taskbar progress + thumbnail buttons ───────
        if self.hwnd == 0 {
            if let Ok(h) = frame.window_handle() {
                if let RawWindowHandle::Win32(w) = h.as_raw() {
                    self.hwnd = w.hwnd.get();
                }
            }
        }
        if self.hwnd != 0 && !self.taskbar_tried {
            self.taskbar_tried = true;
            taskbar::hook_window(self.hwnd);
            self.taskbar = taskbar::Taskbar::new(self.hwnd);
            self.win11_frame = taskbar::round_corners(self.hwnd);
            // (smooth motion needs the window to find the monitor's refresh rate)
            if self.adjust.smooth {
                self.apply_smooth();
            }
        }
        // Maximized last time (see `start_place`): once the window is on screen,
        // drawn at the screen's size, maximize it (nothing visibly changes)
        if self.hwnd != 0 && self.start_place.is_some() {
            if unsafe { IsWindowVisible(self.hwnd) } != 0 {
                if let Some(place) = self.start_place.take() {
                    taskbar::finish_maximized(self.hwnd, place);
                    self.start_max_done = true;
                }
            } else {
                ctx.request_repaint();
            }
        }
        if taskbar::take_fullscreen_failed() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
        }

        // Re-apply "maximized" from last time if the window didn't start that way
        if self.start_max && !self.start_max_done && self.hwnd != 0 && self.start_time.elapsed().as_secs_f32() > 0.5 {
            self.start_max_done = true;
            unsafe {
                if IsZoomed(self.hwnd) == 0 {
                    ShowWindow(self.hwnd, 3); // SW_MAXIMIZE
                }
            }
        }
        if let Some(id) = taskbar::take_click() {
            match id {
                taskbar::PREV => self.play_adjacent(-1),
                taskbar::BACK => self.step(-10.0),
                taskbar::PLAY => self.toggle_play_pause(),
                taskbar::FWD => self.step(10.0),
                taskbar::NEXT => self.play_adjacent(1),
                _ => {}
            }
        }
        // Keyboard media keys
        if let Some(key) = taskbar::take_media_key() {
            use taskbar::MediaKey;
            match key {
                MediaKey::PlayPause if self.has_file => self.toggle_play_pause(),
                MediaKey::Play if self.has_file && !self.is_playing => self.toggle_play_pause(),
                MediaKey::Pause | MediaKey::Stop if self.is_playing => self.toggle_play_pause(),
                MediaKey::Next => self.play_adjacent(1),
                MediaKey::Previous => self.play_adjacent(-1),
                _ => {}
            }
        }
        // yt-dlp has updated after a link failed: try it again
        self.poll_link_retry();
        // A folder for Save As…
        if let Some(folder) = taskbar::take_picked_folder() {
            self.start_save(ctx, &folder);
        }
        // The open dialog: one file opens; several become a selected playlist (in
        // name order), like dropping them in together
        let picked = taskbar::take_picked_files();
        let media: Vec<&String> = picked.iter().filter(|s| is_media_file(s)).collect();
        if media.len() > 1 {
            let mut files: Vec<PathBuf> = media.iter().map(PathBuf::from).collect();
            files = sort_by_name(files);
            let entries: Vec<PlaylistEntry> = files.into_iter().map(|path| PlaylistEntry { path, title: None, secs: None }).collect();
            self.start_playlist(PathBuf::from("Selected files"), entries, true);
        } else if let Some(path) = media.first().map(|s| (*s).clone()).or_else(|| picked.into_iter().next()) {
            self.open_external(path);
        }
        for path in taskbar::take_forwarded() {
            self.open_arriving(path);
        }
        // Several files opened from Explorer together have all arrived: they
        // become a selected playlist (like dropping them in together)
        if let Some(t) = self.arriving_last {
            // (a playlist already started from Explorer's selection is only checked
            // once the rest have had some time to come:
            // on a slow disk the other launches can be more than half a second
            // apart, and checking sooner took the selection for just the first file)
            // (nor while others are still on their way: with a lot of them, or a slow
            // start, longer than that apart, and those that came before were left out)
            let wait = if self.plan_unchecked { 2000 } else { 450 };
            if t.elapsed() > std::time::Duration::from_millis(wait) && self.render_ctx_initialized && !taskbar::more_arriving() {
                self.arriving_last = None;
                let mut files: Vec<PathBuf> = std::mem::take(&mut self.arriving).into_iter().filter(|s| is_media_file(s)).map(PathBuf::from).collect();
                // Already started from Explorer's selection: only if the files that
                // really came are different (some selected ones open in other
                // programs) does it change: to just those, or to the one alone
                let mut planned_ok = false;
                if std::mem::take(&mut self.plan_unchecked) {
                    if let Some((plan, _)) = &self.explorer_plan {
                        let key = |s: String| s.to_lowercase();
                        let mut a: Vec<String> = files.iter().map(|f| key(f.to_string_lossy().into_owned())).collect();
                        let mut b: Vec<String> = plan.iter().cloned().map(key).collect();
                        a.sort();
                        b.sort();
                        planned_ok = a == b;
                        if planned_ok {
                            // (they're all here: one of them opened again from now
                            // on is wanted by itself, not a late one of these)
                            self.explorer_plan = None;
                        }
                        if !planned_ok && files.len() == 1 {
                            let one = files[0].to_string_lossy().into_owned();
                            self.explorer_plan = None;
                            self.open_external(one);
                        }
                    }
                }
                if !planned_ok && files.len() > 1 {
                    files = sort_by_name(files);
                    // (in the order the Explorer window shows them, when it can tell us)
                    taskbar::sort_like_explorer(&mut files);
                    let entries: Vec<PlaylistEntry> = files.into_iter().map(|path| PlaylistEntry { path, title: None, secs: None }).collect();
                    self.start_playlist(PathBuf::from("Selected files"), entries, true);
                }
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
        let status = taskbar::Status {
            has_file: self.has_file,
            playing: self.is_playing,
            has_prev: self.has_prev(),
            has_next: self.has_next(),
        };
        // (no progress on the button for pictures: a looping GIF of a second or
        // two only made it flash green over and over)
        let progress_len = if self.is_picture() { 0.0 } else { self.duration };
        if let Some(tb) = self.taskbar.as_mut() {
            tb.sync(status, self.time_pos, progress_len);
            // (a badge on the taskbar button: a picture, music, or a video playing
            // or paused; see set_badge)
            tb.set_badge(match self.window_icon {
                2 => 1,
                3 => 2,
                _ if !self.has_file => 0,
                _ if self.is_playing => 3,
                _ => 4,
            });
        }

        // Follow the Windows accent colour (changes with wallpaper / Settings)
        if self.accent_checked.elapsed() > std::time::Duration::from_secs(2) {
            // (the registry read once for both)
            self.border_color = border_accent();
            self.accent = system_accent(self.border_color);
            self.accent_borders = accent_borders_on();
            self.accent_checked = std::time::Instant::now();
        }
        if self.show_info {
            self.refresh_info();
        }

        // ── Track window geometry so it can be restored next launch ───────────
        if !self.is_fullscreen {
            let (outer, inner, maximized, minimized) = ctx.input(|i| {
                let v = i.viewport();
                (v.outer_rect, v.inner_rect, v.maximized.unwrap_or(false), v.minimized.unwrap_or(false))
            });
            // egui's own "maximized" flag is unreliable for a frameless window, so ask
            // Windows. For the first moments after starting maximized, trust the saved
            // state: the window may not have been maximized yet.
            let maximized = if self.start_max && self.start_time.elapsed().as_secs_f32() < 3.0 {
                true
            } else if self.hwnd != 0 {
                unsafe { IsZoomed(self.hwnd) != 0 }
            } else {
                maximized
            };
            if let (Some(o), Some(i), false) = (outer, inner, minimized) {
                // (a minimised window reports a position around -32000)
                if o.min.x > -10000.0 && o.min.y > -10000.0 {
                    let mut s = self.win_state;
                    s.maximized = maximized;
                    if !maximized {
                        s.x = o.min.x.round();
                        s.y = o.min.y.round();
                        s.w = i.width().round();
                        s.h = i.height().round();
                        s.ppp = ctx.pixels_per_point();
                    }
                    if s != self.win_state {
                        self.win_state = s;
                        self.win_changed = std::time::Instant::now();
                    }
                }
            }
        }
        // Write it once the window has stopped moving/resizing for a second
        if self.win_state != self.win_saved {
            if self.win_changed.elapsed() > std::time::Duration::from_secs(1) {
                save_window_state(self.win_kind, &self.win_state);
                self.win_saved = self.win_state;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(1100));
            }
        }

        // Picture & sound adjustments: saved a second after the last change
        if self.adjust != self.adjust_saved {
            if self.adjust_changed.elapsed() > std::time::Duration::from_secs(1) {
                self.adjust.save(&adjust_path());
                self.adjust_saved = self.adjust.clone();
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(1100));
            }
        }

        // Same for volume / mute / repeat / always-on-top
        let cur = self.current_settings();
        if cur != self.settings_last {
            self.settings_last = cur;
            self.settings_changed = std::time::Instant::now();
        }
        if self.settings_last != self.settings_saved {
            if self.settings_changed.elapsed() > std::time::Duration::from_secs(1) {
                save_settings(&self.settings_last);
                self.settings_saved = self.settings_last;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(1100));
            }
        }

        // ── Initialize mpv OpenGL render context once GL is ready ─────────────
        if !self.render_ctx_initialized && frame.gl().is_some() {
            let rc = Renderer::new(&self.mpv.lock().unwrap());
            if let Some(rc) = rc {
                // Register mpv's frame-update callback → send wakeup to our repaint thread
                let tx = self.repaint_tx.clone();
                rc.on_update(move || { let _ = tx.try_send(()); });
                TLS_RENDER_CTX.with(|c| *c.borrow_mut() = Some(rc));
                self.render_ctx_initialized = true;
            }
        }

        if self.render_ctx_initialized {
            if let Some(path) = self.startup_file.take() {
                self.open_first_arrival(path);
                // The others opened with it can only get here from now on: counted from
                // the player's start, a slow one left this file out of their playlist
                self.arriving_last = self.arriving_last.map(|_| std::time::Instant::now());
            }
            if frame.gl().is_some() {
                self.thumbs.init_gl(ctx, gl_proc_address);
            }
            // Videos only: music and pictures have no thumbnails to get ready. (Not a
            // heavy one, see heavy.rs: opened when the seek bar is hovered. Nor one that
            // hasn't opened yet.)
            if matches!(media_kind(&self.current_file), Some(MediaKind::Video)) && self.link.opening().light(&self.current_file) {
                self.thumbs.warm(ctx, self.time_pos);
            }
        }

        // The window's title as Windows shows it (taskbar thumbnail, Alt+Tab).
        // Before the minimised check: Next on the taskbar thumbnail changes the
        // song while minimised, and its tooltip should say so.
        let title = if self.has_file { format!("{} - RustMediaPlayer", self.file_name()) } else { "RustMediaPlayer".to_owned() };
        if title != self.os_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.os_title = title;
        }

        // Minimised (the taskbar timer still wakes us): nothing to draw
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        let sc = ctx.viewport_rect();
        if minimized || sc.width() < 64.0 || sc.height() < 64.0 {
            return;
        }

        // ── Live resize: pause dithering while the size keeps changing ────────
        // Newer mpv (seen in 0.42) writes the window HEIGHT as a constant into its
        // dithering shader, so every 1 px height change forces a shader recompile
        // before the next frame can be drawn (mpv 0.36 didn't). That made resizing
        // jerky. With dithering off the shader doesn't depend on the size, so it is
        // compiled once; 300 ms after the resize stops, dithering is switched back
        // on (one compile at the final size).
        let now = std::time::Instant::now();
        let frame_ms = now.duration_since(self.last_frame).as_secs_f32() * 1000.0;
        self.last_frame = now;
        if frame_ms > 0.0 {
            self.ui_fps = self.ui_fps * 0.95 + (1000.0 / frame_ms) * 0.05;
        }
        let size = sc.size();
        if size != self.last_size {
            let first = self.last_size == egui::Vec2::ZERO;
            self.last_size = size;
            if !first && self.has_file && self.fs_settle.is_none() {
                self.resizing = self.resize_until.is_some();
                self.resize_until = Some(std::time::Instant::now() + std::time::Duration::from_millis(300));
                self.set_resize_mode(true);
            }
        }

        if let Some(until) = self.resize_until {
            if std::time::Instant::now() >= until {
                self.resize_until = None;
                self.resizing = false;
                self.set_resize_mode(false);
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(60));
            }
        }

        // ── Read all input first (no viewport commands inside the closure) ────
        let screen = ctx.viewport_rect();
        let mut inp = ctx.input(|i| InputSnapshot {
            dropped: i.raw.dropped_files.iter()
                .map(|f| f.path().to_string_lossy().into_owned())
                .collect(),
            space: i.key_pressed(egui::Key::Space),
            right: i.key_pressed(egui::Key::ArrowRight),
            left:  i.key_pressed(egui::Key::ArrowLeft),
            up:    i.key_pressed(egui::Key::ArrowUp),
            down:  i.key_pressed(egui::Key::ArrowDown),
            f:     i.key_pressed(egui::Key::F),
            d:     i.key_pressed(egui::Key::D),
            enter: i.key_pressed(egui::Key::Enter),
            m:     i.key_pressed(egui::Key::M),
            n:     i.key_pressed(egui::Key::N),
            p:     i.key_pressed(egui::Key::P),
            // (not Alt+Tab, and not the key repeating while held)
            info:  !i.modifiers.alt && i.events.iter().any(|e| matches!(e,
                       egui::Event::Key { key: egui::Key::Tab, pressed: true, repeat: false, .. })),
            focus_back: i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(true))),
            tab_down: i.key_down(egui::Key::Tab),
            hw:    i.key_pressed(egui::Key::H),
            esc:   i.key_pressed(egui::Key::Escape),
            open:  i.modifiers.ctrl && i.key_pressed(egui::Key::O),
            open_url: i.modifiers.ctrl && i.key_pressed(egui::Key::U),
            save: i.modifiers.ctrl && !i.modifiers.shift && i.key_pressed(egui::Key::S),
            clip: i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(egui::Key::S),
            // ([ and ] by the character typed: egui 0.27 has no key codes for them)
            clip_start: i.events.iter().any(|e| matches!(e, egui::Event::Text(t) if t == "[")),
            clip_end: i.events.iter().any(|e| matches!(e, egui::Event::Text(t) if t == "]")),
            zoom: !i.modifiers.ctrl && i.key_pressed(egui::Key::Z),
            pasted: i.events.iter().find_map(|e| if let egui::Event::Paste(t) = e { Some(t.clone()) } else { None }),
            rotate: !i.modifiers.ctrl && i.key_pressed(egui::Key::R),
            adjust: !i.modifiers.ctrl && i.key_pressed(egui::Key::E),
            playlist: !i.modifiers.ctrl && i.key_pressed(egui::Key::L),
            scroll_y: raw_scroll(i).y,
            pressed: i.pointer.primary_pressed(),
            moved: i.pointer.delta().length_sq() > 0.5,
            active: i.pointer.any_down()
                || i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. })),
            pointer: i.pointer.hover_pos(),
        });
        // (the keys are the box's while it's up; asking what to play from an
        // archive: only Esc, to cancel)
        // (and the main menu's list of Windows fonts: typing searches it)
        let font_list = self.main_menu && self.menu_sub.is_some_and(|(k, _)| k == "font") && self.fonts.on_pc;
        if self.url_box.is_some() || self.clip.as_ref().is_some_and(|c| c.editing.is_some()) || self.archive_choice.is_some() || font_list {
            inp.keys_for_typing();
        }
        // Alt+Tab back to the player, letting go of Alt a moment before Tab: Windows
        // hands the window a Tab press as it comes to the front. Ignore Tab from
        // then until it has been let go.
        if inp.focus_back {
            self.tab_blocked = true;
        }
        if self.tab_blocked {
            inp.info = false;
            if !inp.tab_down {
                self.tab_blocked = false;
            }
        }

        // ── Controls visibility logic ─────────────────────────────────────────
        if inp.moved || inp.active || inp.scroll_y != 0.0 {
            self.last_mouse_move = std::time::Instant::now();
        }
        let near_edge = inp.pointer
            .is_some_and(|p| p.y < TOP_H || p.y > screen.bottom() - BOTTOM_H || self.adjust_ui.contains(p));
        let menu_open = self.main_menu || self.show_keys || self.speed_menu || self.list_menu.is_some();
        // (the playlist panel keeps the bar up too, so its lit Playlist button shows
        // where the panel came from and how to close it)
        let list_open = self.adjust_ui.playlist_open && self.playlist.is_some();
        let idle = self.last_mouse_move.elapsed().as_secs_f32();
        let settling = self.fs_settle.is_some_and(|t0| t0.elapsed().as_secs_f32() < FS_SETTLE);
        // (taken each frame: the slider says so again while it's held)
        let vol_drag = std::mem::take(&mut self.vol_drag);
        if !settling {
            self.fs_settle = None;
        }
        // Fullscreen ended from outside the app (Win+Down, snapping, a monitor
        // change...): the window no longer covers its monitor. Leave fullscreen mode
        // too, or the window would keep refusing to be dragged or resized.
        if self.is_fullscreen && !settling && self.hwnd != 0 && !taskbar::still_fullscreen(self.hwnd) {
            self.is_fullscreen = false;
            self.show_controls = true;
            taskbar::forget_fullscreen(self.hwnd);
        }
        if self.is_fullscreen && self.has_file {
            // Fullscreen: the controls show while the pointer is over the bottom of
            // the screen, the filename / menu only while it's over the top. Right after
            // switching the pointer position is stale, so neither reacts to it until
            // the mouse has moved (or left the edges), or until it's where Windows
            // says the mouse really is: the mouse flung to a corner while the window
            // grew, and resting there (the window is told where, see
            // toggle_fullscreen; before, nothing showed there until it moved again).
            if !settling && !self.fs_armed {
                let ppp = ctx.pixels_per_point();
                let real = taskbar::cursor_over(self.hwnd).map(|(x, y)| pos2(x as f32 / ppp, y as f32 / ppp));
                let confirmed = matches!((real, inp.pointer), (Some(r), Some(p)) if r.distance(p) < 1.5);
                if !near_edge || inp.moved || confirmed {
                    self.fs_armed = true;
                }
            }
            let armed = !settling && self.fs_armed;
            let over_top = inp.pointer.is_some_and(|p| p.y < TOP_H);
            // (a picture's bar is lower than a video's controls, 54 px from the
            // bottom: it comes up when the pointer is within 20 px above it)
            let bottom_h = if self.is_picture() { PIC_BOTTOM_H } else { BOTTOM_H };
            let over_bottom = inp.pointer.is_some_and(|p| p.y > screen.bottom() - bottom_h);
            let speed_menu = self.speed_menu || self.list_menu.is_some();
            // (setting up a clip: its ends are on the seek bar, so it stays)
            // (and while its seek bar or volume slider is being dragged: the pointer
            // can wander up off the bar, and the bar must be there to see the drag end)
            self.show_controls =
                speed_menu || list_open || self.clip.is_some() || self.drag_frac.is_some() || vol_drag || (armed && over_bottom);
            self.show_top = self.main_menu || (armed && over_top);
        } else if settling {
            self.show_controls = true;
            self.show_top = true;
        } else {
            self.show_controls = !self.has_file || !self.is_playing || menu_open || list_open || near_edge || idle < HIDE_AFTER || self.clip.is_some();
            self.show_top = self.show_controls;
        }
        // (files being dragged over the window: the title bar and controls show,
        // framing the drop area between them; not for a video of the same kind
        // as the one open, which gets no overlay)
        let dragged: Vec<String> = ctx.input(|i| i.raw.hovered_files.iter().filter_map(|f| f.path.as_ref().map(|p| p.to_string_lossy().into_owned())).collect());
        if !dragged.is_empty() && !controls::quiet_drop(self, &dragged) {
            self.show_controls = true;
            self.show_top = true;
        }
        // Hide the mouse cursor too once it has been still for a moment
        if !self.show_controls && !self.show_top && self.has_file && idle > CURSOR_AFTER {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }

        // ── Actions ───────────────────────────────────────────────────────────
        // Several files dropped at once: a playlist of them, in the order the
        // Explorer window they came from shows them (else by name)
        // (a folder can be called "Film.2019.mp4": its video played, but as something the
        // player hadn't opened)
        let media: Vec<&String> = inp.dropped.iter().filter(|s| is_media_file(s) && !is_folder(s)).collect();
        if media.len() > 1 {
            let mut files: Vec<PathBuf> = media.iter().map(PathBuf::from).collect();
            files = sort_by_name(files);
            taskbar::sort_like_explorer(&mut files);
            let entries: Vec<PlaylistEntry> = files.into_iter().map(|path| PlaylistEntry { path, title: None, secs: None }).collect();
            self.start_playlist(PathBuf::from("Dropped files"), entries, true);
        } else {
            for s in &inp.dropped {
                if is_folder(s) {
                    if media.is_empty() {
                        self.open_list(Path::new(s));
                    }
                } else if is_media_file(s) || is_playlist_file(s) || is_archive_file(s) {
                    self.open_file(s);
                }
            }
        }
        if inp.space { self.toggle_play_pause(); }
        // (a picture: the next / previous one)
        let picture = self.is_picture();
        if inp.right { if picture { self.play_adjacent(1) } else { self.step(5.0) } }
        if inp.left  { if picture { self.play_adjacent(-1) } else { self.step(-5.0) } }
        if inp.up    { self.nudge_volume(5.0); }
        if inp.down  { self.nudge_volume(-5.0); }
        if inp.m     { let m = !self.muted; self.set_mute(m); self.volume_osd = Some(std::time::Instant::now()); self.seek_osd = None; }
        if inp.n     { self.play_adjacent(1); }
        if inp.p     { self.play_adjacent(-1); }
        if inp.info {
            self.show_info = !self.show_info;
            // (it opens where Picture & Sound / Online video settings do)
            if self.show_info {
                self.adjust_ui.open = false;
                self.adjust_ui.eq_open = false;
                self.adjust_ui.online_open = false;
            }
        }
        if inp.hw    { self.toggle_hw_decode(); }
        if inp.open  { self.main_menu = false; self.show_open_dialog(); }
        if inp.open_url { self.show_url_box(); }
        if inp.save { self.ask_save_folder(); }
        if inp.clip { self.start_clip(); }
        if let Some(c) = self.clip.as_mut() {
            if inp.clip_start {
                c.set(ClipEnd::Start, self.time_pos, self.duration);
            }
            if inp.clip_end {
                c.set(ClipEnd::End, self.time_pos, self.duration);
            }
            if inp.zoom {
                c.zoom = !c.zoom;
                c.refit(self.duration);
            }
        }
        // Ctrl+V on the player with a link on the clipboard plays it straight away
        if let Some(url) = inp.pasted.as_deref().and_then(normalize_url) {
            self.open_url(&url);
        }
        if inp.rotate { self.rotate_90(); }
        if inp.playlist && self.playlist.is_some() {
            self.toggle_playlist_panel();
        }
        if inp.adjust {
            self.adjust_ui.open = !self.adjust_ui.open;
            if self.adjust_ui.open {
                self.show_info = false;
            }
            self.adjust_ui.online_open = false;
        }

        // Mouse wheel anywhere in the window = volume, 5 % per notch
        // (egui reports one wheel notch as 50 points). Not over the Picture & sound
        // panels (the wheel adjusts the setting there) or the shortcuts list.
        let over_panels = inp.pointer.is_some_and(|p| self.adjust_ui.contains(p) || self.list_rect.contains(p) || self.font_list.contains(p));
        if picture {
            // A picture: the wheel zooms it, toward the pointer (10 % a notch)
            if !over_panels && !self.show_keys && inp.scroll_y != 0.0 {
                self.picture_zoom_by(inp.scroll_y as f64 / 50.0, inp.pointer);
            }
        } else if !over_panels && !self.show_keys {
            self.scroll_accum += inp.scroll_y;
        }
        let steps = (self.scroll_accum / 50.0).trunc();
        if steps != 0.0 {
            self.scroll_accum -= steps * 50.0;
            self.nudge_volume(steps as f64 * 5.0);
        }

        if inp.f     { self.frame_step(true); }
        if inp.d     { self.frame_step(false); }
        if inp.enter { self.toggle_fullscreen(ctx); }
        if inp.esc {
            if self.archive_choice.is_some() {
                self.archive_choice = None;
            } else if let Some(b) = self.url_box.as_mut().filter(|b| b.menu.is_some()) {
                b.menu = None;
            } else if self.url_box.is_some() {
                self.url_box = None;
            } else if let Some(c) = self.clip.as_mut().filter(|c| c.editing.is_some()) {
                c.editing = None; // (stop typing, keep the old time)
            } else if self.clip.is_some() {
                self.clip = None;
            } else if self.show_keys {
                self.show_keys = false;
            } else if self.speed_menu {
                self.speed_menu = false;
            } else if self.list_menu.is_some() {
                self.list_menu = None;
            } else if font_list && !self.fonts.search.is_empty() {
                self.fonts.search.clear(); // (Esc first clears what's typed)
            } else if font_list {
                self.fonts.turn_page(false, inp.pointer); // (then goes back to the built-in fonts)
            } else if self.main_menu {
                self.main_menu = false;
            } else if self.adjust_ui.playlist_open {
                self.adjust_ui.playlist_open = false;
            } else if self.adjust_ui.open || self.adjust_ui.eq_open || self.adjust_ui.online_open {
                self.adjust_ui.open = false;
                self.adjust_ui.eq_open = false;
                self.adjust_ui.online_open = false;
            } else if self.show_info {
                self.show_info = false;
            } else if self.is_fullscreen {
                self.exit_fullscreen(ctx);
            }
        }

        // ── Resize from the window edges (we have no OS frame) ────────────────
        let maximized = self.is_maximized(ctx);
        let edge = if self.is_fullscreen || maximized {
            None
        } else {
            // (not on the playlist's tab, which sits on the right edge)
            inp.pointer.filter(|p| !self.adjust_ui.playlist_tab.contains(*p)).and_then(|p| hit_edge(p, screen))
        };
        if let Some((dir, _)) = edge {
            if inp.pressed {
                ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
            }
        }

        // ── Video panel: full-bleed, the controls float on top of it ──────────
        // (a picture: grey from the start, before mpv has drawn it)
        let (r, g, b) = PICTURE_GREY;
        let backdrop = if self.is_picture() { Color32::from_rgb(r, g, b) } else { Color32::BLACK };
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(backdrop))
            .show(root, |ui| {
                let rect = ui.max_rect();
                let resp = ui.allocate_rect(rect, Sense::click_and_drag());
                if resp.hovered() {
                    self.blank_hover = true;
                }

                // A picture: dragging it moves it about (an open hand over it, a
                // closed one while dragging); dragging beside it moves the window
                let pic_rect = if self.is_picture() { self.picture_rect() } else { None };
                let on_picture = |p: Option<Pos2>| p.is_some_and(|p| pic_rect.is_some_and(|r| r.contains(p)));

                // Double-click → toggle fullscreen. (A picture: on it, between
                // fitting the window and its own size; beside it nothing, full
                // screen is its button only.)
                if resp.double_clicked() {
                    if self.is_picture() {
                        if on_picture(resp.interact_pointer_pos()) {
                            self.picture_fit_or_actual();
                        }
                    } else {
                        self.toggle_fullscreen(ctx);
                    }
                }
                let pressed_on_picture = on_picture(ctx.input(|i| i.pointer.press_origin()));
                if resp.drag_started_by(egui::PointerButton::Primary) && pressed_on_picture {
                    self.pic_drag = true;
                }
                if self.pic_drag {
                    if resp.dragged_by(egui::PointerButton::Primary) {
                        let d = resp.drag_delta();
                        self.picture_pan_by(d.x, d.y);
                    } else {
                        self.pic_drag = false;
                    }
                }
                // (closed as soon as the button goes down on the picture)
                let hand = if self.pic_drag || (pressed_on_picture && resp.is_pointer_button_down_on()) {
                    2
                } else if resp.hovered() && edge.is_none() && on_picture(resp.hover_pos()) {
                    1
                } else {
                    0
                };
                taskbar::set_hand(hand);

                // Drag anywhere else on the video (left button) → move the window
                if !self.pic_drag && resp.drag_started_by(egui::PointerButton::Primary) && !self.is_fullscreen && edge.is_none() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }

                let music = self.is_music();
                if !music {
                    self.scope.stop();
                }
                self.video_shown = false;
                // (only a picture drawn below is shown from its own texture: a
                // song's cover after a picture must not take the picture's place)
                PIC_FRAME.with(|p| p.set(PicFrame::Off));
                if !self.has_file {
                    self.draw_splash(ui, rect);
                } else if music {
                    self.draw_music(ui, rect);
                } else if self.render_ctx_initialized && self.url_load.is_none() {
                    // (While a link is opening: just black. See VIDEO_STALE for a
                    // new file.)
                    // (again here: a picture's size can become known during
                    // this frame, and its first view must already be the right one)
                    self.opening_view();
                    let frame = self.pic_frame(rect);
                    PIC_FRAME.with(|p| p.set(frame));
                    ui.painter().add(video_callback(rect));
                    self.video_shown = self.video_kind == VideoKind::Video;
                }
            });

        // ── Overlay: title bar + controls (fade in/out) ───────────────────────
        // (0 s fade while switching fullscreen on/off: the bars must not visibly fade out)
        let fade = if self.fs_settle.is_some() { 0.0 } else { 0.2 };
        let t = ctx.animate_bool_with_time(egui::Id::unique("overlay_vis"), self.show_controls, fade);
        let t_top = ctx.animate_bool_with_time(egui::Id::unique("overlay_top"), self.show_top, fade);
        if self.fs_settle.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        if t_top > 0.0 {
            draw_top_bar(self, ctx, t_top);
        }
        // (a right-click menu doesn't wait for the title bar to fade in)
        if t_top > 0.0 || self.menu_at.is_some() {
            draw_main_menu(self, ctx);
        } else {
            self.main_menu = false;
        }
        // The font list closed (or the menu with it): the font picked is shown again
        if !(self.main_menu && self.menu_sub.is_some_and(|(k, _)| k == "font")) {
            self.fonts.closed();
            self.font_list = Rect::NOTHING;
        }
        if self.is_picture() {
            // A picture: its tools in a pill, and arrows at the window's sides
            self.speed_menu = false;
            self.list_menu = None;
            if t > 0.0 {
                draw_picture_bar(self, ctx, t);
            }
            draw_picture_arrows(self, ctx);
        } else if t > 0.0 {
            draw_bottom_bar(self, ctx, t);
            draw_speed_menu(self, ctx);
        } else {
            self.speed_menu = false;
            self.list_menu = None;
        }
        // (also on the frames it was closed on: forgets where it was)
        draw_list_menu(self, ctx);
        glass::set_style(self.glass);

        // Right-click on the video, or on the title / control bars over it: the
        // main menu, where the button is let go (like Windows' own right-click
        // menus; holding it and moving first works too)
        let (r_down, r_up, at) = ctx.input(|i| {
            (
                i.pointer.button_pressed(egui::PointerButton::Secondary),
                i.pointer.button_released(egui::PointerButton::Secondary),
                i.pointer.latest_pos(),
            )
        });
        if r_down {
            // (only on a blank part: not on buttons, the seek bar, sliders, panels)
            self.right_press = self.right_click_menu && (self.blank_hover || self.blank_hover_prev);
        }
        if r_up && std::mem::take(&mut self.right_press) {
            if let Some(p) = at {
                self.main_menu = true;
                self.menu_at = Some(p);
                self.menu_sub = None;
                self.speed_menu = false;
                self.list_menu = None;
            }
        }

        // A click on the video itself (not on the bars, menus or panels) closes the
        // menu and the Picture & Sound / equalizer panels
        let on_video = ctx.input(|i| i.pointer.any_pressed().then(|| i.pointer.press_origin()).flatten())
            .and_then(|p| ctx.layer_id_at(p))
            .is_some_and(|l| l.order == egui::Order::Background);
        if on_video {
            self.main_menu = false;
            self.speed_menu = false;
            self.list_menu = None;
            self.adjust_ui.open = false;
            self.adjust_ui.eq_open = false;
            self.adjust_ui.online_open = false;
            self.url_box = None;
        }

        // Picture & sound panel and the equalizer
        let (before, before_norm) = (self.adjust.clone(), self.normalize);
        let hq_before = self.hq;
        let devices = self.audio_devices.clone();
        adjust::draw_panel(ctx, &mut self.adjust_ui, &mut self.adjust, &mut self.normalize, &mut self.hq, &devices, self.accent);
        if self.hq != hq_before {
            self.link.set("scale", if self.hq { HQ_SCALE } else { NORMAL_SCALE });
        }
        adjust::draw_eq(ctx, &mut self.adjust_ui, &mut self.adjust, self.accent);
        if self.adjust != before || self.normalize != before_norm {
            self.adjust_changed = std::time::Instant::now();
            self.apply_adjust_changes(&before, before_norm);
        }
        draw_shortcuts(self, ctx);
        draw_drop_overlay(self, ctx);
        // An archive with several kinds in it: which to play
        if let Some((path, kinds)) = &self.archive_choice {
            if let Some(i) = draw_archive_choice(ctx, path, kinds, self.accent) {
                if let Some((path, mut kinds)) = self.archive_choice.take() {
                    let files = kinds.swap_remove(i).1;
                    self.play_archive_files(&path, files);
                }
            }
        }

        // Online video settings panel, the Open URL box, and a link opening / failed
        let online_before = self.online;
        adjust::draw_online(ctx, &mut self.adjust_ui, &mut self.online, self.accent);
        self.draw_playlist(ctx);
        if self.online != online_before {
            self.apply_online(false);
        }
        // Save clip as…: its panel at the top
        if let Some(c) = self.clip.as_mut() {
            match adjust::draw_clip_panel(ctx, c, self.duration, self.time_pos, self.accent) {
                adjust::ClipAction::Save => self.ask_clip_folder(),
                adjust::ClipAction::Close => self.clip = None,
                adjust::ClipAction::None => {}
            }
        }
        if let Some(b) = self.url_box.as_mut() {
            match adjust::draw_url_box(ctx, b, self.accent) {
                adjust::UrlBoxAction::Open(text) => {
                    if let Some(url) = normalize_url(&text) {
                        self.open_url(&url);
                    }
                }
                adjust::UrlBoxAction::Cancel => self.url_box = None,
                adjust::UrlBoxAction::None => {}
            }
        }
        if self.has_file || self.link_error.is_some() || self.link_retry.is_some() {
            draw_link_status(self, ctx);
        }

        // The save card: with the title bar while saving; on its own for a few
        // seconds once it has saved (or failed), then it goes
        if let Some(job) = self.save.as_mut() {
            const NEWS_SECS: f32 = 8.0;
            let stage = job.stage();
            if matches!(stage, SaveStage::Done(_) | SaveStage::Failed(_)) && job.ended.is_none() {
                job.ended = Some(std::time::Instant::now());
            }
            let news = job.ended.map_or(0.0, |t0| ((NEWS_SECS - t0.elapsed().as_secs_f32()) / 0.4).clamp(0.0, 1.0));
            if job.ended.is_some() {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
            // (stays up the whole time it's saving, whatever the bars are doing)
            let alpha = if job.ended.is_some() { news } else { 1.0 };
            match adjust::draw_save_card(ctx, &job.title, &stage, job.progress_note(), alpha, self.accent) {
                // (closing it while it's saving cancels: see SaveJob's drop)
                adjust::SaveCardAction::Close => self.save = None,
                adjust::SaveCardAction::ShowInFolder => {
                    if let SaveStage::Done(path) = &stage {
                        show_in_folder(path);
                    }
                }
                adjust::SaveCardAction::None => {
                    if job.ended.is_some() && news <= 0.0 {
                        self.save = None;
                    }
                }
            }
        }

        // Resize cursor wins over any other cursor set this frame
        if let Some((_, icon)) = edge {
            ctx.set_cursor_icon(icon);
        }

        // Volume / seek pop-up (top left) for a moment after a change
        let osd_alpha = |t0: std::time::Instant| {
            let age = t0.elapsed().as_secs_f32();
            // (fully shown for 1.5 s, then fading out over 0.5 s)
            (age < 2.0).then(|| if age > 1.5 { 1.0 - (age - 1.5) / 0.5 } else { 1.0 })
        };
        if let Some(t0) = self.volume_osd {
            if let Some(alpha) = osd_alpha(t0) {
                draw_volume_osd(ctx, self.volume, self.muted, self.accent, alpha);
                ctx.request_repaint_after(std::time::Duration::from_millis(30));
            } else {
                self.volume_osd = None;
            }
        }
        if let Some((t0, kind)) = self.seek_osd {
            if let Some(alpha) = osd_alpha(t0) {
                let target = self.drag_frac.map_or(self.time_pos, |f| f as f64 * self.duration);
                // (a live stream's "length" is only what's been buffered: none shown)
                let length = if self.live { 0.0 } else { self.duration };
                draw_seek_osd(ctx, kind, target, length, self.accent, alpha);
                ctx.request_repaint_after(std::time::Duration::from_millis(30));
            } else {
                self.seek_osd = None;
            }
        }

        // Window border: the menu's "Accent color border" decides
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        let accent_border = self.border;
        if self.win11_frame {
            // Windows 11 draws it (with the rounded corners): accent colour while
            // active when the option is on; otherwise the usual grey, as on a window
            // with Windows' accent-border setting off; none in fullscreen
            let want = if self.is_fullscreen {
                taskbar::BORDER_NONE
            } else if accent_border && focused {
                let c = self.border_color;
                c.r() as u32 | (c.g() as u32) << 8 | (c.b() as u32) << 16
            } else if self.accent_borders {
                // Windows' own setting would colour it: ask for plain grey instead
                taskbar::BORDER_GREY
            } else {
                taskbar::BORDER_DEFAULT
            };
            if self.border_sent != Some(want) {
                taskbar::set_border_color(self.hwnd, want);
                self.border_sent = Some(want);
            }
        } else if accent_border && !self.is_fullscreen && !(self.hwnd != 0 && unsafe { IsZoomed(self.hwnd) != 0 }) {
            // Windows 10: our own 1 px line (Windows doesn't draw one for a window
            // without a standard frame); grey while another window is active
            let col = if focused { self.border_color } else { Color32::from_rgb(70, 70, 72) };
            let px = 1.0 / ctx.pixels_per_point(); // exactly one screen pixel
            ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("window_border")))
                .rect_stroke(screen.shrink(px / 2.0), 0.0, Stroke::new(px, col), egui::StrokeKind::Middle);
        }

        // Technical info overlay (Tab). It appears once mpv's details have arrived
        // (a moment after Tab), so it never shows up half filled, and fades in/out.
        let info_visible = self.show_info && self.has_file && !self.mpv_info.is_empty();
        let info_t = ctx.animate_bool_with_time(egui::Id::unique("info_fade"), info_visible, 0.12);
        if info_t > 0.0 {
            draw_info_overlay(ctx, &self.info_rows, info_t, !self.is_picture() && !self.is_music(), &self.current_file);
            if info_visible {
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }
        } else {
            ctx.data_mut(|d| d.remove::<f32>(egui::Id::unique("info_value_w")));
        }

        // Schedule a time-display refresh every ~250ms while playing.
        // mpv's update callback handles actual frame repaints — we only need
        // this slow tick for the seek-bar clock and the auto-hide timer.
        // A still picture (which mpv has "playing" for good) has no clock: once it's
        // up, only the hiding. Nor does the home screen.
        let still = self.is_picture()
            && !self.pic_animated
            && self.pic_since.elapsed().as_secs_f32() > 2.0
            && self.pic_size != (0.0, 0.0)
            && self.restarted_here();
        // (asked for, but not there yet: mpv is paused on a damaged one, and nothing
        // else would have the note about it drawn)
        let awaited = self.is_picture() && self.pic_size == (0.0, 0.0) && self.pic_since.elapsed().as_secs_f32() < 5.0;
        let wake = next_wake(still, self.is_playing && self.has_file, awaited, self.is_fullscreen && self.has_file, self.last_mouse_move.elapsed().as_secs_f32());
        if let Some(secs) = wake {
            ctx.request_repaint_after(std::time::Duration::from_secs_f32(secs));
        }
    }
}

/// A playlist entry's title tag and length, read on another thread: (which
/// playlist, entry, title, length)
type PlaylistFound = (u64, usize, Option<String>, Option<f64>);

/// White at alpha `a`, as egui 0.27's `Color32::from_white_alpha` made it: `a` was
/// taken as a linear amount of white, so the colour came out much brighter than
/// egui 0.37's (white 6/255 was grey 42; it is 6 now: a far fainter hover). The
/// player's shades were all tuned to the old one.
pub(crate) fn white_alpha(a: u8) -> egui::Color32 {
    let l = egui::ecolor::gamma_u8_from_linear_f32(a as f32 / 255.0);
    egui::Color32::from_rgba_premultiplied(l, l, l, a)
}

/// A colour at alpha `a`, as egui 0.27's `Color32::from_rgba_unmultiplied` made it
/// (blended in linear light: brighter than 0.37's; see `white_alpha`). Kept for
/// any new see-through colour, though nothing uses it right now.
#[allow(dead_code)]
pub(crate) fn rgba_unmultiplied(r: u8, g: u8, b: u8, a: u8) -> egui::Color32 {
    use egui::ecolor::{gamma_u8_from_linear_f32 as gamma, linear_f32_from_gamma_u8 as linear};
    match a {
        255 => egui::Color32::from_rgb(r, g, b),
        0 => egui::Color32::TRANSPARENT,
        _ => {
            let k = a as f32 / 255.0;
            egui::Color32::from_rgba_premultiplied(gamma(linear(r) * k), gamma(linear(g) * k), gamma(linear(b) * k), a)
        }
    }
}

/// This frame's mouse wheel, as egui 0.27 counted it (its `raw_scroll_delta`):
/// a notch is 50 points, unsmoothed, and with Ctrl held it's not scrolling but
/// zooming, so it doesn't count (with Shift it scrolls sideways).
pub(crate) fn raw_scroll(i: &egui::InputState) -> egui::Vec2 {
    let mut sum = egui::Vec2::ZERO;
    for e in &i.events {
        if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = e {
            if modifiers.ctrl || modifiers.command {
                continue;
            }
            let d = match unit {
                egui::MouseWheelUnit::Point => *delta,
                egui::MouseWheelUnit::Line => *delta * 50.0,
                egui::MouseWheelUnit::Page => *delta * i.viewport_rect().height(),
            };
            sum += if modifiers.shift { egui::vec2(d.x + d.y, 0.0) } else { d };
        }
    }
    sum
}

struct InputSnapshot {
    dropped: Vec<String>,
    space: bool, right: bool, left: bool, up: bool, down: bool,
    f: bool, d: bool, enter: bool, m: bool, n: bool, p: bool, info: bool, hw: bool, esc: bool, open: bool, rotate: bool, adjust: bool,
    /// L: the playlist panel (when a playlist is playing)
    playlist: bool,
    open_url: bool,
    save: bool,
    /// Save clip as… (Ctrl+Shift+S), and while setting one up: [ / ] set the
    /// start / end to now, Z zooms the seek bar in or out
    clip: bool,
    clip_start: bool,
    clip_end: bool,
    zoom: bool,
    /// The window came back to the front this frame, and whether Tab is held
    focus_back: bool,
    tab_down: bool,
    /// Text pasted with Ctrl+V this frame
    pasted: Option<String>,
    scroll_y: f32,
    pressed: bool,
    moved: bool, active: bool,
    pointer: Option<Pos2>,
}

impl InputSnapshot {
    /// While typing in the Open URL box, the keys are the text field's, not the
    /// player's (Esc still closes the box)
    fn keys_for_typing(&mut self) {
        self.space = false;
        self.right = false;
        self.left = false;
        self.up = false;
        self.down = false;
        self.f = false;
        self.d = false;
        self.enter = false;
        self.m = false;
        self.n = false;
        self.p = false;
        self.info = false;
        self.hw = false;
        self.open = false;
        self.rotate = false;
        self.adjust = false;
        self.playlist = false;
        self.open_url = false;
        self.save = false;
        self.clip = false;
        self.clip_start = false;
        self.clip_end = false;
        self.zoom = false;
        self.pasted = None;
    }
}

// ── Fonts: Golos Text (built in), then Segoe UI / egui's defaults as fallback ─
/// Which Windows icon font supplies the minimize / maximize / close glyphs
#[derive(Clone, Copy, PartialEq)]
enum CaptionFont {
    /// Segoe Fluent Icons (Windows 11)
    Fluent,
    /// Segoe MDL2 Assets (Windows 10)
    Mdl2,
    /// Neither found: draw the glyphs with lines
    None,
}

/// The fonts, read from disk (and the registry, for where Segoe Fluent Icons
/// is), with the font picked in the menu. Done on another thread at startup,
/// see main.
fn read_fonts() -> (egui::FontDefinitions, CaptionFont, fonts::StartFonts) {
    let mut fonts = egui::FontDefinitions::default();

    // The exact icon font Windows draws its own title-bar buttons with
    // (Segoe Fluent Icons comes with Windows 11, and can be installed on Windows
    // 10, often just for the one user, which puts it in that user's own font
    // folder rather than Windows' one: found through the registry)
    let mut caption = CaptionFont::None;
    let fluent = fluent_icons_paths();
    let mdl2 = [std::path::PathBuf::from(r"C:\Windows\Fonts\segmdl2.ttf")];
    let candidates = fluent.iter().map(|p| (p, CaptionFont::Fluent)).chain(mdl2.iter().map(|p| (p, CaptionFont::Mdl2)));
    for (path, kind) in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert("caption".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
            caption = kind;
            break;
        }
    }

    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts.font_data.insert("segoe".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
            fam.insert(0, "segoe".into());
        }
    }
    // Emoji and symbols in titles and file names (🟢, ★, ✓, …): Windows' own emoji
    // and symbol fonts, after Segoe UI. (egui draws text in one colour, so emoji
    // come out as white shapes rather than in colour; egui's built-in emoji font is
    // too old for newer ones, which were drawn blank.)
    let mut at = 1;
    for (name, path) in [("segoe_emoji", r"C:\Windows\Fonts\seguiemj.ttf"), ("segoe_symbol", r"C:\Windows\Fonts\seguisym.ttf")] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(name.into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
            if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
                let i = at.min(fam.len());
                fam.insert(i, name.into());
                at = i + 1;
            }
        }
    }

    // Golos Text (built into the .exe, see fonts.rs) is the player's font unless
    // another is picked, and the fallback for letters a picked one lacks. Segoe
    // UI stays behind it for characters Golos doesn't have. (The "semibold" and
    // "caption" families are put together in fonts::FontState::definitions.)
    fonts.font_data.insert("golos".into(), std::sync::Arc::new(egui::FontData::from_static(fonts::GOLOS)));
    fonts.font_data.insert("golos_sb".into(), std::sync::Arc::new(egui::FontData::from_static(fonts::GOLOS_SB)));
    if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
        fam.insert(0, "golos".into());
    }
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\seguisb.ttf") {
        fonts.font_data.insert("segoe_sb".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
    }
    (fonts, caption, fonts::read_start())
}

/// What `main` has read before the window opens, handed to the player so
/// nothing is read twice: the settings, the window's last place, the files on
/// the command line, and the fonts and Explorer's answer about the first of those files
/// (both on other threads meanwhile)
struct Startup {
    settings: Settings,
    window: Option<WinState>,
    files: Vec<String>,
    fonts: std::thread::JoinHandle<(egui::FontDefinitions, CaptionFont, fonts::StartFonts)>,
    asking: Option<(String, taskbar::Asking)>,
}

/// Where mpv is, for the seek bar to follow (see `bar_time`)
#[derive(Clone, Copy, Default)]
struct Playhead {
    /// The time now: mpv's last word on it, and what has gone by since, while it plays
    at: f64,
    /// It really plays
    playing: bool,
    /// It did at the last redraw as well
    went_on: bool,
    paused: bool,
    /// Paused, but on its way to the next picture (F)
    stepping: bool,
    /// It's at its end
    ended: bool,
    /// It starts over at its end
    repeats: bool,
    /// How long each picture is up (0: a song). mpv's time is that of the picture that's
    /// up, so the real one is up to this much further on.
    picture: f64,
    /// The file's length (0: not known, or a live stream)
    length: f64,
}

/// The seek bar still has the last bit to go: its file is at its end, `left` seconds
/// before the length it gives (sound and picture hardly ever fill that to the last
/// moment). Not with more than a second to go: then the length was wrong.
fn nearly_through(left: f64) -> bool {
    left > 0.0 && left < 1.0
}

/// The time the seek bar shows, `step` seconds of playing after it was `shown`. In a clip
/// of three seconds a tenth of a second is a visible stretch of the bar, so it only ever
/// runs: up to twice as fast while it's behind mpv (it always is at the start: a clip's
/// first picture is often a little way in, and it's a moment until mpv says it plays),
/// half as fast while it's ahead, evenly while it's where mpv can be; and at the end it
/// goes on to the file's full length. (By time, not by redraws: the same on any screen.)
fn bar_time(shown: f64, step: f64, m: Playhead) -> f64 {
    const NEAR: f64 = 0.5;
    const CATCHES_UP_IN: f64 = 0.2;
    let left = m.length - shown;
    if m.ended {
        return if nearly_through(left) { (shown + step).min(m.length) } else if left == 0.0 { shown } else { m.at };
    }
    // (starting over: to the end first, unless mpv is well on its way by then, and then on
    // from the very start)
    let near = NEAR.min(m.length / 2.0);
    if m.repeats && !m.paused && m.at < near && shown > m.at + near && left < 1.0 {
        let wait = !m.playing || left > 0.0 && m.at < 0.3;
        return if wait { (shown + step).min(m.length) } else { 0.0 };
    }
    // (F while it plays: not back to the picture that's up first)
    if m.stepping && m.at < shown && shown - m.at < near {
        return shown;
    }
    if m.paused || (m.at - shown).abs() > NEAR {
        return m.at;
    }
    // (only just noticed that it plays: the time since the last redraw wasn't playing)
    if !m.went_on {
        return shown;
    }
    let on = shown + step;
    let off = if on < m.at { m.at - on } else { (m.at + m.picture - on).min(0.0) };
    on + (off * (step / CATCHES_UP_IN).min(1.0)).clamp(-step / 2.0, step)
}

/// The player was sent to another place, or another file: the seek bar waits there until
/// mpv plays (or, paused, shows the picture) from there
#[derive(Clone, Copy)]
struct Jump {
    /// Where to (None: a file being opened, or roughly there while dragging)
    to: Option<f64>,
    since: std::time::Instant,
    /// How many times playback had (re)started by then (see PLAYBACK_RESTARTS)
    restarts: u64,
    /// For so long at least (seconds)
    least: f64,
}

impl Jump {
    fn new(to: Option<f64>) -> Self {
        let restarts = mpv_link::PLAYBACK_RESTARTS.load(std::sync::atomic::Ordering::Relaxed);
        Jump { to, since: std::time::Instant::now(), restarts, least: 0.0 }
    }

    /// mpv is there: playback has started again since, near where it was sent. (Or after
    /// 3 seconds, whatever happens.)
    fn arrived(&self, snap: &mpv_link::Snapshot, now: std::time::Instant, speed: f64) -> bool {
        let waited = now.saturating_duration_since(self.since).as_secs_f64();
        let near = self.to.is_none_or(|to| (snap.time_pos - to).abs() < 1.5 + waited * speed);
        waited > 3.0 || waited >= self.least && snap.restarts > self.restarts && near
    }
}

/// A step to the next or previous picture
#[derive(Clone, Copy)]
struct Step {
    /// Back: how many times playback had (re)started by then. (Back is a jump for mpv, which
    /// says when it's there; on is playing for a moment, see `Snapshot::stepping`.)
    back_from: Option<u64>,
    since: std::time::Instant,
}

impl Step {
    /// `snap` is of the new place. (Or after 3 seconds: there's none before the first picture.)
    fn done(&self, snap: &mpv_link::Snapshot, now: std::time::Instant) -> bool {
        // (a reading being made just as the key was pressed can still miss it)
        let settled = self.since + std::time::Duration::from_millis(50);
        let there = match self.back_from {
            Some(restarts) => snap.restarts > restarts,
            None => now > settled && !snap.stepping && snap.taken.is_some_and(|t| t > self.since),
        };
        there || now.saturating_duration_since(self.since).as_secs_f64() > 3.0
    }
}

// ── Window edge resizing ──────────────────────────────────────────────────────
/// Which resize edge/corner (if any) the pointer is on, with its cursor icon
fn hit_edge(p: Pos2, screen: Rect) -> Option<(egui::viewport::ResizeDirection, egui::CursorIcon)> {
    use egui::viewport::ResizeDirection as D;
    use egui::CursorIcon as C;
    const EDGE: f32 = RESIZE_EDGE;
    const CORNER: f32 = 14.0;

    let (dl, dr) = (p.x - screen.left(), screen.right() - p.x);
    let (dt, db) = (p.y - screen.top(), screen.bottom() - p.y);

    // Over the minimize / maximize / close buttons only a thin strip along the edge
    // resizes, so the buttons stay easy to hit
    if p.y < WIN_BTN_H && p.x > screen.right() - WIN_BTN_W * 3.0 {
        if dt < BTN_EDGE && dr < CORNER {
            return Some((D::NorthEast, C::ResizeNeSw));
        }
        if dt < BTN_EDGE {
            return Some((D::North, C::ResizeVertical));
        }
        return None;
    }

    if dl < CORNER && dt < CORNER { return Some((D::NorthWest, C::ResizeNwSe)); }
    if dr < CORNER && dt < CORNER { return Some((D::NorthEast, C::ResizeNeSw)); }
    if dl < CORNER && db < CORNER { return Some((D::SouthWest, C::ResizeNeSw)); }
    if dr < CORNER && db < CORNER { return Some((D::SouthEast, C::ResizeNwSe)); }
    if dl < EDGE { return Some((D::West,  C::ResizeHorizontal)); }
    if dr < EDGE { return Some((D::East,  C::ResizeHorizontal)); }
    if dt < EDGE { return Some((D::North, C::ResizeVertical)); }
    if db < EDGE { return Some((D::South, C::ResizeVertical)); }
    None
}

/// Send mpv a filter chain ("vf" or "af") if it differs from the `last` one sent
/// (or `force`), and remember it
fn send_chain(link: &MpvLink, which: &str, chain: Option<String>, last: &mut Option<String>, force: bool) {
    if force || chain != *last {
        match &chain {
            Some(c) => link.command(which, &["set", c]),
            None => link.command(which, &["clr", ""]),
        }
        *last = chain;
    }
}

/// The JPEG a converted wallpaper is saved as. In the settings folder: Windows
/// keeps going back to the file (e.g. when the screen size changes), so not
/// somewhere temporary. Two names used in turn, so Windows never sees the file
/// it's showing change under the same name; the other is deleted once set.
fn wallpaper_path() -> Option<PathBuf> {
    let dir = settings_dir()?;
    let _ = std::fs::create_dir_all(&dir);
    let first = dir.join("wallpaper-1.jpg");
    Some(if first.is_file() { dir.join("wallpaper-2.jpg") } else { first })
}

// ── Windows accent colour ─────────────────────────────────────────────────────
/// Where Segoe Fluent Icons may be: the registry's font lists (all users', then
/// this user's: any entry named "Segoe Fluent Icons…", as installing it by hand
/// names it "Segoe Fluent Icons Regular (TrueType)", in a file of its own name),
/// then the usual places and file names
fn fluent_icons_paths() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let windows_fonts = PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into())).join("Fonts");
    let user_fonts = std::env::var("LOCALAPPDATA").ok().map(|l| PathBuf::from(l).join(r"Microsoft\Windows\Fonts"));
    let mut out = Vec::new();
    const FONTS_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts";
    // HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER
    for root in [0x8000_0002_u32, 0x8000_0001_u32] {
        for (name, file) in reg_strings(root, FONTS_KEY) {
            if name.to_lowercase().starts_with("segoe fluent icons") {
                let p = PathBuf::from(&file);
                // (a bare file name is in Windows' font folder)
                out.push(if p.is_absolute() { p } else { windows_fonts.join(p) });
            }
        }
    }
    for file in ["SegoeIcons.ttf", "Segoe Fluent Icons.ttf"] {
        out.push(windows_fonts.join(file));
        if let Some(u) = &user_fonts {
            out.push(u.join(file));
        }
    }
    out
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegOpenKeyExW(hkey: isize, sub_key: *const u16, options: u32, sam: u32, result: *mut isize) -> i32;
    fn RegEnumValueW(
        hkey: isize,
        index: u32,
        name: *mut u16,
        name_len: *mut u32,
        reserved: *mut u32,
        value_type: *mut u32,
        data: *mut u8,
        data_len: *mut u32,
    ) -> i32;
    fn RegCloseKey(hkey: isize) -> i32;
}

/// Every text value (name, text) under a registry key (`root`:
/// HKEY_LOCAL_MACHINE 0x80000002 or HKEY_CURRENT_USER 0x80000001)
fn reg_strings(root: u32, sub_key: &str) -> Vec<(String, String)> {
    let key = wide(sub_key);
    let mut h: isize = 0;
    // KEY_READ = 0x20019
    if unsafe { RegOpenKeyExW(root as i32 as isize, key.as_ptr(), 0, 0x20019, &mut h) } != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut name = vec![0u16; 512];
    let mut data = vec![0u8; 2048];
    for index in 0..4096 {
        let mut name_len = name.len() as u32;
        let mut data_len = data.len() as u32;
        let mut kind = 0u32;
        let rc = unsafe {
            RegEnumValueW(h, index, name.as_mut_ptr(), &mut name_len, std::ptr::null_mut(), &mut kind, data.as_mut_ptr(), &mut data_len)
        };
        if rc == 259 {
            break; // ERROR_NO_MORE_ITEMS
        }
        // (REG_SZ 1 / REG_EXPAND_SZ 2 only; a value too long for the buffers is skipped)
        if rc != 0 || !(kind == 1 || kind == 2) {
            continue;
        }
        let text: Vec<u16> = data[..data_len as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
        out.push((String::from_utf16_lossy(&name[..name_len as usize]), String::from_utf16_lossy(&text)));
    }
    unsafe {
        RegCloseKey(h);
    }
    out
}

fn reg_dword(sub_key: &str, value: &str) -> Option<u32> {
    let (key, val) = (wide(sub_key), wide(value));
    let mut data: u32 = 0;
    let mut len: u32 = 4;
    // HKEY_CURRENT_USER = 0x80000001 (sign-extended to pointer size); RRF_RT_REG_DWORD = 0x10
    let rc = unsafe {
        RegGetValueW(
            0x8000_0001_u32 as i32 as isize,
            key.as_ptr(),
            val.as_ptr(),
            0x10,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut std::ffi::c_void,
            &mut len,
        )
    };
    (rc == 0).then_some(data)
}

/// The accent colour the controls use (seek and volume bars, switches, selected
/// items): halfway between Windows' calm title-bar accent (the window border's
/// colour) and a fully vivid version of it, so it stands out on the dark control
/// bar without glaring.
fn system_accent(border: Color32) -> Color32 {
    let c = border;
    let (h, s, v) = rgb_to_hsv(c.r() as f32 / 255.0, c.g() as f32 / 255.0, c.b() as f32 / 255.0);
    // The vivid end: more saturated, near full brightness (genuinely grey accents stay grey)
    let s_vivid = if s < 0.12 { s } else { (s * 1.25).clamp(0.65, 1.0) };
    let v_vivid = v.max(0.96);
    let (r, g, b) = hsv_to_rgb(h, (s + s_vivid) / 2.0, (v + v_vivid) / 2.0);
    Color32::from_rgb((r * 255.0).round() as u8, (g * 255.0).round() as u8, (b * 255.0).round() as u8)
}

/// Windows' "Show accent colour on title bars and window borders" (Settings →
/// Personalisation → Colours)
fn accent_borders_on() -> bool {
    reg_dword(r"Software\Microsoft\Windows\DWM", "ColorPrevalence") == Some(1)
}

/// The window border colour: Windows' title-bar accent (what Explorer's title bar
/// shows), lifted slightly the way Windows draws its own 1 px borders.
fn border_accent() -> Color32 {
    const ACCENT_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent";
    let abgr = reg_dword(ACCENT_KEY, "AccentColorMenu")
        .or_else(|| reg_dword(r"Software\Microsoft\Windows\DWM", "AccentColor"));
    let Some(v) = abgr else { return Color32::from_rgb(0, 95, 184) };
    let ch = |c: u32| ((c & 0xFF) as f32 * 0.9 + 223.0 * 0.1).round() as u8;
    Color32::from_rgb(ch(v), ch(v >> 8), ch(v >> 16))
}

/// h in 0..360, s and v in 0..1
fn rgb_to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if max == 0.0 { 0.0 } else { d / max }, max)
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 % 6 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (r + m, g + m, b + m)
}

fn fmt_time(secs: f64) -> String {
    let s = if secs.is_finite() && secs > 0.0 { secs as u64 } else { 0 };
    let (h, m, s) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// Load libmpv's DLL from the player's folder. If it can't be loaded, say why in
/// a message box and return false (the player then closes).
fn libmpv_loads() -> bool {
    let name = option_env!("MPV_DLL_NAME").unwrap_or("libmpv-2.dll");
    if unsafe { LoadLibraryW(wide(name).as_ptr()) } != 0 {
        return true;
    }
    let there = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join(name)))
        .is_some_and(|p| p.is_file());
    let text = if there {
        format!(
            "{name} is in the player's folder but Windows couldn't load it. It may be damaged, \
             or be a build for a different kind of PC.\n\nDownload the player again, and keep \
             {name} in the same folder as RustMediaPlayer.exe."
        )
    } else {
        format!(
            "{name} is missing.\n\nRust Media Player plays videos with libmpv, which comes as \
             {name} in the same download as the player. Put it back in the same folder as \
             RustMediaPlayer.exe and start the player again."
        )
    };
    let (text, title) = (wide(&text), wide("Rust Media Player"));
    unsafe { MessageBoxW(0, text.as_ptr(), title.as_ptr(), 0x10 /* MB_ICONERROR */) };
    false
}

fn main() -> eframe::Result<()> {
    // If anything ever panics, say so instead of vanishing silently. (No log file:
    // the message box says what happened, and nothing about what was playing is
    // left on disk.)
    std::panic::set_hook(Box::new(|info| {
        if visualizer::is_guarded() {
            return; // (a damaged song: caught, and only that song can't be read)
        }
        let msg = format!("{info}");
        let text = wide(&format!("Rust Media Player hit an error and has to close:\n\n{msg}"));
        let title = wide("Rust Media Player");
        unsafe { MessageBoxW(0, text.as_ptr(), title.as_ptr(), 0x10 /* MB_ICONERROR */); }
        // (closed as it says, whichever thread it was: not going on half dead)
        terminate_now()
    }));

    // Single window: if the player is already running, hand it the file (it plays
    // it in place of the current one) and leave. (First: a file double-clicked
    // in Explorer while the player is open gets to it sooner, without this copy
    // loading libmpv for nothing.)
    let arg_files = files_given(std::env::args_os().skip(1));
    // (unless multiple windows are allowed in the menu)
    let settings = load_settings();
    // (some may be left over: the running player got stuck in between)
    let Some(arg_files) = taskbar::forward_to_running_instance(arg_files, !settings.multi) else { return Ok(()) };
    // The current folder is the one of the file double-clicked: it couldn't be renamed,
    // nor its USB stick taken out, until the player closed. (The files' paths are whole
    // ones by now.) The player's own folder is in use as it is.
    if let Some(own) = std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        let _ = std::env::set_current_dir(own);
    }
    // Is the file one of several selected in Explorer? Asked while the window is made
    // (see `open_first_arrival`): asked only then, the file waited 40 ms for the answer.
    let asking = arg_files.first().filter(|f| !is_url(f)).map(|f| (f.clone(), taskbar::ask_explorer(vec![f.clone()])));
    // The fonts (a few MB from Windows' font folder) are read on another thread,
    // while libmpv loads and the window is made, rather than one after the other
    let fonts = std::thread::Builder::new().name("fonts".into()).spawn(read_fonts).expect("a thread for the fonts");

    // libmpv is delay-loaded (see build.rs): load it now, before anything uses it,
    // so a missing DLL gets a clear message rather than a crash
    if !libmpv_loads() {
        return Ok(());
    }
    // Anything the player starts (yt-dlp and the Deno it runs, ffmpeg; also
    // mpv's own yt-dlp runs) ends when the player does, however it closes
    taskbar::end_children_with_player();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("RustMediaPlayer")
        .with_inner_size([960.0, 540.0])
        .with_min_inner_size([480.0, 300.0])
        // We draw our own title bar and window buttons
        .with_decorations(false)
        .with_drag_and_drop(true);
    // Reopen where (and how big) the window was last time
    let window = load_window_state(start_kind(&arg_files));
    if let Some(w) = window {
        viewport = viewport
            .with_inner_size([w.w.max(480.0), w.h.max(300.0)])
            .with_position([w.x, w.y]);
        // (maximized last time: see `start_place`; asking winit to start the
        // window maximized doesn't work while it's hidden)
    }
    if settings.on_top {
        viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnTop);
    }
    // Window / taskbar icon
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "Rust Media Player",
        options,
        Box::new(move |cc| Ok(Box::new(FluentMediaPlayer::new(cc, Startup { settings, window, files: arg_files, fonts, asking })))),
    )
}

/// (tests that use the current folder, one at a time)
#[cfg(test)]
pub(crate) static TEST_FOLDER: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use eframe::egui;
    use super::files::look_at;
    use super::{bar_time, denoise_suits, files_given, just_ended, next_wake, mpv_link, picture_options, read_ahead, still_wake, wants_loop, zoom_after, Latest, Playhead, Step};

    /// Each picture of a video playing has the window drawn once, not egui's usual twice
    /// (the second waits for the screen as well, and the next picture came too late); and
    /// one that comes while the window is being drawn isn't forgotten
    #[test]
    fn a_picture_of_a_video_is_one_redraw() {
        use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
        let redraws = |video_plays: bool, during: bool| {
            let ctx = egui::Context::default();
            let asked = std::sync::Arc::new(AtomicU32::new(0));
            let a = asked.clone();
            ctx.set_request_repaint_callback(move |i| {
                if i.delay < std::time::Duration::from_millis(1) {
                    a.fetch_add(1, SeqCst);
                }
            });
            // (the player also asks for a redraw a quarter of a second later, each time)
            let draw = |news: bool| {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    if news {
                        super::redraw_for_mpv(ui.ctx(), video_plays);
                    }
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                });
                out.textures_delta.clear();
            };
            (0..5).for_each(|_| draw(false));
            asked.store(0, SeqCst);
            if during {
                draw(true);
            } else {
                super::redraw_for_mpv(&ctx, video_plays);
            }
            let mut n = 0;
            while asked.swap(0, SeqCst) > 0 && n < 9 {
                draw(false);
                n += 1;
            }
            n
        };
        assert_eq!((redraws(true, false), redraws(true, true)), (1, 1), "playing");
        assert_eq!((redraws(false, false), redraws(false, true)), (2, 2), "a picture, or paused: some things only show on the second");
    }

    /// A JPEG is never repeated (see `wants_loop`); a GIF or WebP always is
    #[test]
    fn what_is_repeated() {
        for (file, repeat, playlist, want) in [
            ("a.jpg", true, false, false),
            ("a.JPEG", true, false, false),
            ("a.gif", false, true, true),
            ("a.webp", false, false, true),
            ("a.mp4", true, false, true),
            ("a.mp4", false, false, false),
            ("a.mp4", true, true, false),
        ] {
            assert_eq!(wants_loop(&look_at(file), repeat, playlist), want, "{file} {repeat} {playlist}");
        }
    }

    /// Denoise is for videos up to 1080p, not pictures
    #[test]
    fn denoise_is_for_videos() {
        assert!(denoise_suits(false, 1920 * 1080));
        assert!(!denoise_suits(false, 3840 * 2160));
        assert!(!denoise_suits(false, 0));
        assert!(!denoise_suits(true, 1224 * 439));
    }

    /// A still picture wakes the player to hide the mouse and the bars, then not at all
    #[test]
    fn a_still_picture_is_left_alone() {
        let (mut idle, mut woken) = (0.0, Vec::new());
        while let Some(secs) = still_wake(idle) {
            idle += secs;
            woken.push(idle);
        }
        assert!(matches!(woken[..], [mouse, bars] if mouse > super::CURSOR_AFTER && mouse < 2.1 && bars > super::HIDE_AFTER && bars < 2.6), "{woken:?}");
    }

    /// Paused in full screen, the player still wakes to hide the mouse, then rests
    #[test]
    fn the_mouse_hides_when_paused_in_full_screen() {
        assert!(next_wake(false, false, false, true, 0.1).is_some_and(|s| s > 1.8 && s < 2.1));
        assert_eq!(next_wake(false, false, false, true, 5.0), None);
        // Paused in a window everything stays up: nothing to wake for
        assert_eq!(next_wake(false, false, false, false, 0.1), None);
        assert_eq!(next_wake(false, true, false, true, 0.1), Some(0.25));
        assert_eq!(next_wake(true, true, false, false, 5.0), None);
    }

    /// While a picture asked for hasn't shown yet, the player keeps looking: mpv is
    /// paused on a damaged one, and the note saying so was never drawn
    #[test]
    fn a_picture_that_hasnt_shown_is_waited_for() {
        assert_eq!(next_wake(false, false, true, false, 5.0), Some(0.25));
        assert_eq!(next_wake(false, false, true, true, 5.0), Some(0.25));
    }

    /// A small picture opens at its own size; one step from there is 10 %, whatever
    /// its size
    #[test]
    fn a_small_picture_zooms_in_small_steps() {
        for (w, h) in [(16.0, 16.0), (64.0, 64.0), (128.0, 128.0), (400.0, 300.0)] {
            let fit = (1920.0_f64 / w).min(1080.0 / h);
            let own = -fit.log2();
            let shown = |zoom: f64| (fit * zoom.exp2() * 100.0).round();
            assert_eq!(shown(zoom_after(own, 1.0, fit)), 110.0, "{w} x {h} in");
            assert_eq!(shown(zoom_after(own, -1.0, fit)), 91.0, "{w} x {h} out");
        }
        // A photo: down to an eighth of the window, up to 32 times its own size
        assert_eq!(zoom_after(0.0, -100.0, 0.25), -3.0);
        assert_eq!(zoom_after(0.0, 100.0, 0.25), 7.0);
    }

    /// Each file's end counts once, also when the next one ends straight after it
    #[test]
    fn each_file_ends_once() {
        let mut seen = String::new();
        let mut ends = |file: &str, ended: bool| just_ended(&mut seen, file, ended);
        assert!(!ends("a", false));
        assert!(ends("a", true));
        assert!(!ends("a", true));
        assert!(ends("b", true));
        // (played again)
        assert!(!ends("b", false));
        assert!(ends("b", true));
    }

    /// What's read about a file counts only while it's the file last asked about
    #[test]
    fn a_slow_answer_doesnt_replace_a_newer_one() {
        let slot = Latest::new();
        let first = slot.ask();
        let second = slot.ask();
        second("the song playing");
        first("the song skipped");
        assert_eq!(slot.get().1, Some("the song playing"));
    }

    /// A file on disk is read a good few seconds ahead. (The real mpv, on 40 s of
    /// silence.)
    #[test]
    fn a_file_is_read_seconds_ahead() {
        let bytes: u32 = 48_000 * 4 * 40;
        let mut wav = b"RIFF".to_vec();
        wav.extend((bytes + 36).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0\x80\xBB\0\0\0\xEE\x02\0\x04\0\x10\0data");
        wav.extend(bytes.to_le_bytes());
        wav.resize(wav.len() + bytes as usize, 0);
        let file = std::env::temp_dir().join(format!("rmp-test-{}.wav", std::process::id()));
        std::fs::write(&file, wav).unwrap();
        let m = libmpv2::Mpv::with_initializer(|init| {
            for (k, v) in [("vo", "null"), ("ao", "null"), ("load-scripts", "no"), ("pause", "yes")] {
                init.set_property(k, v)?;
            }
            Ok(())
        })
        .unwrap();
        for (k, v) in read_ahead(false) {
            m.set_property(k, v).unwrap();
        }
        m.command("loadfile", &[&file.to_string_lossy()]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let ahead = m.get_property::<f64>("demuxer-cache-duration").unwrap_or(0.0);
        assert!((7.0..12.0).contains(&ahead), "{ahead} s ahead");
        let _ = std::fs::remove_file(&file);
    }

    /// A short path ("film.mp4") is made a full one: a player already running has
    /// another folder of its own
    #[test]
    fn a_short_path_is_made_whole() {
        let given = |a: &str| files_given([a.into()].into_iter());
        let _cwd = crate::TEST_FOLDER.lock().unwrap_or_else(|e| e.into_inner());
        let here = std::env::current_dir().unwrap().join("Cargo.toml");
        assert_eq!(given("Cargo.toml"), [here.to_string_lossy()]);
        assert_eq!(given(&here.to_string_lossy()), [here.to_string_lossy()]);
        assert_eq!(given("https://example.com/a.mp4"), ["https://example.com/a.mp4"]);
        assert!(given("no such file.mp4").is_empty());
    }

    /// The release build must be able to catch a panic (see visualizer::guarded): a
    /// damaged song would close the player
    #[test]
    fn a_panic_can_be_caught_in_the_release_build() {
        let settings = include_str!("../Cargo.toml");
        assert!(!settings.lines().any(|l| l.starts_with("panic") && l.contains("abort")));
    }

    /// mpv's first look at a file is skipped for pictures, but not for ones that may
    /// move: it finds out how many frames they have
    #[test]
    fn only_moving_pictures_are_looked_through_first() {
        let dir = std::env::temp_dir().join(format!("rmp-options-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let looks = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            !picture_options(&look_at(&p.to_string_lossy())).contains("demuxer-lavf-probe-info=no")
        };
        // (a PNG: its header, and after it `more`)
        let png = |more: &[&[u8; 4]]| {
            let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0crc_".to_vec();
            for kind in more {
                b.extend([0, 0, 0, 0]);
                b.extend(*kind);
                b.extend(b"crc_");
            }
            b
        };
        assert!(!looks("a.jpg", b"\xFF\xD8\xFF\xE0"));
        assert!(!looks("a.gif", b"GIF89a"));
        assert!(!looks("a.bmp", b"BM"));
        assert!(!looks("a.png", &png(&[b"gAMA", b"IDAT"])));
        assert!(looks("b.png", &png(&[b"acTL", b"IDAT"])));
        assert!(looks("c.png", &png(&[b"gAMA"]))); // (can't tell)
        assert!(!looks("a.webp", b"RIFF\x20\0\0\0WEBPVP8 \x0a\0\0\0"));
        assert!(!looks("b.webp", b"RIFF\x20\0\0\0WEBPVP8X\x0a\0\0\0\x10\0\0\0\0\0\0\0\0\0"));
        assert!(looks("c.webp", b"RIFF\x20\0\0\0WEBPVP8X\x0a\0\0\0\x12\0\0\0\0\0\0\0\0\0"));
        assert!(!picture_options(&look_at("archive://C%3A/a.zip|/a.png")).contains("probe-info"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The seek bar drawn `hz` times a second for a clip of `fps` pictures a second, the
    /// first of them at `first`: mpv plays from `late` seconds after the first redraw on
    /// until it's at `stops` (its own idea of the end), and is asked ten times a second.
    /// Gives the time shown at each redraw, and mpv's real one.
    fn a_clip_played(hz: f64, fps: f64, first: f64, late: f64, stops: f64, length: f64, repeats: bool) -> Vec<(f64, f64)> {
        let dt = 1.0 / hz;
        let (mut shown, mut on, mut out) = (0.0, false, Vec::new());
        // (what mpv last said, when)
        let (mut said, mut said_at) = (Playhead::default(), -1.0);
        let round = stops - first + 0.1; // (a tenth of a second to start over)
        for i in 0..(hz * 6.0) as usize {
            let t = i as f64 * dt;
            let real = |t: f64| {
                let mut run = t - late;
                if repeats && run > 0.0 {
                    run %= round;
                }
                (run >= 0.0, first + run.max(0.0))
            };
            let (going, now) = real(t);
            if t - said_at >= 0.1 {
                let up = first + ((now - first) * fps + 1e-6).floor() / fps; // (the picture that's up)
                said = match (going, now < stops) {
                    (true, true) => Playhead { at: up, playing: true, ..Playhead::default() },
                    (true, false) if repeats => Playhead::default(),
                    (true, false) => Playhead { at: stops, ended: true, ..Playhead::default() },
                    _ => Playhead::default(),
                };
                said_at = t;
            }
            let at = if said.playing { said.at + t - said_at } else { said.at };
            let went_on = said.playing && on;
            on = said.playing;
            // (held to the file's length, as the player does)
            shown = bar_time(shown, dt, Playhead { at, went_on, repeats, picture: 1.0 / fps, length, ..said }).min(length);
            out.push((shown, now));
        }
        out
    }

    /// A clip of a few seconds: every bit of time is a stretch of the bar one can see. It
    /// sets off from the start and catches up with mpv, with no jump, on any screen
    #[test]
    fn the_seek_bar_sets_off_without_a_jump() {
        // (Kyle's: the first picture at 0.11 s, and noticed a little late)
        for (hz, first) in [(60.0, 0.114), (144.0, 0.114), (500.0, 0.114), (144.0, 0.0), (144.0, 0.3)] {
            let bar = a_clip_played(hz, 30.0, first, 0.15, 3.9, 4.0, false);
            for (i, w) in bar.windows(2).enumerate() {
                let went = (w[1].0 - w[0].0) * hz;
                assert!((-1e-9..=2.01).contains(&went), "{hz} Hz, redraw {i}: {went} times as fast");
            }
            for (shown, real) in &bar[hz as usize..(hz * 3.0) as usize] {
                assert!((shown - real).abs() < 0.04, "{hz} Hz: {shown} while at {real}");
            }
        }
    }

    /// mpv's time goes in steps, a picture at a time: the bar runs evenly all the same
    /// (it went up to three times as fast for a moment, at 500 Hz)
    #[test]
    fn the_seek_bar_runs_evenly() {
        for hz in [60.0, 144.0, 500.0] {
            for fps in [23.976, 25.0, 30.0, 59.94] {
                let bar = a_clip_played(hz, fps, 0.0, 0.05, 3.9, 4.0, false);
                for w in bar[(hz * 1.5) as usize..(hz * 3.5) as usize].windows(2) {
                    let went = (w[1].0 - w[0].0) * hz;
                    assert!((went - 1.0).abs() < 0.15, "{hz} Hz, {fps} fps: {went} times as fast");
                }
            }
        }
    }

    /// The sound goes on after the last picture, and the file's own length is a little
    /// longer still: the bar goes on to its very end, at the same pace
    #[test]
    fn the_seek_bar_gets_to_the_end() {
        let bar = a_clip_played(144.0, 30.0, 0.0, 0.05, 2.467, 2.621, false);
        assert_eq!(bar.last().unwrap().0, 2.621);
        for w in bar[200..].windows(2) {
            let went = (w[1].0 - w[0].0) * 144.0;
            assert!((-1e-9..=1.1).contains(&went), "{went} times as fast");
        }
        // (a file that stops long before the end it was to have: where it stopped)
        let bar = a_clip_played(144.0, 30.0, 0.0, 0.05, 2.0, 60.0, false);
        assert_eq!(bar.last().unwrap().0, 2.0);
    }

    /// On repeat: to the very end, though mpv has started over by then, and on from the
    /// very start
    #[test]
    fn the_seek_bar_goes_round() {
        // (6 seconds of it; also a clip of half a second)
        for (first, stops, length, times) in [(0.114, 3.9, 4.0, 1), (0.0, 3.8, 4.0, 1), (0.0, 0.45, 0.5, 10)] {
            let bar = a_clip_played(144.0, 30.0, first, 0.05, stops, length, true);
            let mut rounds = 0;
            for w in bar.windows(2) {
                let went = (w[1].0 - w[0].0) * 144.0;
                if went < -1e-9 {
                    rounds += 1;
                    assert_eq!((w[0].0, w[1].0), (length, 0.0));
                } else {
                    assert!(went <= 2.01, "{went} times as fast");
                }
            }
            assert_eq!(rounds, times);
        }
    }

    /// Sent somewhere, the bar waits there until mpv plays from there, and not on the
    /// word of a reading from before (a short clip's old place is never far from the new)
    #[test]
    fn the_seek_bar_waits_for_a_jump() {
        use super::{mpv_link::Snapshot, Jump};
        let start = std::time::Instant::now();
        let after = |secs: f64| start + std::time::Duration::from_secs_f64(secs);
        let mpv = |restarts, time_pos| Snapshot { restarts, time_pos, ..Default::default() };
        let jump = Jump { to: Some(1.0), since: start, restarts: 7, least: 0.0 };
        assert!(!jump.arrived(&mpv(7, 2.0), after(0.1), 1.0));
        assert!(jump.arrived(&mpv(8, 1.0), after(0.1), 1.0));
        // (started again for something else: not there yet)
        assert!(!jump.arrived(&mpv(8, 60.0), after(0.1), 1.0));
        // (it never gets there: not for ever)
        assert!(jump.arrived(&mpv(7, 60.0), after(3.1), 1.0));
        // A file being opened: wherever it starts
        let opened = Jump { to: None, ..jump };
        assert!(!opened.arrived(&mpv(7, 0.0), after(0.1), 1.0));
        assert!(opened.arrived(&mpv(8, 60.0), after(0.1), 1.0));
        // Dragging along the bar: the drag's own time for a moment
        let dragged = Jump { least: 0.4, ..opened };
        assert!(!dragged.arrived(&mpv(8, 60.0), after(0.1), 1.0));
        assert!(dragged.arrived(&mpv(8, 60.0), after(0.5), 1.0));
    }

    /// After F or D the player looks again until the new place has been read
    #[test]
    fn a_step_is_looked_out_for() {
        let since = std::time::Instant::now();
        let after = |ms: u64| since + std::time::Duration::from_millis(ms);
        let read = |ms: u64, stepping: bool, restarts: u64| mpv_link::Snapshot { taken: Some(after(ms)), stepping, restarts, ..Default::default() };
        let on = Step { back_from: None, since };
        assert!(!on.done(&read(0, false, 7), after(60)), "read before the key was pressed");
        assert!(!on.done(&read(2, false, 7), after(5)), "read as it was pressed");
        assert!(!on.done(&read(60, true, 7), after(70)), "still on its way");
        assert!(on.done(&read(60, false, 7), after(70)));
        let back = Step { back_from: Some(7), since };
        assert!(!back.done(&read(60, false, 7), after(70)));
        assert!(back.done(&read(60, false, 8), after(70)));
        assert!(back.done(&read(2900, false, 7), after(3100)), "for ever, at the first picture");
    }

    #[test]
    fn the_seek_bar_is_where_mpv_is() {
        // Paused: exactly at the picture that's up
        let paused = Playhead { at: 1.5, paused: true, length: 4.0, picture: 0.033, ..Playhead::default() };
        assert_eq!(bar_time(1.53, 0.007, paused), 1.5);
        // F while it plays: not back to the picture that's up, only on to the next one
        let step = Playhead { stepping: true, ..paused };
        assert_eq!(bar_time(1.53, 0.007, step), 1.53);
        assert_eq!(bar_time(1.53, 0.007, Playhead { at: 1.533, ..step }), 1.533);
        assert_eq!(bar_time(3.9, 0.007, Playhead { at: 0.0, ..step }), 0.0); // (round to the start)
        // Not paused, but not playing yet: it waits
        assert_eq!(bar_time(0.0, 0.25, Playhead { at: 0.114, length: 4.0, ..Playhead::default() }), 0.0);
        // Somewhere else altogether: straight there
        let far = Playhead { at: 60.0, playing: true, went_on: true, length: 90.0, ..Playhead::default() };
        assert_eq!(bar_time(10.0, 0.007, far), 60.0);
        assert_eq!(bar_time(10.0, 0.007, Playhead { playing: false, ..far }), 60.0);
        // Hardly ever drawn (the bar hidden): not past it
        let near = Playhead { at: 10.3, ..far };
        assert!((bar_time(10.0, 0.25, near) - 10.3).abs() < 0.01);
        // A live stream has no end to go to
        assert_eq!(bar_time(9.9, 0.007, Playhead { at: 10.0, ended: true, ..Playhead::default() }), 10.0);
    }
}
