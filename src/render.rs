//! mpv's drawing for the main picture: its render API, called directly. (libmpv2 has
//! the same, which the thumbnails use, but not `take`.)

use libmpv2::{Mpv, MpvInitializer};
use std::ffi::{c_char, c_int, c_void, CStr};

type GetProc = extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;

unsafe extern "C" {
    fn mpv_render_context_create(ctx: *mut *mut c_void, mpv: *mut c_void, params: *mut Param) -> c_int;
    fn mpv_render_context_set_update_callback(ctx: *mut c_void, callback: extern "C" fn(*mut c_void), data: *mut c_void);
    fn mpv_render_context_update(ctx: *mut c_void) -> u64;
    fn mpv_render_context_render(ctx: *mut c_void, params: *mut Param) -> c_int;
    fn mpv_render_context_get_info(ctx: *mut c_void, param: Param) -> c_int;
}

/// One setting of a call: a list of them ends with kind 0
#[repr(C)]
struct Param {
    kind: c_int,
    data: *mut c_void,
}

impl Param {
    const END: Param = Param { kind: 0, data: std::ptr::null_mut() };

    fn new<T>(kind: c_int, data: &mut T) -> Self {
        Param { kind, data: (data as *mut T).cast() }
    }
}

const API_TYPE: c_int = 1;
const OPENGL_INIT: c_int = 2;
const OPENGL_FBO: c_int = 3;
const FLIP_Y: c_int = 4;
const NEXT_FRAME_INFO: c_int = 11;
const SKIP_RENDERING: c_int = 13;
/// `mpv_render_context_update`: there's a new frame
const UPDATE_FRAME: u64 = 1;
/// What the next frame is: what was shown last, wanted once more
const FRAME_REDRAW: u64 = 2;

/// `mpv_render_frame_info`
#[repr(C)]
#[derive(Default)]
struct FrameInfo {
    flags: u64,
    target_time: i64,
}

#[repr(C)]
struct OpenGlInit {
    get_proc: GetProc,
    data: *mut c_void,
}

#[repr(C)]
struct OpenGlFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    format: c_int,
}

extern "C" fn get_proc(_: *mut c_void, name: *const c_char) -> *mut c_void {
    let name = unsafe { CStr::from_ptr(name) };
    crate::gl_proc_address(&std::ptr::null_mut(), &name.to_string_lossy())
}

extern "C" fn updated<F: Fn() + Send + 'static>(data: *mut c_void) {
    unsafe { (*data.cast::<F>())() };
}

/// Used on the window's thread only, with its OpenGL current. Never freed: it lives as
/// long as the process (see `terminate_now`), and so does what it calls on an update.
pub struct Renderer {
    ctx: *mut c_void,
}

impl Renderer {
    /// None: mpv can't draw with this OpenGL
    pub fn new(mpv: &Mpv) -> Option<Self> {
        let mut ctx = std::ptr::null_mut();
        let mut init = OpenGlInit { get_proc, data: std::ptr::null_mut() };
        let mut params = [
            Param { kind: API_TYPE, data: c"opengl".as_ptr().cast_mut().cast() },
            Param::new(OPENGL_INIT, &mut init),
            Param::END,
        ];
        let err = unsafe { mpv_render_context_create(&mut ctx, mpv.ctx.as_ptr().cast(), params.as_mut_ptr()) };
        (err >= 0 && !ctx.is_null()).then_some(Renderer { ctx })
    }

    /// Call `f` (on a thread of mpv's) whenever there may be something new to draw
    pub fn on_update<F: Fn() + Send + 'static>(&self, f: F) {
        unsafe { mpv_render_context_set_update_callback(self.ctx, updated::<F>, Box::into_raw(Box::new(f)).cast()) };
    }

    /// Whether mpv has a new frame (its docs ask for this after every update)
    pub fn new_frame(&self) -> bool {
        unsafe { mpv_render_context_update(self.ctx) & UPDATE_FRAME != 0 }
    }

    /// Whether the new frame is only what mpv showed last, to be drawn again (something about
    /// the picture was changed, or its video is being closed). To be asked before it's drawn.
    pub fn again(&self) -> bool {
        let mut info = FrameInfo::default();
        let got = unsafe { mpv_render_context_get_info(self.ctx, Param::new(NEXT_FRAME_INFO, &mut info)) };
        got >= 0 && info.flags & FRAME_REDRAW != 0
    }

    /// Draw the newest frame into `fbo` (0: the window), upright
    pub fn draw(&self, fbo: i32, w: i32, h: i32) {
        let mut target = OpenGlFbo { fbo, w, h, format: 0 };
        let mut flip: c_int = 1;
        self.render(&mut [Param::new(OPENGL_FBO, &mut target), Param::new(FLIP_Y, &mut flip), Param::END]);
    }

    /// Take the new frame without drawing it: mpv goes on as if it had been, and it's
    /// what the next `draw` draws
    pub fn take(&self) {
        let mut skip: c_int = 1;
        self.render(&mut [Param::new(SKIP_RENDERING, &mut skip), Param::END]);
    }

    fn render(&self, params: &mut [Param]) {
        unsafe { mpv_render_context_render(self.ctx, params.as_mut_ptr()) };
    }
}

/// The dither pattern 32 x 32 instead of 64 x 64. mpv works it out in its first drawing:
/// 15 ms (1 for this size), long enough for a video to drop a picture at its start. It
/// looks the same (measured on a gentle dark 10-bit ramp: as close to the true shades).
pub fn small_dither(init: &MpvInitializer) {
    let _ = init.set_property("dither-size-fruit", "5");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// mpv takes the smaller pattern under that name (a name it doesn't know is refused
    /// without a word), and still dithers
    #[test]
    fn the_dither_pattern_is_small() {
        let m = Mpv::with_initializer(|init| {
            small_dither(&init);
            Ok(())
        })
        .unwrap();
        let get = |name| m.get_property::<String>(name).unwrap();
        assert_eq!((get("dither-size-fruit"), get("dither"), get("dither-depth")), ("5".into(), "fruit".into(), "auto".into()));
    }

    /// The real mpv, drawing into memory. (Never closed: with a renderer still there mpv
    /// ends the whole process.)
    fn in_memory() -> (Arc<Mutex<Mpv>>, Renderer) {
        let m = Mpv::with_initializer(|init| {
            for (k, v) in [("vo", "libmpv"), ("ao", "null"), ("load-scripts", "no"), ("ytdl", "no"), ("idle", "yes")] {
                init.set_property(k, v)?;
            }
            Ok(())
        })
        .unwrap();
        let mut ctx = std::ptr::null_mut();
        let mut params = [Param { kind: API_TYPE, data: c"sw".as_ptr().cast_mut().cast() }, Param::END];
        assert!(unsafe { mpv_render_context_create(&mut ctx, m.ctx.as_ptr().cast(), params.as_mut_ptr()) } >= 0);
        let m = Arc::new(Mutex::new(m));
        std::mem::forget(m.clone());
        (m, Renderer { ctx })
    }

    /// mpv only says how big a picture is once it's been picked up. That's waited for, so
    /// it's drawn in the same redraw, not the one after. (The real mpv.)
    #[test]
    fn a_picture_picked_up_is_known_by_its_size() {
        use crate::mpv_link::{MpvLink, RESTART};
        // (48 x 32, grey, uncompressed)
        let mut bmp = b"BM\x36\x12\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x30\0\0\0\x20\0\0\0\x01\0\x18\0".to_vec();
        bmp.resize(54, 0);
        bmp.resize(54 + 48 * 3 * 32, 0x80);
        let file = std::env::temp_dir().join(format!("rmp-pick-{}.bmp", std::process::id()));
        std::fs::write(&file, bmp).unwrap();
        let path = file.to_string_lossy().into_owned();
        let (m, r) = in_memory();
        let link = MpvLink::start(m);
        // (more than once: after the first time it has been said about this very file before.
        // Not every time: the other tests' mpvs are heard here too, and end the wait.)
        let known = (0..5).filter(|_| {
            RESTART.lock().unwrap().1 = 0;
            link.command("loadfile", &[&path, "replace", "-1", crate::picture_options(&crate::files::look_at(&path))]);
            let since = std::time::Instant::now();
            while !crate::pick_up(&r) {
                assert!(since.elapsed().as_secs() < 5, "it never came");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            *RESTART.lock().unwrap() == (path.clone(), 48, 32, 0)
        });
        assert!(known.count() >= 3);
        let _ = std::fs::remove_file(&file);
    }

    /// Waiting for mpv to say that a picture is showing ends once it says so of any (going
    /// through quickly, it can be the one before), and isn't for long if it never does
    #[test]
    fn a_picture_is_not_waited_for_in_vain() {
        use crate::mpv_link::{wait_till_told, PLAYBACK_RESTARTS};
        let told = PLAYBACK_RESTARTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let since = std::time::Instant::now();
        wait_till_told(told);
        assert!(since.elapsed().as_millis() < 10);
        wait_till_told(u64::MAX);
        assert!((15..100).contains(&since.elapsed().as_millis()));
    }

    /// The previous video's last picture, which mpv wants drawn again as it closes that one,
    /// can be told from the new one's first. (The real mpv, drawing into memory.)
    #[test]
    fn a_new_picture_is_told_from_an_old_one() {
        const SW_SIZE: c_int = 17;
        const SW_FORMAT: c_int = 18;
        const SW_STRIDE: c_int = 19;
        const SW_POINTER: c_int = 20;
        let (m, r) = in_memory();
        let m = m.lock().unwrap();
        // Whether each picture drawn in the next moment is red (or blue), and `again`
        let watch = || {
            let mut seen = Vec::new();
            let since = std::time::Instant::now();
            while since.elapsed() < std::time::Duration::from_millis(500) {
                if r.new_frame() {
                    let again = r.again();
                    let (mut size, mut stride, mut px) = ([16 as c_int, 16], 64_usize, [0_u8; 16 * 64]);
                    r.render(&mut [
                        Param::new(SW_SIZE, &mut size),
                        Param { kind: SW_FORMAT, data: c"rgb0".as_ptr().cast_mut().cast() },
                        Param::new(SW_STRIDE, &mut stride),
                        Param::new(SW_POINTER, &mut px),
                        Param::END,
                    ]);
                    seen.push((px[8 * 64 + 32] > 100, again));
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            seen
        };
        m.command("loadfile", &["av://lavfi:color=red:s=64x64:r=30"]).unwrap();
        assert_eq!(watch().first(), Some(&(true, false)), "its first picture is a new one");
        for (file, red) in [("av://lavfi:color=blue:s=64x64:r=30", false), ("av://lavfi:color=red:s=64x64:r=30", true)] {
            m.command("loadfile", &[file]).unwrap();
            let seen = watch();
            let first = seen.iter().position(|(r, _)| *r == red).expect("it shows");
            // (one more of the old video may have been on its way)
            assert!(seen[..first].iter().skip(1).all(|(_, again)| *again), "{seen:?}");
            assert!(!seen[first].1, "{seen:?}");
        }
    }
}
