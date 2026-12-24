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
const SKIP_RENDERING: c_int = 13;
/// `mpv_render_context_update`: there's a new frame
const UPDATE_FRAME: u64 = 1;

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
}
