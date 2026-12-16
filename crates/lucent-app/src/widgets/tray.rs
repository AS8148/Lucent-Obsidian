//! Hidden icons (HiddenTrayButton.tsx) and USB Eject (UsbEjectWidget.tsx).
//!
//! Hidden icons: a chevron tile; its card is a grid of compact tiles of the notification-area apps (lucent-core
//! `tray_icons`, never the Windows tray itself). Click = Open, right click = Lucent's own Open / Settings / Quit menu,
//! hover = the app's name. Icons kept on the bar (`tray_pinned`) sit before the chevron and answer like on Windows'
//! taskbar: click, double click, the app's own right-click menu. An icon is what the app shows now (`tray:icon:<exe>`). Plugged USB drives are listed under the grid. Icons are PNG data URLs, decoded into the
//! dock's icon layers like app icons.

use lucent_core::win32::tray_icons::Action;
use lucent_render::Quad;
use serde_json::Value;

use super::data::{flag, num, text};
use super::format;
use super::ui::{RED, Ui, glyph};
use super::{Act, Cx, DockWidget, Need, Span};
use crate::dock::{Button, Measure};
use crate::ui::paint::Align;
use crate::ui::theme::{Size, with_alpha};

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    match id {
        "hidden-tray" => Some(Box::new(Tray::default())),
        "usb" => Some(Box::new(Usb::default())),
        _ => None,
    }
}

const COLUMNS: usize = 5;

pub(crate) const TRAY_SMALL_PX: f32 = 16.0;
pub(crate) const TRAY_LARGE_PX: f32 = 28.0;

/// Default drawn icon size (logical px) when `tray_icon_size == "medium"` (follows the dock bar).
pub(crate) fn default_icon_px(size: &Size) -> f32 {
    let c = (size.icon * 0.933).clamp(20.0, 44.0).round();
    let u = (size.icon / 30.0).clamp(0.72, 1.4);
    (c - 2.0 * (3.0 * u).round()).max(14.0)
}

/// Effective drawn icon size (logical px) for `size` and `pref` (`"small" | "medium" | "large" | "<14..=36>"`).
pub(crate) fn tray_icon_px(size: &Size, pref: &str) -> f32 {
    match pref {
        "small" => TRAY_SMALL_PX,
        "medium" => default_icon_px(size),
        "large" => TRAY_LARGE_PX,
        other => other
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| v.round().clamp(lucent_core::storage::settings::MIN_TRAY_ICON_SIZE as f32, lucent_core::storage::settings::MAX_TRAY_ICON_SIZE as f32))
            .unwrap_or_else(|| default_icon_px(size)),
    }
}

/// The card follows the bar at "medium", or sizes cleanly around the chosen pixel size ("small" = 16 px,
/// "large" = 28 px, or any custom 14..=36 px value from the Settings slider).
fn cell_for(size: &Size, pref: &str) -> f32 {
    if pref == "medium" || (!matches!(pref, "small" | "large") && pref.parse::<f32>().ok().filter(|v| v.is_finite()).is_none()) {
        return (size.icon * 0.933).clamp(20.0, 44.0);
    }
    let icon = tray_icon_px(size, pref);
    let u = (icon / 22.0).clamp(0.72, 1.55);
    let pad = (3.0 * u).round().max(2.0);
    icon + 2.0 * pad
}

fn gap_for(size: &Size, pref: &str) -> f32 {
    if pref == "medium" || (!matches!(pref, "small" | "large") && pref.parse::<f32>().ok().filter(|v| v.is_finite()).is_none()) {
        return (size.icon * 0.25).clamp(4.0, 10.0);
    }
    let icon = tray_icon_px(size, pref);
    (icon * 0.34).round().clamp(4.0, 12.0)
}

/// Paddings and row heights of the card, as a multiplier on the medium preset (icon 30).
fn unit_for(size: &Size, pref: &str) -> f32 {
    if pref == "medium" || (!matches!(pref, "small" | "large") && pref.parse::<f32>().ok().filter(|v| v.is_finite()).is_none()) {
        return (size.icon / 30.0).clamp(0.72, 1.4);
    }
    (tray_icon_px(size, pref) / 22.0).clamp(0.72, 1.55)
}

fn grid_w_for(size: &Size, pref: &str) -> f32 {
    COLUMNS as f32 * cell_for(size, pref) + (COLUMNS as f32 - 1.0) * gap_for(size, pref)
}

/// Whole-pixel grid metrics for the Hidden Icons flyout: `(cell_px, gap_px, pad_px, icon_px, unit)`.
fn flyout_metrics(size: &Size, pref: &str) -> (f32, f32, f32, f32, f32) {
    let cell_px = cell_for(size, pref).round();
    let gap_px = gap_for(size, pref).round();
    let u = unit_for(size, pref);
    let pad_px = (3.0 * u).round().max(2.0);
    let icon_px = (cell_px - 2.0 * pad_px).max(12.0);
    (cell_px, gap_px, pad_px, icon_px, u)
}

#[cfg(test)]
fn cell(size: &Size) -> f32 {
    cell_for(size, "medium")
}

#[cfg(test)]
fn gap(size: &Size) -> f32 {
    gap_for(size, "medium")
}

#[cfg(test)]
fn unit(size: &Size) -> f32 {
    unit_for(size, "medium")
}

#[cfg(test)]
fn grid_w(size: &Size) -> f32 {
    grid_w_for(size, "medium")
}

/// The tile's width: the icon size + 10 px (`calc(var(--lb-icon) + 10px)`), the USB pill the same.
fn chevron_width(size: &Size) -> f32 {
    size.icon + 10.0
}

#[derive(Default)]
struct Tray {
    /// The icon whose menu is open (its id).
    menu: Option<String>,
    /// Some icon is kept on the bar.
    pinned: bool,
    /// Those that open their app's own menu, as drawn.
    own_menu: Vec<[f32; 4]>,
    /// The last click on a kept icon, for double clicks.
    clicked: Option<(String, std::time::Instant)>,
}

/// `C:\…\UniKeyNT.exe` -> `unikeynt`, as `tray_pinned` stores it.
pub(crate) fn pin_name(icon: &Value) -> String {
    let exe = text(icon, "exe").to_lowercase();
    let file = exe.rsplit(['\\', '/']).next().unwrap_or_default();
    file.strip_suffix(".exe").unwrap_or(file).to_string()
}

/// The kept icons of running apps, in the order they were kept.
fn kept<'a>(cx: &Cx<'a>) -> Vec<&'a Value> {
    let all = cx.data.get("tray").as_array().map_or(&[][..], Vec::as_slice);
    cx.settings.tray_pinned.iter().filter_map(|n| all.iter().find(|i| !flag(i, "isSelf") && pin_name(i) == *n)).collect()
}

/// What the app shows now, else the picture of the last listing.
pub(crate) fn picture<'a>(data: &'a super::data::Data, icon: &'a Value) -> Option<&'a str> {
    // This very icon (an app can have several), else the app's latest one, else the picture of the last listing.
    let live = |key: &str| data.get(&format!("tray:icon:{key}")).as_str();
    live(text(icon, "id")).or_else(|| live(&text(icon, "exe").to_lowercase())).or_else(|| icon.get("iconPng").and_then(Value::as_str))
}

fn draw_icon(ui: &mut Ui, icon: &Value, r: [f32; 4]) {
    let png = picture(ui.cx.data, icon);
    if !png.is_some_and(|png| ui.native_png_icon(png, r)) {
        let muted = ui.t().muted;
        ui.glyph(glyph::LAYERS, r[2] * 0.68, r[0] + r[2] / 2.0, r[1] + r[3] / 2.0, muted);
    }
}

fn drives(cx: &Cx) -> Vec<Value> {
    cx.data.get("usb").as_array().cloned().unwrap_or_default()
}

/// One row per drive: name + letter, used space, Eject (`UsbDriveRows`). Returns the height used.
fn drive_rows(ui: &mut Ui, r: [f32; 4], y0: f32, list: &[Value]) -> f32 {
    let cx = ui.cx;
    let (text_c, faint, accent, track, card) = (cx.theme.text, cx.theme.faint, cx.theme.accent, cx.theme.track, cx.theme.card);
    let l = cx.lang;
    let mut y = y0;
    for d in list {
        let b = [r[0], y, r[2], 52.0];
        ui.quad(Quad::new(b[0], b[1], b[2], b[3], card).radius(8.0));
        ui.glyph(glyph::USB, 16.0, ui.at(b, 8.0, 16.0) + 8.0, y + 26.0, accent);
        let (free, total) = (num(d, "freeBytes").unwrap_or(0.0), num(d, "totalBytes").unwrap_or(0.0));
        let used = if total > 0.0 { 1.0 - free / total } else { 0.0 };
        let label = match text(d, "label") {
            "" => cx.t("usb.drive"),
            s => s,
        };
        let eject = cx.t("usb.eject");
        let bw = ui.measure(eject, 12.0, 600) + 20.0;
        let x = 8.0 + 16.0 + 10.0;
        let w = b[2] - x - bw - 16.0;
        ui.label(&format!("{label} ({})", text(d, "letter")), 12.5, 600, ui.at(b, x, w), w, y + 12.0, Align::Start, text_c);
        ui.progress([ui.at(b, x, w), y + 23.0, w, 4.0], used as f32, if used > 0.9 { RED } else { accent });
        let s = cx.tf("storage.freeOf", &[("free", &format::gb(l, free / 1024f64.powi(3))), ("total", &format::gb(l, total / 1024f64.powi(3)))]);
        ui.label_ltr(&s, 10.5, 400, ui.at(b, x, w), w, y + 39.0, if cx.rtl { Align::End } else { Align::Start }, faint);
        let eb = [ui.at(b, b[2] - 8.0 - bw, bw), y + 12.0, bw, 28.0];
        let hover = ui.hovered(eb);
        ui.quad(Quad::new(eb[0], eb[1], eb[2], eb[3], if hover { cx.theme.card_hover } else { track }).radius(8.0));
        ui.label(eject, 12.0, 600, eb[0], eb[2], eb[1] + 14.0, Align::Center, text_c);
        if ui.clicked(eb) {
            ui.act(Act::Eject(text(d, "id").to_string()));
        }
        y += 56.0;
    }
    y - y0
}

/// The last eject's answer: « safe to remove » or why not.
fn eject_status(ui: &mut Ui, r: [f32; 4], y: f32) -> f32 {
    let cx = ui.cx;
    let e = cx.data.get("usb:ejected");
    if e.is_null() {
        return 0.0;
    }
    let (msg, c) = match e.get("error").and_then(Value::as_str) {
        None => (cx.t("usb.safe").to_string(), cx.theme.muted),
        Some("Device is currently in use") => (cx.t("usb.inUse").to_string(), RED),
        Some(err) => (err.to_string(), RED),
    };
    ui.label(&msg, 11.5, 500, r[0], r[2], y + 8.0, Align::Start, c);
    18.0
}

pub(crate) fn click_action(last: &mut Option<(String, std::time::Instant)>, icon: &Value) -> Act {
    let id = text(icon, "id").to_owned();
    let double = std::time::Duration::from_millis(unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() } as u64);
    let again = flag(icon, "hasMenu") && last.take().is_some_and(|(c, at)| c == id && at.elapsed() < double);
    if !again {
        *last = Some((id.clone(), std::time::Instant::now()));
    }
    Act::Tray(id, if again { Action::DoubleClick } else { Action::Click })
}

/// The card's header, above the grid.
fn head_h(u: f32) -> f32 {
    (30.0 * u).round().max(24.0)
}

/// The `i`th icon of the grid, for the card's content rect `r` (reading order: the first icon at the reading start).
fn grid_cell(size: &Size, pref: &str, rtl: bool, r: [f32; 4], i: usize) -> [f32; 4] {
    let (col, row) = (i % COLUMNS, i / COLUMNS);
    let col = if rtl { COLUMNS - 1 - col } else { col };
    let (cell, gap, _, _, u) = flyout_metrics(size, pref);
    let x = (r[0] + (r[2] - (COLUMNS as f32 * (cell + gap) - gap)) / 2.0).round();
    [x + col as f32 * (cell + gap), (r[1].round() + head_h(u)).round() + row as f32 * (cell + gap), cell, cell]
}

pub(crate) fn icons(data: &super::data::Data) -> impl Iterator<Item = &Value> {
    data.get("tray").as_array().into_iter().flatten().filter(|i| !flag(i, "isSelf"))
}

/// The pointer is already unfolded into the same virtual space as the card.
pub(crate) fn hit(widgets: &super::Widgets, size: &Size, pref: &str, rtl: bool, p: (f32, f32)) -> Option<String> {
    let f = widgets.flyout.as_ref()?;
    if f.closing || f.alpha <= 0.5 || widgets.items.get(f.index)?.widget != "hidden-tray" || !super::ui::inside(f.rect, p) {
        return None;
    }
    let mut r = f.rect;
    r[1] += super::FLYOUT_PAD;
    let (_, icon) = icons(&widgets.data).enumerate().find(|(i, _)| super::ui::inside(grid_cell(size, pref, rtl, r, *i), p))?;
    let id = text(icon, "id");
    (!id.is_empty()).then(|| id.to_owned())
}

/// Size of a kept icon and its slot.
fn pin_size(size: &Size) -> (f32, f32) {
    let icon = (size.icon * 0.72).round();
    (icon, icon + 8.0)
}

impl DockWidget for Tray {
    fn width(&mut self, cx: &Cx, _m: &mut dyn Measure, _span: Span, size: &Size) -> f32 {
        self.pinned = !cx.settings.tray_pinned.is_empty();
        chevron_width(size) + kept(cx).len() as f32 * pin_size(size).1
    }

    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], _span: Span) {
        let cx = ui.cx;
        let (icon_w, slot) = pin_size(cx.size);
        let chevron = chevron_width(cx.size).min(r[2]);
        // A left / right bar only has room for the chevron: the kept icons stay in the card.
        let fit = ((r[2] - chevron + 0.5) / slot).max(0.0) as usize;
        self.own_menu.clear();
        for (i, icon) in kept(cx).into_iter().take(fit).enumerate() {
            let b = [ui.at(r, i as f32 * slot, slot), r[1], slot, r[3]];
            if ui.hovered(b) {
                ui.quad(Quad::new(b[0], b[1], b[2], b[3], cx.theme.card_hover).radius(cx.card_radius.min(8.0)));
            }
            let ix = (b[0] + (slot - icon_w) / 2.0).round();
            let iy = (r[1] + (r[3] - icon_w) / 2.0).round();
            draw_icon(ui, icon, [ix, iy, icon_w, icon_w]);
            let id = text(icon, "id").to_string();
            if flag(icon, "hasMenu") {
                self.own_menu.push(b);
                if ui.clicked_with(b, Button::Right) {
                    ui.act(Act::Tray(id.clone(), Action::Menu));
                }
            }
            if ui.clicked_with(b, Button::Middle) {
                ui.act(Act::Tray(id.clone(), Action::Quit));
            }
            if ui.clicked(b) {
                ui.act(click_action(&mut self.clicked, icon));
            }
        }
        let r = [ui.at(r, r[2] - chevron, chevron), r[1], chevron, r[3]];
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        // ^ docked at the bottom (the card opens above).
        let muted = ui.t().muted;
        ui.glyph(glyph::UP, 13.0, r[0] + r[2] / 2.0, r[1] + r[3] / 2.0 - 1.0, muted);
    }

    fn flyout_width(&self, cx: &Cx) -> Option<f32> {
        let pref = cx.settings.tray_icon_size.as_str();
        let u = unit_for(&cx.size, pref);
        Some((grid_w_for(&cx.size, pref) + 2.0 * 16.0 * u + 24.0 * u).round())
    }

    fn opened(&mut self, _acts: &mut Vec<Act>) {
        self.menu = None;
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let (text_c, muted_c, hover_c) = (cx.theme.text, cx.theme.muted, cx.theme.card_hover);
        let tray = cx.data.get("tray");
        let icons: Vec<&Value> = icons(cx.data).collect();
        let mut y = r[1].round();
        let pref = cx.settings.tray_icon_size.as_str();
        let (cell_px, gap_px, pad_px, icon_px, u) = flyout_metrics(&cx.size, pref);
        if icons.is_empty() {
            ui.label(cx.t(if tray.is_null() { "tray.loading" } else { "tray.none" }), cx.size.small, 400, r[0], r[2], (y + 10.0 * u).round(), Align::Center, muted_c);
            y += (24.0 * u).round();
        }
        // The header: the hovered app's name, else the card's own title. Inside the card, so never cut off.
        // Keep a constant font size and whole-pixel vertical centre across hover states so the title never jitters 1 px.
        let head = head_h(u);
        let pill_h = (((head - 8.0) / 2.0).round() * 2.0).max(16.0);
        let head_cy = (y + head / 2.0 - 2.0).round();
        let hovered_name = icons.iter().enumerate().find_map(|(i, icon)| {
            let b = grid_cell(&cx.size, pref, cx.rtl, r, i);
            ui.hovered(b).then(|| text(icon, "name").to_string())
        });
        if !icons.is_empty() {
            match hovered_name.filter(|n| !n.is_empty()) {
                Some(name) => {
                    let size = cx.size.small;
                    let w = (ui.measure(&name, size, 600) + 24.0).min(r[2]);
                    let x = (r[0] + (r[2] - w) / 2.0).round();
                    ui.quad(Quad::new(x, head_cy - pill_h / 2.0, w, pill_h, with_alpha(text_c, 0.08)).radius(pill_h / 2.0).border(1.0, with_alpha(text_c, 0.10)));
                    ui.label(&name, size, 600, x + 12.0, w - 24.0, head_cy, Align::Center, text_c);
                }
                None => {
                    ui.label(cx.t("widget.hidden-tray.name"), cx.size.small, 500, r[0], r[2], head_cy, Align::Center, muted_c);
                }
            }
            y = (y + head).round();
        }
        for (i, icon) in icons.iter().enumerate() {
            let b = grid_cell(&cx.size, pref, cx.rtl, r, i);
            let id = text(icon, "id").to_string();
            if ui.hovered(b) {
                ui.quad(Quad::new(b[0] - pad_px, b[1] - pad_px, b[2] + 2.0 * pad_px, b[3] + 2.0 * pad_px, hover_c).radius(8.0 * u));
            }
            let inner = [b[0] + pad_px, b[1] + pad_px, icon_px, icon_px];
            draw_icon(ui, icon, inner);
            if ui.clicked(b) {
                self.menu = None;
                if flag(icon, "hasMenu") {
                    ui.act(click_action(&mut self.clicked, icon));
                } else {
                    ui.act(Act::Tray(id.clone(), Action::Open));
                    ui.close_flyout = true;
                }
            } else if ui.clicked_with(b, Button::Right) {
                // The dock's glass menu, at the cursor, over this card (Pin · App menu · Open · Settings · Quit).
                let pin = pin_name(icon);
                let on = cx.settings.tray_pinned.contains(&pin);
                ui.act(Act::TrayMenu(id, pin, on, flag(icon, "hasMenu")));
            } else if ui.clicked_with(b, Button::Middle) {
                // Middle click: quit the app (its windows closed, leftovers ended), like the menu's « Quitter ».
                ui.act(Act::Tray(id, Action::Quit));
            }
        }
        if !icons.is_empty() {
            y += icons.len().div_ceil(COLUMNS) as f32 * (cell_px + gap_px) - gap_px;
        }
        let usb = drives(cx);
        if !usb.is_empty() {
            y += 12.0 * u;
            ui.label(cx.t("widget.usb.name"), 11.0, 600, r[0], r[2], y + 6.0 * u, Align::Start, muted_c);
            y += 16.0 * u;
            y += drive_rows(ui, r, y, &usb);
            y += eject_status(ui, r, y);
        }
        y - r[1]
    }

    fn needs(&self, open: bool) -> Vec<Need> {
        match (open, self.pinned) {
            (true, _) => vec![Need::Tray, Need::Usb],
            (false, true) => vec![Need::TrayPinned],
            _ => Vec::new(),
        }
    }

    fn takes_right_click(&self, p: (f32, f32)) -> bool {
        self.own_menu.iter().any(|r| super::ui::inside(*r, p))
    }
}

#[derive(Default)]
struct Usb;

impl DockWidget for Usb {
    fn width(&mut self, _cx: &Cx, _m: &mut dyn Measure, _span: Span, size: &Size) -> f32 {
        chevron_width(size) + 4.0
    }

    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], _span: Span) {
        let cx = ui.cx;
        let count = drives(cx).len();
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let c = if count > 0 { cx.theme.text } else { cx.theme.muted };
        ui.glyph(glyph::USB, 17.0, r[0] + r[2] / 2.0, r[1] + r[3] / 2.0, c);
        if count > 0 {
            // Count badge at the top end corner.
            let n = count.to_string();
            let w = (ui.measure(&n, 9.5, 700) + 8.0).max(15.0);
            let x = ui.at(r, r[2] - 4.0 - w, w);
            let accent = cx.theme.accent;
            ui.quad(Quad::new(x, r[1] + 4.0, w, 15.0, accent).radius(7.5));
            ui.label_ltr(&n, 9.5, 700, x, w, r[1] + 11.5, Align::Center, crate::ui::theme::ink_on(accent));
        }
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(300.0)
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let (text_c, muted_c) = (cx.theme.text, cx.theme.muted);
        let mut y = r[1];
        ui.label(cx.t("widget.usb.name"), cx.size.font, 600, r[0], r[2], y + 9.0, Align::Start, text_c);
        y += 26.0;
        let usb = cx.data.get("usb");
        let list = drives(cx);
        if usb.is_null() || list.is_empty() {
            ui.label(cx.t(if usb.is_null() { "common.loading" } else { "usb.none" }), 12.0, 400, r[0], r[2], y + 18.0, Align::Center, muted_c);
            y += 40.0;
        } else {
            y += drive_rows(ui, r, y, &list);
        }
        y += eject_status(ui, r, y);
        y - r[1]
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Usb]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::size;

    #[test]
    fn the_card_follows_the_bar_instead_of_fixed_pixels() {
        let medium = size("medium");
        assert!((cell(&medium) - 28.0).abs() < 0.5, "medium keeps the 28 px cell: {}", cell(&medium));
        assert!((gap(&medium) - 7.5).abs() < 0.2, "medium gap: {}", gap(&medium));

        let short = size("30");
        assert!(cell(&short) < cell(&medium), "a shorter bar gives smaller cells");
        assert!((cell(&short) - 20.0).abs() < 0.01, "a 30 px bar sits on the 20 px floor: {}", cell(&short));
        assert!(grid_w(&short) < grid_w(&medium) - 40.0, "the whole card narrows: {} vs {}", grid_w(&short), grid_w(&medium));

        let tall = size("large");
        assert!(cell(&tall) > cell(&medium), "a taller bar gives bigger cells");
        assert!(unit(&tall) > 1.0 && unit(&short) < 1.0, "paddings follow the bar too");
    }

    #[test]
    fn tray_icon_size_presets_scale_cells_gaps_and_card_width() {
        let medium = size("medium");
        let small_cell = cell_for(&medium, "small");
        let med_cell = cell_for(&medium, "medium");
        let large_cell = cell_for(&medium, "large");
        assert!(small_cell < med_cell && med_cell < large_cell, "{small_cell} < {med_cell} < {large_cell}");
        assert!(gap_for(&medium, "small") < gap_for(&medium, "medium"));
        assert!(gap_for(&medium, "medium") < gap_for(&medium, "large"));
        assert!(grid_w_for(&medium, "small") < grid_w_for(&medium, "medium"));
        assert!(grid_w_for(&medium, "medium") < grid_w_for(&medium, "large"));
        // At "small" on the medium preset, the drawn icon lands on the native 16 px Windows tray size.
        assert_eq!(flyout_metrics(&medium, "small").3, 16.0);
        // Custom continuous pixel values scale smoothly and keep exact pixel sizes.
        assert_eq!(flyout_metrics(&medium, "14").3, 14.0);
        assert_eq!(flyout_metrics(&medium, "20").3, 20.0);
        assert_eq!(flyout_metrics(&medium, "32").3, 32.0);
        assert!(cell_for(&medium, "20") > cell_for(&medium, "small") && cell_for(&medium, "20") < med_cell);
        // Unknown values fall back cleanly to "medium".
        assert_eq!(cell_for(&medium, "invalid"), med_cell);
    }
}
