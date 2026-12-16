//! Pinned widgets: a dock widget pulled off the bar and dropped anywhere on screen keeps living there, in a glass card
//! of its tile size, above every window. Dragged anywhere on the card (past 5 px, so its own clicks still work), a
//! right-click puts it back on the dock. Kept in `kv.pinned_widgets`. The media widget floats as the LiveIsland instead.
//!
//! Dynamic notch (« Encoche dynamique »): a card let go in the top-centre of a screen (or the setting) becomes a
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
use crate::widgets::ui::Ui;
use crate::widgets::Act;
use lucent_core::win32::media_smtc::MediaCommand;
use lucent_render::Quad;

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
    /// The notch's other pages (widgets dropped onto it), after `item` in arrow order.
    pub pages: Vec<Item>,
    /// The notch's lock: it stays closed under the cursor.
    pub locked: bool,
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
            // No "pages" must not reach `layout`, which reads a missing list as the default dock.
            let pages = v.get("pages").filter(|p| p.is_array()).map_or_else(Vec::new, |p| widgets::layout(Some(&p.to_string()), &[]));
            let pages = pages.into_iter().filter(|p| p.instance != item.instance).collect();
            Some(Saved { item, pos, notch: v.get("notch").and_then(Value::as_bool).unwrap_or(false), desk: v.get("desk").and_then(Value::as_bool).unwrap_or(false), pages, locked: v.get("locked").and_then(Value::as_bool).unwrap_or(false) })
        })
        .collect()
}

pub fn to_json(list: &[Saved]) -> String {
    let v: Vec<Value> = list
        .iter()
        .map(|s| {
            let item: Value = serde_json::from_str(&widgets::layout_json(std::slice::from_ref(&s.item))).unwrap_or(Value::Null);
            let pages: Value = serde_json::from_str(&widgets::layout_json(&s.pages)).unwrap_or(Value::Null);
            json!({ "x": s.pos.0, "y": s.pos.1, "item": item, "notch": s.notch, "desk": s.desk, "pages": pages, "locked": s.locked })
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
/// The notification hub every new notch gets as a page (not from the dock: removing it drops it).
pub const NOTCH_NOTES: &str = "notch-notifications";

/// A page the notch brings itself, never sent to the dock.
pub fn built_in(instance: &str) -> bool {
    instance == NOTCH_MEDIA || instance == NOTCH_NOTES
}

/// The notification hub page.
pub fn hub() -> Item {
    Item { instance: NOTCH_NOTES.into(), widget: "notifications".into(), span: widgets::Span::Two }
}
/// How far above the screen the notch card starts, CSS px: its top corners stay off screen.
const TUCK: f32 = 20.0;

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
/// The closed notch: a small pill under the top edge, CSS px (without the tuck).
const PILL: (f32, f32) = (230.0, 32.0);
/// The closed pill while a lyrics line is sung: room for the line between the track buttons and the end.
const LYRIC_PILL_W: f32 = 380.0;
/// The open notch: its header row, the page row under it, the inner margin and the gap between pages, CSS px.
const HEAD_H: f32 = 40.0;
const SLOT_H: f32 = 150.0;
const PAD: f32 = 14.0;
const GAP: f32 = 14.0;
/// The open notch is never narrower (the shelf tab needs the room).
const OPEN_MIN_W: f32 = 560.0;

/// The tallest a page's flyout view may make the open notch, CSS px.
const SLOT_MAX_H: f32 = 340.0;

/// One page's width in the open notch: its large view (`DockWidget::expanded`), else its flyout view, else room for
/// its tile.
fn slot_w(name: &str, w: &dyn DockWidget, cx: &crate::widgets::Cx) -> f32 {
    match name {
        "media" => 320.0,
        "calendar" => 320.0,
        "notifications" => 300.0,
        _ => w.flyout_width(cx).map_or(200.0, |f| f.clamp(220.0, 360.0)),
    }
}

/// The widgets whose large view (`expanded`) fills a page.
fn has_large_view(name: &str) -> bool {
    matches!(name, "media" | "calendar" | "notifications")
}

/// The page slot a drag over `x` (window CSS px) lands on: the one whose centre is nearest.
fn slot_at(slots: &[[f32; 4]], x: f32) -> Option<usize> {
    slots.iter().enumerate().min_by(|a, b| (a.1[0] + a.1[2] / 2.0 - x).abs().total_cmp(&(b.1[0] + b.1[2] / 2.0 - x).abs())).map(|(i, _)| i)
}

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
    /// The other pages (widgets dropped onto the notch); the arrows rotate them through `item` / `widget`.
    pages: Vec<(Item, Box<dyn DockWidget>)>,
    /// This PC has a battery (else the notch shows the first Bluetooth device's charge).
    pc_battery: bool,
    /// The notch's lock: it stays closed under the cursor.
    locked: bool,
    /// The open notch's tab: 0 the pages, 1 the file shelf.
    tab: usize,
    shelf: Box<dyn DockWidget>,
    /// The open notch's page slots (CSS px), in page order: a right-click there takes that page off.
    slots: Vec<[f32; 4]>,
    /// The current page's card size (the notch carried away becomes that card).
    tile: (f32, f32),
    /// The open notch's page widths and page row height, as the last frame measured them (CSS px).
    slot_ws: Vec<f32>,
    slot_h: f32,
    /// The page being dragged to another place in the open notch (its slot index now).
    drag_page: Option<usize>,
    /// The page clicked last (0 on a desktop card): while it has a text field, the keys are its. `typing`: the window has
    /// the keyboard for it.
    keys_page: Option<usize>,
    typing: bool,
    /// The closed pill's track buttons (window CSS px): the cursor there keeps it closed, so they can be clicked.
    keys: [f32; 4],
    /// The track lyrics were last asked for (`lyrics_key`), and whether the closed pill shows a line (wider).
    lyrics_asked: String,
    sings: bool,
    /// The line on screen, the one before it and when it changed: the new one comes down from the top.
    lyric_on: String,
    lyric_prev: String,
    lyric_at: Option<Instant>,
}

/// The notch's battery chip (glyph + percent), CSS px wide.
const BATT_W: f32 = 52.0;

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
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
    let mut occupied: Vec<_> = pins.iter().filter(|p| p.desk && p.save_at.is_none())
        .map(|p| p.panel.card_screen()).collect();
    for pin in pins.iter_mut().filter(|p| p.desk && p.save_at.is_some()) {
        let panel = &mut pin.panel;
        let card = panel.card_screen();
        // On a screen that is off or unplugged: its place is kept for when it comes back.
        let monitor = unsafe { MonitorFromRect(&card, MONITOR_DEFAULTTONULL) };
        if monitor.is_invalid() {
            continue;
        }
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
        crate::overlay::mark_notch(panel.hwnd, !saved.desk && saved.notch);
        if saved.desk {
            panel.radius = 22.0;
        }
        let pages = saved.pages.iter().filter_map(|it| Some((it.clone(), widgets::make(&it.widget)?))).collect();
        let pc_battery = lucent_core::win32::power::has_battery();
        let mut p = Pinned { panel, item: saved.item.clone(), widget, press: None, save_at: None, wake: None, cover: None, big: false, notch: false, desk: saved.desk, hover: false, grow: 0.0, step_at: Instant::now(), rest: (0.0, 0.0), pages, pc_battery, locked: saved.locked, tab: 0, shelf: widgets::make("shelf").expect("the shelf widget exists"), slots: Vec::new(), tile: (0.0, 0.0), slot_ws: Vec::new(), slot_h: SLOT_H, drag_page: None, keys_page: None, typing: false, keys: [0.0; 4], lyrics_asked: String::new(), sings: false, lyric_on: String::new(), lyric_prev: String::new(), lyric_at: None };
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
        Saved { item: self.item.clone(), pos: self.panel.pos, notch: self.notch, desk: self.desk, pages: self.pages.iter().map(|p| p.0.clone()).collect(), locked: self.locked }
    }

    /// The notch went over a game, where the mouse no longer reaches it: it closes if the cursor had opened it.
    pub fn close_notch(&mut self) {
        self.hover = false;
        self.press = None;
        self.drag_page = None;
        self.panel.redraw();
    }

    /// Every widget it holds: the page on screen first.
    pub fn items(&self) -> Vec<Item> {
        std::iter::once(self.item.clone()).chain(self.pages.iter().map(|p| p.0.clone())).collect()
    }

    /// A widget dropped onto the notch: a new page, shown at once (`show`) or last in line.
    pub fn add_page(&mut self, item: Item, show: bool) {
        if self.items().iter().any(|it| it.instance == item.instance) {
            return;
        }
        let Some(w) = widgets::make(&item.widget) else { return };
        if !show {
            self.pages.push((item, w));
            self.save_at = Some(Instant::now());
            return self.panel.redraw();
        }
        let old = (std::mem::replace(&mut self.item, item), std::mem::replace(&mut self.widget, w));
        self.pages.push(old);
        self.page_changed();
    }

    /// The page on screen leaves (right-click with other pages left): it is returned, the next one shows.
    pub fn take_page(&mut self) -> Option<Item> {
        if self.pages.is_empty() {
            return None;
        }
        let (item, w) = self.pages.remove(0);
        self.widget = w;
        let old = std::mem::replace(&mut self.item, item);
        self.page_changed();
        Some(old)
    }

    /// The arrows: +1 the next page, -1 the previous one.
    fn turn(&mut self, dir: i32) {
        if self.pages.is_empty() {
            return;
        }
        let (mut item, mut w) = if dir > 0 { self.pages.remove(0) } else { self.pages.pop().expect("pages is not empty") };
        std::mem::swap(&mut item, &mut self.item);
        std::mem::swap(&mut w, &mut self.widget);
        if dir > 0 {
            self.pages.push((item, w));
        } else {
            self.pages.insert(0, (item, w));
        }
        self.page_changed();
    }

    fn page_changed(&mut self) {
        self.panel.instance = self.item.instance.clone();
        self.big = false;
        self.save_at = Some(Instant::now());
        self.panel.redraw();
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
        crate::overlay::mark_notch(self.panel.hwnd, on);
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
        self.tile = card(&self.item, size);
        let rest = if self.sings { (LYRIC_PILL_W, PILL.1) } else { PILL };
        self.rest = rest;
        let open = self.open_size();
        let win = (open.0, open.1 + TUCK);
        let radius = TUCK;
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

    /// The open panel: the header, then the pages side by side (at least `OPEN_MIN_W` wide for the shelf tab).
    fn open_size(&self) -> (f32, f32) {
        let n = self.pages.len() + 1;
        // Measured by the last frame; 200 px a page until then.
        let row: f32 = (0..n).map(|i| self.slot_ws.get(i).copied().unwrap_or(200.0)).sum::<f32>() + GAP * (n as f32 - 1.0);
        ((row + 2.0 * PAD).max(OPEN_MIN_W).round(), HEAD_H + self.slot_h + PAD)
    }

    /// Drag in the open notch: the page at slot `from` moves to slot `to` (slot 0 is the page on screen).
    fn move_page(&mut self, from: usize, to: usize) {
        let n = self.pages.len() + 1;
        if from == to || from >= n || to >= n {
            return;
        }
        let Some(blank) = widgets::make("shelf") else { return };
        let shown = std::mem::replace(&mut self.widget, blank);
        self.pages.insert(0, (self.item.clone(), shown));
        let p = self.pages.remove(from);
        self.pages.insert(to, p);
        if from < self.slot_ws.len() && to < self.slot_ws.len() {
            let w = self.slot_ws.remove(from);
            self.slot_ws.insert(to, w);
        }
        let (item, w) = self.pages.remove(0);
        self.item = item;
        self.widget = w;
        self.page_changed();
    }

    pub fn needs(&self) -> Vec<Need> {
        // A desktop card shows the flyout view: it reads what an open flyout reads. Every page keeps its data warm.
        let mut n: Vec<Need> = std::iter::once(&self.widget).chain(self.pages.iter().map(|p| &p.1)).flat_map(|w| w.needs(self.desk || self.notch)).collect();
        if self.notch {
            n.push(if self.pc_battery { Need::Telemetry } else { Need::Batteries });
        }
        n
    }

    /// The charge the notch shows: this PC's, else the first Bluetooth device that tells one. (percent, charging)
    fn charge(&self, data: &Data) -> Option<(f64, bool)> {
        use crate::widgets::data::{flag, num};
        if self.pc_battery {
            let s = data.sample()?;
            return Some((num(s, "batteryPercent")?, flag(s, "charging")));
        }
        let list = data.get("batteries");
        let d = list.as_array()?.iter().find(|d| num(d, "battery").is_some())?;
        Some((num(d, "battery")?, flag(d, "charging")))
    }

    pub fn event(&mut self, event: &WindowEvent) -> Out {
        match event {
            WindowEvent::Moved(p) => {
                self.panel.moved((p.x, p.y));
                self.save_at = Some(Instant::now() + Duration::from_millis(80));
                return Out::Moved;
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } => {
                // The open notch: the page under the cursor is the one that leaves.
                if self.notch && self.tab == 0 {
                    let c = self.panel.input.cursor;
                    if let Some(i) = self.slots.iter().position(|s| crate::widgets::ui::inside(*s, c)) {
                        for _ in 0..i {
                            self.turn(1);
                        }
                    }
                }
                return Out::Close;
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.press = (*state == ElementState::Pressed).then_some(self.panel.input.cursor);
                if let Some(c) = self.press {
                    let in_page = |s: &[f32; 4]| crate::widgets::ui::inside(*s, c);
                    self.keys_page = if self.desk { Some(0) } else { self.slots.iter().position(in_page).filter(|_| self.notch) };
                }
                if self.press.is_none() && self.drag_page.take().is_some() {
                    self.save_at = Some(Instant::now());
                    self.panel.redraw();
                }
            }
            WindowEvent::CursorMoved { .. } => {
                self.panel.window_event(event, None);
                self.hover = true;
                if let Some(from) = self.drag_page {
                    // Follows the cursor: the page takes the slot it is over.
                    if let Some(to) = slot_at(&self.slots, self.panel.input.cursor.0).filter(|&to| to != from) {
                        self.move_page(from, to);
                        self.drag_page = Some(to);
                    }
                    self.panel.redraw();
                    return Out::None;
                }
                if let Some(at) = self.press {
                    let c = self.panel.input.cursor;
                    let on_page = (self.notch && self.tab == 0 && self.grow > 0.85 && self.slots.len() > 1).then(|| self.slots.iter().position(|s| crate::widgets::ui::inside(*s, at))).flatten();
                    if self.panel.input.active.is_none() && (c.0 - at.0).hypot(c.1 - at.1) > MOVE_PX && on_page.is_some() {
                        // A page picked up in the open notch: it moves along the row (the header still carries the notch).
                        self.drag_page = on_page;
                        self.keys_page = None;
                        self.press = None;
                        self.panel.input.down = false;
                        self.panel.input.press_at = None;
                        self.panel.input.press = None;
                    } else if self.panel.input.active.is_none() && (c.0 - at.0).hypot(c.1 - at.1) > MOVE_PX && !(self.notch && self.locked) {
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
            WindowEvent::Focused(false) => {
                self.keys_page = None;
                self.panel.input.keys.clear();
                self.sync_keyboard();
            }
            _ => {}
        }
        if self.panel.window_event(event, None) {
            self.panel.redraw();
        }
        Out::None
    }

    /// A key for the card's text field; None for one it has no use for.
    pub fn key(&mut self, key: Option<widgets::ui::KeyIn>) {
        if let Some(k) = key.filter(|_| self.typing) {
            self.panel.input.keys.push(k);
            self.panel.redraw();
        }
    }

    /// The window takes the keyboard while the page clicked last has a text field: without it the keys went to the window
    /// behind, which beeps at each one (#178). Never over a game: activating this window would push it out of the way.
    fn sync_keyboard(&mut self) {
        let widget = match self.keys_page {
            Some(0) => Some(&self.widget),
            Some(i) => self.pages.get(i - 1).map(|p| &p.1),
            None => None,
        };
        let on = widget.is_some_and(|w| w.wants_focus());
        if on != self.typing && !(on && crate::overlay::game_screen().is_some()) {
            self.typing = on;
            crate::overlay::set_focusable(self.panel.hwnd, on);
            self.panel.redraw();
        }
    }

    /// The notch picked up: a normal card under the cursor, no size jump left for the move loop to fight.
    fn unnotch_for_drag(&mut self) {
        self.notch = false;
        self.hover = false;
        self.grow = 0.0;
        self.big = false;
        crate::overlay::keep_on_top(self.panel.hwnd, self.item.widget == "media");
        crate::overlay::mark_notch(self.panel.hwnd, false);
        self.release_notch(self.tile);
    }

    pub fn draw(&mut self, style: &Style, data: &Data) -> Frame {
        if self.desk {
            return self.draw_desk(style, data);
        }
        if self.notch {
            return self.draw_notch(style, data);
        }
        let (widget, span) = (&mut self.widget, self.item.span);
        // « Ambiance Musique » on a solid theme: the card shows the blurred cover, like the bar behind its tiles.
        let cover = self.cover.clone();
        let radius = self.panel.radius;
        let big = self.big;
        let mut toggle = false;
        let frame = self.panel.draw(style, data, |ui, r| {
            if let Some(c) = cover.as_deref() {
                ui.picture_blurred(&crate::island::cover_key(c), c, r, radius, 4.0);
            }
            if !(big && widget.expanded(ui, r)) {
                widget.tile(ui, r, span);
            }
            toggle = std::mem::take(&mut ui.toggle_flyout);
        });
        // A click on the media card switches between the bar tile and the large player.
        if toggle && self.item.widget == "media" {
            self.big = !self.big;
            let c = if self.big { (BIG.0, BIG.1) } else { card(&self.item, &style.size) };
            self.panel.radius = if self.big { 22.0 } else { (c.1 * 0.36).round() };
            self.panel.resize(c);
            self.panel.redraw();
        }
        frame
    }

    /// The notch. Closed: a small pill with the live activity (playing cover, unread count, battery). Open (under the
    /// cursor, unless locked): a panel with its header (tabs, battery, lock, Settings) and every page side by side,
    /// or the file shelf on the second tab.
    fn draw_notch(&mut self, style: &Style, data: &Data) -> Frame {
        use crate::ui::paint::Align;
        use crate::widgets::data::{list, text};
        use crate::widgets::ui::glyph;
        // Eases toward its hover size (~180 ms), snaps with reduced motion.
        let now = Instant::now();
        let dt = now.duration_since(self.step_at).as_secs_f32().min(0.05);
        self.step_at = now;
        let on_keys = self.grow == 0.0 && crate::widgets::ui::inside(self.keys, self.panel.input.cursor);
        let target = if self.drag_page.is_some() || self.typing || (self.hover && !self.locked && !on_keys) { 1.0 } else { 0.0 };
        let opening = self.grow == 0.0 && target == 1.0;
        self.grow = if crate::motion::reduced() { target } else { self.grow + (target - self.grow) * (1.0 - (-dt * 18.0).exp()) };
        if (self.grow - target).abs() < 0.01 {
            self.grow = target;
        }
        let easing = self.grow != target;
        // Lyrics (same LRCLIB lines as the floating player and the wide media tile): the sung line in the closed pill.
        let m = data.get("media:state");
        let mut ask = None;
        let mut line: Option<(String, f32, f32, Option<i64>)> = None;
        if style.settings.show_lyrics && !text(m, "title").is_empty() {
            let key = crate::widgets::act::lyrics_key(text(m, "artist"), text(m, "title"));
            if key != self.lyrics_asked {
                self.lyrics_asked = key.clone();
                let dur_ms = crate::widgets::data::num(m, "durationMs").unwrap_or(0.0).round() as i64;
                ask = Some(Act::Lyrics(text(m, "artist").into(), text(m, "title").into(), text(m, "album").into(), dur_ms, text(m, "sourceApp").into()));
            }
            let ly = data.get("lyrics");
            if ly.get("key").and_then(Value::as_str) == Some(key.as_str()) {
                let lines: Vec<(i64, String)> = ly.get("lines").and_then(|l| serde_json::from_value(l.clone()).ok()).unwrap_or_default();
                if !lines.is_empty() {
                    use lucent_core::providers::lyrics::{current, progress, sung};
                    let pos = crate::widgets::media::live_position(m, crate::widgets::media::now_ms());
                    let i = current(&lines, pos);
                    let next = lines.get(i.map_or(0, |i| i + 1)).map(|n| n.0 - pos);
                    line = Some(match i.map(|i| (lines[i].1.clone(), sung(&lines, i, pos), progress(&lines, i, pos))) {
                        Some((l, t, p)) if !l.is_empty() => (l, t, p, next),
                        _ => ("♪".into(), 1.0, 1.0, next),
                    });
                }
            }
        }
        self.sings = line.is_some();
        let cur = line.as_ref().map(|l| l.0.clone()).unwrap_or_default();
        if cur != self.lyric_on {
            self.lyric_prev = std::mem::replace(&mut self.lyric_on, cur);
            self.lyric_at = Some(now);
        }
        // 0 -> 1 over 320 ms, eased out (cubic); whole at once with reduced motion.
        let slide = match self.lyric_at {
            Some(at) if !crate::motion::reduced() => (at.elapsed().as_secs_f32() / 0.32).min(1.0),
            _ => 1.0,
        };
        let slide = 1.0 - (1.0 - slide).powi(3);
        let prev_line = (slide < 1.0).then(|| self.lyric_prev.clone()).filter(|l| !l.is_empty());
        self.layout_notch(style.size);
        let charge = self.charge(data);
        let (g, locked, hover, tab) = (self.grow, self.locked, self.hover, self.tab);
        let playing = text(m, "status") == "Playing";
        let thumb = text(m, "thumbnail").to_string();
        let unread = list(data.get("notifications"), "notes").len();
        let names: Vec<String> = self.items().into_iter().map(|it| it.widget).collect();
        let (drag, slot_h) = (self.drag_page, self.slot_h);
        let keys_page = self.keys_page;
        let mut slot_ws: Vec<f32> = Vec::new();
        let mut used_h = SLOT_H;
        let tile_h = crate::widgets::tile_height(style.size);
        let span = self.item.span;
        let spans: Vec<crate::widgets::Span> = std::iter::once(span).chain(self.pages.iter().map(|p| p.0.span)).collect();
        let (widget, pages, shelf) = (&mut self.widget, &mut self.pages, &mut self.shelf);
        let mut slots: Vec<[f32; 4]> = Vec::new();
        let mut keys = [0.0; 4];
        // Once shown the track buttons stay: between two tracks the player is empty for a moment, and the notch opened under the click.
        let has_media = !text(m, "title").is_empty() || !thumb.is_empty() || self.keys[2] > 0.0;
        let (mut lock_hit, mut tab_hit, mut settings) = (false, None, false);
        let mut frame = self.panel.draw(style, data, |ui, r| {
            // The top TUCK px are above the screen.
            let r = [r[0], r[1] + TUCK, r[2], r[3] - TUCK];
            let cx = ui.cx;
            slot_ws = std::iter::once(&**widget).chain(pages.iter().map(|p| &*p.1)).enumerate().map(|(i, w)| slot_w(&names[i], w, cx)).collect();
            // The bar's ink: white on dark bars, near black on Frost White.
            let white = cx.theme.text;
            let muted = cx.theme.muted;
            let tint = |a: f32| [white[0], white[1], white[2], white[3] * a];
            // The battery chip: glyph + percent, `w` wide, centred on `cy`.
            let battery = |ui: &mut Ui, x: f32, cy: f32| {
                if let Some((pct, charging)) = charge {
                    let s = json!({ "batteryPercent": pct, "charging": charging });
                    ui.glyph(crate::widgets::system::battery_glyph(Some(&s)), 14.0, x + 8.0, cy, crate::widgets::devices::ring_color(pct, charging));
                    ui.label_ltr(&format!("{}%", pct.clamp(0.0, 100.0).round()), 11.0, 600, x + 18.0, BATT_W - 18.0, cy, Align::Start, white);
                }
            };
            if g < 0.2 {
                // Closed: the playing cover at the start, unread notifications and the battery at the end.
                let cy = r[1] + r[3] / 2.0;
                if has_media {
                    // Back, the cover, forward: skipping works without opening the notch.
                    let (back, fwd) = ([ui.at(r, 4.0, 22.0), cy - 11.0, 22.0, 22.0], [ui.at(r, 52.0, 22.0), cy - 11.0, 22.0, 22.0]);
                    if ui.icon_button(back, glyph::PREV, 10.0, white, None) {
                        ui.act(Act::Media(MediaCommand::Previous));
                    }
                    if ui.icon_button(fwd, glyph::NEXT, 10.0, white, None) {
                        ui.act(Act::Media(MediaCommand::Next));
                    }
                    keys = [ui.at(r, 0.0, 78.0), r[1], 78.0, r[3]];
                    let art = [ui.at(r, 28.0, 20.0), cy - 10.0, 20.0, 20.0];
                    if thumb.is_empty() || !ui.picture(&crate::island::cover_key(&thumb), &thumb, art, true, 6.0) {
                        ui.music_note(art, muted);
                    }
                    if playing {
                        // Three still bars: the track plays (no animation: the notch never redraws on its own).
                        for (i, h) in [7.0f32, 11.0, 8.0].into_iter().enumerate() {
                            let bx = ui.at(r, 82.0 + i as f32 * 4.0, 2.5);
                            ui.quad(Quad::new(bx, cy - h / 2.0, 2.5, h, cx.theme.accent).radius(1.25));
                        }
                    }
                }
                let mut end = r[2] - 8.0;
                let lyric_end = end - if charge.is_some() { BATT_W } else { 0.0 } - if unread > 0 { 34.0 } else { 0.0 } - 8.0;
                if let Some((l, t, p, next)) = &line {
                    // The sung line, lit as it is sung; too long, it slides across its time (the media tile's way).
                    let x = if playing { 100.0 } else { 84.0 };
                    let w = (lyric_end - x).max(20.0);
                    let x0 = ui.at(r, x, w);
                    let size = 12.0;
                    let full_w = ui.measure(l, size, 700);
                    let lx = if full_w > w {
                        let off = (full_w - w) * ((p - 0.15) / 0.7).clamp(0.0, 1.0);
                        if cx.rtl { x0 + w - full_w + off } else { x0 - off }
                    } else if cx.rtl {
                        x0 + w - full_w
                    } else {
                        x0
                    };
                    let drop = 14.0;
                    ui.clipped([x0, r[1], w, r[3]], |ui| {
                        // The old line leaves downward, the new one comes down from the top.
                        if let Some(old) = &prev_line {
                            let ox = if cx.rtl { x0 + w - ui.measure(old, size, 700).min(w) } else { x0 };
                            ui.label_ltr(old, size, 700, ox, w, cy + drop * slide, Align::Start, tint(1.0 - slide));
                        }
                        ui.karaoke(l, size, 700, lx, cy - drop * (1.0 - slide), tint(slide), *t);
                    });
                    if slide < 1.0 {
                        ui.wake_in(1.0 / 60.0);
                    }
                    if playing {
                        if *t < 1.0 || full_w > w {
                            ui.wake_in(1.0 / 30.0);
                        } else if let Some(n) = next {
                            ui.wake_in(((*n).max(30) as f32) / 1000.0);
                        }
                    }
                }
                if charge.is_some() {
                    end -= BATT_W;
                    battery(ui, ui.at(r, end, BATT_W), cy);
                }
                if unread > 0 {
                    end -= 34.0;
                    let x = ui.at(r, end, 34.0);
                    ui.glyph(glyph::BELL, 12.0, x + 8.0, cy, white);
                    ui.label_ltr(&unread.min(99).to_string(), 11.0, 600, x + 16.0, 18.0, cy, Align::Start, white);
                }
                // Locked, it stays closed: its lock, in the middle under the cursor, is the way to open it again.
                if locked && hover && ui.icon_button([r[0] + r[2] / 2.0 - 12.0, cy - 12.0, 24.0, 24.0], glyph::LOCK, 11.0, white, None) {
                    lock_hit = true;
                }
            } else if g > 0.85 {
                // Header: the two tabs, then battery, lock and Settings at the end.
                let hy = r[1] + 8.0 + 12.0;
                let tabs = [('\u{E80F}', cx.t("settings.tab.widgets")), (glyph::FOLDER, cx.t("widget.shelf.name"))];
                let mut x = PAD;
                for (i, (g, label)) in tabs.into_iter().enumerate() {
                    let w = ui.measure(label, 12.0, 600) + 36.0;
                    let b = [ui.at(r, x, w), hy - 12.0, w, 24.0];
                    let on = tab == i;
                    if on {
                        ui.quad(Quad::new(b[0], b[1], w, 24.0, tint(0.12)).radius(12.0));
                    }
                    ui.glyph(g, 12.0, ui.at(b, 10.0, 12.0) + 6.0, hy, if on { white } else { muted });
                    ui.label(label, 12.0, 600, ui.at(b, 26.0, w - 30.0), w - 30.0, hy, Align::Start, if on { white } else { muted });
                    if ui.clicked(b) {
                        tab_hit = Some(i);
                    }
                    x += w + 4.0;
                }
                let mut end = r[2] - PAD;
                end -= 24.0;
                if ui.icon_button([ui.at(r, end, 24.0), hy - 12.0, 24.0, 24.0], glyph::SETTINGS, 13.0, muted, None) {
                    settings = true;
                }
                end -= 26.0;
                let ink = if locked { white } else { muted };
                if ui.icon_button([ui.at(r, end, 24.0), hy - 12.0, 24.0, 24.0], if locked { glyph::LOCK } else { glyph::UNLOCK }, 12.0, ink, None) {
                    lock_hit = true;
                }
                if charge.is_some() {
                    end -= BATT_W + 4.0;
                    battery(ui, ui.at(r, end, BATT_W), hy);
                }
                let top = r[1] + HEAD_H;
                if tab == 1 {
                    shelf.flyout(ui, [r[0] + PAD, top, r[2] - 2.0 * PAD, slot_h]);
                } else {
                    // Every page side by side, as large as it goes: its large view, else its flyout view (the row grows to
                    // the tallest, up to `SLOT_MAX_H`), else its tile, centred. A page is dragged along the row.
                    let typed = ui.keys();
                    let mut x = PAD;
                    let all = std::iter::once(widget).chain(pages.iter_mut().map(|p| &mut p.1));
                    for (i, w) in all.enumerate() {
                        ui.input.keys = if keys_page == Some(i) { typed.clone() } else { Vec::new() };
                        let sw = slot_ws[i];
                        let s = [ui.at(r, x, sw), top, sw, slot_h];
                        if drag == Some(i) {
                            ui.quad(Quad::new(s[0] - 6.0, s[1], sw + 12.0, slot_h, tint(0.08)).radius(14.0));
                        } else if i > 0 && drag != Some(i - 1) {
                            let sep = ui.at(r, x - GAP / 2.0, 1.0);
                            ui.quad(Quad::new(sep, top + 16.0, 1.0, slot_h - 32.0, tint(0.10)));
                        }
                        if has_large_view(&names[i]) {
                            let big = [s[0], top + ((slot_h - SLOT_H) / 2.0).round(), sw, SLOT_H];
                            if !w.expanded(ui, big) {
                                w.tile(ui, [s[0], top + (slot_h - tile_h) / 2.0, sw, tile_h], spans[i]);
                            }
                        } else if w.flyout_width(cx).is_some() {
                            let h = ui.clipped(s, |ui| w.flyout(ui, [s[0], top, sw, SLOT_MAX_H]));
                            used_h = used_h.max(h);
                        } else {
                            w.tile(ui, [s[0], top + (slot_h - tile_h) / 2.0, sw, tile_h], spans[i]);
                        }
                        slots.push(s);
                        x += sw + GAP;
                    }
                    ui.input.keys.clear();
                }
            }
            // No flyout opens from the notch.
            ui.toggle_flyout = false;
            ui.close_flyout = false;
        });
        self.slots = slots;
        self.keys = keys;
        // The open notch takes the size its pages asked for (next frame).
        let used_h = if g > 0.85 && tab == 0 { used_h.clamp(SLOT_H, SLOT_MAX_H).round() } else { self.slot_h };
        if slot_ws != self.slot_ws || used_h != self.slot_h {
            (self.slot_ws, self.slot_h) = (slot_ws, used_h);
            self.panel.redraw();
        }
        if opening {
            for w in std::iter::once(&mut self.widget).chain(self.pages.iter_mut().map(|p| &mut p.1)) {
                w.opened(&mut frame.acts);
            }
        }
        if let Some(t) = tab_hit.filter(|&t| t != self.tab) {
            self.tab = t;
            if t == 1 {
                self.shelf.opened(&mut frame.acts);
            }
            self.panel.redraw();
        }
        if let Some(a) = ask {
            frame.acts.push(a);
        }
        if lock_hit {
            self.locked = !self.locked;
            self.save_at = Some(Instant::now());
            self.panel.redraw();
        }
        if settings {
            frame.acts.push(crate::widgets::Act::LucentSettings);
        }
        frame.moving |= easing;
        self.sync_keyboard();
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
                want = Some(desk_flyout(widget.as_mut(), ui, r));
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
        self.sync_keyboard();
        frame
    }
}

fn desk_flyout(widget: &mut dyn DockWidget, ui: &mut widgets::ui::Ui, r: [f32; 4]) -> (f32, f32) {
    // The initial 320 px card is only a placeholder. Measure at the final content width.
    let w = widget.flyout_width(ui.cx).unwrap_or(320.0);
    let h = widget.flyout(ui, [r[0] + DESK_PAD, r[1] + DESK_PAD, w, 2000.0]);
    (w + 2.0 * DESK_PAD, (h + 2.0 * DESK_PAD).max(64.0).round())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::Span;

    struct Fixed;
    impl crate::dock::Measure for Fixed {
        fn measure(&mut self, _: &str, _: lucent_render::TextStyle) -> [f32; 2] {
            [49.0, 16.0]
        }
        fn has_icons(&self) -> bool {
            true
        }
    }

    fn with_ui(f: impl FnOnce(&mut widgets::ui::Ui)) {
        let parts = widgets::CxParts {
            settings: &Default::default(),
            theme: &crate::ui::theme::theme("dark", ""),
            size: &crate::ui::theme::size("medium"),
            lang: Lang::En,
            now: chrono::Local::now(),
            card_radius: 14.0,
            icons: &Default::default(),
            pictures: &Default::default(),
        };
        let data = Data::default();
        let cx = parts.cx(&data, "desk-calendar");
        let mut p = crate::ui::paint::Painter::new(1.0, (366.0, 246.0));
        f(&mut widgets::ui::Ui::new(&mut p, &mut Fixed, &mut Default::default(), &mut Vec::new(), &cx, 1.0));
    }

    #[test]
    fn desk_calendar_first_frame_uses_full_width() {
        with_ui(|ui| {
            let mut widget = widgets::make("calendar").unwrap();
            let size = desk_flyout(widget.as_mut(), ui, [23.0, 23.0, 320.0, 200.0]);
            assert_eq!(size.0, 640.0 + 2.0 * DESK_PAD);
            assert_eq!(size, desk_flyout(widget.as_mut(), ui, [23.0, 23.0, size.0, size.1]));
        });
    }

    #[test]
    fn desktop_widgets_draw_on_the_initial_card() {
        for &id in DESK {
            with_ui(|ui| {
                let mut widget = widgets::make(id).unwrap();
                if id == "media-frame" {
                    widget.tile(ui, [23.0, 23.0, DESK_PHOTO.0, DESK_PHOTO.1], Span::Two);
                } else {
                    let (w, h) = desk_flyout(widget.as_mut(), ui, [23.0, 23.0, 320.0, 200.0]);
                    assert!(w.is_finite() && w > 0.0 && h.is_finite() && h >= 64.0, "{id}");
                }
            });
        }
    }

    #[test]
    fn focused_field_narrower_than_caret_is_safe() {
        with_ui(|ui| {
            for w in [-131.0, 0.0, 1.0, 1.5] {
                ui.edit_line([420.0, 0.0, w, 28.0], "", "", Some(&mut Default::default()), 12.5);
            }
        });
    }


    #[test]
    fn the_saved_list_round_trips_and_drops_unknown_widgets() {
        let list = vec![Saved { item: Item { instance: "cpu-1".into(), widget: "cpu".into(), span: Span::One }, pos: (-300, 40), notch: false, desk: false, pages: Vec::new(), locked: false }, Saved { item: Item { instance: "clock-1".into(), widget: "clock".into(), span: Span::One }, pos: (900, 0), notch: true, desk: false, pages: vec![Item { instance: "calendar-1".into(), widget: "calendar".into(), span: Span::Two }], locked: true }, Saved { item: Item { instance: "desk-weather".into(), widget: "weather".into(), span: Span::Two }, pos: (40, 60), notch: false, desk: true, pages: Vec::new(), locked: false }];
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

    #[test]
    fn a_dragged_page_lands_on_the_slot_it_is_over() {
        // Three pages: 320, 220 and 300 wide, 14 px apart.
        let slots = [[14.0, 60.0, 320.0, 150.0], [348.0, 60.0, 220.0, 150.0], [582.0, 60.0, 300.0, 150.0]];
        assert_eq!(slot_at(&slots, 0.0), Some(0));
        assert_eq!(slot_at(&slots, 400.0), Some(1));
        assert_eq!(slot_at(&slots, 2000.0), Some(2));
        assert_eq!(slot_at(&[], 10.0), None);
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
