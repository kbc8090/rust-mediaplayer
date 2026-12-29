//! The controls over the video: top and bottom bars, their buttons and hand-drawn icons, tooltips,
//! the seek and volume bars, and the volume / seek pop-ups.

use super::*;

// ── Small drawing helpers ─────────────────────────────────────────────────────
pub(crate) fn black(alpha: u8, t: f32) -> Color32 {
    Color32::from_black_alpha((alpha as f32 * t) as u8)
}

/// Darkest shade (fraction of black) behind the top bar, at the top edge
const TOP_SHADE: f32 = 0.30;
/// Darkest shade behind the bottom bar, at the bottom edge
const BOTTOM_SHADE: f32 = 175.0 / 255.0;

/// A shade over the video that fades out along a smooth curve rather than a
/// straight line: `alpha` of black at one edge (the top if `dark_at_top`, else the
/// bottom), easing to nothing at the other. A straight fade stops abruptly, and on
/// bright video the eye sees that stop as the edge of a grey band.
pub(crate) fn eased_shade(p: &egui::Painter, rect: Rect, alpha: f32, dark_at_top: bool) {
    const STEPS: u32 = 16;
    let mut m = egui::Mesh::default();
    for i in 0..=STEPS {
        let s = i as f32 / STEPS as f32; // 0 at the dark edge
        let fade = 1.0 - s * s * (3.0 - 2.0 * s); // smoothstep, reversed
        let c = Color32::from_black_alpha((alpha * fade * 255.0).round() as u8);
        let y = if dark_at_top { rect.top() + s * rect.height() } else { rect.bottom() - s * rect.height() };
        m.colored_vertex(pos2(rect.left(), y), c);
        m.colored_vertex(pos2(rect.right(), y), c);
        if i > 0 {
            let k = i * 2;
            m.add_triangle(k - 2, k - 1, k + 1);
            m.add_triangle(k - 2, k + 1, k);
        }
    }
    p.add(egui::Shape::mesh(m));
}

/// Polyline given as offsets from a centre point
pub(crate) fn poly(p: &egui::Painter, c: Pos2, pts: &[(f32, f32)], col: Color32, w: f32) {
    let v: Vec<Pos2> = pts.iter().map(|&(x, y)| pos2(c.x + x, c.y + y)).collect();
    p.add(egui::Shape::line(v, Stroke::new(w, col)));
}

/// Click target (one full step wide, so neighbours never overlap) with a faint
/// rounded hover highlight (8 px radius). Draw the icon afterwards.
pub(crate) fn hit(ui: &mut egui::Ui, centre: Pos2, id: &str, tip: &str, t: f32) -> egui::Response {
    hit_at(ui, centre, id, tip, t, true)
}

/// The title of the chapter at `secs` (None if the video has no chapters, or
/// `secs` is before the first one)
pub(crate) fn chapter_at(chapters: &[(f64, String)], secs: f64) -> Option<&str> {
    chapters.iter().rev().find(|(start, _)| *start <= secs + 0.01).map(|(_, t)| t.as_str())
}

/// One line of text cut to `width` with "…"
pub(crate) fn elide(p: &egui::Painter, text: &str, font: FontId, color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping { max_width: width.max(10.0), max_rows: 1, break_anywhere: true, overflow_character: Some('\u{2026}') };
    p.layout_job(job)
}

/// The space a chapter title's box has beside its text (both sides together)
const CHAPTER_PAD: f32 = 18.0;

/// A chapter title in a box like a tooltip, `w` wide at `left`, its bottom at
/// `bottom`: up to two centred lines, wrapped at words, then cut with "…"
fn chapter_box(p: &egui::Painter, title: &str, left: f32, w: f32, bottom: f32, t: f32) {
    let col = TIP_TEXT.gamma_multiply(t);
    let room = (w - CHAPTER_PAD).max(10.0);
    let mut job = egui::text::LayoutJob::simple(title.to_owned(), FontId::proportional(12.5), col, room);
    job.wrap = egui::text::TextWrapping { max_width: room, max_rows: 2, break_anywhere: false, overflow_character: Some('\u{2026}') };
    job.halign = egui::Align::Center;
    let g = p.layout_job(job);
    let r = Rect::from_min_max(pos2(left, bottom - g.size().y - 10.0), pos2(left + w, bottom));
    tip_frame(p, r, t);
    // (centred rows are laid out around x = 0)
    p.galley(pos2(r.center().x, r.top() + 5.0), g, col);
}

/// A button that's greyed out: does nothing, but is still a button (so a
/// right-click on it doesn't count as the blank bar)
pub(crate) fn inert(ui: &mut egui::Ui, centre: Pos2, id: &str) {
    // (Sense drags too, like the real buttons: egui finds the topmost widget for
    // clicks and for drags separately, and with clicks only, the bar behind still
    // counted as hovered for drags, which made a right-click here open the menu.)
    let _ = ui.interact(Rect::from_center_size(centre, vec2(BTN_STEP, 34.0)), ui.scope_id().with(id), Sense::click_and_drag());
}

/// `hit` with the tooltip above (`above`) or below the button
pub(crate) fn hit_at(ui: &mut egui::Ui, centre: Pos2, id: &str, tip: &str, t: f32, above: bool) -> egui::Response {
    hit_area(ui, centre, Rect::from_center_size(centre, vec2(BTN_STEP, 34.0)), id, tip, t, above)
}

/// `hit_at` answering anywhere in `area` (the button itself still drawn at `centre`)
pub(crate) fn hit_area(ui: &mut egui::Ui, centre: Pos2, area: Rect, id: &str, tip: &str, t: f32, above: bool) -> egui::Response {
    hit_box(ui, Rect::from_center_size(centre, vec2(BTN_BOX, BTN_BOX)), area, id, tip, t, above)
}

/// `hit_area` for a button of any size: `button` is what lights up
pub(crate) fn hit_box(ui: &mut egui::Ui, button: Rect, area: Rect, id: &str, tip: &str, t: f32, above: bool) -> egui::Response {
    let r = ui.interact(
        area,
        ui.scope_id().with(id),
        // drags starting on a button must not move the window (see the window buttons)
        Sense::click_and_drag(),
    );
    let pressed = adjust::pressed(&r);
    if r.hovered() || pressed {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        // hover, and a little brighter while the mouse button is held on it
        let a = if pressed { 13.0 } else { 6.0 };
        ui.painter().rect_filled(button, 8.0, crate::white_alpha((a * t) as u8));
    }
    hover_tooltip(ui.ctx(), &r, button, tip, above);
    r
}

// ── Tooltips ──────────────────────────────────────────────────────────────────
/// Show `text` near `anchor` once the pointer has rested on `resp` for a moment.
/// Placed above (bottom controls) or below (window buttons) from the start, instead
/// of egui's default of trying below the pointer and flipping when it doesn't fit.
pub(crate) fn hover_tooltip(ctx: &egui::Context, resp: &egui::Response, anchor: Rect, text: &str, above: bool) {
    const DELAY: f64 = 0.5;
    let key = resp.id.with("tip_since");
    if !resp.hovered() {
        ctx.data_mut(|d| d.remove::<f64>(key));
        return;
    }
    if resp.is_pointer_button_down_on() {
        // Clicked: no tooltip until the pointer leaves and comes back (like Windows)
        ctx.data_mut(|d| d.insert_temp(key, f64::INFINITY));
        return;
    }
    let now = ctx.input(|i| i.time);
    let since = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(key, || now));
    if !since.is_finite() {
        return;
    }
    let age = now - since;
    if age < DELAY {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(DELAY - age));
        return;
    }
    let alpha = ((age - DELAY) / 0.12).min(1.0) as f32; // quick fade-in
    if alpha < 1.0 {
        ctx.request_repaint();
    }
    draw_tooltip(ctx, anchor, text, above, alpha);
}

/// Windows 11-style dark tooltip: near-opaque dark grey, hairline border,
/// small corner radius and a faint shadow.
pub(crate) fn draw_tooltip(ctx: &egui::Context, anchor: Rect, text: &str, above: bool, alpha: f32) {
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("rmp_tooltip")));
    let galley = p.layout_no_wrap(
        text.to_owned(),
        FontId::proportional(12.5),
        Color32::from_rgb(235, 235, 235).gamma_multiply(alpha),
    );
    let pad = vec2(9.0, 5.0);
    let size = galley.size() + pad * 2.0;
    let screen = ctx.viewport_rect();
    let x = (anchor.center().x - size.x / 2.0)
        .min(screen.right() - 6.0 - size.x)
        .max(screen.left() + 6.0)
        .round();
    let y = if above { anchor.top() - 6.0 - size.y } else { anchor.bottom() + 6.0 }.round();
    let rect = Rect::from_min_size(pos2(x, y), size);
    tip_frame(&p, rect, alpha);
    p.galley(rect.min + pad, galley, Color32::WHITE);
}

/// The tooltip look, frosted glass when that's on in the menu: button tips, and
/// the seek bar's time and chapter boxes
pub(crate) fn tip_frame(p: &egui::Painter, rect: Rect, alpha: f32) {
    glass_box(p, rect, TIP_R, alpha);
}

/// The tooltips' frosted box, shadow and hairline edge, with corners of radius `r`
fn glass_box(p: &egui::Painter, rect: Rect, r: f32, alpha: f32) {
    glass::shadow(p, rect, r, alpha * 0.6);
    glass::fill(p, rect, r, glass::MENU_BG.gamma_multiply(0.96), alpha);
    let edge = glass::edge(glass::BORDER);
    p.rect_stroke(rect.shrink(0.5), r, Stroke::new(1.0_f32, edge.gamma_multiply(alpha)), egui::StrokeKind::Middle);
}

/// Corner radius of tooltips and the time / chapter boxes, and of the seek-bar
/// thumbnail so they all match
const TIP_R: f32 = 5.0;
const THUMB_R: f32 = TIP_R;

/// Text colour of tooltips (and the time / chapter boxes)
const TIP_TEXT: Color32 = Color32::from_rgb(235, 235, 235);

// ── Icons (drawn with shapes so they never depend on font coverage) ───────────
pub(crate) const SW: f32 = 1.35;

/// Overall scale of the control-row icons
pub(crate) const K: f32 = 0.92;

/// Like `poly`, with the offsets scaled by the icon scale `K`
pub(crate) fn kpoly(p: &egui::Painter, c: Pos2, pts: &[(f32, f32)], col: Color32, w: f32) {
    let v: Vec<Pos2> = pts.iter().map(|&(x, y)| pos2(c.x + x * K, c.y + y * K)).collect();
    p.add(egui::Shape::line(v, Stroke::new(w, col)));
}

pub(crate) fn kclosed(p: &egui::Painter, c: Pos2, pts: &[(f32, f32)], col: Color32, w: f32) {
    let v: Vec<Pos2> = pts.iter().map(|&(x, y)| pos2(c.x + x * K, c.y + y * K)).collect();
    p.add(egui::Shape::closed_line(v, Stroke::new(w, col)));
}

/// How round the solid play / pause / previous / next icons' corners are (icon units)
const ROUND: f32 = 2.08;

/// A polygon's outline with its corners rounded (radius `r` in icon units, or
/// less on short sides), as points around it: each corner a short curve.
/// Points on top of each other (play's tip, see icon_play_pause) count once.
fn rounded_outline(pts: &[(f32, f32)], r: f32) -> Vec<(f32, f32)> {
    rounded_outline_each(pts, &vec![r; pts.len()])
}

/// rounded_outline, each corner with its own radius
fn rounded_outline_each(pts: &[(f32, f32)], radii: &[f32]) -> Vec<(f32, f32)> {
    let mut v: Vec<(f32, f32)> = Vec::new();
    let mut rs: Vec<f32> = Vec::new();
    for (&q, &r) in pts.iter().zip(radii) {
        if v.last().is_none_or(|l: &(f32, f32)| (l.0 - q.0).hypot(l.1 - q.1) > 0.05) {
            v.push(q);
            rs.push(r);
        }
    }
    if v.len() > 1 && (v[0].0 - v[v.len() - 1].0).hypot(v[0].1 - v[v.len() - 1].1) <= 0.05 {
        v.pop();
        rs.pop();
    }
    let n = v.len();
    if n < 3 {
        return v;
    }
    let mut out = Vec::with_capacity(n * 7);
    for i in 0..n {
        let (a, b, d) = (v[(i + n - 1) % n], v[i], v[(i + 1) % n]);
        let (l1, l2) = ((a.0 - b.0).hypot(a.1 - b.1), (d.0 - b.0).hypot(d.1 - b.1));
        let rr = rs[i].min(l1 * 0.45).min(l2 * 0.45);
        let p1 = (b.0 + (a.0 - b.0) * rr / l1, b.1 + (a.1 - b.1) * rr / l1);
        let p2 = (b.0 + (d.0 - b.0) * rr / l2, b.1 + (d.1 - b.1) * rr / l2);
        // (a curve from p1 to p2 bent towards the corner)
        for k in 0..=6 {
            let s = k as f32 / 6.0;
            let (u, w) = ((1.0 - s) * (1.0 - s), 2.0 * s * (1.0 - s));
            out.push((u * p1.0 + w * b.0 + s * s * p2.0, u * p1.1 + w * b.1 + s * s * p2.1));
        }
    }
    out
}



/// A line with round ends. A straight one is drawn as one shape (a long
/// rounded bar): dots drawn over the line's ends doubled up where they
/// overlapped it, which showed as brighter tips on the dimmed icons.
fn kline_round(p: &egui::Painter, c: Pos2, pts: &[(f32, f32)], col: Color32) {
    kline_round_w(p, c, pts, col, SW);
}

/// `kline_round` with a line `w` wide
fn kline_round_w(p: &egui::Painter, c: Pos2, pts: &[(f32, f32)], col: Color32, w: f32) {
    let at = |(x, y): (f32, f32)| pos2(c.x + x * K, c.y + y * K);
    if pts.len() == 2 {
        let (a, b) = (at(pts[0]), at(pts[1]));
        let d = b - a;
        let len = d.length();
        if len > 0.0 {
            let r = w / 2.0;
            let base = d.y.atan2(d.x);
            // (round the far end, then back round the near end: clockwise)
            let mut v = Vec::with_capacity(20);
            for (end, from) in [(b, base - std::f32::consts::FRAC_PI_2), (a, base + std::f32::consts::FRAC_PI_2)] {
                for k in 0..=8 {
                    let ang = from + std::f32::consts::PI * k as f32 / 8.0;
                    v.push(end + vec2(ang.cos(), ang.sin()) * r);
                }
            }
            p.add(egui::Shape::convex_polygon(v, col, Stroke::NONE));
        }
        return;
    }
    // (a curve: the line, and a dot at each end)
    kpoly(p, c, pts, col, w);
    for &q in [pts[0], pts[pts.len() - 1]].iter() {
        p.circle_filled(at(q), w / 2.0, col);
    }
}

/// Play and pause as one shape, `k` of the way from pause (0) to play (1): each
/// pause bar turns into one half of the play triangle (the left one its back,
/// the right one its tip), so switching slides one into the other
pub(crate) fn icon_play_pause(p: &egui::Painter, c: Pos2, col: Color32, k: f32) {
    const PAUSE: [[(f32, f32); 4]; 2] = [[(-4.8, -6.5), (-2.2, -6.5), (-2.2, 6.5), (-4.8, 6.5)], [(2.2, -6.5), (4.8, -6.5), (4.8, 6.5), (2.2, 6.5)]];
    // (the triangle split down the middle, x = 1.5)
    const M: f32 = 1.5;
    const YM: f32 = 7.5 * (7.5 - M) / 12.0;
    const PLAY: [[(f32, f32); 4]; 2] = [[(-4.5, -7.5), (M, -YM), (M, YM), (-4.5, 7.5)], [(M, -YM), (7.5, 0.0), (7.5, 0.0), (M, YM)]];
    // (finished as play: one triangle, the same shape as the two halves but
    // with no seam where they'd touch, which smoothing the edges could show)
    if k >= 0.999 {
        let v: Vec<Pos2> = rounded_outline(&[(-4.5, -7.5), (7.5, 0.0), (-4.5, 7.5)], ROUND).iter().map(|&(x, y)| pos2(c.x + x * K, c.y + y * K)).collect();
        p.add(egui::Shape::convex_polygon(v, col, Stroke::NONE));
        return;
    }
    // (the corners where the halves meet lose their rounding as they come
    // together: rounded there, the finished triangle had notches in its edges)
    const INNER: [[bool; 4]; 2] = [[false, true, true, false], [true, false, false, true]];
    for ((bar, half), inner) in PAUSE.iter().zip(PLAY.iter()).zip(INNER.iter()) {
        let q: Vec<(f32, f32)> = bar.iter().zip(half.iter()).map(|(a, b)| (a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k)).collect();
        let radii: Vec<f32> = inner.iter().map(|&i| if i { ROUND * (1.0 - k) } else { ROUND }).collect();
        let v: Vec<Pos2> = rounded_outline_each(&q, &radii).iter().map(|&(x, y)| pos2(c.x + x * K, c.y + y * K)).collect();
        if v.len() >= 3 {
            p.add(egui::Shape::convex_polygon(v, col, Stroke::NONE));
        }
    }
}

/// Play / pause on the bar, sliding into each other over 0.22 s when it changes
/// (and back from wherever it is if it changes again meanwhile)
fn play_pause_morph(ctx: &egui::Context, playing: bool) -> f32 {
    morph(ctx, "play_pause_morph", !playing)
}

/// Mute: 0 sound on … 1 muted, over 0.22 s like play / pause (the volume
/// button's waves turning into an X, and the slider sliding to nothing)
pub(crate) fn mute_morph(ctx: &egui::Context, muted: bool) -> f32 {
    morph(ctx, "mute_morph", muted)
}

/// The volume button's X: muted, or the volume at nothing. Both slide the same
/// way (dragging the slider to the far left too, not only the mute button), each
/// from wherever it is: the icon follows the one further along.
pub(crate) fn silent_morph(ctx: &egui::Context, muted: bool, volume: f64) -> f32 {
    mute_morph(ctx, muted).max(morph(ctx, "zero_morph", volume <= 0.0))
}

/// The volume button's big (outer) wave: 0 gone … 1 there (from 40 %), over
/// 0.22 s like YouTube's: it pops in where it belongs, short and faint, and
/// stretches up and down from its middle as it brightens (going down: back)
pub(crate) fn big_wave_morph(ctx: &egui::Context, volume: f64) -> f32 {
    morph(ctx, "big_wave_morph", volume >= 40.0)
}

/// Jump straight to muted / not (no slide): the slider dragged while muted
fn mute_morph_set(ctx: &egui::Context, muted: bool) {
    let v = if muted { 1.0_f32 } else { 0.0 };
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("mute_morph"), (v, v, 0.0_f64)));
}

/// 0 … 1 towards `on`, eased over 0.22 s, from wherever it was (`name`: which)
fn morph(ctx: &egui::Context, name: &str, on: bool) -> f32 {
    const SECS: f64 = 0.22;
    let target = if on { 1.0 } else { 0.0 };
    let id = egui::Id::unique(name);
    let now = ctx.input(|i| i.time);
    // (remembered from the first frame on: when it only was once a slide had
    // started, the first change of all had nothing to slide from, and jumped)
    let (from, to, start) = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(id, || (target, target, 0.0)));
    let ease = |x: f32| if x < 0.5 { 4.0 * x * x * x } else { 1.0 - (-2.0 * x + 2.0).powi(3) / 2.0 };
    let at = from + (to - from) * ease(((now - start) / SECS).clamp(0.0, 1.0) as f32);
    if to != target {
        ctx.data_mut(|d| d.insert_temp(id, (at, target, now)));
    }
    if at != target {
        ctx.request_repaint();
    }
    at
}

/// A solid rounded convex shape (corners rounded by `r`), like play / pause
fn kfill_round(p: &egui::Painter, c: Pos2, pts: &[(f32, f32)], r: f32, col: Color32) {
    let v: Vec<Pos2> = rounded_outline(pts, r).iter().map(|&(x, y)| pos2(c.x + x * K, c.y + y * K)).collect();
    p.add(egui::Shape::convex_polygon(v, col, Stroke::NONE));
}

/// Previous / next: solid, like play / pause (a bar as wide as a pause bar,
/// and a triangle). `dir`: -1 previous, 1 next.
fn icon_step(p: &egui::Painter, c: Pos2, col: Color32, dir: f32) {
    // (the bar on the side it points to: previous |◀, next ▶|)
    let (b0, b1) = (7.2 * dir, 4.6 * dir);
    kfill_round(p, c, &[(b0.min(b1), -6.5), (b0.max(b1), -6.5), (b0.max(b1), 6.5), (b0.min(b1), 6.5)], ROUND, col);
    kfill_round(p, c, &[(-6.8 * dir, -6.8), (3.2 * dir, 0.0), (-6.8 * dir, 6.8)], ROUND, col);
}

pub(crate) fn icon_prev(p: &egui::Painter, c: Pos2, col: Color32) {
    icon_step(p, c, col, -1.0);
}

pub(crate) fn icon_next(p: &egui::Painter, c: Pos2, col: Color32) {
    icon_step(p, c, col, 1.0);
}

/// A solid rounded shape that needn't be convex, but every point of its edge can
/// be seen from `centre` (the speaker: a box and a cone). egui fills only convex
/// shapes, and two convex pieces side by side leave a faint seam, or where they
/// overlap a brighter strip on see-through colours (the volume pop-up fades):
/// one mesh instead, solid inside, fading out across a pixel at the edge.
fn kfill_star(p: &egui::Painter, c: Pos2, pts: &[(f32, f32)], r: f32, centre: (f32, f32), col: Color32) {
    let v: Vec<Pos2> = rounded_outline(pts, r).iter().map(|&(x, y)| pos2(c.x + x * K, c.y + y * K)).collect();
    let n = v.len();
    if n < 3 {
        return;
    }
    let area: f32 = (0..n).map(|i| { let (a, b) = (v[i], v[(i + 1) % n]); a.x * b.y - b.x * a.y }).sum();
    let side = if area > 0.0 { 1.0 } else { -1.0 };
    let out = |i: usize| {
        let d = (v[(i + 1) % n] - v[i]).normalized();
        vec2(d.y, -d.x) * side
    };
    let half = 0.5 / p.ctx().pixels_per_point();
    let mut m = egui::Mesh::default();
    m.colored_vertex(pos2(c.x + centre.0 * K, c.y + centre.1 * K), col);
    for i in 0..n {
        let nrm = (out((i + n - 1) % n) + out(i)).normalized();
        let miter = nrm / nrm.dot(out(i)).max(0.5);
        m.colored_vertex(v[i] - miter * half, col);
        m.colored_vertex(v[i] + miter * half, Color32::TRANSPARENT);
    }
    for i in 0..n as u32 {
        let (a, b) = (1 + 2 * i, 1 + 2 * ((i + 1) % n as u32));
        m.add_triangle(0, a, b);
        m.add_triangle(a, b, a + 1);
        m.add_triangle(b, a + 1, b + 1);
    }
    p.add(egui::Shape::mesh(m));
}

/// `big`: how far the big wave is in (big_wave_morph); `mute`: silent_morph
pub(crate) fn icon_volume(p: &egui::Painter, c: Pos2, col: Color32, big: f32, mute: f32) {
    let c = pos2(c.x - 3.0 * K, c.y);
    // (the speaker solid, like play / pause; the waves stay lines)
    kfill_star(p, c, &[(-6.5, -3.2), (-3.0, -3.2), (1.8, -7.5), (1.8, 7.5), (-3.0, 3.2), (-6.5, 3.2)], 1.2, (-2.0, 0.0), col);
    // Muted (or at nothing): an X. Muting, the waves turn a quarter round as they
    // fade, and the X turns in where they were (`mute`: 0 … 1 of the way, see
    // silent_morph)
    let k = mute.clamp(0.0, 1.0);
    let (cx, turn) = (7.75_f32, std::f32::consts::FRAC_PI_2);
    let turned = |pts: &[(f32, f32)], a: f32| -> Vec<(f32, f32)> {
        let (sn, cs) = a.sin_cos();
        pts.iter().map(|&(x, y)| (cx + (x - cx) * cs - y * sn, (x - cx) * sn + y * cs)).collect()
    };
    if k < 1.0 {
        // (`span`: how much of its length shows, from the middle out)
        let arc = |r: f32, span: f32| -> Vec<(f32, f32)> {
            (-4..=4).map(|i| {
                let a = (i as f32) * 11.0_f32.to_radians() * span;
                (1.5 + r * a.cos(), r * a.sin())
            }).collect()
        };
        let wc = col.gamma_multiply(1.0 - k);
        kline_round(p, c, &turned(&arc(5.0, 1.0), -turn * k), wc);
        let g = big.clamp(0.0, 1.0);
        if g > 0.0 {
            // (starts as long as the small wave, fading in over the first part)
            let span = 5.0 / 9.0 + 4.0 / 9.0 * g;
            kline_round(p, c, &turned(&arc(9.0, span), -turn * k), wc.gamma_multiply((g * 2.5).min(1.0)));
        }
    }
    if k > 0.0 {
        let xc = col.gamma_multiply(k);
        let a = turn * (1.0 - k);
        kline_round(p, c, &turned(&[(5.0, -3.5), (10.5, 3.5)], a), xc);
        kline_round(p, c, &turned(&[(5.0, 3.5), (10.5, -3.5)], a), xc);
    }
}

pub(crate) fn icon_repeat(p: &egui::Painter, c: Pos2, col: Color32) {
    kpoly(p, c, &[(-8.0, 2.0), (-8.0, -2.0), (-5.0, -5.0), (6.0, -5.0)], col, SW);
    kpoly(p, c, &[(3.5, -7.5), (6.0, -5.0), (3.5, -2.5)], col, SW);
    kpoly(p, c, &[(8.0, -2.0), (8.0, 2.0), (5.0, 5.0), (-6.0, 5.0)], col, SW);
    kpoly(p, c, &[(-3.5, 2.5), (-6.0, 5.0), (-3.5, 7.5)], col, SW);
}

/// Playlist: three lines and a small play arrow; `replay`: a small loop arrow in
/// that colour at the corner (the playlist starts again when it ends)
pub(crate) fn icon_playlist(p: &egui::Painter, c: Pos2, col: Color32, replay: Option<Color32>) {
    kpoly(p, c, &[(-8.0, -5.5), (4.0, -5.5)], col, SW);
    kpoly(p, c, &[(-8.0, -0.5), (4.0, -0.5)], col, SW);
    kpoly(p, c, &[(-8.0, 4.5), (-1.0, 4.5)], col, SW);
    let tri = [(2.5, 1.5), (2.5, 8.0), (8.0, 4.75)].map(|(x, y)| pos2(c.x + x * K, c.y + y * K));
    p.add(egui::Shape::convex_polygon(tri.to_vec(), col, Stroke::NONE));
    if let Some(rc) = replay {
        // a small circle arrow at the top right
        let o = pos2(c.x + 8.5 * K, c.y - 6.5 * K);
        let r = 3.2 * K;
        let pts: Vec<Pos2> = (0..=10).map(|i| {
            let a = -0.6 + 4.6 * i as f32 / 10.0;
            pos2(o.x + r * a.cos(), o.y + r * a.sin())
        }).collect();
        p.add(egui::Shape::line(pts, Stroke::new(1.3_f32, rc)));
        let a = -0.6 + 4.6;
        let tip = |da: f32, dr: f32| pos2(o.x + (r + dr) * (a + da).cos(), o.y + (r + dr) * (a + da).sin());
        p.add(egui::Shape::convex_polygon(vec![tip(0.55, 0.0), tip(-0.1, 1.9), tip(-0.1, -1.9)], rc, Stroke::NONE));
    }
}

pub(crate) fn icon_captions(p: &egui::Painter, c: Pos2, col: Color32) {
    p.rect_stroke(Rect::from_center_size(c, vec2(18.0 * K, 13.0 * K)), 2.0, Stroke::new(SW, col), egui::StrokeKind::Middle);
    kpoly(p, c, &[(-5.0, -1.0), (-1.5, -1.0)], col, SW);
    kpoly(p, c, &[(1.5, -1.0), (5.0, -1.0)], col, SW);
    kpoly(p, c, &[(-5.0, 2.5), (2.0, 2.5)], col, SW);
}

pub(crate) fn icon_compact(p: &egui::Painter, c: Pos2, col: Color32) {
    p.rect_stroke(Rect::from_center_size(c, vec2(17.0 * K, 13.0 * K)), 1.5, Stroke::new(SW, col), egui::StrokeKind::Middle);
    p.rect_filled(Rect::from_min_size(pos2(c.x + 0.5 * K, c.y - 0.5 * K), vec2(6.0 * K, 4.5 * K)), 0.5, col);
}

pub(crate) fn icon_fullscreen(p: &egui::Painter, c: Pos2, col: Color32) {
    kpoly(p, c, &[(-6.5, 6.5), (6.5, -6.5)], col, SW);
    kpoly(p, c, &[(6.5, -1.5), (6.5, -6.5), (1.5, -6.5)], col, SW);
    kpoly(p, c, &[(-6.5, 1.5), (-6.5, 6.5), (-1.5, 6.5)], col, SW);
}

/// Rotate: a curved arrow turning clockwise over a small rectangle
pub(crate) fn icon_rotate(p: &egui::Painter, c: Pos2, col: Color32) {
    let c = pos2(c.x, c.y - 1.5 * K);
    p.rect_stroke(
        Rect::from_min_max(pos2(c.x - 7.5 * K, c.y), pos2(c.x - 0.5 * K, c.y + 8.0 * K)),
        1.5,
        Stroke::new(SW, col), egui::StrokeKind::Middle,
    );
    let (ox, oy, r) = (0.5_f32, 1.5_f32, 6.5_f32);
    let arc: Vec<(f32, f32)> = (0..=16)
        .map(|i| {
            let a = (225.0 + 130.0 * i as f32 / 16.0_f32).to_radians();
            (ox + r * a.cos(), oy + r * a.sin())
        })
        .collect();
    kpoly(p, c, &arc, col, SW);
    // arrowhead at the end, pointing down (the way the arc turns)
    let (ex, ey) = *arc.last().unwrap();
    kpoly(p, c, &[(ex - 2.8, ey - 2.2), (ex, ey + 0.6), (ex + 2.6, ey - 2.4)], col, SW);
}

/// Mirror: two triangles facing each other across a dashed line
pub(crate) fn icon_mirror(p: &egui::Painter, c: Pos2, col: Color32) {
    for i in 0..4 {
        let y0 = -8.0 + i as f32 * 4.5;
        kpoly(p, c, &[(0.0, y0), (0.0, y0 + 2.2)], col, SW);
    }
    p.add(egui::Shape::convex_polygon(
        vec![
            pos2(c.x - 2.5 * K, c.y - 6.0 * K),
            pos2(c.x - 2.5 * K, c.y + 6.0 * K),
            pos2(c.x - 8.5 * K, c.y + 6.0 * K),
        ],
        col,
        Stroke::NONE,
    ));
    kclosed(p, c, &[(2.5, -6.0), (2.5, 6.0), (8.5, 6.0)], col, SW);
}

/// Playback speed: a speedometer, an open dial with a needle pointing up-right
pub(crate) fn icon_speed(p: &egui::Painter, c: Pos2, col: Color32) {
    let c = pos2(c.x, c.y + 1.5 * K); // the dial is open at the bottom: sit it a little lower
    let r = 8.0;
    // 270° arc from bottom-left over the top to bottom-right (screen y points down)
    let dial: Vec<(f32, f32)> = (0..=24)
        .map(|i| {
            let a = (135.0 + 270.0 * i as f32 / 24.0_f32).to_radians();
            (r * a.cos(), r * a.sin())
        })
        .collect();
    kpoly(p, c, &dial, col, SW);
    let n = (-50.0_f32).to_radians();
    kpoly(p, c, &[(0.0, 0.0), (5.5 * n.cos(), 5.5 * n.sin())], col, SW + 0.15);
    adjust::disc(p, c, 1.7 * K, col);
}

/// A bar with fully round ends (a pill), drawn with smooth half circles (egui's own
/// rounded corners are only a few points at this size, and look square)
pub(crate) fn pill(p: &egui::Painter, rect: Rect, color: Color32) {
    let r = rect.height() / 2.0;
    if rect.width() <= 0.0 || r <= 0.0 {
        return;
    }
    if rect.width() <= rect.height() {
        adjust::disc(p, rect.center(), rect.width().min(rect.height()) / 2.0, color);
        return;
    }
    let n = adjust::arc_points(r, p.ctx().pixels_per_point()) / 2;
    let y = rect.center().y;
    let (cl, cr) = (pos2(rect.left() + r, y), pos2(rect.right() - r, y));
    let mut pts = Vec::with_capacity(2 * (n + 1));
    // Clockwise on screen: right end top → bottom, then left end bottom → top
    for i in 0..=n {
        let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / n as f32;
        pts.push(cr + r * vec2(a.cos(), a.sin()));
    }
    for i in 0..=n {
        let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / n as f32;
        pts.push(cl + r * vec2(a.cos(), a.sin()));
    }
    p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// (`gliding`: the knob is on the move by itself, the seek bar during playback. Its
/// x isn't rounded to whole pixels then: rounded, it would hop a pixel at a time
/// while the bar's fill beside it glides.)
pub(crate) fn draw_knob(p: &egui::Painter, ppp: f32, centre: Pos2, hot: bool, accent: Color32, t: f32, gliding: bool) {
    let snap = |v: f32| (v * ppp).round() / ppp;
    let c = pos2(if gliding { centre.x } else { snap(centre.x) }, snap(centre.y));
    let (ring, dot) = if hot { (7.5, 4.6) } else { (6.5, 3.9) };
    adjust::disc(p, pos2(c.x, c.y + 1.0), ring + 0.8, Color32::from_black_alpha((80.0 * t) as u8));
    adjust::disc(p, c, ring, KNOB_RING.gamma_multiply(t));
    adjust::disc(p, c, dot, accent);
}

/// Height of the pill the seek bar's knob grows into (just clear of the buttons' highlights)
const SKIP_H: f32 = 22.0;

/// How far a skip went, for that pill: "+15", "−5", "+1:05"
fn skip_label(secs: f64) -> String {
    let sign = if secs < 0.0 { "\u{2212}" } else { "+" };
    let a = secs.abs().round();
    if a < 60.0 { format!("{sign}{a}") } else { format!("{sign}{}", fmt_time(a)) }
}

/// That pill round the knob's place `at`, `k` of the way from the knob's dot (0) to its
/// full size (1), room for `text_w` in it. Always between the bar's `ends`.
fn skip_pill(at: Pos2, ends: (f32, f32), text_w: f32, k: f32) -> Rect {
    const DOT: f32 = 7.8;
    let full = vec2((text_w + 18.0).max(SKIP_H * 1.3), SKIP_H);
    let size = vec2(DOT, DOT) + (full - vec2(DOT, DOT)) * k;
    let x = at.x.clamp(ends.0 + size.x / 2.0, ends.1 - size.x / 2.0);
    Rect::from_center_size(pos2(x, at.y), size)
}

/// After skipping with the arrow keys the seek bar's knob becomes a pill with the seconds
/// in it, like YouTube's (`k`: 0 = the knob, 1 = the pill)
fn draw_skip(p: &egui::Painter, at: Pos2, ends: (f32, f32), secs: f64, k: f32, accent: Color32, t: f32) {
    let ppp = p.ctx().pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;
    let font = FontId::new(12.5, FontFamily::Name("semibold".into()));
    // (its colour, as it fades, comes with the drawing below)
    let text = p.layout_no_wrap(skip_label(secs), font, Color32::PLACEHOLDER);
    // (on whole pixels, as text always is, or the two would shift against each other)
    let r = skip_pill(pos2(snap(at.x), snap(at.y)), ends, text.size().x, k);
    pill(p, r.expand(0.8).translate(vec2(0.0, 1.0)), Color32::from_black_alpha((80.0 * t) as u8));
    pill(p, r, accent.gamma_multiply(t));
    let shown = ((k - 0.6) / 0.4).clamp(0.0, 1.0) * t;
    if shown > 0.0 {
        p.galley(ink_centred(&text, r.center()), text, Color32::WHITE.gamma_multiply(shown));
    }
}

/// Height of the "most replayed" hill at its highest
const HEAT_H: f32 = 30.0;

/// The "most replayed" hill along the seek bar from `ends.0` to `ends.1`, standing
/// on `base`, like YouTube's: white, fading from the peaks down to the bar, with
/// a 1 px outline that is brighter where the hill is higher. `secs_at`: the video
/// time at a point of the bar.
fn draw_heatmap(p: &egui::Painter, h: &crate::online::Heatmap, ends: (f32, f32), base: f32, secs_at: &dyn Fn(f32) -> f64, alpha: f32) {
    let (left, right) = ends;
    // (a point every pixel: smooth curves, and still only a thousand or two)
    let steps = (right - left).ceil().max(2.0) as usize;
    let heights: Vec<f32> = (0..=steps).map(|i| h.at(secs_at(left + (right - left) * i as f32 / steps as f32))).collect();
    let pts: Vec<Pos2> =
        heights.iter().enumerate().map(|(i, v)| pos2(left + (right - left) * i as f32 / steps as f32, base - HEAT_H * v)).collect();
    // The hill: white, 4 % at the bar to 30 % at the graph's full height, rising
    // faster near the top (so the peaks are the whitest)
    let fill = |y: f32| {
        let f = ((base - y) / HEAT_H).clamp(0.0, 1.0);
        crate::white_alpha(((0.04 + 0.26 * f.powf(1.3)) * 255.0 * alpha) as u8)
    };
    // Its outline: 32 % white along the bottom, up to 85 % at the top
    let line = |v: f32| crate::white_alpha(((0.32 + 0.53 * v.clamp(0.0, 1.0)) * 255.0 * alpha) as u8);
    // One mesh, its bands side by side and never laid twice:
    // a soft outer edge, the 1 px outline, then the hill down to the bar. (A
    // mesh has no anti-aliasing of its own: the outer edge fades out across a
    // pixel, like egui gives its shapes.)
    let px = 1.0 / p.ctx().pixels_per_point();
    let mut m = egui::Mesh::default();
    for (i, q) in pts.iter().enumerate() {
        // the curve's outward (upward) direction here
        let (a, b) = (pts[i.saturating_sub(1)], pts[(i + 1).min(pts.len() - 1)]);
        let d = b - a;
        let mut n = vec2(d.y, -d.x).normalized();
        if n.y > 0.0 {
            n = -n;
        }
        let lc = line(heights[i]);
        let low = *q - n * (px / 2.0);
        m.colored_vertex(*q + n * (px * 1.5), Color32::TRANSPARENT); // outside: none
        m.colored_vertex(*q + n * (px / 2.0), lc); // outline's top
        m.colored_vertex(low, lc); // outline's bottom
        m.colored_vertex(low, fill(low.y)); // the hill's top
        m.colored_vertex(pos2(q.x, base), fill(base));
        if i > 0 {
            let (o, k) = (5 * i as u32 - 5, 5 * i as u32);
            for (u, v) in [(0, 1), (1, 2), (3, 4)] {
                m.add_triangle(o + u, o + v, k + u);
                m.add_triangle(o + v, k + u, k + v);
            }
        }
    }
    p.add(egui::Shape::mesh(m));
}

/// The soft glow round the top bar's text and menu button: black copies this
/// far away on every side (pixels) and this strong, and one down and right
const GLOW: [(f32, u8); 2] = [(2.0, 26), (1.0, 64)];
const GLOW_SHADOW: u8 = 110;

/// Text (left end at `at`, centred on its line) with a soft dark glow round its
/// letters: copies of it in black a pixel or two away on every side, fainter
/// further out, and a firmer one down and right like the title's shadow
pub(crate) fn glow_text(p: &egui::Painter, at: Pos2, text: &str, font: FontId, color: Color32, t: f32) {
    let g = p.layout_no_wrap(text.to_owned(), font, color.gamma_multiply(t));
    let at = pos2(at.x, at.y - g.size().y / 2.0);
    for (r, alpha) in GLOW {
        for k in 0..8 {
            let a = k as f32 * std::f32::consts::FRAC_PI_4;
            let d = vec2(a.cos(), a.sin()) * r;
            p.galley_with_override_text_color(at + d, g.clone(), black(alpha, t));
        }
    }
    p.galley_with_override_text_color(at + vec2(1.0, 1.0), g.clone(), black(GLOW_SHADOW, t));
    p.galley(at, g, color.gamma_multiply(t));
}

/// Text turning from one colour to another from left to right, with a soft edge
/// (`t`: how far along, 0 to 1)
fn sweep(text: &mut std::sync::Arc<egui::Galley>, from: Color32, to: Color32, t: f32) {
    const EDGE: f32 = 0.8; // (of the text's width)
    let w = text.size().x.max(1.0);
    let edge = t * (1.0 + EDGE);
    for placed in &mut std::sync::Arc::make_mut(text).rows {
        let x = placed.pos.x;
        for v in &mut std::sync::Arc::make_mut(&mut placed.row).visuals.mesh.vertices {
            let k = ((edge - (x + v.pos.x) / w) / EDGE).clamp(0.0, 1.0);
            v.color = from.lerp_to_gamma(to, k * k * (3.0 - 2.0 * k));
        }
    }
}

/// Where to put `galley` so its letters (not its line box) are centred on `c`.
/// For a short all-capitals tag ("FLAC") the line box has room for accents
/// above and descenders below that it doesn't use: egui 0.38 places the letters
/// 1.1 px lower in that box than 0.27 did (measured, Golos at 10.5 px), which
/// left more space above "MP3" in its outline than below.
pub(crate) fn ink_centred(galley: &egui::Galley, c: Pos2) -> Pos2 {
    let (mut top, mut bottom) = (f32::MAX, f32::MIN);
    for row in &galley.rows {
        for g in &row.glyphs {
            if g.uv_rect.size.y > 0.0 {
                let y = row.pos.y + g.pos.y + g.uv_rect.offset.y;
                top = top.min(y);
                bottom = bottom.max(y + g.uv_rect.size.y);
            }
        }
    }
    let ink_mid = if top < bottom { (top + bottom) / 2.0 } else { galley.size().y / 2.0 };
    pos2(c.x - galley.size().x / 2.0, c.y - ink_mid)
}

/// The parts of the title bar that are its own to the mouse (moving the window, the usual
/// cursor). Over a picture only what looks like a title bar: a strip as high as the
/// window's buttons, and the second line under the name (`details_w` wide). In full screen
/// there's no window to move: only the name (`name_w`) and that line. The rest of the
/// shade belongs to the picture under it, which is dragged there too.
fn title_bar_parts(bar: Rect, picture: bool, fullscreen: bool, name_w: f32, details_w: f32) -> Vec<Rect> {
    if !picture {
        return vec![bar];
    }
    let part = |right: f32, h: f32| Rect::from_min_size(bar.min, vec2(right.min(bar.width()), h));
    let strip = if fullscreen { TITLE_X + name_w + 8.0 } else { bar.width() };
    vec![part(strip, WIN_BTN_H), part(TITLE_X + details_w + 8.0, DETAILS_Y + 11.0)]
}

/// Where the title bar's texts are centred: the name (its line box sits a little low next
/// to the menu button), and a picture's size under it
const TITLE_Y: f32 = MENU_Y - 1.0;
const DETAILS_Y: f32 = TITLE_Y + 20.0;

// ── Title bar (overlaid on the video) ─────────────────────────────────────────
pub(crate) fn draw_top_bar(app: &mut FluentMediaPlayer, ctx: &egui::Context, t: f32) {
    let screen = ctx.viewport_rect();
    let bar = Rect::from_min_size(screen.min, vec2(screen.width(), TOP_H));
    let maximized = app.is_maximized(ctx);
    let fullscreen = app.is_fullscreen;
    let title = if app.has_file { app.file_name() } else { "Rust Media Player".to_owned() };
    let white = Color32::WHITE.gamma_multiply(t);

    egui::Area::new(egui::Id::unique("top_bar")).constrain(false)
        .order(egui::Order::Foreground)
        .fixed_pos(bar.min)
        .show(ctx, |ui| {
            let p = ui.painter().clone();
            eased_shade(&p, bar, TOP_SHADE * t, true);

            // A picture's size and its file's ("2560 × 1440 · 2.4 MB"), under its name
            let details = app.picture_size().filter(|_| app.is_picture()).map(|(w, h)| {
                let mut size = format!("{w:.0} \u{d7} {h:.0}");
                if let Some(len) = app.picture_bytes() {
                    size += &format!("  \u{b7}  {}", crate::file_size_text(len));
                }
                size
            });
            let title_font = FontId::new(14.5, FontFamily::Name("semibold".into()));
            let details_font = FontId::proportional(12.5);
            let width = |text: &str, font: &FontId| p.layout_no_wrap(text.to_owned(), font.clone(), white).size().x;
            let parts = title_bar_parts(bar, app.is_picture(), fullscreen, width(&title, &title_font), details.as_ref().map_or(0.0, |d| width(d, &details_font)));
            // (what the area takes up hides what's behind it from the mouse, the picture
            // too: nothing but these parts then)
            if !app.is_picture() {
                ui.allocate_rect(bar, Sense::hover());
            }

            for (i, part) in parts.into_iter().enumerate() {
                // Fullscreen: the bar covers the top edge of the screen, so it must
                // handle the double-click itself (the video underneath can't see it)
                if fullscreen {
                    let bg = ui.interact(part, ui.scope_id().with(("fs_bg", i)), Sense::click());
                    if bg.hovered() {
                        app.blank_hover = true;
                    }
                    if bg.double_clicked() && !app.is_picture() {
                        app.toggle_fullscreen(ctx);
                    }
                    continue;
                }

                // Drag region: move the window; double-click goes fullscreen (not
                // for a picture: there only the full screen button does)
                // (Over a video the whole strip, not just its top part: the strip covers
                // the video, so any part of it that doesn't drag is a dead spot.)
                let drag = ui.interact(part, ui.scope_id().with(("drag", i)), Sense::click_and_drag());
                if drag.hovered() {
                    app.blank_hover = true;
                }
                // (a maximised window has no resize edges: the very top drags too)
                let pressed_on_edge = !maximized
                    && ctx.input(|i| i.pointer.press_origin()).is_some_and(|o| hit_edge(o, screen).is_some());
                if drag.drag_started_by(egui::PointerButton::Primary) && !pressed_on_edge {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                // (fullscreen, like double-clicking the video; the maximise button
                // and dragging to the top of the screen still maximise. A picture:
                // maximised and back, like most windows' title bars.)
                if drag.double_clicked() {
                    if app.is_picture() {
                        app.toggle_maximize(ctx);
                    } else {
                        app.toggle_fullscreen(ctx);
                    }
                }
            }

            // Left: menu button, then the file name level with it
            let mc = pos2(MENU_X, MENU_Y);
            let menu = hit_at(ui, mc, "menu", "Menu", t, false);
            app.menu_anchor = menu.rect;
            if app.main_menu && app.menu_at.is_none() {
                // Its menu open: the button stays lit, as if pressed (the same as the
                // Playlist button with its panel open; plus the hover's own on top)
                p.rect_filled(Rect::from_center_size(mc, vec2(BTN_BOX, BTN_BOX)), 8.0, crate::white_alpha((13.0 * t) as u8));
            }
            // (with the same soft glow as the file name beside it, see glow_text)
            let line = |d: egui::Vec2, col: Color32| {
                for dy in [-4.5, 0.0, 4.5] {
                    p.line_segment([pos2(mc.x - 7.0, mc.y + dy) + d, pos2(mc.x + 7.0, mc.y + dy) + d], Stroke::new(SW, col));
                }
            };
            for (r, alpha) in GLOW {
                for k in 0..8 {
                    let a = k as f32 * std::f32::consts::FRAC_PI_4;
                    line(vec2(a.cos(), a.sin()) * r, black(alpha, t));
                }
            }
            line(vec2(1.0, 1.0), black(GLOW_SHADOW, t));
            line(vec2(0.0, 0.0), white);
            // (a right-click on the menu button opens it too, as a left click does)
            if menu.activated() || menu.secondary_clicked() {
                app.main_menu = !app.main_menu;
                app.menu_at = None;
            }

            let y = TITLE_Y;
            let mut right_limit = if fullscreen { screen.right() - 20.0 } else { screen.right() - WIN_BTN_W * 3.0 - 10.0 };
            let tx = TITLE_X;

            // A song's format on the right, before the window buttons: an outlined
            // "FLAC" tag in the accent colour, then quiet details (shorter, then
            // left out, when the window is narrow; the title keeps 160 px)
            if let Some((name, details)) = app.song_format() {
                let accent = app.accent.gamma_multiply(t);
                let tag_font = FontId::new(10.5, FontFamily::Name("semibold".into()));
                let det_font = FontId::proportional(12.0);
                let tag = p.layout_no_wrap(name, tag_font, accent);
                let tag_size = tag.size() + vec2(10.0, 3.0);
                let room = right_limit - (tx + 160.0);
                let fits = |d: &String| {
                    let g = p.layout_no_wrap(d.clone(), det_font.clone(), Color32::from_rgb(141, 148, 166).gamma_multiply(t));
                    let w = tag_size.x + if d.is_empty() { 0.0 } else { 8.0 + g.size().x };
                    (w <= room).then_some((g, w))
                };
                if let Some((i, g, w)) = details.iter().enumerate().find_map(|(i, d)| fits(d).map(|(g, w)| (i, g, w))) {
                    // (placed by the widest these details have been for this song,
                    // so a bitrate that changes as it plays doesn't move the tag)
                    let same = app.format_w.1 == i && app.format_w.0 == app.current_file;
                    let w = if same { w.max(app.format_w.2) } else { w };
                    if !same || w > app.format_w.2 {
                        app.format_w = (app.current_file.clone(), i, w);
                    }
                    let left = right_limit - w;
                    let tr = Rect::from_min_size(pos2(left, y - tag_size.y / 2.0), tag_size);
                    p.rect_stroke(tr.shrink(0.5), 4.0, Stroke::new(1.0_f32, accent.gamma_multiply(0.6)), egui::StrokeKind::Middle);
                    p.galley(ink_centred(&tag, tr.center()), tag, accent);
                    if g.size().x > 0.0 {
                        p.galley(pos2(tr.right() + 8.0, y - g.size().y / 2.0), g, Color32::from_rgb(141, 148, 166));
                    }
                    right_limit = left - 14.0;
                }
            }
            let clip = p.with_clip_rect(Rect::from_min_max(pos2(tx, 0.0), pos2(right_limit, TOP_H)));
            // (the name with the same soft glow as a picture's details under it)
            glow_text(&clip, pos2(tx, y), &title, title_font, Color32::WHITE, t);
            // A picture: its details on a line of their own under the name, starting
            // where it starts. Near-white with a soft dark glow round the letters, so
            // they read on a pale picture (a white wall, a sky) as well as on a dark one.
            if let Some(details) = details {
                glow_text(&clip, pos2(tx, DETAILS_Y), &details, details_font, Color32::from_rgb(241, 241, 244), t);
            }

            // Right: window buttons (not shown in fullscreen)
            if !fullscreen {
                for k in 0..3 {
                    let r = Rect::from_min_size(
                        pos2(screen.right() - WIN_BTN_W * (3 - k) as f32, screen.top()),
                        vec2(WIN_BTN_W, WIN_BTN_H),
                    );
                    // The strip along the window edge resizes instead (see hit_edge), so
                    // the button only reacts inside it (unless maximised)
                    let mut hit_r = r;
                    if !maximized {
                        hit_r.min.y += BTN_EDGE;
                    }
                    // click_and_drag: a button must also "own" drags that start on it,
                    // otherwise egui hands the drag to the draggable title strip behind
                    // it and the window moves
                    let resp = ui.interact(hit_r, ui.scope_id().with(("winbtn", k)), Sense::click_and_drag());
                    let label = match k {
                        0 => "Minimize",
                        1 if maximized => "Restore Down",
                        1 => "Maximize",
                        _ => "Close",
                    };
                    hover_tooltip(ctx, &resp, r, label, false);
                    // Like Windows: lighter while held down (darker for close), and no
                    // highlight while held with the pointer moved off the button
                    let held = resp.is_pointer_button_down_on();
                    let inside = ctx.input(|i| i.pointer.latest_pos()).is_some_and(|pp| hit_r.contains(pp));
                    let pressed = held && inside;
                    if pressed || (resp.hovered() && !held) {
                        // Windows' own colours (the close red differs on 10 and 11)
                        let fill = if k == 2 {
                            let red = if app.caption_font == CaptionFont::Mdl2 {
                                Color32::from_rgb(232, 17, 35)
                            } else {
                                Color32::from_rgb(196, 43, 28)
                            };
                            red.gamma_multiply(if pressed { 0.72 } else { 1.0 } * t)
                        } else {
                            crate::white_alpha((if pressed { 38.0 } else { 22.0 } * t) as u8)
                        };
                        p.rect_filled(r, 0.0, fill);
                    }
                    let c = r.center();
                    let s = Stroke::new(1.1_f32, white);
                    if app.caption_font != CaptionFont::None {
                        // ChromeMinimize / ChromeMaximize / ChromeRestore / ChromeClose
                        let glyph = match k {
                            0 => "\u{E921}",
                            1 if maximized => "\u{E923}",
                            1 => "\u{E922}",
                            _ => "\u{E8BB}",
                        };
                        p.text(c, Align2::CENTER_CENTER, glyph, FontId::new(10.0, FontFamily::Name("caption".into())), white);
                    } else {
                    match k {
                        0 => { p.line_segment([pos2(c.x - 5.0, c.y), pos2(c.x + 5.0, c.y)], s); }
                        1 => {
                            if maximized {
                                p.rect_stroke(Rect::from_min_size(pos2(c.x - 5.0, c.y - 2.0), vec2(7.0, 7.0)), 0.0, s, egui::StrokeKind::Middle);
                                poly(&p, c, &[(-2.0, -2.0), (-2.0, -5.0), (5.0, -5.0), (5.0, 2.0), (2.0, 2.0)], white, 1.1);
                            } else {
                                p.rect_stroke(Rect::from_center_size(c, vec2(10.0, 10.0)), 0.0, s, egui::StrokeKind::Middle);
                            }
                        }
                        _ => {
                            p.line_segment([pos2(c.x - 5.0, c.y - 5.0), pos2(c.x + 5.0, c.y + 5.0)], s);
                            p.line_segment([pos2(c.x - 5.0, c.y + 5.0), pos2(c.x + 5.0, c.y - 5.0)], s);
                        }
                    }
                    }
                    if resp.activated() {
                        match k {
                            0 => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                            1 => app.toggle_maximize(ctx),
                            // End the process right here (see `quit`). Hiding the window
                            // and asking egui to close it later doesn't work: a hidden
                            // window gets no more redraws, so the close was never handled.
                            _ => app.quit(),
                        }
                    }
                }
            }
        });
}

// ── Seek bar + control row (overlaid on the video) ────────────────────────────
pub(crate) fn draw_bottom_bar(app: &mut FluentMediaPlayer, ctx: &egui::Context, t: f32) {
    let screen = ctx.viewport_rect();
    let bar = Rect::from_min_max(pos2(screen.left(), screen.bottom() - BOTTOM_H), screen.right_bottom());
    let white = Color32::WHITE.gamma_multiply(t);
    let accent = app.accent.gamma_multiply(t);

    egui::Area::new(egui::Id::unique("bottom_bar")).constrain(false)
        .order(egui::Order::Foreground)
        .fixed_pos(bar.min)
        .show(ctx, |ui| {
            ui.allocate_rect(bar, Sense::hover());
            let p = ui.painter().clone();
            eased_shade(&p, bar, BOTTOM_SHADE * t, false);

            // Empty parts of the bar behave like the video underneath: double-click
            // toggles fullscreen (so the bottom edge of the screen works too), drag
            // moves the window. Registered first, so the seek bar and buttons added
            // after it take precedence.
            let bg = ui.interact(bar, ui.scope_id().with("bar_bg"), Sense::click_and_drag());
            if bg.hovered() {
                app.blank_hover = true;
            }
            if bg.double_clicked() {
                app.toggle_fullscreen(ctx);
            }
            let pressed_on_edge = !app.is_maximized(ctx)
                && ctx.input(|i| i.pointer.press_origin()).is_some_and(|o| hit_edge(o, screen).is_some());
            if bg.drag_started_by(egui::PointerButton::Primary) && !app.is_fullscreen && !pressed_on_edge {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }

            // ── Seek bar ──────────────────────────────────────────────────────
            let seek_y = screen.bottom() - SEEK_FROM_BOTTOM;
            let sr = Rect::from_min_max(
                pos2(screen.left() + SIDE, seek_y - 10.0),
                pos2(screen.right() - SIDE, seek_y + 10.0),
            );
            let seek = ui.interact(sr, ui.scope_id().with("seek"), Sense::click_and_drag());
            // The knob travels inset by its radius, so at 0 % / 100 % it sits inside
            // the bar's ends (flush with the play / "more" buttons) instead of poking out.
            const KNOB_INSET: f32 = 7.5;
            let (k0, kw) = (sr.left() + KNOB_INSET, sr.width() - 2.0 * KNOB_INSET);
            let frac_at = |x: f32| ((x - k0) / kw).clamp(0.0, 1.0);
            // The stretch of the video the bar stands for: all of it, or (setting up
            // a clip) the part around the clip
            let duration = app.duration;
            let (v0, v1) = app.clip.as_ref().map_or((0.0, duration), |c| c.bar_range(duration));
            let span = (v1 - v0).max(1e-6);
            let to_frac = |t: f64| ((t - v0) / span).clamp(0.0, 1.0) as f32;
            let to_secs = |f: f32| v0 + f as f64 * span;

            // A clip's ends: drag them along the bar (they sit on top of the seek bar)
            let mut end_drag: Option<(ClipEnd, f32)> = None;
            if let Some(c) = app.clip.as_mut() {
                for which in [ClipEnd::Start, ClipEnd::End] {
                    let x = k0 + kw * to_frac(c.time(which));
                    let hr = Rect::from_center_size(pos2(x, seek_y), vec2(14.0, 26.0));
                    let h = ui.interact(hr, ui.scope_id().with(("clip_end", which == ClipEnd::Start)), Sense::click_and_drag());
                    if h.hovered() || h.dragged() {
                        ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    }
                    if h.dragged_by(egui::PointerButton::Primary) {
                        if let Some(pp) = h.interact_pointer_pos() {
                            c.drag(which, to_secs(frac_at(pp.x)), duration);
                            end_drag = Some((which, to_frac(c.time(which))));
                        }
                    }
                    if h.drag_stopped() {
                        c.dragging = None;
                        c.refit(duration);
                    }
                }
            }

            // A live stream: nothing to seek along, so the bar is simply full
            let live = app.live;
            // (a drag ends with the file it began in: see drag_over)
            if !ctx.input(|i| i.pointer.primary_down()) {
                app.drag_over = false;
            }
            let dragging = end_drag.is_none()
                && !live
                && !app.drag_over
                && (seek.dragged_by(egui::PointerButton::Primary)
                    || (seek.is_pointer_button_down_on() && ctx.input(|i| i.pointer.primary_down())));
            // Seeking with the bar: the press seeks exactly there. Moving while
            // held seeks to the nearest keyframe (quick, so the picture keeps up
            // with the drag), and letting go then seeks exactly to where it ended.
            // Only when the spot changes: this used to seek again every frame
            // while the button was held, even standing still, and each new seek
            // started mpv's over, so the picture waited until the button was let go.
            if dragging {
                if let Some(pos) = seek.interact_pointer_pos() {
                    let f = frac_at(pos.x);
                    let pressed_now = app.drag_frac.is_none();
                    let moved = app.drag_frac != Some(f);
                    app.drag_frac = Some(f);
                    if duration > 0.0 && moved {
                        if pressed_now {
                            app.seek_to(to_secs(f));
                        } else {
                            app.seek_keyframe(to_secs(f));
                            app.drag_rough = true;
                        }
                    }
                }
            } else if let Some(f) = app.drag_frac.take() {
                if std::mem::take(&mut app.drag_rough) && duration > 0.0 {
                    app.seek_to(to_secs(f));
                }
            }
            // (while the next file opens, the last one's place: see shown_time)
            // (its length, not mpv's of the moment, which is nothing then)
            let (shown_t, shown_d) = app.shown_time();
            let shown_frac = if app.time_kept.is_some() {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                (shown_t / shown_d).clamp(0.0, 1.0) as f32
            } else if duration > 0.0 {
                to_frac(app.time_pos)
            } else {
                0.0
            };
            let frac = if live { 1.0 } else { app.drag_frac.unwrap_or(shown_frac) };
            let hot = !live && (seek.hovered() || dragging || end_drag.is_some());

            let track_h = if hot { 4.0 } else { 3.0 };
            let (y0, y1) = (seek_y - track_h / 2.0, seek_y + track_h / 2.0);
            pill(&p, Rect::from_min_max(pos2(sr.left(), y0), pos2(sr.right(), y1)), TRACK.gamma_multiply(t));
            let fill_x = k0 + kw * frac;
            if app.clip.is_none() {
                pill(&p, Rect::from_min_max(pos2(sr.left(), y0), pos2(fill_x, y1)), accent);
            }
            // YouTube's "most replayed" graph: a soft white hill over the bar while
            // it's hovered. Follows the bar when it's zoomed in around a clip.
            let heat = app.heatmap.clone().filter(|_| duration > 0.0 && !live);
            let heat_a = ctx.animate_bool_with_time(ui.scope_id().with("heat"), hot && heat.is_some(), 0.15);
            if let Some(h) = heat.filter(|_| heat_a > 0.0) {
                draw_heatmap(&p, &h, (sr.left(), sr.right()), y0 - 3.0, &|x| to_secs(frac_at(x)), heat_a * t);
            }
            // Chapter marks: small gaps in the bar
            if duration > 0.0 && !live {
                let ppp = ctx.pixels_per_point();
                for &(start, _) in app.chapters.iter() {
                    if start > 0.5 && start < duration - 0.5 && start > v0 && start < v1 {
                        let x = ((k0 + kw * to_frac(start)) * ppp).round() / ppp;
                        p.rect_filled(
                            Rect::from_center_size(pos2(x, seek_y), vec2(2.0, track_h)),
                            0.0, Color32::from_black_alpha((200.0 * t) as u8),
                        );
                    }
                }
            }
            if let Some(c) = &app.clip {
                // The clip: a wider band in the accent colour, a grip at each end,
                // and the playhead as a thin line
                let (xa, xb) = (k0 + kw * to_frac(c.start), k0 + kw * to_frac(c.end));
                p.rect_filled(Rect::from_min_max(pos2(xa, seek_y - 4.5), pos2(xb, seek_y + 4.5)), 2.0, accent);
                for x in [xa, xb] {
                    let g = Rect::from_center_size(pos2(x, seek_y), vec2(8.0, 21.0));
                    p.rect_filled(g.translate(vec2(0.0, 1.0)), 3.0, Color32::from_black_alpha((90.0 * t) as u8));
                    p.rect_filled(g, 3.0, white);
                    p.rect_filled(Rect::from_center_size(g.center(), vec2(2.0, 9.0)), 1.0, Color32::from_black_alpha((80.0 * t) as u8));
                }
                if app.time_pos >= v0 && app.time_pos <= v1 {
                    p.rect_filled(Rect::from_center_size(pos2(fill_x, seek_y), vec2(2.0, 26.0)), 1.0, white);
                }
                // Zoomed in: the stretch's ends, and how to see the whole video
                if c.zoomed_in(duration) {
                    let small = FontId::proportional(11.5);
                    let dim = Color32::from_rgb(210, 210, 210).gamma_multiply(t);
                    p.text(pos2(sr.left(), seek_y - 13.0), Align2::LEFT_BOTTOM, fmt_time(v0), small.clone(), dim);
                    p.text(pos2(sr.right(), seek_y - 13.0), Align2::RIGHT_BOTTOM, fmt_time(v1), small.clone(), dim);
                    if !seek.hovered() && end_drag.is_none() {
                        let g = p.layout_no_wrap("Zoomed in around the clip \u{b7} Z: whole video".to_owned(), small, dim);
                        let r = Rect::from_center_size(pos2(sr.center().x, seek_y - 20.0), g.size() + vec2(16.0, 6.0));
                        p.rect_filled(r, r.height() / 2.0, Color32::from_black_alpha((115.0 * t) as u8));
                        p.galley(r.center() - g.size() / 2.0, g, dim);
                    }
                }
            } else if !live {
                let gliding = app.bar_moves() && !dragging;
                draw_knob(&p, ctx.pixels_per_point(), pos2(fill_x, seek_y), hot, accent, t, gliding);
            }
            // Just skipped with the arrow keys: how far, in the knob
            let skipped = !dragging && app.seek_osd.is_some_and(|t0| t0.elapsed().as_secs_f32() < SKIP_SECS);
            let k = ctx.animate_bool_with_time(ui.scope_id().with("skipped"), skipped, 0.15);
            if k > 0.0 && (app.clip.is_none() || (v0..=v1).contains(&app.time_pos)) {
                draw_skip(&p, pos2(fill_x, seek_y), (sr.left(), sr.right()), app.skipped, k * k * (3.0 - 2.0 * k), app.accent, t);
            }

            // While it plays, redraw at the screen's refresh rate so the bar glides.
            // (Otherwise the window is only redrawn when mpv has a new video frame:
            // a 24 or 30 fps video moved the bar in 24 / 30 steps a second, on a
            // 60 Hz screen at uneven intervals, which a quickly moving bar shows as
            // jitter. The extra redraws only copy the last video picture: cheap.
            // Vsync holds it to the screen's rate; the 7 ms is a cap in case a
            // driver ignores vsync. Not for a heavy video (4K60): its own pictures move
            // the bar, and the next one may have to wait for a redraw in between.)
            if app.bar_moves() && t > 0.0 && (app.eof || !app.video_heavy) {
                ctx.request_repaint_after(std::time::Duration::from_millis(7));
            }

            // Hover / drag time preview (dragging a clip end: that end's time)
            let preview = if let Some((_, f)) = end_drag { Some(f) }
                else if dragging { app.drag_frac }
                else if seek.hovered() && !live { seek.hover_pos().map(|pp| frac_at(pp.x)) }
                else { None };
            if let (Some(f), true) = (preview, duration > 0.0) {
                let secs = to_secs(f);
                let txt = match end_drag {
                    Some((ClipEnd::Start, _)) => format!("Start \u{b7} {}", fmt_tenths(secs)),
                    Some((ClipEnd::End, _)) => format!("End \u{b7} {}", fmt_tenths(secs)),
                    None => fmt_time(secs),
                };
                // (the time in a box like a tooltip)
                let font = FontId::proportional(12.5);
                let w = p.layout_no_wrap(txt.clone(), font.clone(), Color32::WHITE).size().x + 18.0;
                let cx = (k0 + kw * f).clamp(sr.left() + w / 2.0, sr.right() - w / 2.0);
                let r = Rect::from_center_size(pos2(cx, seek_y - 28.0), vec2(w, 24.0));
                tip_frame(&p, r, t);
                p.text(r.center(), Align2::CENTER_CENTER, txt, font, TIP_TEXT.gamma_multiply(t));

                // Thumbnail of that moment, above the time (for a link, once its
                // small preview stream is known)
                let thumbs_ok = !is_url(&app.current_file) || app.link_thumbs.as_deref() == Some(app.link_now.as_str());
                if thumbs_ok {
                    app.thumbs.request(ctx, secs);
                }
                // The chapter there (videos with chapters): its title in a box
                // above the thumbnail, no wider than the thumbnail
                let chapter = chapter_at(&app.chapters, secs).map(str::to_owned);
                let thumb_shown = app.thumbs.aspect().filter(|_| thumbs_ok).is_some();
                if let Some(aspect) = app.thumbs.aspect().filter(|_| thumbs_ok) {
                    let (mut tw, mut th) = (thumbs::THUMB_W, thumbs::THUMB_W / aspect);
                    if th > thumbs::THUMB_MAX_H {
                        th = thumbs::THUMB_MAX_H;
                        tw = th * aspect;
                    }
                    let ppp = ctx.pixels_per_point();
                    let snap = |v: f32| (v * ppp).round() / ppp;
                    let tx = (k0 + kw * f - tw / 2.0).clamp(screen.left() + 8.0, screen.right() - 8.0 - tw);
                    let tr = Rect::from_min_size(pos2(snap(tx), snap(r.top() - 6.0 - th)), vec2(snap(tw), snap(th)));
                    let tp = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("thumb")));
                    for (e, a) in [(1.0, 60.0), (2.5, 30.0), (4.0, 14.0)] {
                        tp.rect_filled(tr.expand(e), THUMB_R + e, Color32::from_black_alpha((a * t) as u8));
                    }
                    app.thumbs.paint(&tp, tr, THUMB_R);
                    tp.rect_stroke(tr.expand(0.5), THUMB_R + 0.5, Stroke::new(1.0_f32, { let a = (70.0 * t) as u8; Color32::from_rgba_premultiplied(a, a, a, a) }), egui::StrokeKind::Middle);
                    if let Some(title) = &chapter {
                        chapter_box(&tp, title, tr.left(), tr.width(), tr.top() - 5.0, t);
                    }
                }
                // (no thumbnail: the box goes above the time instead)
                if let (Some(title), false) = (&chapter, thumb_shown) {
                    // (1 px to spare, so a title that fits is never wrapped by a rounding)
                    let w = p.layout_no_wrap(title.clone(), FontId::proportional(12.5), white).size().x + CHAPTER_PAD + 1.0;
                    let bw = w.min(thumbs::THUMB_W);
                    let bx = (k0 + kw * f - bw / 2.0).clamp(screen.left() + 8.0, screen.right() - 8.0 - bw);
                    chapter_box(&p, title, bx, bw, r.top() - 5.0, t);
                }
            }

            // ── Button row ────────────────────────────────────────────────────
            let row_y = screen.bottom() - ROW_FROM_BOTTOM;
            let left = screen.left();
            let right = screen.right();

            // (a live stream: how long it's been playing, then a red dot and "Live")
            let time_text = if live { fmt_time(app.time_pos) } else { format!("{} / {}", fmt_time(shown_t), fmt_time(shown_d)) };
            let time_font = FontId::new(14.5, FontFamily::Name("semibold".into()));
            let clock_w = steady_time(&p, &time_text, &time_font, white, None);
            const LIVE_GAP: f32 = 12.0;
            const LIVE_DOT: f32 = 4.0;
            let live_g = live.then(|| p.layout_no_wrap("Live".to_owned(), time_font.clone(), white));
            let time_w = clock_w + live_g.as_ref().map_or(0.0, |g| LIVE_GAP + LIVE_DOT * 2.0 + 6.0 + g.size().x);
            // (an online video's quality: as wide as its longest name, so nothing
            // in the row moves when it's changed)
            let quality_font = FontId::new(12.5, FontFamily::Name("semibold".into()));
            let quality_w = app.quality.as_ref().map(|q| {
                let w = |i| p.layout_no_wrap(q.label(i), quality_font.clone(), white).size().x;
                (0..q.list.len()).map(|i| w(Some(i))).fold(w(None), f32::max) + 14.0
            });
            let lay = row_layout(left, right, time_w, app.is_music(), quality_w);

            // Play / pause
            let c = pos2(lay.play, row_y);
            if hit(ui, c, "play", if app.is_playing { "Pause (Space)" } else { "Play (Space)" }, t).activated() {
                app.toggle_play_pause();
            }
            icon_play_pause(&p, c, white, play_pause_morph(ctx, app.is_playing));

            // Previous / next file in the same folder (dimmed when there isn't one)
            let dim = white.gamma_multiply(0.4);
            let thing = app.item_noun();
            let c = pos2(lay.prev, row_y);
            if app.has_prev() {
                if hit(ui, c, "prev", &format!("Previous {thing} (P)"), t).activated() { app.play_adjacent(-1); }
            } else {
                inert(ui, c, "prev");
            }
            icon_prev(&p, c, if app.has_prev() { white } else { dim });

            let c = pos2(lay.next, row_y);
            if app.has_next() {
                if hit(ui, c, "next", &format!("Next {thing} (N)"), t).activated() { app.play_adjacent(1); }
            } else {
                inert(ui, c, "next");
            }
            icon_next(&p, c, if app.has_next() { white } else { dim });

            // Time
            steady_time(&p, &time_text, &time_font, white, Some(pos2(lay.time_x, row_y - 1.0)));
            if let Some(g) = live_g {
                let dot = pos2(lay.time_x + clock_w + LIVE_GAP + LIVE_DOT, row_y);
                p.circle_filled(dot, LIVE_DOT, Color32::from_rgb(232, 17, 35).gamma_multiply(t));
                p.galley(pos2(dot.x + LIVE_DOT + 6.0, row_y - 1.0 - g.size().y / 2.0), g, white);
            }
            // The chapter playing (videos with chapters): "12:41 / 33:07 | Title",
            // cut short to the room before the buttons on the right
            if let Some(title) = chapter_at(&app.chapters, app.time_pos) {
                let x = lay.time_x + time_w + 10.0;
                let room = lay.mute - BTN_BOX / 2.0 - 14.0 - x;
                if room > 60.0 {
                    p.text(pos2(x, row_y - 1.0), Align2::LEFT_CENTER, "|", FontId::proportional(14.0), crate::white_alpha((90.0 * t) as u8));
                    let g = elide(&p, title, FontId::proportional(14.0), white, room - 14.0);
                    p.galley(pos2(x + 12.0, row_y - 1.0 - g.size().y / 2.0), g, white);
                }
            }

            // Volume icon (click = mute) + slider (the slider is left out when the
            // window is too narrow for it; the wheel and arrow keys still work)
            let c = pos2(lay.mute, row_y);
            if hit(ui, c, "mute", if app.muted { "Unmute (M)" } else { "Mute (M)" }, t).activated() {
                let m = !app.muted;
                app.set_mute(m);
            }
            let mute = silent_morph(ctx, app.muted, app.volume);
            icon_volume(&p, c, white, big_wave_morph(ctx, app.volume), mute);

            if let Some(space) = lay.vol_x {
            // (its grab area stops where the volume button's starts)
            let vr = Rect::from_min_max(pos2(space - VOL_GAP, row_y - 12.0), pos2(space + VOL_W + 8.0, row_y + 12.0));
            // The knob travels 4 px in from each end of the grey track, so at 0 % it
            // keeps clear of the volume button's hover (the track keeps its length)
            let (vl, vw) = (space + 4.0, VOL_W - 8.0);
            let vresp = ui.interact(vr, ui.scope_id().with("vol"), Sense::click_and_drag());
            // (the left button only, as the seek bar)
            let held = vresp.dragged_by(egui::PointerButton::Primary)
                || (vresp.is_pointer_button_down_on() && ctx.input(|i| i.pointer.primary_down()));
            app.vol_drag = held;
            if held {
                if let Some(pos) = vresp.interact_pointer_pos() {
                    let mut v = ((pos.x - vl) / vw).clamp(0.0, 1.0) as f64 * VOL_MAX;
                    // Gentle snap to 100 % so it's easy to land exactly on it
                    if (v - 100.0).abs() < 2.5 { v = 100.0; }
                    app.set_volume(v.round());
                    if app.muted {
                        app.set_mute(false);
                        mute_morph_set(ctx, false);
                    }
                    app.volume_osd = Some(std::time::Instant::now());
                    app.seek_osd = None; // (they show in the same place)
                }
            }
            // (muting, the level slides to nothing; unmuting, back)
            let ease = |x: f32| if x < 0.5 { 4.0 * x * x * x } else { 1.0 - (-2.0 * x + 2.0).powi(3) / 2.0 };
            let vf = (app.volume / VOL_MAX).clamp(0.0, 1.0) as f32 * (1.0 - ease(mute));
            let vhot = vresp.hovered() || vresp.dragged();
            pill(&p, Rect::from_min_max(pos2(space, row_y - 1.5), pos2(space + VOL_W, row_y + 1.5)), VOL_TRACK.gamma_multiply(t));
            // Small tick marking 100 % (everything right of it is boost)
            let x100 = vl + vw * (100.0 / VOL_MAX) as f32;
            p.line_segment(
                [pos2(x100, row_y - 4.0), pos2(x100, row_y + 4.0)],
                Stroke::new(1.0_f32, VOL_TRACK.gamma_multiply(t * 0.8)),
            );
            pill(&p, Rect::from_min_max(pos2(space, row_y - 1.5), pos2(vl + vw * vf, row_y + 1.5)), accent);
            draw_knob(&p, ctx.pixels_per_point(), pos2(vl + vw * vf, row_y), vhot, accent, t, false);
            }

            // Right-hand buttons
            let tint = |on: bool| if on { accent } else { white };

            // Rotate / mirror (left out when the window is too narrow)
            if let (Some(rx), Some(mx)) = (lay.rotate, lay.mirror) {
                let c = pos2(rx, row_y);
                // (left click clockwise, right click anticlockwise)
                let resp = hit(ui, c, "rotate", ROTATE_TIP, t);
                if let Some(d) = rotate_click(ui, &resp) { app.rotate_by(d); }
                icon_rotate(&p, c, tint(app.rotation != 0));

                let c = pos2(mx, row_y);
                if hit(ui, c, "mirror", "Mirror", t).activated() { app.toggle_mirror(); }
                icon_mirror(&p, c, tint(app.mirror));
            }

            // Repeat; while a playlist plays (which always plays on), the Playlist
            // button instead: click for the list, right-click to replay it at the end
            let c = pos2(lay.repeat, row_y);
            if app.playlist.is_some() {
                let n = app.folder_files.len();
                let noun = app.playlist_noun;
                let tip = format!(
                    "Playlist: {n} {noun} (L)\nRight-click: replay it when it ends ({})",
                    if app.playlist_replay { "on" } else { "off" }
                );
                let r = hit(ui, c, "repeat", &tip, t);
                // Panel open: the button stays lit, its highlight on as if pressed
                // (plus the hover's own when the mouse is on it)
                if app.adjust_ui.playlist_open {
                    p.rect_filled(Rect::from_center_size(c, vec2(BTN_BOX, BTN_BOX)), 8.0, crate::white_alpha((13.0 * t) as u8));
                }
                if r.activated() {
                    app.toggle_playlist_panel();
                }
                if r.secondary_clicked() {
                    app.playlist_replay = !app.playlist_replay;
                }
                icon_playlist(&p, c, tint(app.adjust_ui.playlist_open), app.playlist_replay.then_some(accent));
            } else {
                if hit(ui, c, "repeat", "Repeat this video or song", t).activated() { app.toggle_repeat(); }
                icon_repeat(&p, c, tint(app.repeat));
            }

            if let Some(cx) = lay.captions {
                let c = pos2(cx, row_y);
                let r = hit(ui, c, "captions", "Subtitles", t);
                app.subs_anchor = r.rect;
                if r.activated() { app.toggle_list_menu(ListMenu::Subs); }
                icon_captions(&p, c, white);
            }

            // An online video's quality: "1080p60", and the list to change it
            // (grey while the one picked is still opening; when it takes over, white
            // runs through the letters once)
            if let (Some((cx, w)), Some(q)) = (lay.quality, &app.quality) {
                let c = pos2(cx, row_y);
                let grey = white.gamma_multiply(0.5);
                let col = if q.opening() { grey } else { white };
                let mut label = p.layout_no_wrap(q.label(q.shown()), quality_font.clone(), col);
                if let (Some(t), false) = (q.arriving(), q.opening()) {
                    sweep(&mut label, grey, white, t);
                    ctx.request_repaint();
                }
                // (centred by its digits: the line box and the "p" would sit it high)
                let digits = p.layout_no_wrap("0".to_owned(), quality_font, col);
                let at = pos2(c.x - label.size().x / 2.0, ink_centred(&digits, c).y);
                let button = Rect::from_center_size(c, vec2(w, BTN_BOX));
                let r = hit_box(ui, button, button.expand2(vec2((BTN_STEP - BTN_BOX) / 2.0, 3.0)), "quality", "Quality", t, true);
                p.galley(at, label, col);
                app.quality_anchor = r.rect;
                if r.activated() { app.toggle_list_menu(ListMenu::Quality); }
            }

            let c = pos2(lay.ontop, row_y);
            if hit(ui, c, "ontop", "Always on top", t).activated() { app.toggle_on_top(ctx); }
            icon_compact(&p, c, tint(app.on_top));

            // (in full screen, the whole corner below the seek bar from this
            // button to the screen's edges is the button: the mouse can be flung
            // to the bottom right corner and clicked)
            let c = pos2(lay.fullscreen, row_y);
            let area = if app.is_fullscreen {
                Rect::from_min_max(pos2(c.x - BTN_STEP / 2.0, sr.bottom()), screen.right_bottom())
            } else {
                Rect::from_center_size(c, vec2(BTN_STEP, 34.0))
            };
            if hit_area(ui, c, area, "fs", "Full screen (Enter)", t, true).activated() { app.toggle_fullscreen(ctx); }
            icon_fullscreen(&p, c, white);

            // "More" → playback speed menu
            let c = pos2(lay.speed, row_y);
            let more = hit(ui, c, "more", "Playback speed", t);
            icon_speed(&p, c, white);
            app.speed_anchor = more.rect;
            if more.activated() {
                app.speed_menu = !app.speed_menu;
                app.list_menu = None;
            }
        });
}

// ── Control-row layout ────────────────────────────────────────────────────────
/// Horizontal centres of the control-row items for a window spanning left..right.
/// The first button's highlight starts exactly where the seek bar starts and the last
/// one ends where the seek bar ends.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RowLayout {
    pub(crate) play: f32,
    pub(crate) prev: f32,
    pub(crate) next: f32,
    pub(crate) time_x: f32,
    pub(crate) mute: f32,
    /// Left end of the volume slider track, or None when there's no room for it
    pub(crate) vol_x: Option<f32>,
    /// Rotate / mirror buttons, None when there's no room for them
    pub(crate) rotate: Option<f32>,
    pub(crate) mirror: Option<f32>,
    pub(crate) repeat: f32,
    /// None for songs (no picture to turn, no subtitles), as rotate / mirror
    pub(crate) captions: Option<f32>,
    /// An online video's quality button: its centre and width
    pub(crate) quality: Option<(f32, f32)>,
    pub(crate) ontop: f32,
    pub(crate) speed: f32,
    /// The last button, flush with the seek bar's right end
    pub(crate) fullscreen: f32,
}

/// `music`: a song is playing, so rotate, mirror and subtitles are left out.
/// `quality_w`: the width of the quality button, for an online video (the last to
/// go when the window is too narrow for everything).
pub(crate) fn row_layout(left: f32, right: f32, time_w: f32, music: bool, quality_w: Option<f32>) -> RowLayout {
    let half = BTN_BOX / 2.0;
    let play = left + SIDE + half;
    let prev = play + BTN_STEP;
    let next = prev + BTN_STEP;
    let time_x = next + half + 10.0;
    let time_end = time_x + time_w;

    let fullscreen = right - SIDE - half;
    let speed = fullscreen - BTN_STEP;
    let ontop = speed - BTN_STEP;
    let captions = ontop - BTN_STEP;
    let after = if music { ontop } else { captions }; // (the button right of it)
    // (the gap between two buttons' highlights is the same all along the row)
    let quality = quality_w.map(|w| (after - half - (BTN_STEP - BTN_BOX) - w / 2.0, w));
    let repeat = after - BTN_STEP - quality.map_or(0.0, |(_, w)| w + BTN_STEP - BTN_BOX);
    if quality.is_some() && repeat - BTN_STEP - half < time_end + 14.0 {
        return row_layout(left, right, time_w, music, None);
    }
    if music {
        let (mute, vol_x) = {
            let vol_x = repeat - half - 12.0 - VOL_W;
            let m = vol_x - VOL_GAP - half;
            if m - half >= time_end + 14.0 { (m, Some(vol_x)) } else { (repeat - BTN_STEP, None) }
        };
        return RowLayout { play, prev, next, time_x, mute, vol_x, rotate: None, mirror: None, repeat, captions: None, quality, ontop, speed, fullscreen };
    }

    // Then, right to left: mirror, rotate, the volume slider, the volume icon.
    // When the window is too narrow the slider goes first (the wheel and arrow
    // keys still set the volume), then rotate / mirror.
    let mirror = repeat - BTN_STEP;
    let rotate = mirror - BTN_STEP;
    let fits = |mute: f32| mute - half >= time_end + 14.0;
    let with_slider = |first: f32| {
        let vol_x = first - half - 12.0 - VOL_W;
        (vol_x - VOL_GAP - half, vol_x) // just room for the knob at 0 %
    };
    let (mute, vol_x, rotate, mirror) = {
        let (m, v) = with_slider(rotate);
        if fits(m) {
            (m, Some(v), Some(rotate), Some(mirror))
        } else if fits(rotate - BTN_STEP) {
            (rotate - BTN_STEP, None, Some(rotate), Some(mirror))
        } else {
            (repeat - BTN_STEP, None, None, None)
        }
    };
    RowLayout { play, prev, next, time_x, mute, vol_x, rotate, mirror, repeat, captions: Some(captions), quality, ontop, speed, fullscreen }
}

// ── Pop-ups ───────────────────────────────────────────────────────────────────
/// Pill in the top left: icon, value, and a slim bar showing `frac`
pub(crate) fn draw_osd(
    ctx: &egui::Context,
    icon: &dyn Fn(&egui::Painter, Pos2, Color32),
    label: &str,
    frac: f32,
    accent: Color32,
    alpha: f32,
) {
    let screen = ctx.viewport_rect();
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("osd")));
    let font = FontId::new(17.0, FontFamily::Name("semibold".into()));
    let label_w = p.layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE).size().x;
    // Top left, just below the menu button and lined up with it
    let size = vec2((label_w + 66.0).max(116.0).round(), 42.0);
    let rect = Rect::from_min_size(pos2(screen.left() + OSD_LEFT, screen.top() + OSD_TOP), size);
    osd_frame(&p, rect, alpha);

    let white = Color32::WHITE.gamma_multiply(alpha);
    icon(&p, pos2(rect.left() + 26.0, rect.center().y - 3.0), white);
    p.text(pos2(rect.right() - 16.0, rect.center().y - 3.0), Align2::RIGHT_CENTER, label, font, white);

    osd_bar(ctx, &p, rect.left() + 14.0, rect.right() - 14.0, rect.bottom() - 10.0, frac, accent, alpha);
}

/// The pop-ups' box: frosted glass like the tooltips (with their shadow and
/// hairline edge), rounder corners
fn osd_frame(p: &egui::Painter, rect: Rect, alpha: f32) {
    glass_box(p, rect, 8.0, alpha);
}

/// A pop-up's slim bar, filled to `frac` in the accent colour, its top at `top`
fn osd_bar(ctx: &egui::Context, p: &egui::Painter, left: f32, right: f32, top: f32, frac: f32, accent: Color32, alpha: f32) {
    // 4 px tall and lined up with whole screen pixels, so its round ends show
    let ppp = ctx.pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;
    let bar = Rect::from_min_max(pos2(snap(left), snap(top)), pos2(snap(right), snap(top + 4.0)));
    pill(p, bar, crate::white_alpha((22.0 * alpha) as u8));
    // (the accent fill 1 px inside a faint white track, so a faint white edge
    // shows round it, like the main seek bar's)
    let inner = bar.shrink(1.0);
    let fill = (inner.width() * frac.clamp(0.0, 1.0)).max(if frac > 0.0 { inner.height() } else { 0.0 });
    pill(p, Rect::from_min_max(inner.min, pos2(inner.left() + fill, inner.max.y)), accent.gamma_multiply(alpha));
}

/// A time ("0:02 / 7:39"): the ticking part drawn as it is, right-aligned in
/// a space as wide as it would be with every digit the font's widest, so the
/// "/ 7:39" after it stays still (the font's digits are of different widths).
/// The width, and drawn with its left side and middle at `at` if given.
fn steady_time(p: &egui::Painter, text: &str, font: &FontId, col: Color32, at: Option<Pos2>) -> f32 {
    let galley = |t: String| p.layout_no_wrap(t, font.clone(), col);
    let (now, rest) = text.find(" /").map_or((text, ""), |i| text.split_at(i));
    let widest = ('0'..='9').max_by(|a, b| galley(a.to_string()).size().x.total_cmp(&galley(b.to_string()).size().x)).unwrap_or('0');
    let space = galley(now.chars().map(|c| if c.is_ascii_digit() { widest } else { c }).collect()).size().x;
    let now_g = galley(now.to_owned());
    let rest_g = (!rest.is_empty()).then(|| galley(rest.to_owned()));
    let rest_w = rest_g.as_ref().map_or(0.0, |g| g.size().x);
    if let Some(a) = at {
        p.galley(pos2(a.x + space - now_g.size().x, a.y - now_g.size().y / 2.0), now_g, col);
        if let Some(g) = rest_g {
            p.galley(pos2(a.x + space, a.y - g.size().y / 2.0), g, col);
        }
    }
    space + rest_w
}

/// "🔊 55 %" with the volume level
pub(crate) fn draw_volume_osd(ctx: &egui::Context, volume: f64, muted: bool, accent: Color32, alpha: f32) {
    let label = if muted { "Muted".to_owned() } else { format!("{}%", volume.round() as i32) };
    // (its icon and level move with the bar's: see mute_morph)
    let mute = mute_morph(ctx, muted);
    let ease = |x: f32| if x < 0.5 { 4.0 * x * x * x } else { 1.0 - (-2.0 * x + 2.0).powi(3) / 2.0 };
    let frac = (volume / VOL_MAX) as f32 * (1.0 - ease(mute));
    let icon = silent_morph(ctx, muted, volume);
    let big = big_wave_morph(ctx, volume);
    draw_osd(ctx, &|p, c, col| icon_volume(p, c, col, big, icon), &label, frac, accent, alpha);
}

/// "1:02 / 3:21" after skipping with the arrow keys: where it now is, and the whole
/// length (how far it went stands in the seek bar's knob)
pub(crate) fn draw_seek_osd(ctx: &egui::Context, target: f64, duration: f64, alpha: f32) {
    let screen = ctx.viewport_rect();
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("osd")));
    let white = Color32::WHITE.gamma_multiply(alpha);
    let grey = Color32::from_rgb(168, 168, 168).gamma_multiply(alpha);
    let font = FontId::proportional(18.0);
    let now = fmt_time(target.max(0.0));
    let now_w = steady_time(&p, &now, &font, white, None);
    // (no length known, e.g. a live stream: just the time)
    let total = (duration > 0.0).then(|| p.layout_no_wrap(format!(" / {}", fmt_time(duration)), font.clone(), grey));
    let w = 15.0 + now_w + total.as_ref().map_or(0.0, |g| g.size().x) + 15.0;
    let rect = Rect::from_min_size(pos2(screen.left() + OSD_LEFT, screen.top() + OSD_TOP), vec2(w.round(), 38.0));
    osd_frame(&p, rect, alpha);
    let (x, cy) = (rect.left() + 15.0, rect.center().y);
    steady_time(&p, &now, &font, white, Some(pos2(x, cy)));
    if let Some(total) = total {
        p.galley(pos2(x + now_w, cy - total.size().y / 2.0), total, grey);
    }
}

// ── Dropping files: what's coming ─────────────────────────────────────────────
/// What's being dragged over the window, worked out from the file names
/// (Windows says which files they are while they're still being dragged)
#[derive(Clone)]
pub(crate) struct DropPreview {
    icon: DropIcon,
    /// In big letters: "FLAC", "MP4", "8 SONGS"…
    big: String,
    /// Under it: the file name, or how many of each format
    detail: String,
    /// "Drop to play", "Drop to play as a playlist", "Can't play this file"
    action: &'static str,
    playable: bool,
    /// An archive with several kinds in it: what to play is asked once it's dropped
    choose: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum DropIcon {
    Music,
    Video,
    Picture,
    Playlist,
    Unknown,
}

/// A folder: its playlist file, else its songs (else whatever in it plays). Looks
/// through it on disk: for another thread.
fn folder_preview(dir: &Path) -> DropPreview {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let folder = name(dir);
    match crate::files::folder_plan(dir, crate::settings::SortBy::Name, false) {
        crate::files::FolderPlan::Playlist(list) => {
            DropPreview { icon: DropIcon::Playlist, big: "PLAYLIST".to_owned(), detail: name(&list), action: "Drop to play", playable: true, choose: false }
        }
        crate::files::FolderPlan::Files(files) => {
            let kinds: Vec<Option<MediaKind>> = files.iter().map(|f| media_kind(&f.to_string_lossy())).collect();
            let all = |k: MediaKind| kinds.iter().all(|x| *x == Some(k));
            let noun = if all(MediaKind::Music) { "SONGS" } else if all(MediaKind::Video) { "VIDEOS" } else if all(MediaKind::Image) { "PICTURES" } else { "FILES" };
            DropPreview { icon: DropIcon::Playlist, big: format!("{} {noun}", files.len()), detail: folder, action: "Drop to play as a playlist", playable: true, choose: false }
        }
        crate::files::FolderPlan::Nothing => {
            DropPreview { icon: DropIcon::Unknown, big: "FOLDER".to_owned(), detail: folder, action: "Nothing to play in it", playable: false, choose: false }
        }
    }
}

/// What to say about the folder `dir`, dragged over the window: looked through on
/// another thread (a big one on a hard disk takes a while, and the video would stand
/// still meanwhile). "Looking inside…" if that takes a moment; None for that moment,
/// so it doesn't flash up for a folder read at once. (true: that's the answer)
fn peek_folder(app: &mut FluentMediaPlayer, ctx: &egui::Context, dir: &str) -> (Option<DropPreview>, bool) {
    const A_MOMENT: std::time::Duration = std::time::Duration::from_millis(120);
    if app.folder_peek.as_ref().is_none_or(|(d, ..)| d != dir) {
        let (tx, rx) = std::sync::mpsc::channel();
        let (path, ctx) = (std::path::PathBuf::from(dir), ctx.clone());
        let _ = std::thread::Builder::new().name("folder peek".into()).spawn(move || {
            let _ = tx.send(folder_preview(&path));
            ctx.request_repaint();
        });
        app.folder_peek = Some((dir.to_owned(), std::time::Instant::now(), rx));
    }
    let Some((_, since, rx)) = &app.folder_peek else { return (None, false) };
    if let Ok(d) = rx.try_recv() {
        return (Some(d), true);
    }
    if since.elapsed() < A_MOMENT {
        ctx.request_repaint_after(A_MOMENT - since.elapsed());
        return (None, false);
    }
    let detail = Path::new(dir).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (Some(DropPreview { icon: DropIcon::Playlist, big: "FOLDER".to_owned(), detail, action: "Looking inside\u{2026}", playable: true, choose: false }), false)
}

/// (`inside`: what's in it, when it's one archive)
fn drop_preview(paths: &[String], inside: Option<&Inside>) -> Option<DropPreview> {
    if paths.is_empty() {
        return None;
    }
    let ext = |p: &str| Path::new(p).extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
    let name = |p: &str| Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // An archive: what's in it ("ZIP" while it's being looked into)
    if let (Some(inside), [archive]) = (inside, paths) {
        let (big, detail) = (ext(archive), name(archive));
        return Some(match inside {
            Inside::Looking => DropPreview { icon: DropIcon::Playlist, big, detail, action: "Looking inside\u{2026}", playable: true, choose: false },
            Inside::Media(files) if files.len() == 1 => {
                let icon = match media_kind(&files[0]) {
                    Some(MediaKind::Music) => DropIcon::Music,
                    Some(MediaKind::Image) => DropIcon::Picture,
                    _ => DropIcon::Video,
                };
                DropPreview { icon, big: ext(&files[0]), detail: name(&files[0]), action: "Drop to play", playable: true, choose: false }
            }
            Inside::Media(files) => {
                let noun = match media_kind(&files[0]) {
                    Some(MediaKind::Music) => "SONGS",
                    Some(MediaKind::Image) => "PICTURES",
                    _ => "VIDEOS",
                };
                DropPreview { icon: DropIcon::Playlist, big: format!("{} {noun}", files.len()), detail, action: "Drop to play as a playlist", playable: true, choose: false }
            }
            Inside::Mixed(kinds) => {
                let n: usize = kinds.iter().map(|(_, f)| f.len()).sum();
                DropPreview { icon: DropIcon::Playlist, big: format!("{n} FILES"), detail, action: "Drop, then choose what to play", playable: true, choose: true }
            }
            Inside::Nothing => DropPreview { icon: DropIcon::Unknown, big, detail, action: "Nothing to play inside", playable: false, choose: false },
            Inside::Unreadable => DropPreview { icon: DropIcon::Unknown, big, detail, action: "Can't open this archive", playable: false, choose: false },
        });
    }
    let media: Vec<&String> = paths.iter().filter(|p| is_media_file(p) && !is_folder(p)).collect();
    // One thing to play: that file (or a playlist file on its own)
    let single = match (paths.len(), media.len()) {
        (_, 1) => Some(media[0].as_str()),
        (1, 0) => Some(paths[0].as_str()),
        _ => None,
    };
    if let Some(p) = single {
        let (icon, playable) = match media_kind(p) {
            Some(MediaKind::Music) => (DropIcon::Music, true),
            Some(MediaKind::Video) => (DropIcon::Video, true),
            Some(MediaKind::Image) => (DropIcon::Picture, true),
            None if is_playlist_file(p) => (DropIcon::Playlist, true),
            None => (DropIcon::Unknown, false),
        };
        let big = match ext(p) {
            e if e.is_empty() && Path::new(p).is_dir() => "FOLDER".to_owned(),
            e if e.is_empty() => "?".to_owned(),
            e => e,
        };
        let action = if playable { "Drop to play" } else { "Can't play this file" };
        return Some(DropPreview { icon, big, detail: name(p), action, playable, choose: false });
    }
    if media.is_empty() {
        return Some(DropPreview { icon: DropIcon::Unknown, big: format!("{} FILES", paths.len()), detail: String::new(), action: "Can't play these files", playable: false, choose: false });
    }
    // Several: a playlist of them ("8 SONGS", or videos, or just files when mixed)
    let n = media.len();
    let kinds: Vec<Option<MediaKind>> = media.iter().map(|p| media_kind(p)).collect();
    let all = |k: MediaKind| kinds.iter().all(|x| *x == Some(k));
    let noun = if all(MediaKind::Music) { "SONGS" } else if all(MediaKind::Video) { "VIDEOS" } else if all(MediaKind::Image) { "PICTURES" } else { "FILES" };
    // "FLAC ×6 · MP3 ×2", most first
    let mut counts: Vec<(String, usize)> = Vec::new();
    for p in &media {
        let e = ext(p);
        match counts.iter_mut().find(|(x, _)| *x == e) {
            Some((_, c)) => *c += 1,
            None => counts.push((e, 1)),
        }
    }
    counts.sort_by_key(|c| std::cmp::Reverse(c.1));
    let detail = counts.iter().take(4).map(|(e, c)| format!("{e} \u{d7}{c}")).collect::<Vec<_>>().join(" \u{b7} ");
    Some(DropPreview { icon: DropIcon::Playlist, big: format!("{n} {noun}"), detail, action: "Drop to play as a playlist", playable: true, choose: false })
}

/// Text whose colour runs across it along `colour(0…1)` (each glyph's
/// vertices recoloured by where they are)
fn gradient_text(p: &egui::Painter, centre: Pos2, text: &str, font: FontId, colour: &dyn Fn(f32) -> Color32) {
    let g = p.layout_no_wrap(text.to_owned(), font, Color32::WHITE);
    let ppp = p.ctx().pixels_per_point();
    let origin = ((centre - g.size() / 2.0) * ppp).round() / ppp;
    let w = g.size().x.max(1.0);
    // (a galley's vertices are relative to it, their texture coordinates in
    // font-atlas pixels: the same conversion egui makes when it draws text)
    let [tw, th] = p.ctx().fonts(|f| f.font_image_resolution());
    let uv_scale = vec2(1.0 / tw as f32, 1.0 / th as f32);
    for row in &g.rows {
        let mut m = row.visuals.mesh.clone();
        for v in &mut m.vertices {
            v.pos = origin + v.pos.to_vec2();
            v.uv = (v.uv.to_vec2() * uv_scale).to_pos2();
            let f = ((v.pos.x - origin.x) / w).clamp(0.0, 1.0);
            v.color = colour(f);
        }
        p.add(egui::Shape::mesh(m));
    }
}

/// The kind-of-file icon, drawn with lines `size` across; each piece coloured
/// by where it is across the icon
fn drop_icon(p: &egui::Painter, c: Pos2, size: f32, icon: DropIcon, colour: &dyn Fn(f32) -> Color32) {
    let k = size / 24.0;
    let w = (1.6 * k).max(1.5);
    let at = |x: f32, y: f32| pos2(c.x + (x - 12.0) * k, c.y + (y - 12.0) * k);
    let col_at = |x: f32| colour((x / 24.0).clamp(0.0, 1.0));
    let line = |pts: &[(f32, f32)]| {
        for s in pts.windows(2) {
            let mid = (s[0].0 + s[1].0) / 2.0;
            p.line_segment([at(s[0].0, s[0].1), at(s[1].0, s[1].1)], Stroke::new(w, col_at(mid)));
        }
    };
    let circle = |cx: f32, cy: f32, r: f32| {
        let pts: Vec<(f32, f32)> = (0..=32).map(|i| {
            let a = i as f32 / 32.0 * std::f32::consts::TAU;
            (cx + r * a.cos(), cy + r * a.sin())
        }).collect();
        line(&pts);
    };
    let rrect = |x0: f32, y0: f32, x1: f32, y1: f32, r: f32| {
        let mut pts = Vec::new();
        for (cx, cy, a0) in [(x1 - r, y0 + r, -90.0_f32), (x1 - r, y1 - r, 0.0), (x0 + r, y1 - r, 90.0), (x0 + r, y0 + r, 180.0)] {
            for i in 0..=6 {
                let a = (a0 + i as f32 * 15.0).to_radians();
                pts.push((cx + r * a.cos(), cy + r * a.sin()));
            }
        }
        pts.push(pts[0]);
        line(&pts);
    };
    match icon {
        DropIcon::Music => {
            line(&[(9.0, 18.0), (9.0, 6.0), (19.0, 4.0), (19.0, 16.0)]);
            circle(6.5, 18.0, 2.5);
            circle(16.5, 16.0, 2.5);
        }
        DropIcon::Video => {
            rrect(3.0, 6.0, 16.0, 18.0, 2.5);
            line(&[(16.0, 10.5), (21.0, 7.5), (21.0, 16.5), (16.0, 13.5)]);
        }
        DropIcon::Picture => {
            rrect(3.0, 5.0, 21.0, 19.0, 2.5);
            line(&[(3.5, 17.0), (9.0, 11.5), (13.0, 15.5), (15.5, 13.0), (20.5, 18.0)]);
            circle(15.5, 9.0, 1.6);
        }
        DropIcon::Playlist => {
            line(&[(4.0, 6.0), (16.0, 6.0)]);
            line(&[(4.0, 11.0), (16.0, 11.0)]);
            line(&[(4.0, 16.0), (11.0, 16.0)]);
            let tri = vec![at(15.0, 13.5), at(15.0, 19.5), at(20.0, 16.5)];
            p.add(egui::Shape::convex_polygon(tri, col_at(17.5), Stroke::NONE));
        }
        DropIcon::Unknown => {
            circle(12.0, 12.0, 8.5);
            line(&[(6.0, 6.0), (18.0, 18.0)]);
        }
    }
}

/// While files are dragged over the window: between the title bar and the
/// controls, the video blurs inside an accent-coloured frame (grey for
/// something it can't play), with an
/// icon for the kind of file, its format in big letters, and what dropping it
/// will do
pub(crate) fn draw_drop_overlay(app: &mut FluentMediaPlayer, ctx: &egui::Context) {
    let paths: Vec<String> = ctx.input(|i| {
        i.raw.hovered_files.iter().filter_map(|f| f.path.as_ref().map(|p| p.to_string_lossy().into_owned())).collect()
    });
    // A video open (playing or paused) and more of the same kind dragged over
    // it (MP4 over MP4): nothing at all, it just plays when dropped. A
    // different kind (an MKV over an MP4) gets the overlay.
    if quiet_drop(app, &paths) {
        app.drop_seen = None;
        return;
    }
    let inside = match paths.as_slice() {
        [p] if is_archive_file(p) && !app.drags_folder(&paths) => Some(app.peek_archive(p)),
        _ => None,
    };
    // (worked out once per set of files dragged, not every frame: a folder's is
    // read from the disk. An archive's changes as it's looked into, and costs
    // nothing: peek_archive keeps what it found.)
    if paths.is_empty() {
        app.drop_cache = None;
        app.folder_peek = None;
        app.forget_peek();
    }
    let preview = if inside.is_some() {
        drop_preview(&paths, inside.as_ref())
    } else {
        match &app.drop_cache {
            Some((p, d)) if *p == paths => d.clone(),
            _ => {
                let looking = app.folder_peek.as_ref().is_some_and(|(d, ..)| paths == [d.as_str()]);
                let (d, done) = match paths.as_slice() {
                    [dir] if looking || Path::new(dir).is_dir() => peek_folder(app, ctx, dir),
                    _ => (drop_preview(&paths, None), true),
                };
                if done {
                    app.drop_cache = Some((paths.clone(), d.clone()));
                }
                d
            }
        }
    };
    if let Some(d) = preview {
        paint_drop(ctx, app.accent, &d, None);
        app.drop_seen = Some(d);
        return;
    }
    // Let go: a short send-off (a third of a second) for songs, pictures and
    // playlists (a video just starts). Taken: the frame opens out a little and
    // everything fades; refused: it shakes its head, then fades. (Dragged away
    // again: it just goes.)
    if let Some(d) = app.drop_seen.take() {
        // (nor for an archive that asks what to play: the question takes its place)
        if ctx.input(|i| !i.raw.dropped_files.is_empty()) && d.icon != DropIcon::Video && !d.choose {
            app.drop_anim = Some((d, std::time::Instant::now()));
        }
    }
    if let Some((d, t0)) = &app.drop_anim {
        let k = t0.elapsed().as_secs_f32() / DROP_ANIM_SECS;
        if k >= 1.0 {
            app.drop_anim = None;
        } else {
            paint_drop(ctx, app.accent, d, Some(k));
            ctx.request_repaint();
        }
    }
}

impl FluentMediaPlayer {
    /// Whether a folder is among the `paths` dragged over the window (it may be called
    /// "Film.2019.mp4"). The disk is asked once per set of them, not every frame.
    fn drags_folder(&self, paths: &[String]) -> bool {
        let mut known = self.drag_folder.borrow_mut();
        if known.0 != paths {
            *known = (paths.to_vec(), paths.iter().any(|p| is_folder(p)));
        }
        known.1
    }
}

/// Videos of the same kind as the video that's open (playing or paused) being
/// dragged over it: no overlay (they just play when dropped)
pub(crate) fn quiet_drop(app: &FluentMediaPlayer, paths: &[String]) -> bool {
    let video_open = app.has_file && (app.video_kind == VideoKind::Video || matches!(media_kind(&app.current_file), Some(MediaKind::Video)));
    let ext = |p: &str| Path::new(p).extension().map(|e| e.to_string_lossy().to_lowercase());
    let open_ext = ext(&app.current_file);
    let mut media = paths.iter().filter(|p| is_media_file(p)).peekable();
    video_open
        && open_ext.is_some()
        && media.peek().is_some()
        && media.all(|p| matches!(media_kind(p), Some(MediaKind::Video)) && ext(p) == open_ext)
        && !app.drags_folder(paths)
}

/// How long the send-off after a drop takes
const DROP_ANIM_SECS: f32 = 0.32;

/// The drop overlay itself. `after`: how far through the send-off after the
/// drop (0…1), None while still dragging.
fn paint_drop(ctx: &egui::Context, accent: Color32, d: &DropPreview, after: Option<f32>) {
    let screen = ctx.viewport_rect();
    let area = Rect::from_min_max(
        pos2(screen.left(), screen.top() + WIN_BTN_H + 1.0),
        pos2(screen.right(), screen.bottom() - SEEK_FROM_BOTTOM - 12.0),
    );
    if area.height() < 60.0 {
        return;
    }
    let k = after.unwrap_or(0.0).clamp(0.0, 1.0);
    let out = 1.0 - (1.0 - k).powi(3); // (eased)
    let alpha = 1.0 - out;
    // Taken: opens out a little; refused: a quick shake that dies down
    let (grow, shake) = if d.playable {
        (14.0 * out, 0.0)
    } else {
        (0.0, (k * std::f32::consts::PI * 6.0).sin() * 9.0 * (1.0 - k))
    };
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("drop_overlay")));
    let acc = crate::splash::rgb(accent);
    let grey = move |_: f32| Color32::from_rgb(128, 128, 136).gamma_multiply(alpha);
    // (the start screen's teal → accent → violet, but mostly the accent: a
    // gentle shift across the letters rather than the full ribbon)
    let ribbon = move |f: f32| {
        let [r, g, b] = crate::splash::mix(acc, crate::splash::ribbon_colour(acc, f), 0.4);
        Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8).gamma_multiply(alpha)
    };
    let colour: &dyn Fn(f32) -> Color32 = if d.playable { &ribbon } else { &grey };

    // Inside a rounded frame 10 px in from the window's edges: the video blurred
    // (the frosted glass the menus use; a dark veil without it), outlined in
    // the accent colour (grey for something it can't play)
    let fr = area.shrink(10.0).expand(grow).translate(vec2(shake, 0.0));
    let r = 16.0;
    crate::glass::fill(&p, fr, r, Color32::from_black_alpha(170), alpha);
    let edge = if d.playable { accent } else { Color32::from_rgb(128, 128, 136) };
    p.rect_stroke(fr.shrink(1.0), r - 1.0, Stroke::new(2.0_f32, edge.gamma_multiply(alpha)), egui::StrokeKind::Middle);

    // The icon, the format, the details and what dropping does: centred
    // (growing a touch as it's taken)
    let s = (area.height() / 560.0).clamp(0.55, 1.4) * (1.0 + 0.06 * out);
    let cx = area.center().x + shake;
    let big = FontId::new((96.0 * s).round(), FontFamily::Name("semibold".into()));
    let icon_size = (64.0 * s).round();
    let gap = 14.0 * s;
    let big_h = big.size;
    let block = icon_size + gap + big_h + 14.0 * s + 18.0 + 8.0 + 20.0;
    let mut y = area.center().y - block / 2.0;
    drop_icon(&p, pos2(cx, y + icon_size / 2.0), icon_size, d.icon, colour);
    y += icon_size + gap;
    gradient_text(&p, pos2(cx, y + big_h / 2.0), &d.big, big, colour);
    y += big_h + 14.0 * s;
    if !d.detail.is_empty() {
        let dc = Color32::from_rgb(214, 214, 222).gamma_multiply(alpha);
        let g = elide(&p, &d.detail, FontId::proportional(14.0), dc, area.width() * 0.8);
        p.galley(pos2(cx - g.size().x / 2.0, y), g, dc);
    }
    y += 18.0 + 8.0;
    let col = if d.playable { Color32::WHITE } else { Color32::from_rgb(200, 200, 206) };
    p.text(pos2(cx, y), Align2::CENTER_TOP, d.action, FontId::new(16.0, FontFamily::Name("semibold".into())), col.gamma_multiply(alpha));
}

/// An archive with several kinds of file in it (305 pictures, 160 videos) was
/// opened: the drop box stays up and asks which to play, a button for each.
/// The number of the one clicked.
pub(crate) fn draw_archive_choice(ctx: &egui::Context, archive: &str, kinds: &[(MediaKind, Vec<String>)], accent: Color32) -> Option<usize> {
    let screen = ctx.viewport_rect();
    let area = Rect::from_min_max(
        pos2(screen.left(), screen.top() + WIN_BTN_H + 1.0),
        pos2(screen.right(), screen.bottom() - SEEK_FROM_BOTTOM - 12.0),
    );
    // (where the drop box was, so it carries straight on from the drop)
    let fr = area.shrink(10.0);
    if fr.height() < 40.0 {
        return None;
    }
    let mut picked = None;
    egui::Area::new(egui::Id::unique("archive_choice")).constrain(false).order(egui::Order::Foreground).fixed_pos(fr.min).show(ctx, |ui| {
        // (clicks around the buttons don't reach the video underneath)
        ui.allocate_rect(fr, Sense::click_and_drag());
        let p = ui.painter().clone();
        let r = 16.0;
        crate::glass::fill(&p, fr, r, Color32::from_black_alpha(170), 1.0);
        p.rect_stroke(fr.shrink(1.0), r - 1.0, Stroke::new(2.0_f32, accent), egui::StrokeKind::Middle);

        let cx = fr.center().x;
        let semibold = |size: f32| FontId::new(size, FontFamily::Name("semibold".into()));
        // The question, the buttons, and how to back out: centred
        let name = Path::new(archive).file_name().map_or_else(|| archive.to_owned(), |n| n.to_string_lossy().into_owned());
        let q1 = p.layout_no_wrap("What do you want to play from".to_owned(), FontId::proportional(17.0), Color32::from_rgb(226, 226, 232));
        let q2 = elide(&p, &format!("{name}?"), semibold(17.0), Color32::WHITE, fr.width() - 60.0);
        let (btn_h, gap) = (58.0, 16.0);
        let block = q1.size().y + 4.0 + q2.size().y + 28.0 + btn_h + 22.0 + 16.0;
        let mut y = fr.center().y - block / 2.0;
        p.galley(pos2(cx - q1.size().x / 2.0, y), q1.clone(), Color32::WHITE);
        y += q1.size().y + 4.0;
        p.galley(pos2(cx - q2.size().x / 2.0, y), q2.clone(), Color32::WHITE);
        y += q2.size().y + 28.0;

        // A button for each kind: its icon, how many, and what they are
        let icon_size = 28.0;
        let parts: Vec<(DropIcon, std::sync::Arc<egui::Galley>, std::sync::Arc<egui::Galley>)> = kinds
            .iter()
            .map(|(k, files)| {
                let one = files.len() == 1;
                let (icon, noun) = match k {
                    MediaKind::Video => (DropIcon::Video, if one { "video" } else { "videos" }),
                    MediaKind::Music => (DropIcon::Music, if one { "song" } else { "songs" }),
                    MediaKind::Image => (DropIcon::Picture, if one { "picture" } else { "pictures" }),
                };
                let n = p.layout_no_wrap(files.len().to_string(), semibold(26.0), Color32::WHITE);
                let w = p.layout_no_wrap(noun.to_owned(), FontId::proportional(16.0), Color32::WHITE);
                (icon, n, w)
            })
            .collect();
        let widths: Vec<f32> = parts.iter().map(|(_, n, w)| (22.0 + icon_size + 12.0 + n.size().x + 8.0 + w.size().x + 24.0).round()).collect();
        let total = widths.iter().sum::<f32>() + gap * (widths.len().saturating_sub(1)) as f32;
        let mut x = (cx - total / 2.0).round();
        for (i, ((icon, n, w), bw)) in parts.into_iter().zip(&widths).enumerate() {
            let b = Rect::from_min_size(pos2(x, y), vec2(*bw, btn_h));
            let resp = ui.interact(b, ui.scope_id().with(("archive_kind", i)), Sense::click());
            let hot = resp.hovered();
            if hot {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let (fill, edge) = if hot { (accent.gamma_multiply(0.16), accent) } else { (crate::white_alpha(14), crate::glass::BORDER) };
            p.rect_filled(b, 12.0, fill);
            p.rect_stroke(b.shrink(0.5), 11.5, Stroke::new(1.0_f32, edge), egui::StrokeKind::Middle);
            let icon_col = if hot { accent } else { Color32::from_rgb(232, 232, 238) };
            let mut bx = b.left() + 22.0;
            drop_icon(&p, pos2(bx + icon_size / 2.0, b.center().y), icon_size, icon, &move |_| icon_col);
            bx += icon_size + 12.0;
            p.galley(pos2(bx, b.center().y - n.size().y / 2.0), n.clone(), Color32::WHITE);
            bx += n.size().x + 8.0;
            let dim = Color32::from_rgb(207, 207, 214);
            p.galley(pos2(bx, b.center().y - w.size().y / 2.0 + 2.0), w, dim);
            if resp.clicked() {
                picked = Some(i);
            }
            x += bw + gap;
        }
        y += btn_h + 22.0;
        p.text(pos2(cx, y), Align2::CENTER_TOP, "Esc to cancel", FontId::proportional(12.5), Color32::from_rgb(154, 154, 163));
    });
    picked
}

// ── Picture mode ──────────────────────────────────────────────────────────────
/// Zoom in / out: a magnifying glass with a plus or a minus
fn icon_zoom(p: &egui::Painter, c: Pos2, col: Color32, plus: bool) {
    let g = pos2(c.x - 1.5 * K, c.y - 1.5 * K);
    p.circle_stroke(g, 6.0 * K, Stroke::new(SW, col));
    kpoly(p, c, &[(2.9, 2.9), (7.5, 7.5)], col, SW);
    p.line_segment([pos2(g.x - 3.0 * K, g.y), pos2(g.x + 3.0 * K, g.y)], Stroke::new(SW, col));
    if plus {
        p.line_segment([pos2(g.x, g.y - 3.0 * K), pos2(g.x, g.y + 3.0 * K)], Stroke::new(SW, col));
    }
}

/// Set as wallpaper: a monitor showing a little landscape
fn icon_wallpaper(p: &egui::Painter, c: Pos2, col: Color32) {
    // (drawn on a 24-unit grid around the middle, like the other icons)
    let at = |x: f32, y: f32| pos2(c.x + (x - 12.0) * K, c.y + (y - 12.0) * K);
    p.rect_stroke(Rect::from_min_max(at(3.0, 4.0), at(21.0, 16.5)), 1.8, Stroke::new(SW, col), egui::StrokeKind::Middle);
    p.line_segment([at(12.0, 16.5), at(12.0, 20.5)], Stroke::new(SW, col));
    p.line_segment([at(8.5, 20.5), at(15.5, 20.5)], Stroke::new(SW, col));
    kpoly(p, c, &[(-6.5, 2.0), (-3.0, -1.5), (-0.2, 1.3), (1.8, -0.7), (5.0, 2.5)], col, SW);
    p.circle_stroke(at(15.6, 8.0), 1.2 * K, Stroke::new(SW, col));
}

/// The rotate buttons' tooltip
const ROTATE_TIP: &str = "Rotate 90\u{b0} (R) \u{b7} right-click: the other way";

/// A rotate button let go of: 90 (left button, clockwise) or -90 (right button,
/// anticlockwise). (Which button is told by the one let go: a right-click that
/// moved a little counts as a drag, which `activated` takes too.)
fn rotate_click(ui: &egui::Ui, resp: &egui::Response) -> Option<i32> {
    let right_up = ui.input(|i| i.pointer.button_released(egui::PointerButton::Secondary));
    // (the right button counts here, also released after the pointer moved a
    // little, as the left one does for every button)
    let right = resp.clicked_by(egui::PointerButton::Secondary)
        || (resp.drag_stopped_by(egui::PointerButton::Secondary) && ui.input(|i| i.pointer.latest_pos()).is_some_and(|p| resp.rect.contains(p)));
    (resp.activated() || right).then_some(if right_up { -90 } else { 90 })
}

/// Previous / next picture: a chevron, like the arrows at the window's edges
fn icon_chevron(p: &egui::Painter, c: Pos2, col: Color32, left: bool) {
    let s = if left { 1.0 } else { -1.0 };
    kpoly(p, c, &[(3.5 * s, -7.5), (-4.0 * s, 0.0), (3.5 * s, 7.5)], col, SW);
}

/// Fit to window: a small frame inside four corners
fn icon_fit(p: &egui::Painter, c: Pos2, col: Color32) {
    for (sx, sy) in [(-1.0_f32, -1.0_f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        kpoly(p, c, &[(8.0 * sx, 3.5 * sy), (8.0 * sx, 7.5 * sy), (4.0 * sx, 7.5 * sy)], col, SW);
    }
    p.rect_stroke(Rect::from_center_size(c, vec2(8.0 * K, 6.5 * K)), 1.0, Stroke::new(SW, col), egui::StrokeKind::Middle);
}

/// A picture's tools, in a frosted pill floating at the bottom in place of the
/// controls: previous / next, zoom out / the zoom / zoom in, fit to the window, its own size,
/// rotate, mirror, set as wallpaper (a file here), full screen
pub(crate) fn draw_picture_bar(app: &mut FluentMediaPlayer, ctx: &egui::Context, t: f32) {
    let screen = ctx.viewport_rect();
    let white = Color32::WHITE.gamma_multiply(t);
    let accent = app.accent.gamma_multiply(t);
    let tint = |on: bool| if on { accent } else { white };
    // (between pictures, until the next one's size is known, the last zoom stays
    // shown rather than a dash for a moment: going through quickly, it flickered)
    let percent = app.picture_percent();
    let shown_id = egui::Id::unique("picture_zoom_shown");
    if let Some(z) = percent {
        ctx.data_mut(|d| d.insert_temp(shown_id, z));
    }
    let zoom_txt = percent
        .or_else(|| ctx.data(|d| d.get_temp::<f64>(shown_id)))
        .map_or_else(|| "\u{2013}".to_owned(), |z| format!("{z:.0}%"));

    // Laid out left to right: (play / pause |) ‹ › | − 62% + | fit 1:1 | rotate mirror | wallpaper | full screen
    const PAD: f32 = 8.0;
    const SEP: f32 = 17.0;
    const ZOOM_W: f32 = 50.0;
    // The bar is centred as it is for any picture; an animated GIF / WebP's play /
    // pause (and a divider) is added to its left, so the other buttons stay
    // where they always are. The bar opens out to the left for it (and closes
    // again) over a moment, and as it opens a soft highlight slides from where
    // its left end was over to the new button, then fades: there's a play
    // button now.
    // (while mpv hasn't said yet whether a GIF / WebP moves, which it does as it opens,
    // it stays as it was: from GIF to GIF it doesn't close and open again. Any other can't
    // be animated: it closes at once.)
    let open_id = egui::Id::unique("pic_play_open");
    let was_open = ctx.data(|d| d.get_temp::<bool>(open_id));
    let may_move = crate::gif_like(&app.look);
    let decided = app.pic_animated_known || !may_move || app.pic_since.elapsed().as_secs_f32() > 1.5;
    let open = if decided { app.pic_animated } else { was_open.unwrap_or(app.pic_animated) };
    ctx.data_mut(|d| d.insert_temp(open_id, open));
    let now = ctx.input(|i| i.time);
    let glow_id = egui::Id::unique("pic_play_glow");
    if open && was_open == Some(false) {
        ctx.data_mut(|d| d.insert_temp(glow_id, now));
    }
    // (closing quicker than opening: out of the way)
    let k = ctx.animate_bool_with_time_and_easing(egui::Id::unique("pic_play_k"), open, if open { 0.3 } else { 0.16 }, egui::emath::easing::cubic_out);
    let full = BTN_STEP + SEP;
    let extra = full * k;
    let width = |wallpaper: bool| {
        PAD * 2.0 + BTN_STEP * 2.0 + SEP + BTN_STEP * 2.0 + ZOOM_W + SEP + BTN_STEP * 2.0 + SEP + BTN_STEP * 2.0 + if wallpaper { SEP + BTN_STEP } else { 0.0 } + SEP + BTN_STEP
    };
    // (an animated picture in the narrowest window: no room for everything, so
    // the wallpaper button is left out there)
    let wallpaper = app.can_set_wallpaper() && width(true) + if k > 0.0 { full } else { 0.0 } <= screen.width() - 8.0;
    let base_w = width(wallpaper);
    let h = 42.0;
    // (kept inside the window: an animated picture's bar is a little wider than
    // the narrowest window, so there it moves right rather than losing its left end)
    // (its left end on a whole pixel; the rest of it doesn't move at all while
    // it opens: `after` is where the buttons it always has start)
    let left = ((screen.center().x - base_w / 2.0).round() - extra).max(screen.left() + 4.0);
    let after = left + extra + PAD;
    let rect = Rect::from_min_max(pos2(left.round(), screen.bottom() - 12.0 - h), pos2(left + extra + base_w, screen.bottom() - 12.0));

    egui::Area::new(egui::Id::unique("picture_bar")).constrain(false).order(egui::Order::Foreground).fixed_pos(rect.min).show(ctx, |ui| {
        // (its blank parts are like the picture behind: right-click for the menu)
        let bg = ui.interact(rect, ui.scope_id().with("pill_bg"), Sense::click_and_drag());
        if bg.hovered() {
            app.blank_hover = true;
        }
        let p = ui.painter().clone();
        // Lighter glass than the menus (it sits over the picture all the time);
        // edge and dividers as the menus have them
        crate::glass::fill_tinted(&p, rect, 14.0, crate::glass::MENU_BG.gamma_multiply(0.85), t, 0.42);
        p.rect_stroke(rect.shrink(0.5), 13.5, Stroke::new(1.0_f32, crate::glass::edge(crate::glass::BORDER).gamma_multiply(t)), egui::StrokeKind::Middle);

        let y = rect.center().y;
        let mut x = rect.left() + PAD;
        let sep = |p: &egui::Painter, x: f32| {
            p.line_segment([pos2(x, y - 9.0), pos2(x, y + 9.0)], Stroke::new(1.0_f32, crate::glass::BORDER.gamma_multiply(t)));
        };
        let button = |ui: &mut egui::Ui, x: &mut f32, id: &str, tip: &str| {
            let c = pos2(*x + BTN_STEP / 2.0, y);
            *x += BTN_STEP;
            (hit(ui, c, id, tip, t).activated(), c)
        };

        // Play / pause an animated picture: the video player's own button
        // (same icon and the same pause-to-play morph). Shown only as far as
        // the bar has opened for it, and fading in once it has room.
        if k > 0.0 {
            let c = pos2(x + BTN_STEP / 2.0, y);
            // (the highlight: from the left end's old button to this one in the
            // first half, then fading. Under the icons.)
            const GLOW_SECS: f64 = 0.75;
            let since = ctx.data(|d| d.get_temp::<f64>(glow_id)).map(|t0| now - t0);
            if let Some(e) = since.filter(|e| (0.0..GLOW_SECS).contains(e)) {
                let q = (e / GLOW_SECS) as f32;
                let along = egui::emath::easing::cubic_out((q / 0.55).min(1.0));
                let alpha = if q < 0.15 { q / 0.15 } else if q < 0.55 { 1.0 } else { 1.0 - (q - 0.55) / 0.45 };
                let from = after + BTN_STEP / 2.0;
                let gx = from + (c.x - from) * along;
                p.rect_filled(Rect::from_center_size(pos2(gx, y), vec2(BTN_BOX, BTN_BOX)), 8.0, crate::white_alpha((10.0 * alpha * t) as u8));
                ctx.request_repaint();
            }
            if open && k > 0.6 {
                if hit(ui, c, "pic_play", if app.is_playing { "Pause (Space)" } else { "Play (Space)" }, t).activated() {
                    app.toggle_play_pause();
                }
            }
            let shown = p.with_clip_rect(Rect::from_min_max(rect.min, pos2(after - PAD, rect.max.y)));
            let fade = ((k - 0.35) / 0.65).clamp(0.0, 1.0);
            icon_play_pause(&shown, c, white.gamma_multiply(fade), play_pause_morph(ctx, app.is_playing));
            let sx = x + BTN_STEP + SEP / 2.0;
            shown.line_segment([pos2(sx, y - 9.0), pos2(sx, y + 9.0)], Stroke::new(1.0_f32, crate::glass::BORDER.gamma_multiply(t * fade)));
        }
        x = after;

        // Previous / next picture (greyed out at either end of the folder)
        for (delta, left) in [(-1_isize, true), (1, false)] {
            let tip = if left { "Previous picture (\u{2190})" } else { "Next picture (\u{2192})" };
            let c = pos2(x + BTN_STEP / 2.0, y);
            x += BTN_STEP;
            let id = if left { "pic_prev" } else { "pic_next" };
            let can = app.step_index(delta).is_some();
            // (none that way: greyed, and no hover, tooltip or click, like the
            // video bar's)
            if can {
                let resp = hit(ui, c, id, tip, t);
                step_clicks(app, ctx, &resp, delta);
            } else {
                inert(ui, c, id);
            }
            icon_chevron(&p, c, if can { white } else { white.gamma_multiply(0.35) }, left);
        }
        sep(&p, x + SEP / 2.0);
        x += SEP;

        let (go, c) = button(ui, &mut x, "zoom_out", "Zoom out (mouse wheel)");
        icon_zoom(&p, c, white, false);
        if go {
            app.picture_zoom_by(-1.0, None);
        }
        // The zoom (just shown: fit has its own button)
        let zr = Rect::from_min_size(pos2(x, y - 15.0), vec2(ZOOM_W, 30.0));
        p.text(zr.center(), Align2::CENTER_CENTER, &zoom_txt, FontId::new(12.5, FontFamily::Name("semibold".into())), white);
        x += ZOOM_W;
        let (go, c) = button(ui, &mut x, "zoom_in", "Zoom in (mouse wheel)");
        icon_zoom(&p, c, white, true);
        if go {
            app.picture_zoom_by(1.0, None);
        }

        sep(&p, x + SEP / 2.0);
        x += SEP;
        let (go, c) = button(ui, &mut x, "fit", "Fit to window");
        icon_fit(&p, c, tint(app.pic_zoom == 0.0 && app.pic_pan == (0.0, 0.0)));
        if go {
            app.picture_fit();
        }
        let (go, c) = button(ui, &mut x, "actual", "Actual size (100%)");
        p.text(c, Align2::CENTER_CENTER, "1:1", FontId::new(12.5, FontFamily::Name("semibold".into())), tint(app.picture_is_actual()));
        if go {
            app.picture_actual();
        }

        sep(&p, x + SEP / 2.0);
        x += SEP;
        // (left click clockwise, right click anticlockwise)
        let c = pos2(x + BTN_STEP / 2.0, y);
        x += BTN_STEP;
        let resp = hit(ui, c, "rotate", ROTATE_TIP, t);
        icon_rotate(&p, c, tint(app.rotation != 0));
        if let Some(d) = rotate_click(ui, &resp) {
            app.rotate_by(d);
        }
        let (go, c) = button(ui, &mut x, "mirror", "Mirror");
        icon_mirror(&p, c, tint(app.mirror));
        if go {
            app.toggle_mirror();
        }
        if wallpaper {
            sep(&p, x + SEP / 2.0);
            x += SEP;
            let (go, c) = button(ui, &mut x, "wallpaper", "Set as wallpaper");
            icon_wallpaper(&p, c, white);
            if go {
                app.set_wallpaper();
            }
        }

        sep(&p, x + SEP / 2.0);
        x += SEP;
        let (go, c) = button(ui, &mut x, "fs", "Full screen (Enter)");
        icon_fullscreen(&p, c, white);
        if go {
            app.toggle_fullscreen(ctx);
        }
    });
}

/// Where a picture's previous (left) / next arrow is: 70 × 160 at the side,
/// in the middle
pub(crate) fn picture_arrow_rect(screen: Rect, left: bool) -> Rect {
    let (w, h) = (94.0, 160.0_f32.min(screen.height() - TOP_H - 90.0).max(60.0));
    let x0 = if left { screen.left() } else { screen.right() - w };
    Rect::from_min_size(pos2(x0, (screen.center().y - h / 2.0).round()), vec2(w, h))
}

/// A previous / next picture button's clicks. Pressing it starts opening that
/// picture already, unseen; letting go on it shows it, letting go elsewhere
/// forgets it (see step_press)
fn step_clicks(app: &mut FluentMediaPlayer, ctx: &egui::Context, resp: &egui::Response, delta: isize) {
    let (pressed, released, at) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.latest_pos()));
    // (the press is its own, not one on a menu or panel lying over it)
    if pressed && resp.is_pointer_button_down_on() {
        app.step_press(delta, resp.id);
    }
    if released && app.step_pressed(resp.id) {
        app.step_release(at.is_some_and(|p| resp.rect.contains(p)));
    } else if resp.clicked() {
        app.play_adjacent(delta);
    }
}

/// Previous / next picture: a tall strip with a thin arrow at each side of the
/// window, shown while the pointer is on it
pub(crate) fn draw_picture_arrows(app: &mut FluentMediaPlayer, ctx: &egui::Context) {
    if app.folder_files.len() < 2 {
        return;
    }
    let screen = ctx.viewport_rect();
    // (the strip along the window's edge resizes the window, see hit_edge: it isn't
    // the arrow's, or resizing went to another picture as well. In full screen or
    // maximised there's none, and the arrow reaches the screen's edge.)
    let edge = if app.is_fullscreen || app.is_maximized(ctx) { 0.0 } else { RESIZE_EDGE };
    for (delta, left) in [(-1_isize, true), (1, false)] {
        let id = egui::Id::unique(("picture_arrow", left));
        // (not on the side the playlist is open on). Its hover shading is
        // forgotten while it's away: else, after the first picture was reached
        // with this arrow, the next picture brought it back still shaded, fading
        // out, a flash of an arrow not even pointed at.
        if app.step_index(delta).is_none() || (!left && app.adjust_ui.playlist_open) {
            ctx.animate_bool_with_time(id, false, 0.0);
            continue;
        }
        let mut r = picture_arrow_rect(screen, left);
        // (clear of the playlist's tab on the right edge, should a small window
        // leave no room for the tab above it: below it)
        let tab = app.adjust_ui.playlist_tab;
        if !left && tab.is_positive() && r.intersects(tab.expand(6.0)) {
            r = r.translate(vec2(0.0, tab.bottom() + 8.0 - r.top()));
        }
        egui::Area::new(id).constrain(false).order(egui::Order::Foreground).fixed_pos(r.min).show(ctx, |ui| {
            // (a drag that starts on it is its own: not passed on to the picture
            // underneath, which would move it or the window)
            let mut hit_r = r;
            if left {
                hit_r.min.x += edge;
            } else {
                hit_r.max.x -= edge;
            }
            let resp = ui.interact(hit_r, id.with("hit"), Sense::click_and_drag());
            let hot = resp.hovered();
            let a = ctx.animate_bool_with_time(id, hot, 0.12);
            // (the usual arrow over them, not the pointing hand)
            if a > 0.0 {
                let p = ui.painter();
                let rounding = if left {
                    egui::CornerRadius { nw: 0, sw: 0, ne: 10, se: 10 }
                } else {
                    egui::CornerRadius { nw: 10, sw: 10, ne: 0, se: 0 }
                };
                p.rect_filled(r, rounding, Color32::from_black_alpha((128.0 * a) as u8));
                // A thin chevron, 44 px tall (a little toward the window's edge, so it
                // looks centred: a chevron's weight is in its open side)
                let c = r.center() + vec2(if left { -3.0 } else { 3.0 }, 0.0);
                let dx = if left { 10.0 } else { -10.0 };
                // (one joined line, 2.6 px, so the point is clean; bolder than before)
                let stroke = Stroke::new(2.6_f32, Color32::WHITE.gamma_multiply(a));
                p.add(egui::Shape::line(vec![pos2(c.x + dx, c.y - 22.0), pos2(c.x - dx, c.y), pos2(c.x + dx, c.y + 22.0)], stroke));
            }
            step_clicks(app, ctx, &resp, delta);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Over a picture the title bar is as low as the window's buttons, and the name's
    /// second line; under it, and in full screen beside the name, the picture is dragged
    #[test]
    fn the_title_bar_leaves_the_picture_free() {
        let bar = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, TOP_H));
        let on = |picture, fullscreen, x, y| title_bar_parts(bar, picture, fullscreen, 680.0, 130.0).iter().any(|r| r.contains(pos2(x, y)));
        for fullscreen in [false, true] {
            assert!(on(true, fullscreen, 300.0, 20.0), "the name");
            assert!(on(true, fullscreen, 100.0, 42.0), "its second line");
            assert!(on(true, fullscreen, 20.0, 0.0), "over the menu button");
            assert!(!on(true, fullscreen, 300.0, 45.0), "under the name");
            assert!(!on(true, fullscreen, 1000.0, 45.0), "under the strip");
            assert!(!on(true, fullscreen, 100.0, 60.0), "under the second line");
            // (what's under the bar of a video does the same as the bar)
            assert!(on(false, fullscreen, 1000.0, 60.0), "a video");
        }
        assert!(on(true, false, 1000.0, 20.0), "the window is moved by the whole strip");
        assert!(!on(true, true, 1000.0, 20.0), "in full screen there's none to move");
    }

    /// The seconds skipped, as they stand in the seek bar's knob
    #[test]
    fn how_far_a_skip_went() {
        let said: Vec<String> = [5.0, 15.0, -5.0, -15.0, 59.8, 4.6, -3.2, 60.0, 65.0, -605.0].map(skip_label).into();
        assert_eq!(said, ["+5", "+15", "\u{2212}5", "\u{2212}15", "+1:00", "+5", "\u{2212}3", "+1:00", "+1:05", "\u{2212}10:05"]);
    }

    /// The knob grows into the pill round its own place, and at the bar's ends the
    /// pill stays inside them. It never reaches the buttons under the bar.
    #[test]
    fn the_knob_grows_into_the_skip() {
        let ends = (20.0, 1000.0);
        for x in [27.5, 40.0, 500.0, 992.5] {
            assert_eq!(skip_pill(pos2(x, 600.0), ends, 23.0, 0.0).center(), pos2(x, 600.0));
            let mut width = 0.0;
            for i in 0..=20 {
                let r = skip_pill(pos2(x, 600.0), ends, 23.0, i as f32 / 20.0);
                // (but for the last digit of the numbers)
                assert!(r.left() > ends.0 - 0.001 && r.right() < ends.1 + 0.001 && r.contains(pos2(x, 600.0)), "{x}: {r:?}");
                assert!(r.width() > width && r.center().y == 600.0, "{x}: {r:?}");
                assert!(r.bottom() <= 600.0 + SEEK_FROM_BOTTOM - ROW_FROM_BOTTOM - BTN_BOX / 2.0, "{r:?}");
                width = r.width();
            }
            assert!(width >= 23.0 + 16.0, "room beside the text");
        }
        // (a short one is still a pill, not a circle)
        let r = skip_pill(pos2(500.0, 600.0), ends, 10.0, 1.0);
        assert!(r.width() > r.height() * 1.2, "{r:?}");
    }

    /// At every window width: nothing in the row overlaps, and the quality button
    /// has the same gap to its neighbours as the others
    #[test]
    fn button_row() {
        for music in [false, true] {
            for quality in [None, Some(48.0), Some(66.0)] {
                for width in 420..1700 {
                    let l = row_layout(0.0, width as f32, 90.0, music, quality);
                    let half = BTN_BOX / 2.0;
                    let mut ends: Vec<(f32, f32)> = [Some(l.mute), l.rotate, l.mirror, Some(l.repeat), l.captions, Some(l.ontop), Some(l.speed), Some(l.fullscreen)]
                        .into_iter()
                        .flatten()
                        .map(|c| (c - half, c + half))
                        .collect();
                    ends.extend(l.quality.map(|(c, w)| (c - w / 2.0, c + w / 2.0)));
                    ends.extend(l.vol_x.map(|x| (x, x + VOL_W)));
                    ends.sort_by(|a, b| a.0.total_cmp(&b.0));
                    assert!(ends.windows(2).all(|w| w[1].0 - w[0].1 > 3.99), "{width} {music} {quality:?}: {ends:?}");
                    assert!(l.mute - half >= l.time_x + 90.0 || width < 480, "{width} {music} {quality:?}");
                    // (left out only when the window is really narrow)
                    assert!(l.quality.is_some() || quality.is_none() || width < 560, "{width} {music}");
                }
            }
        }
    }
}
