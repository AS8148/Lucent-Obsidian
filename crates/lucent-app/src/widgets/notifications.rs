//! Notification center: Windows' own list (lucent-core `notifications`). A row opens its app and leaves the list, the
//! cross dismisses it, « Clear all » empties Windows' list too.

use chrono::TimeZone;
use lucent_render::Quad;
use serde_json::Value;

use super::data::{flag, list, num, text};
use super::format;
use super::ui::{Ui, glyph};
use super::{Act, Cx, DockWidget, Need, Span, span_width};
use crate::dock::Measure;
use crate::ui::paint::Align;
use crate::ui::theme::{Size, with_alpha};

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    (id == "notifications").then(|| Box::new(Notifications) as Box<dyn DockWidget>)
}

struct Notifications;

const TITLE_H: f32 = 18.0;
const LINE_H: f32 = 16.0;
const VIEW: f32 = 420.0;

/// Windows was asked and refused (nothing read yet is not a refusal).
fn refused(cx: &Cx) -> bool {
    let c = cx.data.get("notifications");
    !c.is_null() && !flag(c, "access")
}

/// The app's name and time, then the title, then up to two lines of text.
fn row_h(n: &Value) -> f32 {
    16.0 + 16.0 + TITLE_H + body_lines(n).len() as f32 * LINE_H
}

fn body_lines(n: &Value) -> Vec<&str> {
    text(n, "body").lines().filter(|l| !l.trim().is_empty()).take(2).collect()
}

impl DockWidget for Notifications {
    /// The notch's hub (open notch only): the flyout's list, inside the notch.
    fn expanded(&mut self, ui: &mut Ui, r: [f32; 4]) -> bool {
        let pad = 12.0;
        self.flyout(ui, [r[0] + pad, r[1] + 6.0, r[2] - 2.0 * pad, r[3] - 6.0 - pad]);
        true
    }

    fn width(&mut self, _cx: &Cx, m: &mut dyn Measure, span: Span, size: &Size) -> f32 {
        // 1x1: bell + count, sized for two digits.
        if span == Span::One { 8.0 + 17.0 + 6.0 + super::ui::text_w(m, "88", size.font, 600) + 10.0 } else { span_width(size, span) }
    }

    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let notes = list(cx.data.get("notifications"), "notes");
        let cy = r[1] + r[3] / 2.0;
        let (text_c, muted, accent, font) = (cx.theme.text, cx.theme.muted, cx.theme.accent, cx.size.font);
        let bell = if refused(cx) { glyph::BELL_OFF } else { glyph::BELL };
        let tint = if notes.is_empty() { muted } else { accent };
        if span == Span::One {
            ui.glyph(bell, 17.0, ui.at(r, 8.0, 17.0) + 8.5, cy, tint);
            let w = r[2] - 31.0 - 8.0;
            ui.label_ltr(&notes.len().to_string(), font, 600, ui.at(r, 31.0, w), w, cy, Align::End, text_c);
            return;
        }
        ui.glyph(bell, 17.0, ui.at(r, 10.0, 17.0) + 8.5, cy, tint);
        let x = 35.0;
        let w = r[2] - x - 10.0;
        let (top, sub) = match notes.first() {
            Some(n) => (text(n, "app").to_string(), text(n, "title").to_string()),
            None => (cx.t("widget.notifications.name").into(), cx.t(if refused(cx) { "notifications.off" } else { "notifications.none" }).into()),
        };
        let count = if notes.len() > 1 { notes.len().to_string() } else { String::new() };
        let cw = if count.is_empty() { 0.0 } else { ui.measure(&count, cx.size.small, 600) + 8.0 };
        ui.label(&top, font, 600, ui.at(r, x, w - cw), w - cw, cy - crate::widgets::ls(7.0), Align::Start, text_c);
        if cw > 0.0 {
            ui.label_ltr(&count, cx.size.small, 600, ui.at(r, r[2] - 10.0 - cw, cw), cw, cy - crate::widgets::ls(7.0), if cx.rtl { Align::Start } else { Align::End }, accent);
        }
        ui.label(&sub, cx.size.small, 400, ui.at(r, x, w), w, cy + crate::widgets::ls(8.0), Align::Start, muted);
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(360.0)
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let (text_c, muted_c, faint) = (cx.theme.text, cx.theme.muted, cx.theme.faint);
        let notes = list(cx.data.get("notifications"), "notes");
        let mut y = r[1];
        let end = if cx.rtl { r[0] } else { r[0] + r[2] };
        ui.label(cx.t("widget.notifications.name"), cx.size.font, 600, r[0], r[2], y + 10.0, Align::Start, text_c);
        if !notes.is_empty() && ui.pill_button(end, y + 10.0, cx.t("notifications.clearAll"), 11.5, !cx.rtl).1 {
            ui.act(Act::NotesClear);
        }
        y += 28.0;
        if refused(cx) {
            y += 6.0;
            y += ui.wrapped(cx.t("notifications.offHint"), 12.0, 400, r[0], r[2], y, 17.0, muted_c) + 12.0;
            if ui.pill_button(if cx.rtl { r[0] + r[2] } else { r[0] }, y + 12.0, cx.t("notifications.allow"), 12.0, cx.rtl).1 {
                ui.act(Act::Open("ms-settings:privacy-notifications".into()));
                ui.close_flyout = true;
            }
            return y + 28.0 - r[1];
        }
        if notes.is_empty() {
            ui.label(cx.t("notifications.none"), 12.0, 400, r[0], r[2], y + 20.0, Align::Center, muted_c);
            return y + 40.0 - r[1];
        }
        let content: f32 = notes.iter().map(row_h).sum();
        // `r[3]` is the room left (the notch's hub is shorter than the flyout).
        let view = content.min(VIEW).min((r[1] + r[3] - y).max(0.0));
        let today = cx.now.date_naive();
        ui.scroll(1, [r[0], y, r[2], view], content, |ui, off| {
            let mut ry = y - off;
            for n in notes {
                let h = row_h(n);
                if ry + h < y || ry > y + view {
                    ry += h;
                    continue;
                }
                let b = [r[0], ry, r[2], h - 2.0];
                let hovered = ui.hovered(b);
                if hovered {
                    ui.quad(Quad::new(b[0], b[1], b[2], b[3], cx.theme.card_hover).radius(8.0));
                }
                let (id, aumid) = (num(n, "id").unwrap_or(0.0) as u32, text(n, "aumid"));
                let icon = [ui.at(b, 8.0, 22.0), ry + 9.0, 22.0, 22.0];
                if aumid.is_empty() {
                    ui.glyph(glyph::BELL, 14.0, icon[0] + 11.0, icon[1] + 11.0, muted_c);
                } else {
                    ui.app_icon(&format!(r"shell:AppsFolder\{aumid}"), icon);
                }
                let x = 40.0;
                let w = b[2] - x - 10.0;
                let cross = [ui.at(b, b[2] - 28.0, 22.0), ry + 5.0, 22.0, 22.0];
                let when = chrono::Local.timestamp_millis_opt(num(n, "at").unwrap_or(0.0) as i64).single();
                let when = when.map(|t| if t.date_naive() == today { format::time(cx.lang, &cx.settings.time_format, &t) } else { t.format("%d/%m").to_string() }).unwrap_or_default();
                ui.label(text(n, "app"), 11.0, 500, ui.at(b, x, w - 60.0), w - 60.0, ry + 15.0, Align::Start, muted_c);
                // The cross takes the time's place under the pointer.
                let dismiss = hovered && ui.icon_button(cross, glyph::CLOSE, 10.0, with_alpha(muted_c, 0.9), None);
                if !hovered {
                    ui.label(&when, 10.5, 400, ui.at(b, b[2] - 70.0, 60.0), 60.0, ry + 15.0, Align::End, faint);
                }
                ui.label(text(n, "title"), 12.5, 600, ui.at(b, x, w), w, ry + 16.0 + 16.0, Align::Start, text_c);
                for (i, line) in body_lines(n).into_iter().enumerate() {
                    ui.label(line, 12.0, 400, ui.at(b, x, w), w, ry + 32.0 + TITLE_H * 0.9 + i as f32 * LINE_H, Align::Start, muted_c);
                }
                if dismiss {
                    ui.act(Act::NoteDismiss(id));
                } else if !ui.hovered(cross) && ui.clicked(b) {
                    // shortcut: opens the app, not the exact message: Windows gives other programs no way to replay a toast's own action.
                    if !aumid.is_empty() {
                        ui.act(Act::Launch(format!(r"shell:AppsFolder\{aumid}")));
                    }
                    ui.act(Act::NoteDismiss(id));
                    ui.close_flyout = true;
                }
                ry += h;
            }
        });
        y + view - r[1]
    }

    fn opened(&mut self, acts: &mut Vec<Act>) {
        acts.push(Act::Poke(Need::Notifications));
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Notifications]
    }
}
