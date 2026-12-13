//! Clipboard history (ClipboardWidget.tsx): lucent-core's listener (started on demand) pushes `clipboard:changed`;
//! a row pastes into the app that was in front, pins or deletes. Password-manager copies never reach the list.

use chrono::TimeZone;
use lucent_render::Quad;
use serde_json::Value;

use super::data::{flag, num, text};
use super::format;
use super::ui::{Ui, glyph};
use super::{Act, Cx, DockWidget, Need, Span, span_width};
use crate::dock::Measure;
use crate::ui::paint::Align;
use crate::ui::theme::{Size, with_alpha};

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    (id == "clipboard").then(|| Box::new(Clipboard) as Box<dyn DockWidget>)
}

struct Clipboard;

fn items<'a>(cx: &Cx<'a>) -> Vec<&'a Value> {
    cx.data.get("clipboard:changed").as_array().into_iter().flatten().collect()
}

/// « Image 640 × 480 », the text's first line, or « Nothing copied yet ».
fn summary(cx: &Cx, item: Option<&Value>) -> String {
    match item {
        None => cx.t("clipboard.empty").into(),
        Some(i) if text(i, "kind") == "image" => image_label(cx, i),
        Some(i) => text(i, "text").lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string(),
    }
}

fn image_label(cx: &Cx, i: &Value) -> String {
    let n = |k| num(i, k).unwrap_or(0.0).to_string();
    cx.tf("clipboard.image", &[("w", &n("width")), ("h", &n("height"))])
}

impl DockWidget for Clipboard {
    fn width(&mut self, _cx: &Cx, m: &mut dyn Measure, span: Span, size: &Size) -> f32 {
        // 1x1: icon + count (`fit`), sized for two digits so 9 -> 10 never resizes it.
        if span == Span::One { 8.0 + 17.0 + 6.0 + super::ui::text_w(m, "88", size.font, 600) + 8.0 + 2.0 } else { span_width(size, span) }
    }

    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let list = items(cx);
        let cy = r[1] + r[3] / 2.0;
        let (text_c, muted, accent) = (cx.theme.text, cx.theme.muted, cx.theme.accent);
        let font = cx.size.font;
        if span == Span::One {
            ui.glyph(glyph::PASTE, 17.0, ui.at(r, 8.0, 17.0) + 8.5, cy, accent);
            let w = r[2] - 31.0 - 8.0;
            ui.label_ltr(&list.len().to_string(), font, 600, ui.at(r, 31.0, w), w, cy, Align::End, text_c);
            return;
        }
        ui.glyph(glyph::PASTE, 17.0, ui.at(r, 10.0, 17.0) + 8.5, cy, accent);
        let x = 10.0 + 17.0 + 8.0;
        let w = r[2] - x - 10.0;
        let latest = list.iter().find(|i| !flag(i, "pinned")).or(list.first()).copied();
        ui.label(cx.t("widget.clipboard.name"), font, 600, ui.at(r, x, w), w, cy - crate::widgets::ls(7.0), Align::Start, text_c);
        ui.label(&summary(cx, latest), cx.size.small, 400, ui.at(r, x, w), w, cy + crate::widgets::ls(8.0), Align::Start, muted);
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(360.0)
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let (text_c, muted_c, faint, track) = (cx.theme.text, cx.theme.muted, cx.theme.faint, cx.theme.track);
        let list = items(cx);
        let (pinned, recent): (Vec<&Value>, Vec<&Value>) = list.iter().partition(|i| flag(i, "pinned"));
        let mut y = r[1];
        ui.label(cx.t("widget.clipboard.name"), cx.size.font, 600, r[0], r[2], y + 10.0, Align::Start, text_c);
        if !recent.is_empty() {
            let (_, hit) = ui.pill_button(if cx.rtl { r[0] } else { r[0] + r[2] }, y + 10.0, cx.t("clipboard.clear"), 11.5, !cx.rtl);
            if hit {
                ui.act(Act::ClipClear);
            }
        }
        y += 26.0;
        if list.is_empty() {
            ui.label(cx.t("clipboard.emptyHint"), 12.0, 400, r[0], r[2], y + 24.0, Align::Center, muted_c);
            y += 48.0;
        } else {
            // Rows: section label, then items (text 44 px, image 84 px).
            enum Row<'a> {
                Header(&'static str),
                Item(&'a Value),
            }
            let row_h = |i: &Value| if text(i, "kind") == "image" { 84.0 } else { 44.0 };
            let mut rows: Vec<Row<'_>> = Vec::new();
            if !pinned.is_empty() {
                rows.push(Row::Header("clipboard.pinned"));
                rows.extend(pinned.iter().map(|i| Row::Item(*i)));
                if !recent.is_empty() {
                    rows.push(Row::Header("clipboard.recent"));
                }
            }
            rows.extend(recent.iter().map(|i| Row::Item(*i)));
            let content: f32 = rows.iter().map(|row| match row { Row::Header(_) => 22.0, Row::Item(i) => row_h(i) }).sum();
            let view = content.min(340.0);
            let tf = cx.settings.time_format.clone();
            ui.scroll(1, [r[0], y, r[2], view], content, |ui, off| {
                let mut ry = y - off;
                for row in &rows {
                    let i = match row {
                        Row::Header(l) => {
                            ui.label(cx.t(l), 11.0, 600, r[0] + 6.0, r[2] - 12.0, ry + 12.0, Align::Start, muted_c);
                            ry += 22.0;
                            continue;
                        }
                        Row::Item(i) => *i,
                    };
                    let h = row_h(i);
                    let b = [r[0], ry, r[2], h - 2.0];
                    if ry + h < y || ry > y + view {
                        ry += h;
                        continue;
                    }
                    let id = num(i, "id").unwrap_or(0.0) as u64;
                    let hovered = ui.hovered(b);
                    let btn = 24.0;
                    let pin_b = [ui.at(b, b[2] - 6.0 - 2.0 * btn - 2.0, btn), ry + 6.0, btn, btn];
                    let del_b = [ui.at(b, b[2] - 6.0 - btn, btn), ry + 6.0, btn, btn];
                    let on_buttons = ui.hovered(pin_b) || ui.hovered(del_b);
                    if hovered {
                        let c = cx.theme.card_hover;
                        ui.quad(Quad::new(b[0], b[1], b[2], b[3], c).radius(8.0));
                    }
                    let x = 8.0;
                    let w = b[2] - x - 2.0 * btn - 16.0;
                    let at = num(i, "at").unwrap_or(0.0) as i64;
                    let when = chrono::Local.timestamp_millis_opt(at).single().map(|t| format::time(cx.lang, &tf, &t)).unwrap_or_default();
                    if text(i, "kind") == "image" {
                        let thumb = text(i, "thumb");
                        let tr = [ui.at(b, x, 96.0), ry + 6.0, 96.0, 54.0];
                        ui.quad(Quad::new(tr[0], tr[1], tr[2], tr[3], track).radius(6.0));
                        // shortcut: thumbnails use the 64 px icon layers (a little soft at 96 px); give them picture layers if it shows.
                        ui.app_icon(thumb, [tr[0] + 21.0, tr[1], 54.0, 54.0]);
                        let meta = format!("{} · {when}", image_label(cx, i));
                        ui.label(&meta, 10.5, 400, ui.at(b, x, w), w, ry + 72.0, Align::Start, faint);
                    } else {
                        let first = text(i, "text").replace(['\r', '\n', '\t'], " ");
                        ui.label(first.trim(), 12.5, 500, ui.at(b, x, w), w, ry + 14.0, Align::Start, text_c);
                        let chars = num(i, "chars").unwrap_or(0.0) as usize;
                        let mut meta = when;
                        if chars > text(i, "text").chars().count() {
                            meta = format!("{meta} · {}", cx.tf("clipboard.chars", &[("n", &chars.to_string())]));
                        }
                        ui.label(&meta, 10.5, 400, ui.at(b, x, w), w, ry + 31.0, Align::Start, faint);
                    }
                    // Pin / delete show on hover (pinned items keep the pin visible).
                    let pinned = flag(i, "pinned");
                    if hovered || pinned {
                        let g = if pinned { glyph::UNPIN } else { glyph::PIN };
                        if ui.icon_button(pin_b, g, 12.0, if pinned { cx.theme.accent } else { muted_c }, None) {
                            ui.act(Act::ClipPin(id, !pinned));
                        }
                    }
                    if hovered && ui.icon_button(del_b, glyph::DELETE, 12.0, with_alpha(muted_c, 0.9), None) {
                        ui.act(Act::ClipDelete(id));
                    }
                    // The rest of the row pastes into the app that was in front.
                    if !on_buttons && ui.clicked(b) {
                        ui.act(Act::ClipPaste(id));
                        ui.close_flyout = true;
                    }
                    ry += h;
                }
            });
            y += view + 6.0;
        }
        y - r[1]
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Clipboard]
    }
}
