//! Pinned widgets: a dock widget pulled off the bar and dropped anywhere on screen keeps living there, in a glass card
//! of its tile size, above every window. Dragged anywhere on the card (past 5 px, so its own clicks still work), a
//! right-click puts it back on the dock. Kept in `kv.pinned_widgets`. The media widget floats as the LiveIsland instead.
//!
//! Dynamic notch (« Encoche dynamique »): a card let go in the top-centre of a screen (or the setting) becomes a black
//! notch hanging from the top edge, centred; it grows under the cursor (the media widget opens its large player).
//! Its top corners sit above the screen so only the bottom ones show. Dragged away it is a normal card again.
//!
//! Desktop widgets (`desk`, the « Widgets du bureau » menu): a large card showing the widget's flyout view (the photo
//! frame: its picture), kept at the bottom of the window stack, so it shows on the desktop and under every app.

use std::time::{Duration, Instant};

use lucent_core::i18n::Lang;
use lucent_render::Gpu;
use serde_json::{Value, json};
use windows::Win32::Foundation::{POINT, RECT};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;

use crate::panel::{Frame, Panel, Style};
use crate::ui::theme::Size;
use crate::widgets::{self, DockWidget, Item, Need};
use crate::widgets::data::Data;

pub const KV: &str = "pinned_widgets";
/// Pointer travel (CSS px) before a press on the card becomes a move.
const MOVE_PX: f32 = 5.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub item: Item,
    /// Card top-left, screen px.
    pub pos: (i32, i32),
    /// Hangs as the dynamic notch from the top of the screen holding `pos`.
    pub notch: bool,
    /// A desktop widget: the large view, under every app.
    pub desk: bool,
}

/// The widgets the desktop menu offers, in its order.
pub const DESK: &[&str] = &["weather", "calendar", "clock", "media", "media-frame", "prayer", "todos", "notes"];
/// Inner margin of a desktop card around the flyout view, CSS px.
const DESK_PAD: f32 = 14.0;
/// The photo card (the Image widget's picture), CSS px.
const DESK_PHOTO: (f32, f32) = (240.0, 240.0);

pub fn parse(raw: &str) -> Vec<Saved> {
    let Ok(Value::Array(list)) = serde_json::from_str::<Value>(raw) else { return Vec::new() };
    list.iter()
        .filter_map(|v| {
            let pos = (v.get("x")?.as_i64()? as i32, v.get("y")?.as_i64()? as i32);
            // The item goes through the layout sanitizer (unknown widgets, bad spans dropped).
            let item = widgets::layout(Some(&v.get("item")?.to_string()), &[]).into_iter().next()?;
            Some(Saved { item, pos, notch: v.get("notch").and_then(Value::as_bool).unwrap_or(false), desk: v.get("desk").and_then(Value::as_bool).unwrap_or(false) })
        })
        .collect()
}

pub fn to_json(list: &[Saved]) -> String {
    let v: Vec<Value> = list
        .iter()
        .map(|s| {
            let item: Value = serde_json::from_str(&widgets::layout_json(std::slice::from_ref(&s.item))).unwrap_or(Value::Null);
            json!({ "x": s.pos.0, "y": s.pos.1, "item": item, "notch": s.notch, "desk": s.desk })
        })
        .collect();
    Value::Array(v).to_string()
}

/// Card size for `item` at the dock's `size`, CSS px.
pub fn card(item: &Item, size: &Size) -> (f32, f32) {
    (widgets::span_width(size, item.span), widgets::tile_height(size))
}

/// The instance of the media card the setting puts in the notch (not from the dock: closing it drops it).
pub const NOTCH_MEDIA: &str = "notch-media";
/// How far above the screen the notch card starts, CSS px: its top corners stay off screen.
const TUCK: f32 = 20.0;
/// What the notch grows by under the cursor (widgets other than media), CSS px.
const GROW: (f32, f32) = (18.0, 8.0);

/// A card centred at `c` (screen px) on monitor `mon` lies in the notch zone: the middle third, top 140 px.
pub fn in_notch_zone(c: (i32, i32), mon: RECT, scale: f64) -> bool {
    let w = mon.right - mon.left;
    (c.0 - (mon.left + w / 2)).abs() <= w / 6 && c.1 - mon.top <= (140.0 * scale) as i32
}

/// The whole monitor holding `p` (nearest one).
pub fn monitor_at(p: (i32, i32)) -> RECT {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
    let m = unsafe { MonitorFromPoint(POINT { x: p.0, y: p.1 }, MONITOR_DEFAULTTONEAREST) };
    crate::overlay::areas(m).map(|(_, full)| full).unwrap_or(RECT { left: 0, top: 0, right: 1920, bottom: 1080 })
}

/// The notch card's top-left (screen px) for a card `w` CSS px wide on `mon`.
fn notch_pos(mon: RECT, w: f32, scale: f64) -> (i32, i32) {
    let w = (w as f64 * scale).round() as i32;
    ((mon.left + mon.right - w) / 2, mon.top - (TUCK as f64 * scale).round() as i32)
}

pub enum Out {
    None,
    /// Moved: save soon.
    Moved,
    /// Back to the dock.
    Close,
}

/// The media player's large card, CSS px.
const BIG: (f32, f32) = (340.0, 150.0);

pub struct Pinned {
    pub panel: Panel,
    pub item: Item,
    widget: Box<dyn DockWidget>,
    press: Option<(f32, f32)>,
    pub save_at: Option<Instant>,
    /// Its content changes then with no event (a clock), redraw.
    pub wake: Option<Instant>,
    /// The playing cover painted behind the card (solid themes under « Ambiance Musique »).
    pub cover: Option<String>,
    /// The media player's large card (a click switches).
    big: bool,
    pub notch: bool,
    pub desk: bool,
    /// Notch: under the cursor, and how far it grew toward that (0..1), last step time.
    hover: bool,
    grow: f32,
    step_at: Instant,
    /// The notch's resting card, CSS px (without the tuck).
    rest: (f32, f32),
}

/// Keep a valid drop exactly as placed. Otherwise try the edges of the work area
/// and of each occupied card, including a flush fit when the gutter won't fit.
fn desk_position(work: RECT, card: RECT, occupied: &[RECT], gap: i32) -> (i32, i32) {
    let (w, h) = (card.right - card.left, card.bottom - card.top);
    let xmax = (work.right - w).max(work.left);
    let ymax = (work.bottom - h).max(work.top);
    let x = card.left.clamp(work.left, xmax);
    let y = card.top.clamp(work.top, ymax);
    let overlap = |x: i32, y: i32, pad: i32| -> i64 {
        occupied.iter().map(|r| {
            let dx = (x + w).min(r.right + pad) - x.max(r.left - pad);
            let dy = (y + h).min(r.bottom + pad) - y.max(r.top - pad);
            i64::from(dx.max(0)) * i64::from(dy.max(0))
        }).sum()
    };
    if overlap(x, y, 0) == 0 {
        return (x, y);
    }
    let mut xs = vec![x, work.left, xmax];
    let mut ys = vec![y, work.top, ymax];
    for r in occupied {
        for pad in [gap, 0] {
            xs.extend([r.left - w - pad, r.right + pad]);
            ys.extend([r.top - h - pad, r.bottom + pad]);
        }
    }
    // If the screen is full, minimize the covered area before travel distance.
    xs.into_iter().filter(|&a| (work.left..=xmax).contains(&a))
        .flat_map(|a| ys.iter().copied().map(move |b| (a, b)))
        .filter(|&(_, b)| (work.top..=ymax).contains(&b))
        .min_by_key(|&(a, b)| {
            let distance = i64::from(a - x).pow(2) + i64::from(b - y).pow(2);
            (overlap(a, b, 0), overlap(a, b, gap), distance)
        })
        .unwrap_or((x, y))
}

/// Run once after movement has settled, never during the native drag loop.
pub fn settle_desktop(pins: &mut [Pinned]) {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromRect};
    let mut occupied: Vec<_> = pins.iter().filter(|p| p.desk && p.save_at.is_none())
        .map(|p| p.panel.card_screen()).collect();
    for pin in pins.iter_mut().filter(|p| p.desk && p.save_at.is_some()) {
        let panel = &mut pin.panel;
        let card = panel.card_screen();
        let monitor = unsafe { MonitorFromRect(&card, MONITOR_DEFAULTTONEAREST) };
        if let Some((work, _)) = crate::overlay::areas(monitor) {
            let pos = desk_position(work, card, &occupied, (12.0 * panel.scale).round() as i32);
            if pos != panel.pos {
                panel.place(pos);
            }
        }
        occupied.push(panel.card_screen());
    }
}

impl Pinned {
    pub fn new(event_loop: &ActiveEventLoop, gpus: &mut Vec<Gpu>, saved: &Saved, size: &Size, lang: Lang, exclude: bool) -> Result<Pinned, String> {
        let widget = widgets::make(&saved.item.widget).ok_or_else(|| format!("unknown widget {}", saved.item.widget))?;
        let c = if !saved.desk {
            card(&saved.item, size)
        } else if saved.item.widget == "media-frame" {
            DESK_PHOTO
        } else {
            // Measured on the first frame (the flyout says its height).
            (320.0, 200.0)
        };
        let mut panel = Panel::new(event_loop, gpus, saved.pos, c, (c.1 * 0.36).round(), lang, "LucentObsidianPinned", exclude)?;
        panel.instance = saved.item.instance.clone();
        // The music widget pulled off the bar stays over every other app.
        crate::overlay::keep_on_top(panel.hwnd, !saved.desk && (saved.item.widget == "media" || saved.notch));
        if saved.desk {
            panel.radius = 22.0;
        }
        let mut p = Pinned { panel, item: saved.item.clone(), widget, press: None, save_at: None, wake: None, cover: None, big: false, notch: false, desk: saved.desk, hover: false, grow: 0.0, step_at: Instant::now(), rest: (0.0, 0.0) };
        if saved.desk {
            p.save_at = Some(Instant::now() + Duration::from_millis(80));
        }
        if saved.notch {
            p.set_notch(true, size);
        }
        // The desktop widgets menu, dragged out of the bar, lives on the desktop with its cards.
        let on_desk = p.desk || p.item.widget == "desk-widgets";
        if on_desk {
            // Before show: winit rewrites the styles from its own flags (no WS_VISIBLE, it never showed the window), and
            // AlwaysOnTop, how a panel is made, would come back with any later rewrite.
            p.panel.window.set_window_level(winit::window::WindowLevel::Normal);
        }
        p.panel.show();
        if on_desk {
            crate::overlay::keep_on_desktop(p.panel.hwnd, true);
        }
        Ok(p)
    }

    pub fn saved(&self) -> Saved {
        Saved { item: self.item.clone(), pos: self.panel.pos, notch: self.notch, desk: self.desk }
    }

    /// Hang it as the notch (snapped to the top centre of its screen) or make it a normal card again.
    pub fn set_notch(&mut self, on: bool, size: &Size) {
        if on == self.notch {
            return;
        }
        self.notch = on;
        self.hover = false;
        self.grow = 0.0;
        self.big = false;
        crate::overlay::keep_on_top(self.panel.hwnd, on || self.item.widget == "media");
        let c = card(&self.item, size);
        if on {
            self.layout_notch(size);
        } else {
            self.release_notch(c);
        }
    }

    /// Back to a normal card `c` CSS px, under where the notch showed.
    fn release_notch(&mut self, c: (f32, f32)) {
        let s = self.panel.scale;
        let x = self.panel.card_rect()[0] - crate::dock::PAD;
        let pos = (self.panel.pos.0 + (x as f64 * s).round() as i32, self.panel.pos.1 + (TUCK as f64 * s).round() as i32);
        self.panel.set_view(None);
        self.panel.radius = (c.1 * 0.36).round();
        self.panel.card = c;
        self.panel.place(pos);
    }

    /// The notch: a window of its open size hung at the top centre of its screen (placed only when that changes), and
    /// inside it the shape for the current growth, centred.
    fn layout_notch(&mut self, size: &Size) {
        let rest = card(&self.item, size);
        self.rest = rest;
        let open = if self.item.widget == "media" { BIG } else { (rest.0 + GROW.0, rest.1 + GROW.1) };
        let win = (open.0, open.1 + TUCK);
        let radius = (rest.1 * 0.5).min(TUCK).round();
        let s = self.panel.scale;
        let centre = (self.panel.pos.0 + (self.panel.card.0 as f64 * s / 2.0) as i32, self.panel.pos.1 + (TUCK as f64 * s) as i32 + 1);
        let pos = notch_pos(monitor_at(centre), win.0, s);
        if win != self.panel.card || pos != self.panel.pos || radius != self.panel.radius {
            self.panel.card = win;
            self.panel.radius = radius;
            self.panel.place(pos);
        }
        let g = self.grow;
        let (w, h) = ((rest.0 + (open.0 - rest.0) * g).round(), (rest.1 + (open.1 - rest.1) * g).round() + TUCK);
        self.panel.set_view(Some([((win.0 - w) / 2.0).round(), 0.0, w, h]));
    }

    pub fn needs(&self) -> Vec<Need> {
        // A desktop card shows the flyout view: it reads what an open flyout reads.
        self.widget.needs(self.desk)
    }

    pub fn event(&mut self, event: &WindowEvent) -> Out {
        match event {
            WindowEvent::Moved(p) => {
                self.panel.moved((p.x, p.y));
                self.save_at = Some(Instant::now() + Duration::from_millis(80));
                return Out::Moved;
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } => return Out::Close,
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.press = (*state == ElementState::Pressed).then_some(self.panel.input.cursor);
            }
            WindowEvent::CursorMoved { .. } => {
                self.panel.window_event(event, None);
                self.hover = true;
                if let Some(at) = self.press {
                    let c = self.panel.input.cursor;
                    if self.panel.input.active.is_none() && (c.0 - at.0).hypot(c.1 - at.1) > MOVE_PX {
                        // Carried away: a normal card while it moves (let go in the zone, it hangs again).
                        if self.notch {
                            self.unnotch_for_drag();
                        }
                        // Windows' move loop eats the release: the widget never sees this press as a click.
                        self.press = None;
                        self.panel.input.down = false;
                        self.panel.input.press_at = None;
                        self.panel.input.press = None;
                        crate::overlay::drag_keeping_clip(&self.panel.window);
                    }
                }
                self.panel.redraw();
                return Out::None;
            }
            WindowEvent::CursorLeft { .. } => self.hover = false,
            _ => {}
        }
        if self.panel.window_event(event, None) {
            self.panel.redraw();
        }
        Out::None
    }

    /// The notch picked up: a normal card under the cursor, no size jump left for the move loop to fight.
    fn unnotch_for_drag(&mut self) {
        self.notch = false;
        self.hover = false;
        self.grow = 0.0;
        self.big = false;
        crate::overlay::keep_on_top(self.panel.hwnd, self.item.widget == "media");
        self.release_notch(self.rest);
    }

    pub fn draw(&mut self, style: &Style, data: &Data) -> Frame {
        // The notch eases toward its hover size (~180 ms), snaps with reduced motion.
        let mut easing = false;
        if self.notch {
            let now = Instant::now();
            let dt = now.duration_since(self.step_at).as_secs_f32().min(0.05);
            self.step_at = now;
            let target = if self.hover { 1.0 } else { 0.0 };
            self.grow = if crate::motion::reduced() { target } else { self.grow + (target - self.grow) * (1.0 - (-dt * 18.0).exp()) };
            if (self.grow - target).abs() < 0.01 {
                self.grow = target;
            }
            easing = self.grow != target;
            self.big = self.item.widget == "media" && self.grow > 0.6;
            self.layout_notch(style.size);
        }
        if self.desk {
            return self.draw_desk(style, data);
        }
        let tuck = if self.notch { TUCK } else { 0.0 };
        let (widget, span) = (&mut self.widget, self.item.span);
        // « Ambiance Musique » on a solid theme: the card shows the blurred cover, like the bar behind its tiles.
        let cover = self.cover.clone();
        let radius = self.panel.radius;
        let big = self.big;
        let mut toggle = false;
        let mut frame = self.panel.draw(style, data, |ui, r| {
            if let Some(c) = cover.as_deref() {
                // The whole card, the part above the screen too: no rounded top corners show on the notch.
                if tuck > 0.0 {
                    // Cropped, never stretched, and blurred deeper than the floating cards.
                    ui.picture_blurred_cropped(&crate::island::cover_key(c), c, r, radius, 6.0);
                    // A dark veil keeps the white type readable over a bright cover.
                    ui.quad(lucent_render::Quad::new(r[0], r[1], r[2], r[3], [0.0, 0.0, 0.0, 0.38]).radius(radius));
                } else {
                    ui.picture_blurred(&crate::island::cover_key(c), c, r, radius, 4.0);
                }
            }
            // The notch's top TUCK px are above the screen.
            let r = [r[0], r[1] + tuck, r[2], r[3] - tuck];
            // Its blurred cover is the background: the media tile paints no sharp copy over it.
            ui.backdrop_cover = tuck > 0.0 && cover.is_some();
            if !(big && widget.expanded(ui, r)) {
                widget.tile(ui, r, span);
            }
            toggle = std::mem::take(&mut ui.toggle_flyout);
        });
        // A click on the media card switches between the bar tile and the large player.
        frame.moving |= easing;
        if toggle && self.item.widget == "media" && !self.notch {
            self.big = !self.big;
            let c = if self.big { (BIG.0, BIG.1) } else { card(&self.item, &style.size) };
            self.panel.radius = if self.big { 22.0 } else { (c.1 * 0.36).round() };
            self.panel.resize(c);
            self.panel.redraw();
        }
        frame
    }
}

impl Pinned {
    /// A desktop card: the widget's flyout view (the photo frame: its picture), the card sized to what it drew.
    fn draw_desk(&mut self, style: &Style, data: &Data) -> Frame {
        let widget = &mut self.widget;
        let photo = self.item.widget == "media-frame";
        let cover = self.cover.clone();
        let radius = self.panel.radius;
        let mut want = None;
        let frame = self.panel.draw(style, data, |ui, r| {
            if let Some(c) = cover.as_deref() {
                ui.picture_blurred(&crate::island::cover_key(c), c, r, radius, 4.0);
            }
            if photo {
                widget.tile(ui, r, crate::widgets::Span::Two);
            } else {
                let w = widget.flyout_width(ui.cx).unwrap_or(320.0);
                let h = widget.flyout(ui, [r[0] + DESK_PAD, r[1] + DESK_PAD, r[2] - 2.0 * DESK_PAD, 2000.0]);
                want = Some((w + 2.0 * DESK_PAD, (h + 2.0 * DESK_PAD).max(64.0).round()));
            }
            // No flyout to open or close here.
            ui.toggle_flyout = false;
            ui.close_flyout = false;
        });
        if let Some(c) = want.filter(|c| (c.0 - self.panel.card.0).abs() > 0.5 || (c.1 - self.panel.card.1).abs() > 0.5) {
            self.save_at = Some(Instant::now() + Duration::from_millis(80));
            self.panel.resize(c);
            self.panel.redraw();
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::Span;

    #[test]
    fn the_saved_list_round_trips_and_drops_unknown_widgets() {
        let list = vec![Saved { item: Item { instance: "cpu-1".into(), widget: "cpu".into(), span: Span::One }, pos: (-300, 40), notch: false, desk: false }, Saved { item: Item { instance: "clock-1".into(), widget: "clock".into(), span: Span::One }, pos: (900, 0), notch: true, desk: false }, Saved { item: Item { instance: "desk-weather".into(), widget: "weather".into(), span: Span::Two }, pos: (40, 60), notch: false, desk: true }];
        assert_eq!(parse(&to_json(&list)), list);
        assert!(parse(r#"[{"x":1,"y":2,"item":[{"instanceId":"a","widgetId":"nope","span":"1x1"}]}]"#).is_empty());
        assert!(parse("garbage").is_empty());
        // Saved before the notch existed: a normal card.
        assert!(!parse(r#"[{"x":1,"y":2,"item":[{"instanceId":"cpu-1","widgetId":"cpu","span":"1x1"}]}]"#)[0].notch);
    }

    #[test]
    fn the_notch_zone_is_the_top_middle_third() {
        let mon = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };
        assert!(in_notch_zone((2880, 30), mon, 1.0));
        assert!(in_notch_zone((2880 + 300, 130), mon, 1.0));
        assert!(!in_notch_zone((2880 + 400, 30), mon, 1.0));
        assert!(!in_notch_zone((2880, 200), mon, 1.0));
        assert_eq!(notch_pos(mon, 200.0, 1.5), (2880 - 150, -30));
    }

    fn rect(left: i32, top: i32, w: i32, h: i32) -> RECT {
        RECT { left, top, right: left + w, bottom: top + h }
    }

    #[test]
    fn calendar_restores_inside_the_screen_clear_of_the_photo() {
        let work = rect(0, 0, 2560, 1440);
        let photo = rect(2180, 40, 240, 240);
        let calendar = rect(2180, 88, 668, 364);
        let pos = desk_position(work, calendar, &[photo], 12);
        assert_eq!(pos, (1892, 292));
        assert_eq!(desk_position(work, rect(pos.0, pos.1, 668, 364), &[photo], 12), pos);
    }

    #[test]
    fn desktop_drop_respects_secondary_work_area_and_manual_positions() {
        let work = rect(-1920, 30, 1920, 1000);
        assert_eq!(desk_position(work, rect(-2100, 0, 360, 360), &[], 18), (-1920, 30));
        assert_eq!(desk_position(work, rect(-50, 900, 360, 360), &[], 18), (-360, 670));
        assert_eq!(desk_position(work, rect(-650, 95, 360, 360), &[rect(-289, 95, 150, 150)], 18), (-650, 95));
    }

    #[test]
    fn desktop_finds_tight_spaces_and_handles_oversized_cards() {
        let work = rect(0, 0, 600, 400);
        let taken = [rect(0, 0, 300, 400), rect(300, 0, 300, 200)];
        assert_eq!(desk_position(work, rect(30, 20, 300, 200), &taken, 12), (300, 200));
        assert_eq!(desk_position(work, rect(125, 125, 668, 450), &taken, 12), (0, 0));
        assert_eq!(desk_position(work, rect(0, 0, 400, 400), &taken[..1], 12), (200, 0));
    }
}
