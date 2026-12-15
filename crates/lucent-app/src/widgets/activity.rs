//! Activity widgets: Screen Time (ScreenTimeWidget.tsx) and Recently Opened (ActivityWidgets.tsx: files and folders
//! in Windows' Recent list, one click to reopen; programs and scripts are only revealed in Explorer by the core).

use chrono::{TimeZone, Timelike};
use lucent_render::Quad;
use serde_json::Value;

use super::data::{list, num, text};
use super::format;
use super::ui::{Ui, glyph};
use super::{Act, Cx, DockWidget, Need, Span};
use crate::ui::paint::Align;
use crate::ui::theme::with_alpha;

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    match id {
        "screen-time" => Some(Box::new(ScreenTime)),
        "recent" => Some(Box::new(Recent)),
        _ => None,
    }
}

struct ScreenTime;

fn hourly(day: &Value) -> Vec<f32> {
    let h: Vec<f32> = list(day, "hourly").iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect();
    if h.len() == 24 { h } else { vec![0.0; 24] }
}

/// Hour bars from `first` (the current hour in the accent, used hours muted, empty ones on the track). Time runs
/// left to right in every language.
fn hour_bars(ui: &mut Ui, r: [f32; 4], values: &[f32], first: usize, now: usize, min_frac: f32) {
    let t = ui.t();
    let (accent, muted, track) = (t.accent, t.muted, t.track);
    let max = values.iter().copied().fold(3600.0, f32::max);
    let n = values.len() as f32;
    let gap = 2.0;
    let w = ((r[2] - gap * (n - 1.0)) / n).max(1.0);
    for (i, v) in values.iter().enumerate() {
        let h = (v / max).max(min_frac) * r[3];
        let c = if first + i == now {
            accent
        } else if *v > 0.0 {
            muted
        } else {
            with_alpha(track, track[3] * 0.6)
        };
        ui.quad(Quad::new(r[0] + i as f32 * (w + gap), r[1] + r[3] - h, w, h, c).radius(2.0));
    }
}

impl DockWidget for ScreenTime {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let day = cx.data.get("screen-time");
        let (text_c, muted, accent) = (cx.theme.text, cx.theme.muted, cx.theme.accent);
        let cy = r[1] + r[3] / 2.0;
        ui.glyph(glyph::HISTORY, 18.0, ui.at(r, 10.0, 18.0) + 9.0, cy, accent);
        let x = 10.0 + 18.0 + 8.0;
        let total = if day.is_null() { "–".to_string() } else { format::duration(cx.lang, num(day, "totalSeconds").unwrap_or(0.0)) };
        let label = cx.t(if span == Span::One { "screenTime.short" } else { "screenTime.label" });
        let big = cx.size.font + 2.0;
        // The text column is as wide as its longest line; the histogram takes the rest.
        let tw = ui.measure(label, cx.size.small, 400).max(ui.measure(&total, big, 600)).min(r[2] - x - 8.0);
        ui.label(label, cx.size.small, 400, ui.at(r, x, tw), tw, cy - crate::widgets::ls(8.0), Align::Start, muted);
        ui.label(&total, big, 600, ui.at(r, x, tw), tw, cy + crate::widgets::ls(7.0), Align::Start, text_c);
        if span == Span::One {
            return;
        }
        let h = hourly(day);
        let now = cx.now.hour() as usize;
        // 3x1 shows the whole day; smaller spans the 12 hours leading up to now.
        let (first, shown) = if span == Span::Three { (0, &h[..]) } else { let f = now.saturating_sub(11); (f, &h[f..f + 12]) };
        let bx = x + tw + 10.0;
        let bw = r[2] - bx - 10.0;
        if bw > 20.0 {
            let bh = r[3] * 0.62;
            hour_bars(ui, [ui.at(r, bx, bw), cy - bh / 2.0, bw, bh], shown, first, now, 0.06);
        }
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(280.0)
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let day = cx.data.get("screen-time");
        let (text_c, muted, faint, accent) = (cx.theme.text, cx.theme.muted, cx.theme.faint, cx.theme.accent);
        let small = cx.size.small;
        let mut y = r[1];
        let total = if day.is_null() { "–".to_string() } else { format::duration(cx.lang, num(day, "totalSeconds").unwrap_or(0.0)) };
        ui.label(cx.t("common.today"), cx.size.font, 600, r[0], r[2], y + 9.0, Align::Start, text_c);
        ui.label(&total, cx.size.font, 500, r[0], r[2], y + 9.0, Align::End, muted);
        y += 26.0;
        hour_bars(ui, [r[0], y, r[2], 44.0], &hourly(day), 0, cx.now.hour() as usize, 0.05);
        y += 48.0;
        let suffix = if cx.lang == lucent_core::i18n::Lang::Fr { " h" } else { ":00" };
        for (h, align) in [(0, Align::Start), (12, Align::Center), (23, Align::End)] {
            ui.label_ltr(&format!("{h}{suffix}"), small - 1.0, 400, r[0], r[2], y + 6.0, align, faint);
        }
        y += 18.0;
        let apps = list(day, "topApps");
        if apps.is_empty() {
            ui.label(cx.t("screenTime.empty"), small, 400, r[0], r[2], y + 8.0, Align::Start, muted);
            y += 18.0;
        } else {
            let top = num(&apps[0], "seconds").unwrap_or(1.0).max(1.0);
            for a in apps {
                let name = a.get("domain").and_then(Value::as_str).unwrap_or_else(|| text(a, "app"));
                let secs = num(a, "seconds").unwrap_or(0.0);
                let d = format::duration(cx.lang, secs);
                let dw = ui.measure(&d, small, 500);
                ui.label(name, small, 500, ui.at(r, 0.0, r[2] - dw - 8.0), r[2] - dw - 8.0, y + 8.0, Align::Start, text_c);
                ui.label(&d, small, 500, ui.at(r, r[2] - dw, dw), dw, y + 8.0, Align::Start, muted);
                ui.progress([r[0], y + 18.0, r[2], 3.0], (secs / top) as f32, accent);
                y += 28.0;
            }
        }
        y += 4.0;
        ui.label(cx.t("screenTime.local"), small, 400, r[0], r[2], y + 8.0, Align::Start, faint);
        y + 16.0 - r[1]
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::ScreenTime]
    }
}

// ---------------------------------------------------------------- recently opened

struct Recent;

/// The row icon by kind.
// shortcut: images, audio, code and folders get their own Fluent glyph, every other file the document one (the
// WebView also had video / archive / spreadsheet icons); add glyphs once they are checked against the font's cmap.
pub(super) fn kind_glyph(item: &Value) -> char {
    if item.get("isDir").and_then(Value::as_bool) == Some(true) {
        return glyph::FOLDER;
    }
    let name = text(item, "name").to_lowercase();
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "heic" | "avif" | "ico" => glyph::PHOTO,
        "mp3" | "wav" | "flac" | "m4a" | "ogg" | "aac" => glyph::MUSIC,
        "ts" | "tsx" | "js" | "jsx" | "rs" | "py" | "json" | "html" | "css" | "md" | "toml" | "yml" | "yaml" | "c" | "cpp" | "cs" | "java" | "go" => glyph::CODE,
        _ => glyph::DOC,
    }
}

impl DockWidget for Recent {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let items = cx.data.get("recent");
        let cy = r[1] + r[3] / 2.0;
        let accent = cx.theme.accent;
        if span == Span::One {
            ui.glyph(glyph::HISTORY, 17.0, r[0] + r[2] / 2.0, cy, accent);
            return;
        }
        ui.glyph(glyph::HISTORY, 17.0, ui.at(r, 10.0, 17.0) + 8.5, cy, accent);
        let x = 10.0 + 17.0 + 8.0;
        let w = r[2] - x - 10.0;
        let (text_c, muted) = (cx.theme.text, cx.theme.muted);
        ui.label(cx.t("widget.recent.name"), cx.size.font, 600, ui.at(r, x, w), w, cy - crate::widgets::ls(7.0), Align::Start, text_c);
        let small = cx.size.small;
        match items.as_array().and_then(|a| a.first()) {
            Some(latest) => {
                ui.glyph(kind_glyph(latest), 10.0, ui.at(r, x, 10.0) + 5.0, cy + crate::widgets::ls(8.0), muted);
                ui.label(text(latest, "name"), small, 400, ui.at(r, x + 14.0, w - 14.0), w - 14.0, cy + crate::widgets::ls(8.0), Align::Start, muted);
            }
            None => {
                let line = if items.is_null() { cx.t("common.loading") } else { cx.t("recent.empty") };
                ui.label(line, small, 400, ui.at(r, x, w), w, cy + crate::widgets::ls(8.0), Align::Start, muted);
            }
        }
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(360.0)
    }

    fn opened(&mut self, acts: &mut Vec<Act>) {
        acts.push(Act::Poke(Need::Recent));
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let data = cx.data.get("recent");
        let items = data.as_array().map_or(&[][..], Vec::as_slice);
        let (text_c, muted, faint) = (cx.theme.text, cx.theme.muted, cx.theme.faint);
        let mut y = r[1];
        ui.label(cx.t("widget.recent.name"), cx.size.font, 600, r[0], r[2], y + 9.0, Align::Start, text_c);
        y += 22.0;
        if items.is_empty() {
            let line = if data.is_null() { cx.t("common.loading") } else { cx.t("recent.empty") };
            ui.label(line, 12.0, 400, r[0], r[2], y + 24.0, Align::Center, muted);
            y += 48.0;
        } else {
            let row_h = 40.0;
            let content = items.len() as f32 * row_h;
            let view = [r[0], y, r[2], content.min(340.0)];
            let tf = &cx.settings.time_format;
            let now = cx.now.timestamp_millis();
            ui.scroll(1, view, content, |ui, off| {
                for (i, item) in items.iter().enumerate() {
                    let ry = view[1] - off + i as f32 * row_h;
                    if ry + row_h < view[1] || ry > view[1] + view[3] {
                        continue;
                    }
                    let row = [r[0], ry, r[2], row_h - 2.0];
                    let rcy = ry + (row_h - 2.0) / 2.0;
                    let path = text(item, "path");
                    if ui.row(row) {
                        ui.act(Act::OpenRecent(path.to_string()));
                        ui.close_flyout = true;
                    }
                    let dir = item.get("isDir").and_then(Value::as_bool) == Some(true);
                    let color = if dir { super::ui::AMBER } else { cx.theme.accent };
                    ui.glyph(kind_glyph(item), 16.0, ui.at(row, 8.0, 16.0) + 8.0, rcy, color);
                    let at = num(item, "openedAt").unwrap_or(0.0) as i64;
                    let when = chrono::Local.timestamp_millis_opt(at).single().map_or_else(String::new, |t| {
                        if now - at < 86_400_000 { format::time(cx.lang, tf, &t) } else { format::relative_day(cx.lang, t.date_naive(), cx.now.date_naive()) }
                    });
                    let ww = ui.measure(&when, 10.5, 400) + 4.0;
                    ui.label_ltr(&when, 10.5, 400, ui.at(row, row[2] - ww - 8.0, ww), ww, rcy, Align::End, muted);
                    let tw = row[2] - 34.0 - ww - 16.0;
                    let folder = path.rsplit_once('\\').map_or(path, |(d, _)| if d.is_empty() { path } else { d });
                    ui.label(text(item, "name"), 12.5, 600, ui.at(row, 34.0, tw), tw, rcy - 7.0, Align::Start, text_c);
                    ui.label(folder, 10.5, 400, ui.at(row, 34.0, tw), tw, rcy + 8.0, Align::Start, faint);
                }
            });
            y += view[3];
        }
        y += 6.0;
        y += ui.wrapped(cx.t("recent.hint"), 10.5, 400, r[0] + 6.0, r[2] - 12.0, y, 14.0, faint);
        y - r[1]
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Recent]
    }
}
