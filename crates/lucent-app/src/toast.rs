//! ToastOverlay (ToastOverlay.tsx): up to three glass cards stacked 12 px above the main dock (below it on a top
//! dock), the newest nearest the dock. Each card is a `Panel` of its own, so the region of each window is its card and
//! every click beside the cards reaches the desktop. Never activated, out of Alt+Tab.
//!
//! A card: kind icon, title, subtitle, an optional action pill (or a keep / cancel pair on their own row) and an ×.
//! A click on the card dismisses it; the auto-dismiss timer pauses while the pointer is over it. It rises in on an
//! underdamped spring and leaves shrinking and fading; the windows are destroyed once it is gone, so nothing draws
//! (and no window exists) while no toast shows.

use std::time::{Duration, Instant};

use lucent_core::i18n::Lang;
use lucent_render::{Gpu, Quad, Rgba};
use serde::Deserialize;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use crate::panel::{Frame, Panel, Style};
use crate::ui::paint::Align;
use crate::ui::theme::{oklch, rgba};
use crate::widgets::Act;
use crate::widgets::data::Data;
use crate::widgets::ui::{AMBER, glyph, inside};

const MAX_VISIBLE: usize = 3;
const DEFAULT_MS: u64 = 8000;
pub const W: f32 = 360.0;
const RADIUS: f32 = 20.0;
/// Card padding; inner radii are `RADIUS - INSET` (concentric).
const INSET: f32 = 12.0;
const GAP: f32 = 8.0;
/// Between the dock's capsule and the nearest card.
const ABOVE_DOCK: f32 = 12.0;
/// A new card starts this far toward the dock.
const RISE: f32 = 16.0;

/// A `ToastSpec` (src/types/lucent.ts).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Toast {
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    /// calendar | ai | revenue | renewal | system | prayer | track, plus success / warning for results and failures.
    pub kind: Option<String>,
    pub action_label: Option<String>,
    pub action: Option<ToastAction>,
    pub secondary_label: Option<String>,
    pub secondary_action: Option<ToastAction>,
    pub duration_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ToastAction {
    Open { target: String },
    Window { label: String },
    Dismiss,
}

impl Toast {
    pub fn new(id: impl Into<String>, kind: &str, title: impl Into<String>, subtitle: Option<String>) -> Toast {
        Toast { id: id.into(), kind: Some(kind.into()), title: title.into(), subtitle: subtitle.filter(|s| !s.is_empty()), ..Toast::default() }
    }

    pub fn lasting(mut self, ms: u64) -> Toast {
        self.duration_ms = Some(ms);
        self
    }

    /// Kind of an automation or provider toast: kept under « Ne pas déranger » only for system ones.
    pub fn is_system(&self) -> bool {
        matches!(self.kind.as_deref(), None | Some("system" | "success" | "warning"))
    }

    fn height(&self) -> f32 {
        let sub = if self.subtitle.is_some() { 17.0 } else { 0.0 };
        let row = if self.secondary_label.is_some() { 34.0 } else { 0.0 };
        (2.0 * INSET + 20.0 + sub + row).max(60.0)
    }
}

/// Icon and its colour per kind (`KIND`).
fn kind_mark(kind: Option<&str>, accent: Rgba) -> (char, Rgba) {
    match kind.unwrap_or("system") {
        "calendar" => (glyph::CALENDAR, rgba(0xEF, 0x44, 0x44, 1.0)),
        "ai" => (glyph::PULSE, rgba(0xD9, 0x77, 0x57, 1.0)),
        "revenue" => (glyph::UP, rgba(0x22, 0xC5, 0x5E, 1.0)),
        "renewal" => (glyph::REFRESH, AMBER),
        "track" => (glyph::MUSIC, accent),
        "prayer" => (glyph::MOON, oklch(0.80, 0.12, 85.0, 1.0)),
        "success" => (glyph::CHECK, rgba(0x22, 0xC5, 0x5E, 1.0)),
        "warning" => (glyph::WARNING, AMBER),
        _ => (glyph::BELL, accent),
    }
}

/// Where the stack starts: the main dock's capsule, screen px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub center_x: i32,
    /// The capsule's top (bottom dock) or bottom (top dock).
    pub edge_y: i32,
    /// Cards stack upward (bottom dock).
    pub up: bool,
    pub scale: f64,
}

/// One underdamped spring step (`cubic-bezier(0.2, 0.9, 0.3, 1.1)`'s small overshoot), sub-stepped for stability.
fn spring(mut x: f32, mut v: f32, dt: f32) -> (f32, f32) {
    const K: f32 = 420.0;
    const C: f32 = 2.0 * 0.68 * 20.49; // ζ 0.68, √K ≈ 20.49
    let n = (dt / (1.0 / 240.0)).ceil().max(1.0) as usize;
    let h = dt / n as f32;
    for _ in 0..n {
        v += (-K * x - C * v) * h;
        x += v * h;
    }
    (x, v)
}

/// Card tops (screen px) for heights listed newest first.
fn stack(anchor: Anchor, heights: &[f32]) -> Vec<i32> {
    let s = anchor.scale as f32;
    let mut edge = anchor.edge_y as f32 + if anchor.up { -ABOVE_DOCK * s } else { ABOVE_DOCK * s };
    heights
        .iter()
        .map(|h| {
            let hp = h * s;
            let top = if anchor.up { edge - hp } else { edge };
            edge = if anchor.up { top - GAP * s } else { top + hp + GAP * s };
            top.round() as i32
        })
        .collect()
}

struct Live {
    spec: Toast,
    panel: Panel,
    /// Time left on the auto-dismiss timer, and since when it runs (None while hovered or leaving).
    remaining: Duration,
    since: Option<Instant>,
    leaving: bool,
    /// Offset from its slot (CSS px, toward the dock) and its velocity.
    y: f32,
    vy: f32,
    /// 0 gone .. 1 shown.
    show: f32,
    slot: (i32, i32),
    last: Instant,
}

impl Live {
    fn dismiss(&mut self) {
        if !self.leaving {
            self.leaving = true;
            self.since = None;
            self.panel.redraw();
        }
    }

    fn moving(&self) -> bool {
        self.y.abs() > 0.2 || self.vy.abs() > 1.0 || self.show < 1.0
    }

    fn gone(&self) -> bool {
        self.leaving && self.show <= 0.0
    }

    fn hovered(&self) -> bool {
        inside(self.panel.card_rect(), self.panel.input.cursor)
    }
}

#[derive(Default)]
pub struct Toasts {
    /// Oldest first.
    live: Vec<Live>,
    anchor: Option<Anchor>,
    data: Data,
}

impl Toasts {
    pub fn owns(&self, id: WindowId) -> bool {
        self.live.iter().any(|l| l.panel.window.id() == id)
    }

    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }

    /// Show `spec`; one with the same id is replaced in place (no duplicate stacking).
    pub fn push(&mut self, event_loop: &ActiveEventLoop, gpus: &mut Vec<Gpu>, spec: Toast, anchor: Anchor, lang: Lang, exclude: bool) -> Result<(), String> {
        self.anchor = Some(anchor);
        let remaining = Duration::from_millis(spec.duration_ms.unwrap_or(DEFAULT_MS));
        if let Some(l) = self.live.iter_mut().find(|l| l.spec.id == spec.id && !l.leaving) {
            l.panel.resize((W, spec.height()));
            l.spec = spec;
            (l.remaining, l.since) = (remaining, Some(Instant::now()));
            self.relayout();
            return Ok(());
        }
        let x = anchor.center_x - (W as f64 * anchor.scale / 2.0).round() as i32;
        let panel = Panel::new(event_loop, gpus, (x, anchor.edge_y), (W, spec.height()), RADIUS, lang, "LucentObsidianToast", exclude)?;
        let dir = if anchor.up { 1.0 } else { -1.0 };
        self.live.push(Live { spec, panel, remaining, since: Some(Instant::now()), leaving: false, y: RISE * dir, vy: 0.0, show: 0.0, slot: (x, anchor.edge_y), last: Instant::now() });
        // The oldest beyond three leave.
        let shown: Vec<usize> = (0..self.live.len()).filter(|i| !self.live[*i].leaving).collect();
        for i in shown.iter().take(shown.len().saturating_sub(MAX_VISIBLE)) {
            self.live[*i].dismiss();
        }
        self.relayout();
        if let Some(l) = self.live.last_mut() {
            l.panel.show();
        }
        Ok(())
    }

    /// Slots for the current stack: every card springs to its own.
    fn relayout(&mut self) {
        let Some(anchor) = self.anchor else { return };
        let heights: Vec<f32> = self.live.iter().rev().map(|l| l.panel.card.1).collect();
        let tops = stack(anchor, &heights);
        let x = anchor.center_x - (W as f64 * anchor.scale / 2.0).round() as i32;
        for (l, top) in self.live.iter_mut().rev().zip(tops) {
            if l.slot != (x, top) {
                // Keep the card where it is on screen: the spring carries it to the new slot.
                let s = l.panel.scale as f32;
                l.y += (l.slot.1 - top) as f32 / s;
                l.slot = (x, top);
                l.panel.redraw();
            }
        }
    }

    /// The dock moved (monitor, edge, size): the stack follows.
    pub fn set_anchor(&mut self, anchor: Anchor) {
        if self.anchor != Some(anchor) && !self.live.is_empty() {
            self.anchor = Some(anchor);
            self.relayout();
        }
    }

    pub fn dismiss_all(&mut self) {
        self.live.iter_mut().for_each(Live::dismiss);
    }

    /// Input for a toast's window.
    pub fn window_event(&mut self, id: WindowId, event: &WindowEvent) {
        let Some(l) = self.live.iter_mut().find(|l| l.panel.window.id() == id) else { return };
        if l.panel.window_event(event, None) {
            if !l.leaving {
                // Hover pauses the timer; leaving resumes it with what was left (at least 1.2 s, as in the WebView).
                match (l.hovered(), l.since) {
                    (true, Some(t)) => {
                        l.remaining = l.remaining.saturating_sub(t.elapsed()).max(Duration::from_millis(1200));
                        l.since = None;
                    }
                    (false, None) => l.since = Some(Instant::now()),
                    _ => {}
                }
            }
            l.panel.redraw();
        }
    }

    /// Expired timers start leaving, gone cards are destroyed. The next instant something is due.
    pub fn tick(&mut self, now: Instant) -> Option<Instant> {
        for l in &mut self.live {
            if l.since.is_some_and(|t| now >= t + l.remaining) {
                l.dismiss();
            }
        }
        let before = self.live.len();
        self.live.retain(|l| !l.gone());
        if self.live.len() != before {
            self.relayout();
        }
        self.live.iter().filter_map(|l| l.since.map(|t| t + l.remaining)).min()
    }

    /// Draw the toast whose window asked for it.
    pub fn draw(&mut self, id: WindowId, style: &Style) -> Frame {
        let Some(l) = self.live.iter_mut().find(|l| l.panel.window.id() == id) else { return Frame::default() };
        let now = Instant::now();
        let dt = (now - l.last).as_secs_f32().min(0.05);
        l.last = now;
        (l.y, l.vy) = spring(l.y, l.vy, dt);
        let target = if l.leaving { 0.0 } else { 1.0 };
        // In 220 ms, out in 180 ms.
        l.show = if target > l.show { (l.show + dt / 0.22).min(1.0) } else { (l.show - dt / 0.18).max(0.0) };
        let s = l.panel.scale as f32;
        let pos = (l.slot.0, l.slot.1 + (l.y * s).round() as i32);
        if pos != l.panel.pos {
            l.panel.place(pos);
        }
        let eased = 1.0 - (1.0 - l.show).powi(3);
        l.panel.zoom = 0.94 + 0.06 * eased;
        l.panel.alpha = eased;
        let spec = l.spec.clone();
        let mut dismiss = false;
        let mut frame = l.panel.draw(style, &self.data, |ui, r| {
            let (text_c, muted, accent) = (ui.t().text, ui.t().muted, ui.t().accent);
            let rtl = ui.rtl();
            let row = if spec.secondary_label.is_some() { 34.0 } else { 0.0 };
            let body_h = r[3] - row;
            // Kind icon, concentric with the card.
            let (g, color) = kind_mark(spec.kind.as_deref(), accent);
            let icon = [ui.at(r, 14.0, 36.0), r[1] + (body_h - 36.0) / 2.0, 36.0, 36.0];
            let card_c = ui.t().card;
            ui.quad(Quad::new(icon[0], icon[1], 36.0, 36.0, card_c).radius(RADIUS - INSET));
            ui.glyph(g, 18.0, icon[0] + 18.0, icon[1] + 18.0, color);
            // Close at the top end.
            let close = [ui.at(r, r[2] - 30.0, 22.0), r[1] + 8.0, 22.0, 22.0];
            if ui.icon_button(close, glyph::CLOSE, 10.0, muted, None) {
                dismiss = true;
            }
            // One answer: a pill at the end; two: both on their own row under the text.
            let mut end_room = 30.0;
            let mut acted = None;
            if let (Some(label), None) = (&spec.action_label, &spec.secondary_label) {
                let w = ui.measure(label, 12.0, 600) + 16.0;
                let x = if rtl { r[0] + 36.0 } else { r[0] + r[2] - 36.0 };
                if ui.pill_button(x, r[1] + body_h / 2.0, label, 12.0, !rtl).1 {
                    acted = Some(spec.action.clone());
                }
                end_room += w + 8.0;
            }
            let tx = 62.0;
            let tw = r[2] - tx - end_room;
            let x0 = ui.at(r, tx, tw);
            let (title_y, sub_y) = match spec.subtitle {
                Some(_) => (r[1] + INSET + 9.0, Some(r[1] + INSET + 26.0)),
                None if row > 0.0 => (r[1] + INSET + 10.0, None),
                None => (r[1] + body_h / 2.0, None),
            };
            ui.label(&spec.title, 13.5, 600, x0, tw, title_y, Align::Start, text_c);
            if let (Some(sub), Some(y)) = (&spec.subtitle, sub_y) {
                ui.label(sub, 12.0, 400, x0, tw, y, Align::Start, muted);
            }
            if let Some(second) = &spec.secondary_label {
                let cy = r[1] + body_h + 4.0;
                let mut x = if rtl { r[0] + r[2] - tx } else { r[0] + tx };
                if let Some(label) = &spec.action_label {
                    let (b, clicked) = ui.pill_button(x, cy, label, 12.0, rtl);
                    if clicked {
                        acted = Some(spec.action.clone());
                    }
                    x = if rtl { b[0] - 6.0 } else { b[0] + b[2] + 6.0 };
                }
                if ui.pill_button(x, cy, second, 12.0, rtl).1 {
                    acted = Some(spec.secondary_action.clone());
                }
            }
            match acted {
                Some(Some(ToastAction::Open { target })) => ui.act(Act::OpenTarget(target)),
                Some(Some(ToastAction::Window { label })) if label == "settings" => ui.act(Act::LucentSettings),
                Some(Some(ToastAction::Window { label })) if label == "admin-keys" => ui.act(Act::UpdateAdminKeys),
                _ => {}
            }
            // Any click on the card ends it (the buttons included, once they ran).
            if ui.clicked(r) {
                dismiss = true;
            }
        });
        if dismiss {
            l.dismiss();
        }
        if l.moving() || (l.leaving && !l.gone()) {
            frame.moving = true;
        }
        if l.gone() {
            l.panel.hide();
            frame.wake = Some(0.0);
        }
        frame
    }

    pub fn redraw(&self, id: WindowId) {
        if let Some(l) = self.live.iter().find(|l| l.panel.window.id() == id) {
            l.panel.redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_from_the_webview_parse() {
        let t: Toast = serde_json::from_str(r#"{"id":"r","title":"Netflix","kind":"renewal","actionLabel":"Keep","action":{"kind":"dismiss"},"secondaryLabel":"Cancel","secondaryAction":{"kind":"open","target":"https://x"},"durationMs":20000}"#).unwrap();
        assert_eq!(t.secondary_action, Some(ToastAction::Open { target: "https://x".into() }));
        assert_eq!(t.duration_ms, Some(20000));
        assert!(!t.is_system());
        assert!(t.height() > Toast::new("a", "system", "x", None).height());
    }

    #[test]
    fn cards_stack_away_from_the_dock() {
        let up = stack(Anchor { center_x: 0, edge_y: 1000, up: true, scale: 1.0 }, &[60.0, 80.0]);
        assert_eq!(up, vec![928, 840]);
        let down = stack(Anchor { center_x: 0, edge_y: 50, up: false, scale: 2.0 }, &[60.0, 80.0]);
        assert_eq!(down, vec![74, 210]);
    }

    #[test]
    fn the_spring_overshoots_a_little_then_settles() {
        let (mut x, mut v) = (16.0, 0.0);
        let mut low = 0.0f32;
        for _ in 0..60 {
            (x, v) = spring(x, v, 1.0 / 60.0);
            low = low.min(x);
        }
        assert!(low < -0.1 && low > -3.0, "overshoot {low}");
        assert!(x.abs() < 0.05 && v.abs() < 0.5);
    }
}
