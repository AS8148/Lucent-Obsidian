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

/// The card follows the bar instead of a fixed 28 / 10 px: at the medium preset (icon 30) a cell is
/// 28 px with a 7.5 px gap, and a bar dragged down to 30 px gives 20 px cells with a 4.7 px gap.
fn cell(size: &Size) -> f32 {
    (size.icon * 0.933).clamp(20.0, 44.0)
}

fn gap(size: &Size) -> f32 {
    (size.icon * 0.25).clamp(4.0, 10.0)
}

/// Paddings and row heights of the card, as a multiplier on the medium preset (icon 30).
fn unit(size: &Size) -> f32 {
    (size.icon / 30.0).clamp(0.72, 1.4)
}

fn grid_w(size: &Size) -> f32 {
    COLUMNS as f32 * cell(size) + (COLUMNS as f32 - 1.0) * gap(size)
}

/// The tile's width: the icon size + 10 px (`calc(var(--lb-icon) + 10px)`), the USB pill the same.
fn chevron_width(size: &Size) -> f32 {
    size.icon + 10.0
}

#[derive(Default)]
struct Tray {
    /// The icon whose menu is open (its id).
    menu: Option<String>,
    /// Apps just quit: hidden from the grid until the list drops them (5 s at most), so the next one can be quit at once.
    quitting: Vec<(String, std::time::Instant)>,
    /// Some icon is kept on the bar.
    pinned: bool,
    /// Those that open their app's own menu, as drawn.
    own_menu: Vec<[f32; 4]>,
    /// The last click on a kept icon, for double clicks.
    clicked: Option<(String, std::time::Instant)>,
}

/// `C:\…\UniKeyNT.exe` -> `unikeynt`, as `tray_pinned` stores it.
fn pin_name(icon: &Value) -> String {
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
fn draw_icon(ui: &mut Ui, icon: &Value, r: [f32; 4]) {
    let live = ui.cx.data.get(&format!("tray:icon:{}", text(icon, "exe").to_lowercase()));
    match live.as_str().or_else(|| icon.get("iconPng").and_then(Value::as_str)) {
        Some(png) => ui.app_icon(png, r),
        None => {
            let muted = ui.t().muted;
            ui.glyph(glyph::LAYERS, r[2] * 0.68, r[0] + r[2] / 2.0, r[1] + r[3] / 2.0, muted)
        }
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
            draw_icon(ui, icon, [b[0] + (slot - icon_w) / 2.0, r[1] + (r[3] - icon_w) / 2.0, icon_w, icon_w]);
            let id = text(icon, "id").to_string();
            if flag(icon, "hasMenu") {
                self.own_menu.push(b);
                if ui.clicked_with(b, Button::Right) {
                    ui.act(Act::Tray(id.clone(), Action::Menu));
                }
            }
            if ui.clicked(b) {
                let double = std::time::Duration::from_millis(unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() } as u64);
                let again = flag(icon, "hasMenu") && self.clicked.take().is_some_and(|(c, at)| c == id && at.elapsed() < double);
                if !again {
                    self.clicked = Some((id.clone(), std::time::Instant::now()));
                }
                ui.act(Act::Tray(id, if again { Action::DoubleClick } else { Action::Click }));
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
        let u = unit(&cx.size);
        Some(grid_w(&cx.size) + 2.0 * 16.0 * u + 24.0 * u)
    }

    fn opened(&mut self, _acts: &mut Vec<Act>) {
        self.menu = None;
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let (text_c, muted_c, hover_c) = (cx.theme.text, cx.theme.muted, cx.theme.card_hover);
        let tray = cx.data.get("tray");
        // shortcut: Lucent's own entry is left out (its Open / Quit belong to the Settings window, Step 3b).
        self.quitting.retain(|(_, at)| at.elapsed().as_secs() < 5);
        let quitting = &self.quitting;
        let icons: Vec<&Value> =
            tray.as_array().into_iter().flatten().filter(|i| !flag(i, "isSelf") && !quitting.iter().any(|(q, _)| q == text(i, "id"))).collect();
        let mut y = r[1];
        let (cell, gap, u) = (cell(&cx.size), gap(&cx.size), unit(&cx.size));
        if icons.is_empty() {
            ui.label(cx.t(if tray.is_null() { "tray.loading" } else { "tray.none" }), cx.size.small, 400, r[0], r[2], y + 10.0 * u, Align::Center, muted_c);
            y += 24.0 * u;
        }
        let grid_w = COLUMNS as f32 * cell + (COLUMNS as f32 - 1.0) * gap;
        let gx = r[0] + (r[2] - grid_w) / 2.0;
        let mut tip: Option<([f32; 4], String)> = None;
        for (i, icon) in icons.iter().enumerate() {
            let (col, row) = (i % COLUMNS, i / COLUMNS);
            // Reading order: the first icon at the reading start.
            let col = if cx.rtl { COLUMNS - 1 - col } else { col };
            let b = [gx + col as f32 * (cell + gap), y + row as f32 * (cell + gap), cell, cell];
            let id = text(icon, "id").to_string();
            let hovered = ui.hovered(b);
            if hovered || self.menu.as_deref() == Some(&id) {
                ui.quad(Quad::new(b[0] - 3.0 * u, b[1] - 3.0 * u, b[2] + 6.0 * u, b[3] + 6.0 * u, hover_c).radius(8.0 * u));
            }
            let inner = [b[0] + 3.0 * u, b[1] + 3.0 * u, cell - 6.0 * u, cell - 6.0 * u];
            draw_icon(ui, icon, inner);
            if hovered {
                tip = Some((b, text(icon, "name").to_string()));
            }
            if ui.clicked(b) {
                self.menu = None;
                ui.act(Act::Tray(id.clone(), Action::Open));
                ui.close_flyout = true;
            } else if ui.clicked_with(b, Button::Right) {
                self.menu = if self.menu.as_deref() == Some(&id) { None } else { Some(id) };
            }
        }
        if !icons.is_empty() {
            y += icons.len().div_ceil(COLUMNS) as f32 * (cell + gap) - gap;
        }
        // The app's own menu (Open · Settings · Quit), under the grid.
        let row_h = 30.0 * u;
        if let Some(id) = self.menu.clone() {
            if let Some(icon) = icons.iter().find(|i| text(i, "id") == id) {
                y += 10.0 * u;
                ui.hairline(r[0], y, r[2]);
                y += 6.0 * u;
                ui.label(text(icon, "name"), cx.size.small, 600, r[0] + 4.0 * u, r[2] - 8.0 * u, y + 10.0 * u, Align::Start, text_c);
                y += 22.0 * u;
                let pin = pin_name(icon);
                let on = cx.settings.tray_pinned.contains(&pin);
                let b = [r[0], y, r[2], row_h];
                if ui.row(b) {
                    ui.act(Act::TrayPin(pin, !on));
                    self.menu = None;
                }
                ui.glyph(if on { glyph::UNPIN } else { glyph::PIN }, 13.0 * u, ui.at(b, 10.0 * u, 14.0 * u) + 7.0 * u, y + row_h / 2.0, with_alpha(text_c, 0.8));
                ui.label(cx.t(if on { "tray.unpin" } else { "tray.pin" }), cx.size.small, 500, ui.at(b, 32.0 * u, b[2] - 40.0 * u), b[2] - 40.0 * u, y + row_h / 2.0, Align::Start, text_c);
                y += row_h;
                let own = flag(icon, "hasMenu").then_some((Action::Menu, "tray.appMenu", glyph::LIST, false));
                for (action, key, g, danger) in own.into_iter().chain([(Action::Open, "tray.open", glyph::OPEN, false), (Action::Settings, "tray.settings", glyph::SETTINGS, false), (Action::Quit, "tray.quit", glyph::POWER, true)]) {
                    let b = [r[0], y, r[2], row_h];
                    let c = if danger { RED } else { text_c };
                    if ui.row(b) {
                        ui.act(Act::Tray(id.clone(), action));
                        self.menu = None;
                        if action == Action::Quit {
                            // The card stays open: several apps can be quit in a row.
                            self.quitting.push((id.clone(), std::time::Instant::now()));
                        } else {
                            ui.close_flyout = true;
                        }
                    }
                    ui.glyph(g, 13.0 * u, ui.at(b, 10.0 * u, 14.0 * u) + 7.0 * u, y + row_h / 2.0, with_alpha(c, 0.8));
                    ui.label(cx.t(key), cx.size.small, 500, ui.at(b, 32.0 * u, b[2] - 40.0 * u), b[2] - 40.0 * u, y + row_h / 2.0, Align::Start, c);
                    y += row_h;
                }
            } else {
                self.menu = None;
            }
        }
        let usb = drives(cx);
        if !usb.is_empty() {
            y += 12.0 * u;
            ui.label(cx.t("widget.usb.name"), 11.0, 600, r[0], r[2], y + 6.0 * u, Align::Start, muted_c);
            y += 16.0 * u;
            y += drive_rows(ui, r, y, &usb);
            y += eject_status(ui, r, y);
        }
        // Hover name, over the grid (drawn last).
        if let Some((b, name)) = tip.filter(|(_, n)| !n.is_empty()) {
            let small = cx.size.small;
            let w = (ui.measure(&name, small, 500) + 16.0).min(r[2]);
            let x = (b[0] + b[2] / 2.0 - w / 2.0).clamp(r[0], r[0] + r[2] - w);
            let ty = b[1] - small - 12.0;
            let menu = cx.theme.menu;
            ui.quad(Quad::new(x, ty, w, small + 9.0, [menu[0], menu[1], menu[2], 0.97]).radius(6.0).border(1.0, cx.theme.border));
            ui.label(&name, small, 500, x + 8.0, w - 16.0, ty + (small + 9.0) / 2.0, Align::Center, text_c);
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
            ui.label_ltr(&n, 9.5, 700, x, w, r[1] + 11.5, Align::Center, [1.0; 4]);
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
}
