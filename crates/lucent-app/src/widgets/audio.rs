//! Volume (VolumeWidget.tsx), Brightness (BrightnessWidget.tsx) and Microphone (ActivityWidgets.tsx).
//! Writes are optimistic: the tile shows the asked level at once and keeps it until the core reports one that
//! agrees (or a short timeout), so a fast wheel or a drag never jumps back.

use std::collections::HashMap;
use std::time::Instant;

use lucent_render::Quad;
use serde_json::Value;

use super::data::{flag, list, num, text};
use super::format;
use super::ui::{AMBER, GREEN, RED, Ui, glyph, text_w};
use super::{Act, Cx, DockWidget, Need, Span, span_width};
use crate::dock::Measure;
use crate::ui::paint::Align;
use crate::ui::theme::Size;

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    match id {
        "volume" => Some(Box::new(Volume::default())),
        "brightness" => Some(Box::new(Brightness::default())),
        "mic" => Some(Box::new(Mic::default())),
        _ => None,
    }
}

/// A local value that wins over the reported one until they agree or `hold` seconds passed.
#[derive(Clone, Copy)]
pub(super) struct Pending {
    pub value: f64,
    pub at: Instant,
}

pub(super) fn resolve(p: &mut Option<Pending>, real: Option<f64>, hold: f32) -> Option<f64> {
    if let Some(x) = *p {
        if real.is_some_and(|r| (r - x.value).abs() < 0.5) || x.at.elapsed().as_secs_f32() > hold {
            *p = None;
        } else {
            return Some(x.value);
        }
    }
    real
}

/// Wheel lines -> volume step: 2 % a notch, 4 % when notches come fast (`wheelStep`).
/// The volume change for `lines` wheel lines: `step` % a notch (« Pas du volume »), twice that on a fast spin.
pub(crate) fn wheel_step(lines: f32, last: &mut Option<Instant>, step: f64) -> i32 {
    let fast = last.is_some_and(|t| t.elapsed().as_millis() < 60);
    *last = Some(Instant::now());
    let s = step.clamp(1.0, 25.0).round() as i32;
    let m = if fast || lines.abs() >= 2.0 { 2 * s } else { s };
    if lines > 0.0 { m } else { -m }
}

fn speaker(volume: f64, muted: bool) -> char {
    if muted || volume <= 0.0 {
        glyph::MUTE
    } else if volume < 34.0 {
        glyph::VOLUME[1]
    } else if volume < 67.0 {
        glyph::VOLUME[2]
    } else {
        glyph::VOLUME[3]
    }
}

#[derive(Default)]
struct Volume {
    pending: Option<Pending>,
    apps: HashMap<u32, Pending>,
    last_wheel: Option<Instant>,
}

impl DockWidget for Volume {
    fn width(&mut self, _cx: &Cx, m: &mut dyn Measure, span: Span, size: &Size) -> f32 {
        // `fit="icon"`: 4 px 7 px around the glyph and the StableValue « 100% ».
        if span == Span::One { 7.0 + 17.0 + 8.0 + text_w(m, "100%", size.small, 600) + 7.0 + 2.0 } else { span_width(size, span) }
    }

    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        let s = cx.data.get("audio:state");
        let available = flag(s, "available");
        let muted = flag(s, "muted");
        let shown = resolve(&mut self.pending, num(s, "volume"), 1.5).unwrap_or(0.0);
        if self.pending.is_some() {
            ui.wake_in(0.3);
        }
        if ui.card(r, available) {
            ui.toggle_flyout = true;
        }
        let lines = ui.wheel(r);
        if lines != 0.0 && available {
            let step = wheel_step(lines, &mut self.last_wheel, ui.cx.settings.volume_step);
            let v = (shown + step as f64).clamp(0.0, 100.0);
            self.pending = Some(Pending { value: v, at: Instant::now() });
            ui.act(Act::Volume(v as u32));
        }
        let g = speaker(shown, muted || !available);
        let gc = if muted || !available || shown <= 0.0 { RED } else { cx.theme.text };
        let cy = r[1] + r[3] / 2.0;
        let label = if !available { "–".to_string() } else if muted { "0%".to_string() } else { format!("{}%", shown.round()) };
        if span == Span::One {
            ui.glyph(g, 17.0, ui.at(r, 7.0, 17.0) + 8.5, cy, gc);
            let w = r[2] - 32.0 - 7.0;
            ui.label_ltr(&label, cx.size.small, 600, ui.at(r, 32.0, w), w, cy, Align::End, cx.theme.text);
            return;
        }
        let pad = 10.0;
        ui.glyph(g, 18.0, ui.at(r, pad, 18.0) + 9.0, cy, gc);
        let w = r[2] - pad * 2.0 - 26.0;
        let x = ui.at(r, pad + 26.0, w);
        let font = cx.size.font;
        let big = if !available { "–".to_string() } else if muted { cx.t("volume.muted").to_string() } else { label.clone() };
        let bw = text_w(ui.m, &big, font, 600);
        ui.label_ltr(&big, font, 600, ui.at([x, 0.0, w, 0.0], w - bw, bw), bw + 1.0, cy - crate::widgets::ls(5.0), Align::Start, cx.theme.text);
        ui.label(cx.t("volume.title"), font, 600, ui.at([x, 0.0, w, 0.0], 0.0, w - bw - 6.0), w - bw - 6.0, cy - crate::widgets::ls(5.0), Align::Start, cx.theme.text);
        ui.progress([x, cy + crate::widgets::ls(6.0), w, 4.0], if muted { 0.0 } else { shown as f32 / 100.0 }, cx.theme.accent);
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(320.0)
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let (text_c, muted_c, faint, accent) = (cx.theme.text, cx.theme.muted, cx.theme.faint, cx.theme.accent);
        let s = cx.data.get("audio:state");
        let muted = flag(s, "muted");
        let shown = resolve(&mut self.pending, num(s, "volume"), 1.5).unwrap_or(0.0);
        let small = cx.size.small;
        // Master: mute button, slider, value. A drag while muted moves the knob at once (the core un-mutes on a level > 0).
        let mut y = r[1];
        let cy = y + 16.0;
        let level = if muted && self.pending.is_none() { 0.0 } else { shown };
        if ui.icon_button([ui.at(r, 0.0, 32.0), y, 32.0, 32.0], speaker(level, muted), 17.0, if muted { RED } else { text_c }, None) {
            ui.act(Act::Mute(!muted));
        }
        let sw = r[2] - 40.0 - 48.0;
        if let Some(v) = ui.slider(1, [ui.at(r, 40.0, sw), cy - crate::widgets::ls(2.0), sw, 4.0], level as f32 / 100.0, accent, cx.rtl, 0.02) {
            let v = (v * 100.0).round() as f64;
            self.pending = Some(Pending { value: v, at: Instant::now() });
            ui.act(Act::Volume(v as u32));
        }
        ui.label_ltr(&format!("{}%", level.round()), 13.0, 600, ui.at(r, r[2] - 40.0, 40.0), 40.0, cy, if cx.rtl { Align::Start } else { Align::End }, text_c);
        y += 32.0 + 12.0;

        // Outputs, then microphones: compact rows, three at most on show, the rest scrolled. A click makes one Windows'
        // default (every role), the same `Act::AudioDevice` for both kinds.
        let caps = |s: &str| s.to_uppercase();
        y = devices(ui, r, y, &caps(cx.t("volume.output")), list(s, "devices"), 3, '\u{E7F5}');
        let mics = list(s, "inputs");
        if !mics.is_empty() {
            y = devices(ui, r, y, &caps(cx.t("widget.mic.name")), mics, 4, '\u{E720}');
        }

        // Per-app mixer: the wheel changes a volume only over a slider (`Ui::slider` takes it there).
        ui.label(&caps(cx.t("volume.apps")), small - 1.0, 600, r[0], r[2], y + 6.0, Align::Start, faint);
        y += 16.0;
        let apps = cx.data.get("mixer");
        let apps = apps.as_array().map_or(&[][..], Vec::as_slice);
        if apps.is_empty() {
            ui.label(cx.t("volume.noApps"), small, 400, r[0] + 4.0, r[2] - 8.0, y + 10.0, Align::Start, muted_c);
            y += 22.0;
        }
        let list_top = y;
        let row_h = 44.0;
        let max_h = (r[3] - (y - r[1])).clamp(row_h, 420.0 - (y - r[1]).min(300.0));
        let view = (apps.len() as f32 * row_h).min(max_h);
        let mut sends = Vec::new();
        ui.scroll(2, [r[0], list_top, r[2], view], apps.len() as f32 * row_h, |ui, off| {
            for (k, a) in apps.iter().enumerate() {
                let ry = list_top + k as f32 * row_h - off;
                let pid = num(a, "pid").unwrap_or(0.0) as u32;
                let app_muted = flag(a, "muted");
                let mut p = self.apps.get(&pid).copied();
                let lvl = resolve(&mut p, num(a, "volume"), 1.5).unwrap_or(0.0);
                match p {
                    Some(p) => self.apps.insert(pid, p),
                    None => self.apps.remove(&pid),
                };
                let shown = if app_muted { 0.0 } else { lvl };
                let ix = ui.at(r, 4.0, 28.0);
                let alpha = if flag(a, "active") { 1.0 } else { 0.65 };
                if flag(a, "isSystem") {
                    ui.glyph(glyph::VOLUME[3], 18.0, ix + 14.0, ry + 22.0, [muted_c[0], muted_c[1], muted_c[2], muted_c[3] * alpha]);
                } else {
                    ui.app_icon(text(a, "iconKey"), [ix + 3.0, ry + 11.0, 22.0, 22.0]);
                }
                let inner = [r[0] + 40.0, ry, r[2] - 44.0, row_h];
                let inner = if cx.rtl { [r[0] + 4.0, ry, r[2] - 44.0, row_h] } else { inner };
                let name = if flag(a, "isSystem") { cx.t("volume.systemSounds") } else { text(a, "name") };
                let pct = format!("{}%", shown.round());
                let pw = text_w(ui.m, &pct, small, 400);
                ui.label(name, small, 400, ui.at(inner, 0.0, inner[2] - pw - 8.0), inner[2] - pw - 8.0, ry + 10.0, Align::Start, text_c);
                ui.label_ltr(&pct, small, 400, ui.at(inner, inner[2] - pw, pw), pw + 1.0, ry + 10.0, Align::Start, muted_c);
                let by = ry + 28.0;
                if ui.icon_button([ui.at(inner, 0.0, 24.0), by - 12.0, 24.0, 24.0], speaker(lvl, app_muted), 14.0, if app_muted { RED } else { text_c }, None) {
                    sends.push(Act::AppMute(pid, !app_muted));
                }
                // The 14 px knob overhangs the track by 7 px: the scroll view clips at the card edge, so leave it room.
                let sw = inner[2] - 38.0;
                if let Some(v) = ui.slider(100 + pid as u64, [ui.at(inner, 30.0, sw), by - 2.0, sw, 4.0], shown as f32 / 100.0, accent, cx.rtl, 0.02) {
                    let v = (v * 100.0).round() as f64;
                    self.apps.insert(pid, Pending { value: v, at: Instant::now() });
                    sends.push(Act::AppVolume(pid, v as u32));
                }
            }
        });
        for a in sends {
            ui.act(a);
        }
        y + view - r[1]
    }

    fn needs(&self, open: bool) -> Vec<Need> {
        if open { vec![Need::Audio, Need::Mixer] } else { vec![Need::Audio] }
    }
}

/// One device section of the flyout from `y`: its caps title, then `rows` in 24 px lines, at most 3 on show and the
/// rest behind the wheel (`scroll` id `n`). Returns the y under it.
#[allow(clippy::too_many_arguments)]
fn devices(ui: &mut Ui, r: [f32; 4], y: f32, title: &str, rows: &[Value], n: u64, icon: char) -> f32 {
    const ROW: f32 = 24.0;
    let cx = ui.cx;
    let (text_c, muted_c, faint, accent) = (cx.theme.text, cx.theme.muted, cx.theme.faint, cx.theme.accent);
    ui.label(title, cx.size.small - 1.0, 600, r[0], r[2], y + 6.0, Align::Start, faint);
    let top = y + 14.0;
    let view = rows.len().min(3) as f32 * ROW;
    let mut pick = None;
    ui.scroll(n, [r[0], top, r[2], view], rows.len() as f32 * ROW, |ui, off| {
        for (k, d) in rows.iter().enumerate() {
            let ry = top + k as f32 * ROW - off;
            let def = flag(d, "isDefault");
            if ui.row([r[0], ry, r[2], ROW]) && !def {
                pick = Some(text(d, "id").to_string());
            }
            let inner = [r[0] + 8.0, ry, r[2] - 16.0, ROW];
            let cy = ry + ROW / 2.0;
            ui.glyph(icon, 12.0, ui.at(inner, 0.0, 12.0) + 6.0, cy, muted_c);
            let name = Some(text(d, "name")).filter(|n| !n.is_empty()).unwrap_or(cx.t("volume.unknownDevice"));
            ui.label(name, 12.0, 400, ui.at(inner, 20.0, inner[2] - 40.0), inner[2] - 40.0, cy, Align::Start, text_c);
            if def {
                ui.glyph(glyph::CHECK, 12.0, ui.at(inner, inner[2] - 12.0, 12.0) + 6.0, cy, accent);
            }
        }
    });
    if let Some(id) = pick {
        ui.act(Act::AudioDevice(id));
    }
    top + view + 10.0
}

/// Screens: the laptop panel (WMI) and DDC/CI monitors. Wheel over the tile: ±5 % on every display.
#[derive(Default)]
struct Brightness {
    local: HashMap<String, Pending>,
}

impl Brightness {
    /// The displays with any local level applied: (id, label, percent).
    fn displays(&mut self, cx: &Cx) -> Vec<(String, String, f64)> {
        let all = cx.data.get("brightness");
        let all = all.as_array().map_or(&[][..], Vec::as_slice);
        let first_internal = all.first().is_some_and(|d| flag(d, "internal"));
        all.iter()
            .enumerate()
            .map(|(i, d)| {
                let id = text(d, "id").to_string();
                let mut p = self.local.get(&id).copied();
                let v = resolve(&mut p, num(d, "percent"), 2.0).unwrap_or(0.0);
                match p {
                    Some(p) => self.local.insert(id.clone(), p),
                    None => self.local.remove(&id),
                };
                let name = text(d, "name");
                let label = if flag(d, "internal") {
                    cx.t("brightness.internal").to_string()
                } else if all.len() > 1 || name.is_empty() || name.starts_with('#') {
                    cx.tf("brightness.monitor", &[("n", &(i + 1 - usize::from(first_internal)).to_string())])
                } else {
                    name.to_string()
                };
                (id, label, v)
            })
            .collect()
    }

    fn set(&mut self, ui: &mut Ui, id: &str, v: f64) {
        let v = v.clamp(0.0, 100.0).round();
        self.local.insert(id.to_string(), Pending { value: v, at: Instant::now() });
        ui.act(Act::Brightness(id.to_string(), v as u32));
    }
}

impl DockWidget for Brightness {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        let list = self.displays(cx);
        if !self.local.is_empty() {
            ui.wake_in(0.5);
        }
        if ui.card(r, !list.is_empty()) {
            ui.toggle_flyout = true;
        }
        let lines = ui.wheel(r);
        if lines != 0.0 {
            for (id, _, v) in &list {
                self.set(ui, id, v + if lines > 0.0 { 5.0 } else { -5.0 });
            }
        }
        let main = list.first().map(|d| d.2);
        let cy = r[1] + r[3] / 2.0;
        let pad = 10.0;
        ui.glyph(if main.is_some_and(|v| v < 40.0) { '\u{EC8A}' } else { glyph::SUN }, 18.0, ui.at(r, pad, 18.0) + 9.0, cy, AMBER);
        let w = r[2] - pad * 2.0 - 26.0;
        let x = ui.at(r, pad + 26.0, w);
        let loaded = !cx.data.get("brightness").is_null();
        if span == Span::One {
            let big = main.map_or_else(|| "–".to_string(), |v| format::percent(cx.lang, v));
            ui.label_ltr(&big, cx.size.font + 4.0, 600, x, w, cy - crate::widgets::ls(5.0), if cx.rtl { Align::End } else { Align::Start }, cx.theme.text);
            let sub = if main.is_none() && loaded { cx.t("brightness.none") } else { cx.t("brightness.short") };
            ui.label(sub, cx.size.small, 400, x, w, cy + crate::widgets::ls(10.0), Align::Start, cx.theme.muted);
            return;
        }
        let Some(v) = main else {
            ui.label(if loaded { cx.t("brightness.none") } else { "–" }, cx.size.small, 400, x, w, cy, Align::Start, cx.theme.muted);
            return;
        };
        let vw = 38.0;
        let sw = w - vw - 8.0;
        if let Some(nv) = ui.slider(1, [ui.at([x, 0.0, w, 0.0], 0.0, sw), cy - crate::widgets::ls(2.0), sw, 4.0], v as f32 / 100.0, AMBER, cx.rtl, 0.05) {
            for (id, _, _) in &list {
                self.set(ui, id, nv as f64 * 100.0);
            }
        }
        ui.label_ltr(&format::percent(cx.lang, v), cx.size.font, 600, ui.at([x, 0.0, w, 0.0], w - vw, vw), vw, cy, if cx.rtl { Align::Start } else { Align::End }, cx.theme.text);
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(300.0)
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let small = cx.size.small;
        ui.label(cx.t("widget.brightness.name"), 13.0, 600, r[0], r[2], r[1] + 9.0, Align::Start, cx.theme.text);
        let mut y = r[1] + 30.0;
        for (k, (id, label, v)) in self.displays(cx).into_iter().enumerate() {
            let pct = format::percent(cx.lang, v);
            let pw = text_w(ui.m, &pct, small, 400);
            ui.label(&label, small, 400, ui.at(r, 0.0, r[2] - pw - 8.0), r[2] - pw - 8.0, y + 7.0, Align::Start, cx.theme.text);
            ui.label_ltr(&pct, small, 400, ui.at(r, r[2] - pw, pw), pw + 1.0, y + 7.0, Align::Start, cx.theme.muted);
            if let Some(nv) = ui.slider(10 + k as u64, [r[0] + 7.0, y + 22.0, r[2] - 14.0, 4.0], v as f32 / 100.0, AMBER, cx.rtl, 0.05) {
                self.set(ui, &id, nv as f64 * 100.0);
            }
            y += 40.0;
        }
        ui.label(cx.t("brightness.hint"), small - 1.0, 400, r[0], r[2], y + 6.0, Align::Start, cx.theme.faint);
        y + 14.0 - r[1]
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Brightness]
    }
}

/// Mute switch, live level and who is listening; polled every second while on the dock.
#[derive(Default)]
struct Mic {
    pending: Option<(bool, Instant)>,
}

impl DockWidget for Mic {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        let mic = cx.data.get("mic");
        let loaded = !mic.is_null();
        let available = flag(mic, "available");
        let real = flag(mic, "muted");
        let muted = match self.pending {
            Some((m, at)) if m != real && at.elapsed().as_secs() < 3 => m,
            _ => {
                self.pending = None;
                real
            }
        };
        if ui.card(r, available) {
            self.pending = Some((!muted, Instant::now()));
            ui.act(Act::MicMute(!muted));
        }
        let in_use: Vec<&str> = list(mic, "inUse").iter().filter_map(Value::as_str).collect();
        let capturing = !in_use.is_empty();
        let status = if !loaded {
            cx.t("common.loading").to_string()
        } else if !available {
            cx.t("mic.none").to_string()
        } else if muted {
            cx.t("mic.muted").to_string()
        } else if capturing {
            cx.tf("mic.inUse", &[("apps", &in_use.join(", "))])
        } else {
            cx.t("mic.idle").to_string()
        };
        let color = if !available { cx.theme.faint } else if muted { RED } else if capturing { GREEN } else { cx.theme.text };
        let cy = r[1] + r[3] / 2.0;
        let bars_w = if capturing && !muted { 18.0 } else { 0.0 };
        let gx = if span == Span::One { r[0] + (r[2] - 17.0 - if bars_w > 0.0 { bars_w + 8.0 } else { 0.0 }) / 2.0 } else { ui.at(r, 10.0, 17.0) };
        let gx = if span == Span::One && cx.rtl { r[0] + r[2] - (gx - r[0]) - 17.0 } else { gx };
        ui.glyph(if muted { '\u{EC54}' } else { glyph::MIC }, 17.0, gx + 8.5, cy, color);
        if capturing && !muted {
            // Recording dot at the icon's top end corner.
            let dx = if cx.rtl { gx - 1.0 } else { gx + 13.0 };
            ui.quad(Quad::new(dx, cy - crate::widgets::ls(11.0), 6.0, 6.0, RED).radius(3.0));
            let level = num(mic, "level").unwrap_or(0.0) as f32;
            let bx = if span == Span::One {
                if cx.rtl { gx - 8.0 - bars_w } else { gx + 17.0 + 8.0 }
            } else {
                ui.at(r, r[2] - 10.0 - bars_w, bars_w)
            };
            for (i, th) in [0.15f32, 0.35, 0.6, 0.85].iter().enumerate() {
                let h = 14.0 * (0.3 + th * 0.7);
                let c = if level >= *th { GREEN } else { cx.theme.track };
                ui.quad(Quad::new(bx + i as f32 * 5.0, cy + crate::widgets::ls(7.0) - h, 3.0, h, c).radius(1.5));
            }
        }
        if span != Span::One {
            let w = r[2] - 20.0 - 25.0 - if bars_w > 0.0 { bars_w + 8.0 } else { 0.0 };
            let x = ui.at(r, 35.0, w);
            ui.label(cx.t("widget.mic.name"), cx.size.font, 600, x, w, cy - crate::widgets::ls(6.0), Align::Start, cx.theme.text);
            ui.label(&status, cx.size.small, 400, x, w, cy + crate::widgets::ls(8.0), Align::Start, cx.theme.muted);
        }
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Mic]
    }
}
