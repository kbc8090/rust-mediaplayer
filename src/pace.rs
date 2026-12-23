//! Smooth motion with two screens of different refresh rates: drawing in step
//! with the screen the window is on.
//!
//! Smooth motion needs one drawing per refresh of that screen. Normally the
//! graphics driver holds each drawing until a refresh ("vsync"), but with two
//! screens it keeps to one of them wherever the window is: on Kyle's 60 Hz TV the
//! player was still drawing at his monitor's 144 (Dec 2026), and mpv, told 60,
//! ran ahead and corrected itself all the time (jitter; "late" and "mistimed"
//! climbing together). So there, while smooth motion is active, the driver's
//! waiting is switched off and the player waits for that screen's own refresh,
//! which Windows can report for any one screen.
//!
//! Not used otherwise: with smooth motion off, or on the screen the driver keeps
//! to anyway, nothing here runs.

use eframe::{egui, egui_glow, glow};
use glow::HasContext as _;
use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

/// A screen's name as Windows gives it (`\\.\DISPLAY2`)
pub type Device = [u16; 32];

#[repr(C)]
struct OpenAdapter {
    device: Device,
    adapter: u32,
    luid: [u32; 2],
    source: u32,
}

#[repr(C)]
struct WaitForRefresh {
    adapter: u32,
    device: u32,
    source: u32,
}

#[cfg_attr(windows, link(name = "gdi32", kind = "raw-dylib"))]
unsafe extern "system" {
    fn D3DKMTOpenAdapterFromGdiDisplayName(open: *mut OpenAdapter) -> i32;
    fn D3DKMTWaitForVerticalBlankEvent(wait: *const WaitForRefresh) -> i32;
    fn D3DKMTCloseAdapter(adapter: *const u32) -> i32;
}

/// Waits in a row that must fail before giving up on a screen (about a third of a
/// second at 60 Hz, when a sleeping screen answers at once; a second if it doesn't)
const GIVE_UP: u32 = 20;

/// Waits for one screen's refreshes, on a thread of its own: should the screen be
/// asleep or unplugged, Windows may not answer, and the window mustn't hang on it.
/// The thread only does anything when asked, once per drawing.
struct Pacer {
    device: Device,
    period: Duration,
    ask: Sender<u64>,
    answer: Receiver<(u64, bool)>,
    asked: u64,
    last: Option<Instant>,
    failed: u32,
}

thread_local! {
    // (all on the window's thread: the drawing callbacks run there too)
    static PACER: RefCell<Option<Pacer>> = const { RefCell::new(None) };
    /// The driver's own waiting is switched off
    static UNSYNCED: Cell<bool> = const { Cell::new(false) };
    static BROKEN: Cell<bool> = const { Cell::new(false) };
}

/// From the next drawing on, draw in step with this screen
pub fn start(device: Device, hz: f64) {
    let period = Duration::from_secs_f64(1.0 / hz.clamp(10.0, 1000.0));
    PACER.with_borrow_mut(|p| {
        if p.as_ref().is_some_and(|p| p.device == device && p.period == period) {
            return;
        }
        let (ask, asks) = std::sync::mpsc::channel();
        let (answers, answer) = std::sync::mpsc::channel();
        let started = std::thread::Builder::new()
            .name("screen refresh".into())
            .spawn(move || answer_refreshes(device, asks, answers));
        BROKEN.set(started.is_err());
        *p = started.is_ok().then_some(Pacer { device, period, ask, answer, asked: 0, last: None, failed: 0 });
    });
}

/// Back to the driver's own waiting
pub fn stop() {
    PACER.set(None);
    BROKEN.set(false);
}

/// True once if the screen's refreshes can't be waited for after all
pub fn take_broken() -> bool {
    BROKEN.replace(false)
}

/// Add this frame's wait, after everything else drawn, if there's one to do
pub fn add_wait(ctx: &egui::Context) {
    if PACER.with_borrow(|p| p.is_none()) && !UNSYNCED.get() {
        return;
    }
    let layer = egui::LayerId::new(egui::Order::Debug, egui::Id::unique("pace"));
    ctx.layer_painter(layer).add(egui::PaintCallback {
        rect: ctx.viewport_rect(),
        callback: std::sync::Arc::new(egui_glow::CallbackFn::new(|_, painter| before_showing(painter.gl()))),
    });
}

/// The frame is drawn and shown right after this: wait for the screen's refresh
fn before_showing(gl: &glow::Context) {
    PACER.with_borrow_mut(|p| {
        let on = p.is_some();
        if on != UNSYNCED.get() {
            let done = driver_waits(!on);
            UNSYNCED.set(on && done);
            if on && !done {
                BROKEN.set(true);
                *p = None;
            }
        }
        if let Some(p) = p.as_mut() {
            // (the graphics card gets on with the drawing meanwhile)
            unsafe { gl.flush() };
            p.wait();
            if p.failed >= GIVE_UP {
                BROKEN.set(true);
            }
        }
    });
}

/// Whether the driver holds each drawing until a refresh (of the screen it picks)
fn driver_waits(on: bool) -> bool {
    let f = crate::gl_proc_address(&std::ptr::null_mut(), "wglSwapIntervalEXT");
    if f.is_null() {
        return false;
    }
    let set: unsafe extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(f) };
    unsafe { set(on as i32) != 0 }
}

impl Pacer {
    fn wait(&mut self) {
        self.asked += 1;
        let limit = Instant::now() + self.period * 3;
        let ok = self.ask.send(self.asked).is_ok()
            && loop {
                match self.answer.recv_timeout(limit.saturating_duration_since(Instant::now())) {
                    // (an answer to an earlier drawing's wait, given up on)
                    Ok((n, _)) if n != self.asked => {}
                    Ok((_, ok)) => break ok,
                    Err(_) => break false,
                }
            };
        // A sleeping screen can answer at once, every time: no refresh follows
        // another that closely (one can seem to, when this one was noticed late)
        let since = self.last.map(|t| t.elapsed());
        if ok && since.is_none_or(|s| s > self.period / 2) {
            self.failed = 0;
        } else {
            self.failed += 1;
            // (never drawing as fast as it can go: nothing else holds it back now)
            if self.failed >= 3 {
                std::thread::sleep(self.period.saturating_sub(since.unwrap_or_default()));
            }
        }
        self.last = Some(Instant::now());
    }
}

/// The thread: each time it's asked, wait for the screen's next refresh and say so
fn answer_refreshes(device: Device, asks: Receiver<u64>, answers: Sender<(u64, bool)>) {
    let mut a = OpenAdapter { device, adapter: 0, luid: [0; 2], source: 0 };
    let open = unsafe { D3DKMTOpenAdapterFromGdiDisplayName(&mut a) } == 0;
    let wait = WaitForRefresh { adapter: a.adapter, device: 0, source: a.source };
    while let Ok(mut n) = asks.recv() {
        while let Ok(later) = asks.try_recv() {
            n = later;
        }
        let ok = open && unsafe { D3DKMTWaitForVerticalBlankEvent(&wait) } == 0;
        if answers.send((n, ok)).is_err() {
            break;
        }
    }
    if open {
        unsafe { D3DKMTCloseAdapter(&a.adapter) };
    }
}
