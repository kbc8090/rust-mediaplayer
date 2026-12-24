//! Menus and panels: the main menu (with its submenu), the playback speed menu, the keyboard
//! shortcuts panel and the info panel (Tab).

use super::*;

// ── Keyboard shortcuts panel (menu) ───────────────────────────────────────────
/// Keys (each drawn as a key cap) and what they do
pub(crate) const SHORTCUTS: &[(&[&str], &str)] = &[
    (&["Space"], "Play / pause"),
    (&["\u{2190}", "\u{2192}"], "Back / forward 5 seconds"),
    (&["D"], "Previous frame"),
    (&["F"], "Next frame"),
    (&["\u{2191}", "\u{2193}"], "Volume up / down"),
    (&["Mouse wheel"], "Volume up / down"),
    (&["\u{2190}", "\u{2192}"], "Pictures: previous / next"),
    (&["Mouse wheel"], "Pictures: zoom"),
    (&["M"], "Mute"),
    (&["P"], "Previous file"),
    (&["N"], "Next file"),
    (&["Enter"], "Full screen"),
    (&["Double-click"], "Full screen"),
    (&["Right-click"], "Main menu"),
    (&["Esc"], "Leave full screen / close menu"),
    (&["R"], "Rotate 90\u{b0}"),
    (&["Ctrl+O"], "Open file(s)"),
    (&["Ctrl+U"], "Open URL"),
    (&["Ctrl+S"], "Save video as (online videos)"),
    (&["Ctrl+Shift+S"], "Save clip as"),
    (&["[  ]"], "Clip: start / end at the playhead"),
    (&["Z"], "Clip: zoom the seek bar in / out"),
    (&["Ctrl+V"], "Play a copied link"),
    (&["E"], "Picture & Sound"),
    (&["L"], "Playlist (while one plays)"),
    (&["Right-click"], "Seek a song in the playlist"),
    (&["Tab"], "Video info"),
    (&["H"], "Next decoding method"),
    (&["Media keys"], "Play / pause, next, previous"),
];

pub(crate) fn draw_shortcuts(app: &mut FluentMediaPlayer, ctx: &egui::Context) {
    if !app.show_keys {
        return;
    }
    const COL_W: f32 = 390.0;
    const HEAD_H: f32 = 48.0;
    const ROW_H: f32 = 28.0;
    const PAD: f32 = 10.0;
    let screen = ctx.viewport_rect();
    // Two columns side by side (playback on the left, files and panels on the
    // right), or one long list if the window is too narrow for both
    let cols = if screen.width() - 24.0 >= COL_W * 2.0 + 1.0 { 2 } else { 1 };
    let rows = SHORTCUTS.len().div_ceil(cols);
    let full_h = HEAD_H + rows as f32 * ROW_H + PAD;
    let size = vec2((COL_W * cols as f32 + (cols - 1) as f32).min(screen.width() - 24.0), full_h.min(screen.height() - 40.0));
    let ppp = ctx.pixels_per_point();
    let r0 = Rect::from_center_size(screen.center(), size);
    let rect = Rect::from_min_size(pos2((r0.left() * ppp).round() / ppp, (r0.top() * ppp).round() / ppp), size);

    // A click anywhere outside the panel closes it
    let pressed_outside = ctx.input(|i| {
        i.pointer.any_pressed() && i.pointer.press_origin().is_some_and(|o| !rect.contains(o))
    });
    if pressed_outside {
        app.show_keys = false;
        return;
    }

    let id = egui::Id::unique("shortcuts");
    let mut close = false;
    egui::Area::new(id).constrain(false)
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            // Keep the player's clicks / drags away from the video behind
            ui.allocate_rect(screen, Sense::click_and_drag());
            let p = ui.painter().clone();
            adjust::panel_frame(&p, rect);
            ui.interact(rect, ui.scope_id().with("panel"), Sense::click_and_drag());

            let text = Color32::from_rgb(240, 240, 240);
            p.text(
                pos2(rect.left() + 18.0, rect.top() + HEAD_H / 2.0),
                Align2::LEFT_CENTER,
                "Keyboard shortcuts",
                FontId::new(15.0, FontFamily::Name("semibold".into())),
                text,
            );

            // Close button (top right)
            let xr = Rect::from_center_size(pos2(rect.right() - 24.0, rect.top() + HEAD_H / 2.0), vec2(30.0, 30.0));
            let xb = ui.interact(xr, ui.scope_id().with("close"), Sense::click_and_drag());
            if let Some(c) = adjust::state_fill(&xb) {
                p.rect_filled(xr, 4.0, c);
            }
            let c = xr.center();
            for (a, b) in [((-5.0, -5.0), (5.0, 5.0)), ((-5.0, 5.0), (5.0, -5.0))] {
                p.line_segment([c + vec2(a.0, a.1), c + vec2(b.0, b.1)], Stroke::new(1.2_f32, text));
            }
            if xb.activated() {
                close = true;
            }
            p.line_segment(
                [pos2(rect.left() + 1.0, rect.top() + HEAD_H - 0.5), pos2(rect.right() - 1.0, rect.top() + HEAD_H - 0.5)],
                Stroke::new(1.0_f32, glass::BORDER),
            );

            // The line between the columns
            if cols == 2 {
                let x = rect.left() + COL_W + 0.5;
                p.line_segment([pos2(x, rect.top() + HEAD_H + 10.0), pos2(x, rect.bottom() - 10.0)], Stroke::new(1.0_f32, glass::BORDER));
            }

            // The list (scrolls if the window is too short for all of it)
            let list = Rect::from_min_max(pos2(rect.left(), rect.top() + HEAD_H + 4.0), pos2(rect.right(), rect.bottom() - 6.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list).layout(egui::Layout::top_down(egui::Align::Min)));
            egui::ScrollArea::vertical().max_height(list.height()).show(&mut child, |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                for r in 0..rows {
                    let (line, _) = ui.allocate_exact_size(vec2(list.width() - 8.0, ROW_H), Sense::hover());
                    let p = ui.painter();
                    for c in 0..cols {
                        let Some((keys, what)) = SHORTCUTS.get(c * rows + r) else { continue };
                        let row = line.translate(vec2(c as f32 * (COL_W + 1.0), 0.0));
                        let mut x = row.left() + 18.0;
                        for key in keys.iter() {
                            let g = p.layout_no_wrap(
                                key.to_string(),
                                FontId::new(12.5, FontFamily::Name("semibold".into())),
                                text,
                            );
                            let cap = Rect::from_min_size(pos2(x, row.center().y - 10.5), vec2((g.size().x + 14.0).max(24.0), 21.0));
                            p.rect_filled(cap, 4.0, Color32::from_rgb(64, 64, 66));
                            p.rect_filled(
                                Rect::from_min_max(pos2(cap.left() + 1.0, cap.bottom() - 2.0), pos2(cap.right() - 1.0, cap.bottom())),
                                2.0,
                                Color32::from_rgb(52, 52, 54),
                            );
                            p.galley(cap.center() - g.size() / 2.0 - vec2(0.0, 0.5), g, text);
                            x = cap.right() + 6.0;
                        }
                        p.text(pos2(row.left() + 150.0, row.center().y), Align2::LEFT_CENTER, *what, FontId::proportional(13.5), text);
                    }
                }
            });
        });
    ctx.move_to_top(egui::LayerId::new(egui::Order::Foreground, id));
    if close {
        app.show_keys = false;
    }
}

// ── Main menu (top left) ──────────────────────────────────────────────────────
pub(crate) enum MenuRow<'a> {
    Item { key: &'a str, label: &'a str, hint: Option<&'a str>, mark: Mark },
    /// Opens a submenu to the right; `hint` is the current choice, shown at the right
    Sub { key: &'a str, label: &'a str, hint: &'a str },
    /// Centred heading
    Title(&'a str),
    /// An item that can't be used right now (greyed out, does nothing)
    Off { label: &'a str, hint: Option<&'a str> },
    Sep,
}

/// What's drawn in front of a menu item: nothing, a check mark (on/off setting) or a
/// dot (one choice out of several, like Explorer's "Sort by")
pub(crate) enum Mark {
    None,
    Check(bool),
    Dot(bool),
}

pub(crate) const SORT_CHOICES: [(SortBy, &str); 4] = [
    (SortBy::Name, "Name"),
    (SortBy::Modified, "Date modified"),
    (SortBy::Created, "Date created"),
    (SortBy::Size, "Size"),
];

/// "Ascending" / "Descending" in words that fit the sort
pub(crate) fn order_labels(by: SortBy) -> (&'static str, &'static str) {
    match by {
        SortBy::Name => ("A to Z", "Z to A"),
        SortBy::Size => ("Smallest first", "Largest first"),
        SortBy::Modified | SortBy::Created => ("Oldest first", "Newest first"),
    }
}

/// The layer popup menus (main, speed, text field, dropdowns) live on: above every
/// panel. (On the panels' own layer they'd end up underneath one once they'd been
/// closed and opened again, because egui keeps the last stacking order.)
pub(crate) const POPUP: egui::Order = egui::Order::Debug;

pub(crate) const MENU_ITEM_H: f32 = 28.0;

/// From a menu's edge to its rows' highlights (the same as in the panels)
pub(crate) const MENU_PAD: f32 = adjust::EDGE;

/// A separator row: its line with a 4 px gap above and below
pub(crate) const MENU_SEP_H: f32 = 9.0;

/// Hovering a row this long opens its submenu (or closes another one)
pub(crate) const SUBMENU_DELAY: f32 = 0.3;

pub(crate) fn menu_row_h(r: &MenuRow) -> f32 {
    MenuSize::NORMAL.row_h(r)
}

/// Row sizes and fonts of a menu: the main menu, or the smaller speed menu
#[derive(Clone, Copy)]
pub(crate) struct MenuSize {
    pub(crate) item_h: f32,
    pub(crate) sep_h: f32,
    pub(crate) font: f32,
    pub(crate) small_font: f32,
    /// Distance of the text / the mark from the row's left edge
    pub(crate) text_x: f32,
    pub(crate) mark_x: f32,
}

impl MenuSize {
    const NORMAL: Self = Self { item_h: MENU_ITEM_H, sep_h: MENU_SEP_H, font: 14.5, small_font: 13.5, text_x: 28.0, mark_x: 14.0 };
    const COMPACT: Self = Self { item_h: 22.0, sep_h: MENU_SEP_H, font: 13.0, small_font: 12.5, text_x: 22.0, mark_x: 11.0 };

    pub(crate) fn row_h(&self, r: &MenuRow) -> f32 {
        match r {
            MenuRow::Sep => self.sep_h,
            _ => self.item_h,
        }
    }
}

/// Glass panel with rows; returns (row picked, hovered row key, rect of each Sub row)
pub(crate) fn draw_menu_rows<'a>(
    ui: &mut egui::Ui,
    rect: Rect,
    rows: &[MenuRow<'a>],
    sub_open: Option<&str>,
    selected: Option<Color32>,
    size: MenuSize,
) -> (Option<&'a str>, Option<&'a str>, Vec<(&'a str, Rect)>) {
    // The menu's own background swallows clicks (so they don't reach the video)
    ui.allocate_rect(rect, Sense::click_and_drag());
    adjust::panel_frame(ui.painter(), rect);
    menu_rows(ui, rect, rect.top() + MENU_PAD, rows, sub_open, selected, size)
}

/// A menu's rows from `top` down, across `rect`'s width (without the panel)
fn menu_rows<'a>(
    ui: &mut egui::Ui,
    rect: Rect,
    top: f32,
    rows: &[MenuRow<'a>],
    sub_open: Option<&str>,
    selected: Option<Color32>,
    size: MenuSize,
) -> (Option<&'a str>, Option<&'a str>, Vec<(&'a str, Rect)>) {
    let p = ui.painter().clone();
    let text = Color32::from_rgb(240, 240, 240);
    let dim = Color32::from_rgb(160, 160, 160);
    let font = FontId::proportional(size.font);
    let small = FontId::proportional(size.small_font);
    let text_x = rect.left() + MENU_PAD + size.text_x;
    let mark_x = rect.left() + MENU_PAD + size.mark_x;
    let (mut picked, mut hovered, mut subs) = (None, None, Vec::new());

    let mut top = top;
    for row in rows {
        let h = size.row_h(row);
        let cy = top + h / 2.0;
        let ir = Rect::from_min_size(pos2(rect.left() + MENU_PAD, top), vec2(rect.width() - 2.0 * MENU_PAD, h));
        match row {
            MenuRow::Sep => {
                p.line_segment(
                    [pos2(rect.left() + 1.0, cy), pos2(rect.right() - 1.0, cy)],
                    Stroke::new(1.0_f32, glass::BORDER),
                );
            }
            MenuRow::Title(label) => {
                p.text(pos2(rect.center().x, cy), Align2::CENTER_CENTER, *label, small.clone(), dim);
            }
            MenuRow::Off { label, hint } => {
                let faint = Color32::from_rgb(110, 110, 110);
                p.text(pos2(text_x, cy), Align2::LEFT_CENTER, *label, font.clone(), faint);
                if let Some(hint) = hint {
                    p.text(pos2(rect.right() - MENU_PAD - 10.0, cy), Align2::RIGHT_CENTER, *hint, small.clone(), faint);
                }
            }
            MenuRow::Item { key, label, hint, mark } => {
                let resp = ui.interact(ir, ui.scope_id().with(*key), Sense::click_and_drag());
                // The current choice (speed menu): tinted with the accent colour
                if let (Some(sel), Mark::Dot(true)) = (selected, mark) {
                    p.rect_filled(ir, 4.0, sel);
                }
                if let Some(c) = adjust::state_fill(&resp) {
                    p.rect_filled(ir, 4.0, c);
                }
                match mark {
                    Mark::Check(true) => {
                        poly(&p, pos2(mark_x, cy), &[(-4.5, 0.0), (-1.5, 3.2), (4.5, -3.5)], text, 1.5);
                    }
                    Mark::Dot(true) => {
                        adjust::disc(&p, pos2(mark_x, cy), if size.item_h < MENU_ITEM_H { 2.5 } else { 3.0 }, text);
                    }
                    _ => {}
                }
                p.text(pos2(text_x, cy), Align2::LEFT_CENTER, *label, font.clone(), text);
                if let Some(hint) = hint {
                    p.text(pos2(rect.right() - MENU_PAD - 10.0, cy), Align2::RIGHT_CENTER, *hint, small.clone(), dim);
                }
                if resp.hovered() {
                    hovered = Some(*key);
                }
                if resp.activated() {
                    picked = Some(*key);
                }
            }
            MenuRow::Sub { key, label, hint } => {
                let resp = ui.interact(ir, ui.scope_id().with(*key), Sense::click_and_drag());
                // Highlighted while hovered, or while its submenu is open
                let fill = adjust::state_fill(&resp).or((sub_open == Some(*key)).then_some(adjust::HOVER));
                if let Some(c) = fill {
                    p.rect_filled(ir, 4.0, c);
                }
                p.text(pos2(text_x, cy), Align2::LEFT_CENTER, *label, font.clone(), text);
                let c = pos2(rect.right() - MENU_PAD - 13.0, cy);
                adjust::row_chevron(&p, c, text);
                p.text(pos2(c.x - 14.0, cy), Align2::RIGHT_CENTER, *hint, small.clone(), dim);
                if resp.hovered() {
                    hovered = Some(*key);
                }
                if resp.activated() {
                    picked = Some(*key);
                }
                subs.push((*key, ir));
            }
        }
        top += h;
    }
    (picked, hovered, subs)
}

/// A text field's right-click menu at `at`: Cut, Copy, Paste, Delete, Select all
/// (greyed out when there's nothing to cut / paste / select). Returns the item
/// picked, or "close" for a press outside it.
pub(crate) fn draw_text_menu(ctx: &egui::Context, at: Pos2, selected: bool, can_paste: bool, has_text: bool) -> Option<&'static str> {
    let item = |on: bool, key: &'static str, label: &'static str, hint: &'static str| {
        if on {
            MenuRow::Item { key, label, hint: Some(hint), mark: Mark::None }
        } else {
            MenuRow::Off { label, hint: Some(hint) }
        }
    };
    let rows = [
        item(selected, "cut", "Cut", "Ctrl+X"),
        item(selected, "copy", "Copy", "Ctrl+C"),
        item(can_paste, "paste", "Paste", "Ctrl+V"),
        item(selected, "delete", "Delete", "Del"),
        MenuRow::Sep,
        item(has_text, "select_all", "Select all", "Ctrl+A"),
    ];
    let screen = ctx.viewport_rect();
    let size = vec2(200.0, MENU_PAD * 2.0 + rows.iter().map(menu_row_h).sum::<f32>());
    let x = if at.x + size.x <= screen.right() - 4.0 { at.x } else { at.x - size.x };
    let y = if at.y + size.y <= screen.bottom() - 4.0 { at.y } else { at.y - size.y };
    let rect = Rect::from_min_size(pos2(x.max(screen.left() + 4.0), y.max(screen.top() + 4.0)), size);
    let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.press_origin().is_some_and(|o| !rect.contains(o)));
    if outside {
        return Some("close");
    }
    let id = egui::Id::unique("text_menu");
    let mut picked = None;
    egui::Area::new(id).constrain(false).order(POPUP).fixed_pos(rect.min).show(ctx, |ui| {
        picked = draw_menu_rows(ui, rect, &rows, None, None, MenuSize::NORMAL).0;
    });
    ctx.move_to_top(egui::LayerId::new(POPUP, id));
    picked
}

/// Is `p` inside the triangle a, b, c (either winding)?
pub(crate) fn in_triangle(p: Pos2, a: Pos2, b: Pos2, c: Pos2) -> bool {
    let side = |u: Pos2, v: Pos2| (v.x - u.x) * (p.y - u.y) - (v.y - u.y) * (p.x - u.x);
    let (d1, d2, d3) = (side(a, b), side(b, c), side(c, a));
    !((d1 < 0.0 || d2 < 0.0 || d3 < 0.0) && (d1 > 0.0 || d2 > 0.0 || d3 > 0.0))
}

pub(crate) fn draw_main_menu(app: &mut FluentMediaPlayer, ctx: &egui::Context) {
    if !app.main_menu {
        app.menu_sub = None;
        app.menu_hover = None;
        app.menu_aim = None;
        app.menu_at = None;
        return;
    }
    const W: f32 = 272.0;
    const SORT_W: f32 = 190.0;
    /// The rows that open a submenu
    const SUBS: [&str; 2] = ["sort", "font"];

    let sort_label = SORT_CHOICES.iter().find(|(by, _)| *by == app.sort_by).map_or("Name", |(_, l)| *l);
    let font_hint = interned(&short_name(&app.fonts.choice.name, 20));
    let mut rows = vec![
        MenuRow::Item { key: "open", label: "Open file(s)\u{2026}", hint: Some("Ctrl+O"), mark: Mark::None },
        MenuRow::Item { key: "open_url", label: "Open URL\u{2026}", hint: Some("Ctrl+U"), mark: Mark::None },
    ];
    // Save As… while an online video is playing (not a live one: it has no end to
    // save up to); Cancel saving while one saves
    if app.has_file && is_url(&app.current_file) {
        if app.save.as_ref().is_some_and(|j| j.running()) {
            rows.push(MenuRow::Item { key: "cancel_save", label: "Cancel saving", hint: None, mark: Mark::None });
        } else if !app.live {
            rows.push(MenuRow::Item { key: "save", label: "Save video as\u{2026}", hint: Some("Ctrl+S"), mark: Mark::None });
        }
    }
    // Save clip as… for whatever a clip can be cut from
    if app.can_clip() {
        rows.push(MenuRow::Item { key: "clip", label: "Save clip as\u{2026}", hint: Some("Ctrl+Shift+S"), mark: Mark::None });
    }
    // Set as wallpaper, for a picture that's a file here (not one inside an archive)
    if app.can_set_wallpaper() {
        rows.push(MenuRow::Item { key: "wallpaper", label: "Set as wallpaper", hint: None, mark: Mark::None });
    }
    rows.extend([
        MenuRow::Sep,
        MenuRow::Item { key: "adjust", label: "Picture & Sound", hint: Some("E"), mark: Mark::None },
        MenuRow::Item { key: "online", label: "Online video settings", hint: None, mark: Mark::None },
        MenuRow::Item { key: "snap", label: "Snap to screen edges", hint: None, mark: Mark::Check(app.snap) },
        MenuRow::Item { key: "multi", label: "Allow multiple windows", hint: None, mark: Mark::Check(app.multi) },
        MenuRow::Item { key: "border", label: "Accent color border", hint: None, mark: Mark::Check(app.border) },
        MenuRow::Item { key: "glass", label: "Frosted glass menus", hint: None, mark: Mark::Check(app.glass) },
        MenuRow::Item { key: "right_click", label: "Right-click for main menu", hint: None, mark: Mark::Check(app.right_click_menu) },
        MenuRow::Sep,
        MenuRow::Item { key: "autoplay", label: "Auto-play next file in folder", hint: None, mark: Mark::Check(app.autoplay) },
        MenuRow::Sub { key: "sort", label: "Sort folder by", hint: sort_label },
        MenuRow::Sub { key: "font", label: "Font", hint: font_hint },
        MenuRow::Sep,
        MenuRow::Item { key: "keys", label: "Keyboard shortcuts", hint: None, mark: Mark::None },
        MenuRow::Item { key: "quit", label: "Quit", hint: Some("Alt+F4"), mark: Mark::None },
    ]);
    let (asc, desc) = order_labels(app.sort_by);
    let mut sub_rows: Vec<MenuRow> = SORT_CHOICES
        .iter()
        .map(|(by, label)| MenuRow::Item { key: label, label, hint: None, mark: Mark::Dot(app.sort_by == *by) })
        .collect();
    sub_rows.push(MenuRow::Sep);
    sub_rows.push(MenuRow::Item { key: "asc", label: asc, hint: None, mark: Mark::Dot(!app.sort_desc) });
    sub_rows.push(MenuRow::Item { key: "desc", label: desc, hint: None, mark: Mark::Dot(app.sort_desc) });

    let screen = ctx.viewport_rect();
    let size = vec2(W, MENU_PAD * 2.0 + rows.iter().map(menu_row_h).sum::<f32>());
    let rect = match app.menu_at {
        // Opened by a right-click: at the pointer, kept inside the window (opening
        // upwards / leftwards when there's no room below / to the right)
        Some(p) => {
            let x = if p.x + size.x <= screen.right() - 4.0 { p.x } else { p.x - size.x };
            let y = if p.y + size.y <= screen.bottom() - 4.0 { p.y } else { p.y - size.y };
            Rect::from_min_size(
                pos2(
                    x.clamp(screen.left() + 4.0, (screen.right() - 4.0 - size.x).max(screen.left() + 4.0)),
                    y.clamp(screen.top() + 4.0, (screen.bottom() - 4.0 - size.y).max(screen.top() + 4.0)),
                ),
                size,
            )
        }
        None => Rect::from_min_size(pos2(MENU_X - BTN_BOX / 2.0, MENU_Y + BTN_BOX / 2.0 + 4.0), size),
    };
    let font_open = app.menu_sub.is_some_and(|(k, _)| k == "font");
    if font_open {
        app.fonts.opened();
    }

    // The submenu sits beside its row (last frame's position of the row): to the
    // right, else to the left, else over the menu's right side
    let (sub_w, sub_h) = if font_open {
        (FONT_W, font_list_h(&app.fonts, screen.height()))
    } else {
        (SORT_W, MENU_PAD * 2.0 + sub_rows.iter().map(menu_row_h).sum::<f32>())
    };
    let sub_rect = app.menu_sub.map(|(_, row)| {
        let x = if rect.right() - 2.0 + sub_w <= screen.right() - 4.0 {
            rect.right() - 2.0
        } else if rect.left() + 2.0 - sub_w >= screen.left() + 4.0 {
            rect.left() + 2.0 - sub_w
        } else {
            (screen.right() - 4.0 - sub_w).max(screen.left() + 4.0)
        };
        // (the font list's top is where its taller page fits: it stays there as the
        // page turns)
        let room_for = if font_open { font_page_h(FONT_ROWS, screen.height()) } else { sub_h };
        let y = sub_top(row, sub_h, room_for, screen);
        Rect::from_min_size(pos2(x, y), vec2(sub_w, sub_h))
    });

    // Any press outside the menus (and the menu button, which toggles it) closes it
    let anchor = app.menu_anchor;
    let pressed_outside = ctx.input(|i| {
        i.pointer.any_pressed()
            && i.pointer.press_origin().is_some_and(|o| {
                !rect.contains(o) && !anchor.contains(o) && !sub_rect.is_some_and(|s| s.contains(o))
            })
    });
    if pressed_outside {
        app.main_menu = false;
        app.menu_sub = None;
        return;
    }

    let id = egui::Id::unique("main_menu");
    let sub_open = app.menu_sub.map(|(k, _)| k);
    let mut out = (None, None, Vec::new());
    egui::Area::new(id).constrain(false).order(POPUP).fixed_pos(rect.min).show(ctx, |ui| {
        out = draw_menu_rows(ui, rect, &rows, sub_open, None, MenuSize::NORMAL);
    });
    ctx.move_to_top(egui::LayerId::new(POPUP, id));
    let (mut picked, hovered, subs) = out;

    let mut sub_picked = None;
    let mut font_picked = None;
    app.font_list = Rect::NOTHING;
    if let Some(sr) = sub_rect {
        let sid = egui::Id::unique("main_menu_sub");
        let mut hovered_font = None;
        egui::Area::new(sid).constrain(false).order(POPUP).fixed_pos(sr.min).show(ctx, |ui| {
            if font_open {
                (font_picked, hovered_font) = draw_font_list(&mut app.fonts, app.accent, ui, sr);
            } else {
                sub_picked = draw_menu_rows(ui, sr, &sub_rows, None, None, MenuSize::NORMAL).0;
            }
        });
        ctx.move_to_top(egui::LayerId::new(POPUP, sid));
        if font_open {
            app.font_list = sr;
            // The pointer on a font's name: the whole player shows it (until the
            // pointer leaves the list)
            let inside = ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| sr.contains(p));
            if let Some(name) = &hovered_font {
                app.fonts.try_font(Some(name));
            } else if !inside {
                app.fonts.try_font(None);
            }
        }
    }

    // Submenu opening / closing, with a short delay like Windows' menus (so the
    // pointer can cross other rows on its way into the submenu)
    let now = std::time::Instant::now();
    if hovered != app.menu_hover.map(|(k, _)| k) {
        app.menu_hover = hovered.map(|k| (k, now));
    }
    let rested = app.menu_hover.is_some_and(|(_, t0)| t0.elapsed().as_secs_f32() >= SUBMENU_DELAY);
    if app.menu_hover.is_some() && !rested {
        ctx.request_repaint_after(std::time::Duration::from_millis(60));
    }
    let row_of = |key: &str| subs.iter().find(|(k, _)| *k == key).map(|(_, r)| *r);
    let was_open = app.menu_sub.is_some();
    let pointer = ctx.input(|i| i.pointer.hover_pos());
    let is_sub = |k: Option<&str>| k.is_some_and(|k| SUBS.contains(&k));
    let open_key = app.menu_sub.map(|(k, _)| k);
    if is_sub(hovered) {
        app.menu_aim = pointer;
    }
    if let Some(key) = picked.filter(|k| is_sub(Some(k))) {
        // Clicking the row opens / closes it straight away
        app.menu_sub = if open_key == Some(key) { None } else { row_of(key).map(|r| (key, r)) };
        picked = None;
    } else if hovered.is_some_and(|k| Some(k) != open_key) {
        // On another row the submenu closes straight away, unless the pointer is
        // still moving across towards it (through the triangle between where it
        // left the row and the submenu's near edge, like Windows' menus)
        let heading_in = match (sub_rect, app.menu_aim, pointer) {
            (Some(s), Some(from), Some(p)) => {
                ctx.input(|i| i.pointer.time_since_last_movement()) < 0.12
                    && in_triangle(p, from - vec2(2.0, 0.0), s.left_top() - vec2(0.0, 4.0), s.left_bottom() + vec2(0.0, 4.0))
            }
            _ => false,
        };
        if heading_in {
            ctx.request_repaint_after(std::time::Duration::from_millis(40));
        } else {
            app.menu_sub = None;
        }
    }
    if let Some(key) = hovered.filter(|k| rested && is_sub(Some(k)) && app.menu_sub.is_none()) {
        app.menu_sub = row_of(key).map(|r| (key, r));
    }
    // Opened or closed after this frame was laid out: draw again right away
    if app.menu_sub.is_some() != was_open {
        ctx.request_repaint();
    }
    if sub_picked.is_some() {
        picked = sub_picked;
    }
    if let Some(name) = font_picked {
        app.fonts.pick(&name);
        picked = Some("font_picked");
    }

    // Any choice closes the menu
    if picked.is_some() {
        app.main_menu = false;
        app.menu_sub = None;
    }
    match picked {
        Some("open") => app.show_open_dialog(),
        Some("keys") => app.show_keys = true,
        Some("quit") => app.quit(),
        Some("autoplay") => app.autoplay = !app.autoplay,
        Some("open_url") => app.show_url_box(),
        Some("save") => app.ask_save_folder(),
        Some("clip") => app.start_clip(),
        Some("wallpaper") => app.set_wallpaper(),
        Some("cancel_save") => app.save = None,
        Some("font_picked") => {}
        Some("adjust") => {
            app.adjust_ui.open = true;
            app.show_info = false;
            app.adjust_ui.online_open = false;
        }
        Some("online") => {
            app.adjust_ui.online_open = true;
            app.show_info = false;
            app.adjust_ui.open = false;
            app.adjust_ui.eq_open = false;
        }
        Some("multi") => app.multi = !app.multi,
        Some("border") => app.border = !app.border,
        Some("glass") => app.glass = !app.glass,
        Some("right_click") => app.right_click_menu = !app.right_click_menu,
        Some("snap") => {
            app.snap = !app.snap;
            taskbar::set_snap(app.snap);
        }
        Some("asc") => app.set_sort(app.sort_by, false),
        Some("desc") => app.set_sort(app.sort_by, true),
        Some(key) => {
            if let Some((by, _)) = SORT_CHOICES.iter().find(|(_, label)| *label == key) {
                app.set_sort(*by, app.sort_desc);
            }
        }
        None => {}
    }
}

/// The top of a submenu `h` high beside its `row`: level with it, higher up where
/// `room_for` wouldn't fit below, but never so high that it ends above the row
fn sub_top(row: Rect, h: f32, room_for: f32, screen: Rect) -> f32 {
    let end = screen.bottom() - 4.0;
    (row.top() - MENU_PAD).min(end - room_for).max(row.bottom() + MENU_PAD - h).min(end - h).max(screen.top() + 4.0)
}

// ── Font list (main menu → Font) ──────────────────────────────────────────────
const FONT_W: f32 = 250.0;
const FONT_SEARCH_H: f32 = 34.0;
/// Fonts on this PC shown at once (each one in view is read from the disk)
const FONT_ROWS: usize = 11;

/// What stands above the fonts on this PC: the way back and the search box
const FONT_HEAD_H: f32 = MENU_PAD + MENU_ITEM_H + MENU_SEP_H + FONT_SEARCH_H;

/// The height of the page with the fonts on this PC, `n` of them, in a window `room` high
fn font_page_h(n: usize, room: f32) -> f32 {
    let list_room = (room - 8.0 - FONT_HEAD_H - MENU_PAD).max(MENU_ITEM_H * 3.0);
    FONT_HEAD_H + (n.clamp(1, FONT_ROWS) as f32 * MENU_ITEM_H).min(list_room) + MENU_PAD
}

/// The font list's height, on the page it's showing (not less while a search
/// narrows it: it would jump about under the mouse)
fn font_list_h(fonts: &fonts::FontState, room: f32) -> f32 {
    if fonts.on_pc {
        font_page_h(fonts.sys.as_ref().map_or(FONT_ROWS, |l| l.len()), room)
    } else {
        MENU_PAD * 2.0 + (fonts::BUILT_IN.len() + 1) as f32 * MENU_ITEM_H + MENU_SEP_H
    }
}

/// A lasting copy of a font's name for the menu's row (whose keys are kept from
/// frame to frame): one per name, so a few bytes for each font picked in a run
fn interned(name: &str) -> &'static str {
    static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let Ok(mut names) = NAMES.lock() else { return "" };
    if let Some(n) = names.iter().find(|n| **n == name) {
        return n;
    }
    let n: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.push(n);
    n
}

/// `name` cut to `max` characters, with "…"
fn short_name(name: &str, max: usize) -> String {
    if name.chars().count() <= max {
        name.to_owned()
    } else {
        name.chars().take(max - 1).collect::<String>().trim_end().to_owned() + "\u{2026}"
    }
}

/// The font list: the fonts built into the player and, on a page of their own, the
/// ones on this PC (scrolling, narrowed by what's typed). Those are looked for only
/// when a click turns to them. Each name is written in its own font; the one in use is
/// tinted and dotted. Returns (font picked, font the pointer is on).
fn draw_font_list(fonts: &mut fonts::FontState, accent: Color32, ui: &mut egui::Ui, rect: Rect) -> (Option<String>, Option<String>) {
    let size = MenuSize::NORMAL;
    let text = Color32::from_rgb(240, 240, 240);
    let selected = accent.gamma_multiply(0.42);
    ui.allocate_rect(rect, Sense::click_and_drag());
    adjust::panel_frame(ui.painter(), rect);
    let p = ui.painter().clone();
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let just_turned = fonts.just_turned(pointer);

    // One font's row: its name in its own font (once read), tinted and dotted
    // when it's the one in use
    let (mut picked, mut hovered) = (None, None);
    let chosen = fonts.choice.name.clone();
    let mut font_row = |ui: &mut egui::Ui, r: Rect, name: &str, fonts: &fonts::FontState| {
        let resp = ui.interact(r, ui.scope_id().with(("font", name)), Sense::click_and_drag());
        // (the list's own painter: rows scrolled half out of it are cut off)
        let p = ui.painter();
        if name == chosen {
            p.rect_filled(r, 4.0, selected);
            adjust::disc(p, pos2(r.left() + size.mark_x, r.center().y), 3.0, text);
        }
        if let Some(c) = adjust::state_fill(&resp) {
            p.rect_filled(r, 4.0, c);
        }
        let family = fonts.label_family(name);
        let label = short_name(name, 28);
        let g = p.layout_no_wrap(label, FontId::new(size.font, family), text);
        let at = pos2(r.left() + size.text_x, r.center().y - g.size().y / 2.0);
        p.with_clip_rect(r.intersect(ui.clip_rect())).galley(at, g, text);
        if resp.hovered() && !just_turned {
            hovered = Some(name.to_owned());
        }
        if resp.clicked() && !just_turned {
            picked = Some(name.to_owned());
        }
    };
    // The row that turns the page: at the end of one, at the top of the other.
    // Returns (clicked, where its words end)
    let turn_row = |ui: &mut egui::Ui, r: Rect, label: &str, in_use: bool| {
        let resp = ui.interact(r, ui.scope_id().with(("font page", label)), Sense::click_and_drag());
        if in_use {
            p.rect_filled(r, 4.0, selected);
            adjust::disc(&p, pos2(r.left() + size.mark_x, r.center().y), 3.0, text);
        }
        if let Some(c) = adjust::state_fill(&resp) {
            p.rect_filled(r, 4.0, c);
        }
        let words = p.text(pos2(r.left() + size.text_x, r.center().y), Align2::LEFT_CENTER, label, FontId::proportional(size.font), text);
        (resp.activated() && !just_turned, words.right())
    };
    let row_at = |y: f32| Rect::from_min_size(pos2(rect.left() + MENU_PAD, y), vec2(rect.width() - 2.0 * MENU_PAD, MENU_ITEM_H));
    let separator = |y: f32| {
        p.line_segment(
            [pos2(rect.left() + 1.0, y + MENU_SEP_H / 2.0), pos2(rect.right() - 1.0, y + MENU_SEP_H / 2.0)],
            Stroke::new(1.0_f32, glass::BORDER),
        );
    };
    let mut y = rect.top() + MENU_PAD;

    if !fonts.on_pc {
        for (name, _, _) in fonts::BUILT_IN {
            font_row(ui, row_at(y), name, fonts);
            y += MENU_ITEM_H;
        }
        separator(y);
        let r = row_at(y + MENU_SEP_H);
        let from_pc = fonts.choice.sys.is_some();
        let (turn, words_end) = turn_row(ui, r, "Windows fonts\u{2026}", from_pc);
        if from_pc {
            let dim = Color32::from_rgb(160, 160, 160);
            let mut job = egui::text::LayoutJob::simple_singleline(fonts.choice.name.clone(), FontId::proportional(size.small_font), dim);
            job.wrap = egui::text::TextWrapping::truncate_at_width(r.right() - 10.0 - words_end - 14.0);
            let g = p.layout_job(job);
            p.galley(pos2(r.right() - 10.0 - g.size().x, r.center().y - g.size().y / 2.0), g, dim);
        }
        if turn {
            fonts.turn_page(true, pointer);
            ui.ctx().request_repaint();
        }
        return (picked, hovered);
    }

    let r = row_at(y);
    let (back, _) = turn_row(ui, r, "Windows fonts", false);
    poly(&p, pos2(r.left() + size.mark_x, r.center().y), &[(2.0, -4.5), (-2.5, 0.0), (2.0, 4.5)], text, 1.5);
    if back {
        fonts.turn_page(false, pointer);
        ui.ctx().request_repaint();
        return (None, None);
    }
    y += MENU_ITEM_H;
    separator(y);
    y += MENU_SEP_H;

    // What's typed while this page is open goes into the search
    let before = fonts.search.clone();
    ui.input(|i| {
        for e in &i.events {
            match e {
                egui::Event::Text(t) => fonts.search.extend(t.chars().filter(|c| !c.is_control())),
                egui::Event::Key { key: egui::Key::Backspace, pressed: true, modifiers, .. } => {
                    if modifiers.ctrl {
                        fonts.search.clear();
                    } else {
                        fonts.search.pop();
                    }
                }
                _ => {}
            }
        }
    });
    let typed = fonts.search != before;
    draw_font_search(&p, Rect::from_min_size(pos2(rect.left() + MENU_PAD + 4.0, y + 2.0), vec2(rect.width() - 2.0 * MENU_PAD - 8.0, FONT_SEARCH_H - 8.0)), &fonts.search);

    let list = Rect::from_min_max(pos2(rect.left(), rect.top() + FONT_HEAD_H), pos2(rect.right(), rect.bottom() - MENU_PAD));
    let note = |msg: &str| {
        p.text(pos2(list.left() + MENU_PAD + size.text_x, list.top() + MENU_ITEM_H / 2.0), Align2::LEFT_CENTER, msg, FontId::proportional(size.font), Color32::from_rgb(110, 110, 110));
    };
    let Some(all) = fonts.sys.clone() else {
        note("Looking for fonts\u{2026}");
        return (None, None);
    };
    let search = fonts.search.to_lowercase();
    let matches: Vec<&fonts::SysFont> = all.iter().filter(|f| f.name.to_lowercase().contains(&search)).collect();
    if matches.is_empty() {
        note(if search.is_empty() { "No other fonts found" } else { "No fonts match" });
        return (None, None);
    }
    let scrolls = matches.len() as f32 * MENU_ITEM_H > list.height() + 0.5;
    ui.scope_builder(egui::UiBuilder::new().max_rect(list), |ui| {
        // (a slim scroll bar inside the panel, there whenever the mouse is on the list)
        ui.spacing_mut().scroll.bar_width = 6.0;
        ui.spacing_mut().scroll.floating_width = 6.0;
        ui.spacing_mut().scroll.bar_outer_margin = 3.0;
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut area = egui::ScrollArea::vertical().id_salt("font_rows").max_height(list.height()).auto_shrink([false, false]);
        if typed {
            area = area.vertical_scroll_offset(0.0);
        }
        area.show_rows(ui, MENU_ITEM_H, matches.len(), |ui, range| {
            let w = rect.width() - 2.0 * MENU_PAD - if scrolls { 8.0 } else { 0.0 };
            for f in &matches[range] {
                let (r, _) = ui.allocate_exact_size(vec2(w, MENU_ITEM_H), Sense::hover());
                // (its name in its own font: the file is read when the name comes
                // into view)
                fonts.want(f);
                font_row(ui, r.translate(vec2(MENU_PAD, 0.0)), &f.name, fonts);
            }
        });
    });
    (picked, hovered)
}

/// The search box above the fonts on this PC, with what's been typed
fn draw_font_search(p: &egui::Painter, field: Rect, search: &str) {
    let text = Color32::from_rgb(240, 240, 240);
    let dim = Color32::from_rgb(160, 160, 160);
    p.rect_filled(field, 4.0, Color32::from_black_alpha(70));
    p.rect_stroke(field.shrink(0.5), 4.0, Stroke::new(1.0_f32, Color32::from_rgb(64, 64, 64)), egui::StrokeKind::Middle);
    let glass_c = pos2(field.left() + 13.0, field.center().y - 1.0);
    p.circle_stroke(glass_c, 4.5, Stroke::new(1.4_f32, dim));
    p.line_segment([glass_c + vec2(3.3, 3.3), glass_c + vec2(6.8, 6.8)], Stroke::new(1.4_f32, dim));
    let tx = field.left() + 27.0;
    if search.is_empty() {
        p.text(pos2(tx, field.center().y), Align2::LEFT_CENTER, "Type to search", FontId::proportional(13.5), Color32::from_rgb(133, 135, 141));
        return;
    }
    let g = p.layout_no_wrap(search.to_owned(), FontId::proportional(13.5), text);
    let w = g.size().x;
    p.with_clip_rect(field.shrink(2.0)).galley(pos2(tx, field.center().y - g.size().y / 2.0), g, text);
    // (a steady caret after the text)
    let cx = (tx + w + 1.5).min(field.right() - 6.0);
    p.line_segment([pos2(cx, field.center().y - 7.0), pos2(cx, field.center().y + 7.0)], Stroke::new(1.5_f32, text));
}

/// Playback speed menu, above its button in the control bar
pub(crate) fn draw_speed_menu(app: &mut FluentMediaPlayer, ctx: &egui::Context) {
    if !app.speed_menu {
        return;
    }
    const W: f32 = 124.0;
    let mut rows = vec![MenuRow::Title("Playback speed"), MenuRow::Sep];
    for (s, label) in SPEEDS {
        rows.push(MenuRow::Item { key: label, label, hint: None, mark: Mark::Dot((app.speed - s).abs() < 1e-6) });
    }
    let h = MENU_PAD * 2.0 + rows.iter().map(|r| MenuSize::COMPACT.row_h(r)).sum::<f32>();
    let screen = ctx.viewport_rect();
    let anchor = app.speed_anchor;
    let x = (anchor.center().x + BTN_BOX / 2.0 - W).clamp(screen.left() + 4.0, screen.right() - 4.0 - W);
    let y = (anchor.top() - 4.0 - h).max(screen.top() + 4.0);
    let rect = Rect::from_min_size(pos2(x, y), vec2(W, h));

    // A press outside (other than on its button, which toggles it) closes it
    let pressed_outside = ctx.input(|i| {
        i.pointer.any_pressed()
            && i.pointer.press_origin().is_some_and(|o| !rect.contains(o) && !anchor.contains(o))
    });
    if pressed_outside {
        app.speed_menu = false;
        return;
    }
    let id = egui::Id::unique("speed_menu");
    let mut picked = None;
    let selected = app.accent.gamma_multiply(0.42);
    egui::Area::new(id).constrain(false).order(POPUP).fixed_pos(rect.min).show(ctx, |ui| {
        picked = draw_menu_rows(ui, rect, &rows, None, Some(selected), MenuSize::COMPACT).0;
    });
    ctx.move_to_top(egui::LayerId::new(POPUP, id));
    if let Some(key) = picked {
        if let Some((s, _)) = SPEEDS.iter().find(|(_, l)| *l == key) {
            app.set_speed(*s);
        }
        app.speed_menu = false;
    }
}

/// The menus opened by a button in the bottom bar that list what can be picked
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum ListMenu {
    Subs,
    Quality,
}

/// The subtitles or quality menu, if it's open
pub(crate) fn draw_list_menu(app: &mut FluentMediaPlayer, ctx: &egui::Context) {
    match app.list_menu {
        Some(ListMenu::Subs) => draw_subs_menu(app, ctx),
        Some(ListMenu::Quality) => draw_quality_menu(app, ctx),
        None => app.list_rect = Rect::NOTHING,
    }
}

/// The subtitles menu: Off, then every subtitle track in the file
fn draw_subs_menu(app: &mut FluentMediaPlayer, ctx: &egui::Context) {
    let snap = app.link.snapshot();
    let keys: Vec<String> = snap.subs.iter().map(|(id, _)| id.to_string()).collect();
    let mut tracks: Vec<MenuRow> = snap
        .subs
        .iter()
        .zip(&keys)
        .map(|((id, label), key)| MenuRow::Item { key, label, hint: None, mark: Mark::Dot(snap.sid == *id) })
        .collect();
    if tracks.is_empty() {
        tracks.push(MenuRow::Off { label: "No subtitles in this file", hint: None });
    }
    let head = [
        MenuRow::Title("Subtitles"),
        MenuRow::Sep,
        MenuRow::Item { key: "off", label: "Off", hint: None, mark: Mark::Dot(snap.sid == 0) },
        MenuRow::Sep,
    ];
    if let Some(key) = list_menu(app, ctx, &head, &tracks, app.subs_anchor) {
        match key.parse::<i64>() {
            Ok(sid) => app.link.set("sid", sid),
            Err(_) => app.link.set("sid", "no"),
        }
    }
}

/// The quality menu: the sizes the online video comes in, then only its sound
fn draw_quality_menu(app: &mut FluentMediaPlayer, ctx: &egui::Context) {
    let Some(q) = &app.quality else {
        app.list_menu = None;
        app.list_rect = Rect::NOTHING;
        return;
    };
    let shown = q.shown();
    let names: Vec<(String, String)> = q
        .list
        .iter()
        .enumerate()
        .map(|(i, s)| (i.to_string(), format!("{}{}", s.label(), if s.hdr { " HDR" } else { "" })))
        .collect();
    let mut rows: Vec<MenuRow> = names
        .iter()
        .enumerate()
        .map(|(i, (key, label))| MenuRow::Item { key, label, hint: None, mark: Mark::Dot(shown == Some(i)) })
        .collect();
    rows.push(MenuRow::Sep);
    rows.push(MenuRow::Item { key: "audio", label: "Audio only", hint: None, mark: Mark::Dot(shown.is_none()) });
    let head = [MenuRow::Title("Quality"), MenuRow::Sep];
    if let Some(key) = list_menu(app, ctx, &head, &rows, app.quality_anchor) {
        app.pick_quality(key.parse().ok());
    }
}

/// A menu above its button (`anchor`): `head`, then `rows`, which scroll if
/// there's no room for all. Returns the key of the row picked.
fn list_menu(app: &mut FluentMediaPlayer, ctx: &egui::Context, head: &[MenuRow], rows: &[MenuRow], anchor: Rect) -> Option<String> {
    let size = MenuSize::COMPACT;

    // As wide as the longest name (within reason), as tall as there's room for
    let font = FontId::proportional(size.font);
    let widest = rows
        .iter()
        .map(|r| match r {
            MenuRow::Item { label, .. } | MenuRow::Off { label, .. } => {
                ctx.fonts_mut(|f| f.layout_no_wrap((*label).to_owned(), font.clone(), Color32::WHITE).size().x)
            }
            _ => 0.0,
        })
        .fold(0.0, f32::max);
    let w = (MENU_PAD * 2.0 + size.text_x + widest + 22.0).clamp(150.0, 340.0);
    let screen = ctx.viewport_rect();
    let head_h: f32 = head.iter().map(|r| size.row_h(r)).sum();
    let full_h: f32 = rows.iter().map(|r| size.row_h(r)).sum();
    let room = anchor.top() - 4.0 - (screen.top() + 4.0) - MENU_PAD * 2.0 - head_h;
    let list_h = full_h.min(room.max(size.item_h * 3.0));
    let scrolls = full_h > list_h + 0.5;
    let h = MENU_PAD * 2.0 + head_h + list_h;
    // (its right edge where the button's highlight ends)
    let x = (anchor.right() - (BTN_STEP - BTN_BOX) / 2.0 - w).clamp(screen.left() + 4.0, screen.right() - 4.0 - w);
    let y = (anchor.top() - 4.0 - h).max(screen.top() + 4.0);
    let rect = Rect::from_min_size(pos2(x, y), vec2(w, h));
    app.list_rect = rect;

    // A press outside (other than on its button, which toggles it) closes it
    let pressed_outside = ctx.input(|i| {
        i.pointer.any_pressed()
            && i.pointer.press_origin().is_some_and(|o| !rect.contains(o) && !anchor.contains(o))
    });
    if pressed_outside {
        app.list_menu = None;
        app.list_rect = Rect::NOTHING;
        return None;
    }
    let id = egui::Id::unique("list_menu");
    let selected = app.accent.gamma_multiply(0.42);
    let fresh = std::mem::take(&mut app.list_fresh);
    let mut picked: Option<String> = None;
    egui::Area::new(id).constrain(false).order(POPUP).fixed_pos(rect.min).show(ctx, |ui| {
        if let Some(k) = draw_menu_rows(ui, rect, head, None, Some(selected), size).0 {
            picked = Some(k.to_owned());
        }
        let list = Rect::from_min_size(pos2(rect.left(), rect.top() + MENU_PAD + head_h), vec2(w, list_h));
        ui.scope_builder(egui::UiBuilder::new().max_rect(list), |ui| {
            // (the playlist's slim scroll bar)
            ui.spacing_mut().scroll.bar_width = 6.0;
            ui.spacing_mut().scroll.bar_inner_margin = 2.0;
            egui::ScrollArea::vertical().id_salt("list_rows").max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
                // (short of the scroll bar when it scrolls)
                let (r, _) = ui.allocate_exact_size(vec2(w - if scrolls { 8.0 } else { 0.0 }, full_h), Sense::hover());
                // Opened: the row chosen is scrolled into view
                if fresh && scrolls {
                    let chosen = rows.iter().position(|r| matches!(r, MenuRow::Item { mark: Mark::Dot(true), .. }));
                    if let Some(i) = chosen {
                        let above: f32 = rows[..i].iter().map(|r| size.row_h(r)).sum();
                        let row = Rect::from_min_size(pos2(r.left(), r.top() + above), vec2(r.width(), size.item_h));
                        ui.scroll_to_rect(row, Some(egui::Align::Center));
                    }
                }
                if let Some(k) = menu_rows(ui, r, r.top(), rows, None, Some(selected), size).0 {
                    picked = Some(k.to_owned());
                }
            });
        });
    });
    ctx.move_to_top(egui::LayerId::new(POPUP, id));
    if picked.is_some() {
        app.list_menu = None;
        app.list_rect = Rect::NOTHING;
    }
    picked
}

/// Decoder / video details (toggle with I) — shows whether hardware decoding is active
/// The info overlay (Tab): a frosted panel like the menus, with sections, bold
/// labels and a value column
/// (`video`: a video is open, so the footer mentions H, the decoding method;
/// `file`: the file it's about, see the value column's width)
pub(crate) fn draw_info_overlay(ctx: &egui::Context, rows: &[InfoRow], alpha: f32, video: bool, file: &str) {
    if rows.is_empty() {
        return;
    }
    const PAD_X: f32 = 16.0;
    const PAD_Y: f32 = 10.0;
    const ROW_H: f32 = 20.0;
    const HEAD_H: f32 = 26.0;
    const COL_GAP: f32 = 18.0;
    const FOOT_H: f32 = 30.0;
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("info_osd")));
    let label_font = FontId::new(13.0, FontFamily::Name("semibold".into()));
    let value_font = FontId::proportional(13.0);
    let head_font = FontId::new(11.5, FontFamily::Name("semibold".into()));
    let foot_font = FontId::proportional(12.0);
    let (label_col, value_col) = (Color32::from_rgb(236, 236, 236).gamma_multiply(alpha), Color32::from_rgb(208, 208, 208).gamma_multiply(alpha));
    let dim = Color32::from_rgb(150, 150, 150).gamma_multiply(alpha);
    let width_of = |t: &str, f: &FontId| p.layout_no_wrap(t.to_owned(), f.clone(), Color32::WHITE).size().x;

    let label_w = rows
        .iter()
        .filter_map(|r| if let InfoRow::Item(l, _) = r { Some(width_of(l, &label_font)) } else { None })
        .fold(0.0_f32, f32::max);
    // The value column only ever grows while the panel shows one file: numbers
    // changing width every refresh would otherwise make the whole panel twitch.
    // Another file starts afresh (one long name kept it wide for all after it).
    let value_now = rows
        .iter()
        .filter_map(|r| if let InfoRow::Item(_, v) = r { Some(width_of(v, &value_font)) } else { None })
        .fold(0.0_f32, f32::max);
    let id = egui::Id::unique("info_value_w");
    let file_key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        file.hash(&mut h);
        h.finish()
    };
    let value_w = ctx.data_mut(|d| {
        let (key, w) = d.get_temp_mut_or(id, (file_key, 0.0_f32));
        if *key != file_key {
            *key = file_key;
            *w = 0.0;
        }
        *w = w.max(value_now);
        *w
    });
    let footer = if video { "Tab to close  \u{b7}  H for the next decoding method" } else { "Tab to close" };
    let width = (PAD_X * 2.0 + label_w + COL_GAP + value_w).max(width_of(footer, &foot_font) + PAD_X * 2.0).ceil();
    let content_h: f32 = rows
        .iter()
        .enumerate()
        .map(|(i, r)| match r {
            InfoRow::Section(_) if i == 0 => HEAD_H - 6.0,
            InfoRow::Section(_) => HEAD_H,
            InfoRow::Item(..) => ROW_H,
        })
        .sum();
    let screen = ctx.viewport_rect();
    // (top left, where Picture & Sound opens: one or the other)
    let rect = Rect::from_min_size(
        pos2(screen.left() + 8.0, screen.top() + adjust::PANEL_TOP),
        vec2(width, PAD_Y * 2.0 + content_h + FOOT_H),
    );
    glass::shadow(&p, rect, 8.0, alpha);
    glass::fill(&p, rect, 8.0, glass::MENU_BG, alpha);
    p.rect_stroke(
        rect.shrink(0.5),
        8.0,
        Stroke::new(1.0_f32, glass::edge(glass::BORDER).gamma_multiply(alpha)), egui::StrokeKind::Middle,
    );

    let x = rect.left() + PAD_X;
    let vx = x + label_w + COL_GAP;
    let mut y = rect.top() + PAD_Y;
    for (i, row) in rows.iter().enumerate() {
        match row {
            InfoRow::Section(name) => {
                let h = if i == 0 { HEAD_H - 6.0 } else { HEAD_H };
                p.text(pos2(x, y + h - 9.0), Align2::LEFT_CENTER, name.to_uppercase(), head_font.clone(), dim);
                y += h;
            }
            InfoRow::Item(label, value) => {
                let cy = y + ROW_H / 2.0;
                p.text(pos2(x, cy), Align2::LEFT_CENTER, *label, label_font.clone(), label_col);
                p.text(pos2(vx, cy), Align2::LEFT_CENTER, value, value_font.clone(), value_col);
                y += ROW_H;
            }
        }
    }
    // Footer: a hairline, then the keys
    let line_y = y + PAD_Y - 2.0;
    p.line_segment(
        [pos2(rect.left() + 1.0, line_y), pos2(rect.right() - 1.0, line_y)],
        Stroke::new(1.0_f32, glass::BORDER.gamma_multiply(alpha)),
    );
    p.text(pos2(x, (line_y + rect.bottom()) / 2.0), Align2::LEFT_CENTER, footer, foot_font, dim);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Event;

    /// The font list on its own, on a 1280 x 720 screen, with 40 made-up fonts on the PC
    struct List {
        ctx: egui::Context,
        fonts: fonts::FontState,
        time: f64,
    }

    impl List {
        fn open() -> Self {
            let (base, caption, start) = crate::read_fonts();
            let mut fonts = fonts::FontState::new(base, caption != crate::CaptionFont::None, start);
            fonts.choice = fonts::Choice::default();
            let ctx = egui::Context::default();
            ctx.set_fonts(fonts.definitions());
            fonts.opened();
            fonts.sys = Some(std::sync::Arc::new((1..=40).map(|i| fonts::SysFont::named(&format!("PC font {i:02}"))).collect()));
            List { ctx, fonts, time: 0.0 }
        }

        /// One frame: the words shown and where, the font picked, the one pointed at
        fn frame(&mut self, events: Vec<Event>) -> (Vec<(String, Rect)>, Option<String>, Option<String>) {
            self.time += 0.02;
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
            let input = egui::RawInput { screen_rect: Some(screen), time: Some(self.time), events, ..Default::default() };
            let (ctx, fonts) = (self.ctx.clone(), &mut self.fonts);
            fonts.update(&ctx);
            let mut got = (None, None);
            let mut out = ctx.run_ui(input, |ui| {
                let rect = Rect::from_min_size(pos2(100.0, 50.0), vec2(FONT_W, font_list_h(fonts, 720.0)));
                got = draw_font_list(fonts, Color32::RED, ui, rect);
            });
            out.textures_delta.clear();
            let words = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.visual_bounding_rect())),
                _ => None,
            });
            (words.collect(), got.0, got.1)
        }

        fn words(&mut self) -> Vec<String> {
            self.frame(vec![]);
            self.frame(vec![]).0.into_iter().map(|(w, _)| w).collect()
        }

        fn place(&mut self, word: &str) -> Rect {
            self.frame(vec![]);
            self.frame(vec![]).0.into_iter().find(|(w, _)| w == word).unwrap_or_else(|| panic!("no {word}")).1
        }

        fn at(&mut self, word: &str) -> Pos2 {
            self.place(word).center()
        }

        fn point(&mut self, p: Pos2) -> Option<String> {
            self.frame(vec![Event::PointerMoved(p)]);
            self.frame(vec![]).2
        }

        fn click(&mut self, p: Pos2) -> Option<String> {
            let button = |pressed| Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            self.point(p);
            let a = self.frame(vec![button(true)]).1;
            a.or(self.frame(vec![button(false)]).1)
        }
    }

    const MORE: &str = "Windows fonts\u{2026}";

    /// The list opens with the fonts built into the player and a way to the PC's, no more
    #[test]
    fn font_list_starts_with_the_built_in_ones() {
        let words = List::open().words();
        let expected: Vec<&str> = fonts::BUILT_IN.iter().map(|(n, _, _)| *n).chain([MORE]).collect();
        assert_eq!(words, expected);
    }

    /// The row at the end turns to the PC's fonts, the one at the top turns back
    #[test]
    fn font_list_turns_to_the_pcs_fonts_and_back() {
        let mut list = List::open();
        let p = list.at(MORE);
        assert_eq!(list.click(p), None);
        let words = list.words();
        assert_eq!(words[..3], ["Windows fonts", "Type to search", "PC font 01"]);
        assert!(words.iter().filter(|w| w.starts_with("PC font")).count() <= 12, "{words:?}");
        list.frame(vec![Event::Text("font 27".into())]);
        assert_eq!(list.words(), ["Windows fonts", "font 27", "PC font 27"]);
        let p = list.at("Windows fonts");
        list.click(p);
        assert_eq!(list.words().last().map(String::as_str), Some(MORE));
    }

    /// The font that comes to be under the mouse as the page turns isn't tried, nor
    /// picked by a double-click: only once the mouse moves
    #[test]
    fn turning_the_font_list_picks_nothing() {
        let mut list = List::open();
        let p = list.at(MORE);
        list.click(p);
        assert_eq!(list.point(p), None);
        assert_eq!(list.click(p), None);
        let p = list.at("PC font 03");
        assert_eq!(list.point(p).as_deref(), Some("PC font 03"));
        assert_eq!(list.click(p).as_deref(), Some("PC font 03"));
    }

    /// Both pages of the font list start at the same height, unless the window is too low
    /// for that: the first one still reaches down to the menu's row
    #[test]
    fn the_font_list_stays_beside_its_row() {
        let row = Rect::from_min_size(pos2(10.0, 398.0), vec2(262.0, MENU_ITEM_H));
        let (first, second) = (243.0, 389.0);
        for (window, same) in [(1080.0, true), (700.0, true), (620.0, true), (500.0, false), (430.0, false)] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, window));
            let (a, b) = (sub_top(row, first, second, screen), sub_top(row, second, second, screen));
            assert!(a <= row.top() && a + first >= row.bottom(), "{window}: first page {a} to {}", a + first);
            assert!(a >= 4.0 && a + first <= window && b >= 4.0 && b + second <= window, "{window}: {a}, {b}");
            assert_eq!(a == b, same, "{window}: {a}, {b}");
        }
    }

    /// A PC font in use is named on the row that leads to them
    #[test]
    fn font_list_names_the_pc_font_in_use() {
        let mut list = List::open();
        list.fonts.choice = fonts::Choice { name: "PC font 05".into(), sys: Some(fonts::SysFont::named("PC font 05")) };
        assert_eq!(list.words()[7..], [MORE, "PC font 05"]);
    }

    /// However long (or wide) its name is, it stays clear of the row's own words
    #[test]
    fn a_long_font_name_keeps_its_distance() {
        let mut list = List::open();
        let name = "WWWWWWWWWWWWWWWWWWWWWWWW";
        list.fonts.choice = fonts::Choice { name: name.into(), sys: Some(fonts::SysFont::named(name)) };
        let label = list.place(MORE);
        let words = list.frame(vec![]).0;
        let hint = words.last().unwrap();
        assert!(hint.0.starts_with("WWW") && hint.1.left() >= label.right() + 10.0, "{label:?} {hint:?}");
    }
}
