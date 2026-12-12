//! « Batteries des appareils »: one ring per device whose charge Windows or the device tells (connected Bluetooth ones,
//! Logitech HID++ ones), after the user's render: the charge as a green arc round a glass disc, the device glyph
//! (cut from that render) in the middle and the percentage under it, inside the ring. The flyout lists every connected
//! device, those that tell no charge included.

use lucent_render::Quad;
use serde_json::Value;

use super::brand::arc;
use super::data::{flag, num, text};
use super::ui::{AMBER, GREEN, RED, Ui, glyph};
use super::{Act, Cx, DockWidget, Need, Span};
use crate::ui::paint::Align;

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    (id == "device-battery").then(|| Box::new(Devices) as Box<dyn DockWidget>)
}

/// The glyphs, white masks tinted with the theme's text colour (`scripts/gen_device_icons.py`).
const GLYPHS: [(&str, &[u8]); 4] = [
    ("devices:mouse", include_bytes!("../../assets/devices/mouse.png")),
    ("devices:keyboard", include_bytes!("../../assets/devices/keyboard.png")),
    ("devices:audio", include_bytes!("../../assets/devices/audio.png")),
    ("devices:controller", include_bytes!("../../assets/devices/controller.png")),
];

pub fn glyph_png(key: &str) -> Option<&'static [u8]> {
    GLYPHS.iter().find(|(k, _)| *k == key).map(|(_, png)| *png)
}

/// A device kind (`bluetooth::kind_of` vocabulary) -> its glyph; the render's « other device » is the gamepad.
fn glyph_key(kind: &str) -> &'static str {
    match kind {
        "keyboard" => "devices:keyboard",
        "audio" => "devices:audio",
        "mouse" => "devices:mouse",
        _ => "devices:controller",
    }
}

/// Ring colour: green, amber under 30 %, red at 15 % and under; green while charging.
pub fn ring_color(pct: f64, charging: bool) -> lucent_render::Rgba {
    if charging || pct >= 30.0 {
        GREEN
    } else if pct > 15.0 {
        AMBER
    } else {
        RED
    }
}

struct Devices;

/// « 70% », « ~70% » when the device only tells a rough level.
fn percent(dev: &Value) -> String {
    format!("{}{}%", if flag(dev, "about") { "~" } else { "" }, num(dev, "battery").unwrap_or(0.0).clamp(0.0, 100.0).round())
}

impl Devices {
    /// One ring of diameter `d` centred on `c`; `dev` None = the empty state (track only).
    fn ring(ui: &mut Ui, c: (f32, f32), d: f32, dev: Option<&Value>) {
        let t = ui.t().clone();
        let w = (d * 0.085).clamp(2.5, 4.0);
        let r = (d - w) / 2.0;
        // The glass disc inside the ring.
        let inner = r - w / 2.0 - 1.0;
        ui.quad(Quad::new(c.0 - inner, c.1 - inner, 2.0 * inner, 2.0 * inner, t.card).radius(inner).border(1.0, t.border));
        // Track.
        ui.quad(Quad::new(c.0 - r - w / 2.0, c.1 - r - w / 2.0, 2.0 * r + w, 2.0 * r + w, [0.0; 4]).radius(r + w / 2.0).border(w, t.track));
        let pct = dev.and_then(|v| num(v, "battery")).unwrap_or(0.0).clamp(0.0, 100.0);
        let color = ring_color(pct, dev.is_some_and(|v| flag(v, "charging")));
        if pct > 0.0 {
            let end = 360.0 * pct as f32 / 100.0;
            // A soft glow under the arc, then the arc.
            arc(ui, c, r, 0.0, end, w * 2.4, [color[0], color[1], color[2], 0.18]);
            arc(ui, c, r, 0.0, end, w, color);
        }
        // Glyph a little above the centre, percentage under it, both inside the ring.
        let g = inner * 0.95;
        let gy = c.1 - inner * 0.22;
        let ink = if dev.is_some() { t.text } else { t.faint };
        let key = glyph_key(dev.map_or("mouse", |v| text(v, "kind")));
        ui.loaded_mask(key, [c.0 - g / 2.0, gy - g / 2.0, g, g], ink);
        let label = dev.map_or_else(|| "–".to_string(), percent);
        let fs = (inner * 0.42).max(7.0);
        ui.label_ltr(&label, fs, 700, c.0 - inner, 2.0 * inner, c.1 + inner * 0.55, Align::Center, if dev.is_some() { t.text } else { t.faint });
    }
}

impl DockWidget for Devices {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let list: Vec<&Value> = ui.cx.data.get("batteries").as_array().into_iter().flatten().filter(|d| num(d, "battery").is_some()).collect();
        let slots = match span {
            Span::Three => 3,
            Span::Two => 2,
            _ => 1,
        };
        let shown = list.len().clamp(1, slots);
        let d = r[3] - 6.0;
        let cy = r[1] + r[3] / 2.0;
        if list.is_empty() && span != Span::One {
            // Wide and empty: the dim ring, then why.
            let x = ui.at(r, 6.0, d);
            Self::ring(ui, (x + d / 2.0, cy), d, None);
            let w = r[2] - d - 20.0;
            let none = ui.cx.t("devices.none").to_string();
            let (size, faint) = (ui.cx.size.small, ui.t().muted);
            ui.label(&none, size, 500, ui.at(r, d + 14.0, w), w, cy, Align::Start, faint);
            return;
        }
        let step = r[2] / shown as f32;
        for i in 0..shown {
            // Reading order: the first device at the reading start.
            let k = if ui.rtl() { shown - 1 - i } else { i };
            let c = (r[0] + step * (k as f32 + 0.5), cy);
            Self::ring(ui, c, d, list.get(i).copied());
        }
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(300.0)
    }

    fn opened(&mut self, acts: &mut Vec<Act>) {
        acts.push(Act::Poke(Need::Batteries));
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let (text_c, muted_c, track) = (cx.theme.text, cx.theme.muted, cx.theme.track);
        let data = cx.data.get("batteries");
        let mut y = r[1];
        ui.label(cx.t("widget.device-battery.name"), cx.size.font, 600, r[0], r[2], y + 10.0, Align::Start, text_c);
        y += 28.0;
        let devices = data.as_array().map_or(&[][..], Vec::as_slice);
        if devices.is_empty() {
            let key = if data.is_null() { "common.loading" } else { "devices.emptyHint" };
            y += 4.0;
            y += ui.wrapped(cx.t(key), 12.0, 400, r[0], r[2], y, 17.0, muted_c) + 10.0;
        }
        // shortcut: ten devices fit the card; scroll it if anyone has more.
        for d in devices.iter().take(10) {
            let b = [r[0], y, r[2], 42.0];
            let (g, cy) = (22.0, y + 21.0);
            match text(d, "kind") {
                // No drawing for these: a controller would be wrong.
                "phone" | "computer" | "other" => ui.glyph(glyph::BLUETOOTH, 18.0, ui.at(b, 2.0, g) + g / 2.0, cy, text_c),
                kind => {
                    ui.loaded_mask(glyph_key(kind), [ui.at(b, 2.0, g), cy - g / 2.0, g, g], text_c);
                }
            }
            let (x, w) = (34.0, r[2] - 34.0);
            let level = num(d, "battery");
            let cw = if level.is_some() { 52.0 } else { 0.0 };
            ui.label(text(d, "name"), 12.5, 600, ui.at(b, x, w - cw), w - cw, y + 13.0, Align::Start, text_c);
            match level {
                Some(pct) => {
                    let c = ring_color(pct, flag(d, "charging"));
                    ui.label_ltr(&percent(d), 12.5, 600, ui.at(b, r[2] - cw, cw), cw, y + 13.0, if cx.rtl { Align::Start } else { Align::End }, text_c);
                    ui.progress([ui.at(b, x, w), y + 27.0, w, 4.0], pct as f32 / 100.0, c);
                }
                None => {
                    ui.label(cx.t("devices.noLevel"), 11.0, 400, ui.at(b, x, w), w, y + 29.0, Align::Start, muted_c);
                }
            }
            y += 42.0;
        }
        ui.quad(Quad::new(r[0], y + 4.0, r[2], 1.0, track));
        y += 10.0;
        let b = [r[0], y, r[2], 30.0];
        if ui.row(b) {
            ui.act(Act::Open("ms-settings:bluetooth".into()));
            ui.close_flyout = true;
        }
        ui.label(cx.t("devices.settings"), cx.size.small, 500, ui.at(b, 8.0, b[2] - 16.0), b[2] - 16.0, y + 15.0, Align::Start, text_c);
        y + 30.0 - r[1]
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Batteries]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_a_glyph_and_the_ring_warns_when_low() {
        for k in ["mouse", "keyboard", "audio", "controller", "other", "phone"] {
            assert!(glyph_png(glyph_key(k)).is_some(), "{k}");
        }
        assert_eq!(ring_color(80.0, false), GREEN);
        assert_eq!(ring_color(25.0, false), AMBER);
        assert_eq!(ring_color(10.0, false), RED);
        assert_eq!(ring_color(10.0, true), GREEN);
    }
}
