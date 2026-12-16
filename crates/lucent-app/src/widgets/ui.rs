//! Immediate-mode controls for the widgets: each call paints its part and answers the input that landed on it.
//! Pointer input arrives between frames (`Input`); a click is a press and a release both inside the rect. The one
//! thing kept across frames is which control holds the pointer (a slider being dragged) and scroll offsets.

use std::collections::HashMap;

use lucent_render::{Quad, Rgba};

use super::caret::{self, Caret};
use super::{Act, Cx};
use crate::dock::{Button, Measure};
use crate::ui::menu;
use crate::ui::paint::{Align, Painter};
use crate::ui::theme::{Body, Theme, lighten, rgba, with_alpha};

/// The Lucide icon (`ui::lucide::ICONS`) the 2.x web bar drew where the native bar draws a Segoe Fluent glyph.
pub fn lucide_for(g: char) -> Option<&'static str> {
    use glyph::*;
    const MAP: &[(char, &str)] = &[
        (WIFI, "wifi"), (ETHERNET, "ethernet-port"), (BLUETOOTH, "bluetooth"), (HOTSPOT, "radio-tower"), (MOON, "moon"),
        (SUN, "sun"), (CLOUD, "cloud"), (BOLT, "zap"), (SUNRISE, "sunrise"), (GLOBE, "globe"), (KEYBOARD, "keyboard"),
        (MIC, "mic"), (VOLUME[0], "volume"), (VOLUME[1], "volume-1"), (VOLUME[2], "volume-2"), (VOLUME[3], "volume-2"),
        (MUTE, "volume-x"), (PLAY, "play-fill"), (PAUSE, "pause-fill"), (PREV, "skip-back-fill"), (NEXT, "skip-forward-fill"),
        (MUSIC, "music"), (CALENDAR, "calendar"), (CPU, "cpu"), (RAM, "memory-stick"), (GPU, "gpu"), (TEMP, "thermometer"),
        (GAME, "gamepad-2"), (CODE, "code"), (PASTE, "clipboard"), (NOTE, "sticky-note"), (DESKTOPS, "layout-grid"),
        (DELETE, "trash-2"), (PIN, "pin"), (UNPIN, "pin-off"), (POWER, "power"), (ADD, "plus"), (CLOSE, "x"),
        (REFRESH, "rotate-cw"), (SETTINGS, "settings"), (UP, "chevron-up"), (DOWN, "chevron-down"), (SEARCH, "search"),
        (BATTERY, "battery-full"), (CHARGING, "battery-charging"), (DOC, "file"), (FOLDER, "folder"), (DRIVE, "hard-drive"),
        (USB, "usb"), (HISTORY, "history"), (FLAG, "flag"), (CHECK, "check"), (LIST, "list"), (LAYERS, "layers"),
        (PHOTO, "image"), (PULSE, "activity"), (INBOX, "inbox"), (OPEN, "external-link"), (TIMER, "timer"),
        (LOCK, "lock"), (UNLOCK, "lock-open"),
    ];
    MAP.iter().find(|(c, _)| *c == g).map(|(_, n)| *n)
}

/// `--lb-green / amber / red / purple` (dark themes).
pub const GREEN: Rgba = rgba(0x30, 0xD1, 0x58, 1.0);
pub const AMBER: Rgba = rgba(0xFF, 0xB3, 0x40, 1.0);
pub const RED: Rgba = rgba(0xFF, 0x45, 0x3A, 1.0);
pub const PURPLE: Rgba = rgba(0xBF, 0x5A, 0xF2, 1.0);

/// Segoe Fluent Icons code points used by the widgets (checked against the font's cmap).
pub mod glyph {
    pub const CPU: char = '\u{E950}';
    pub const RAM: char = '\u{E964}';
    pub const GPU: char = '\u{E7F4}';
    pub const TEMP: char = '\u{E9CA}';
    pub const WIFI: char = '\u{E701}';
    pub const ETHERNET: char = '\u{E839}';
    pub const BLUETOOTH: char = '\u{E702}';
    pub const HOTSPOT: char = '\u{E704}';
    pub const MOON: char = '\u{E708}';
    pub const SUN: char = '\u{E706}';
    pub const CLOUD: char = '\u{E753}';
    pub const BOLT: char = '\u{E945}';
    pub const SUNRISE: char = '\u{ED39}';
    pub const GLOBE: char = '\u{E774}';
    pub const KEYBOARD: char = '\u{E765}';
    pub const MIC: char = '\u{E720}';
    pub const VOLUME: [char; 4] = ['\u{E992}', '\u{E993}', '\u{E994}', '\u{E995}'];
    pub const MUTE: char = '\u{E74F}';
    // Filled media glyphs (PlaySolid, PauseSolid, PreviousSolid, NextSolid), like the React lucide `fill="currentColor"` icons.
    pub const PLAY: char = '\u{F5B0}';
    pub const GAME: char = '\u{E7FC}';
    pub const PAUSE: char = '\u{F8AE}';
    pub const PREV: char = '\u{F8AC}';
    pub const NEXT: char = '\u{F8AD}';
    pub const MUSIC: char = '\u{EC4F}';
    pub const CALENDAR: char = '\u{E787}';
    pub const NOTE: char = '\u{E70B}';
    pub const DESKTOPS: char = '\u{E7C4}';
    pub const CODE: char = '\u{E943}';
    pub const PASTE: char = '\u{E77F}';
    pub const DELETE: char = '\u{E74D}';
    pub const PIN: char = '\u{E718}';
    pub const UNPIN: char = '\u{E77A}';
    pub const POWER: char = '\u{E7E8}';
    pub const ADD: char = '\u{E710}';
    pub const CLOSE: char = '\u{E711}';
    pub const REFRESH: char = '\u{E72C}';
    pub const SETTINGS: char = '\u{E713}';
    pub const UP: char = '\u{E70E}';
    pub const DOWN: char = '\u{E70D}';
    pub const SEARCH: char = '\u{E721}';
    pub const BATTERY: char = '\u{E850}';
    pub const CHARGING: char = '\u{EA93}';
    pub const DOC: char = '\u{E8A5}';
    pub const FOLDER: char = '\u{E8B7}';
    pub const DRIVE: char = '\u{EDA2}';
    pub const USB: char = '\u{E88E}';
    pub const HISTORY: char = '\u{E81C}';
    pub const FLAG: char = '\u{E7C1}';
    pub const CHECK: char = '\u{E73E}';
    pub const LIST: char = '\u{E762}';
    pub const LAYERS: char = '\u{E81E}';
    pub const PHOTO: char = '\u{E91B}';
    pub const PULSE: char = '\u{E9D9}';
    pub const INBOX: char = '\u{E8D1}';
    pub const OPEN: char = '\u{E8A7}';
    pub const TIMER: char = '\u{E916}';
    pub const LOCK: char = '\u{E72E}';
    pub const UNLOCK: char = '\u{E785}';
    pub const DOWNLOAD: char = '\u{E896}';
    pub const FIRE: char = '\u{ECAD}';
    pub const BELL: char = '\u{EA8F}';
    pub const BELL_OFF: char = '\u{E7ED}';
    pub const CHEVRON_LEFT: char = '\u{E76B}';
    pub const CHEVRON_RIGHT: char = '\u{E76C}';
    pub const FILTER: char = '\u{E71C}';
    pub const COPY: char = '\u{E8C8}';
    pub const WARNING: char = '\u{E7BA}';
}

/// One key or typed text for the focused widget (search).
#[derive(Clone, Debug, PartialEq)]
pub enum KeyIn {
    Text(String),
    Backspace,
    Enter,
    /// Explicit elevation request, handled only for selected app results.
    AdminEnter,
    Escape,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    Tab,
    /// Shift+Tab.
    BackTab,
    // Text editing (`caret::Caret`): Delete, End, Shift+arrows / Home / End, Ctrl+A, Ctrl+C, Ctrl+X.
    Delete,
    End,
    SelLeft,
    SelRight,
    SelHome,
    SelEnd,
    SelectAll,
    Copy,
    Cut,
    /// Ctrl+arrows, Ctrl+Shift+arrows, Ctrl+Backspace / Ctrl+Delete: by whole words.
    WordLeft,
    WordRight,
    SelWordLeft,
    SelWordRight,
    DeleteWordBack,
    DeleteWordForward,
}

/// Pointer and keyboard since the last frame, plus what controls keep between frames.
/// One thing a screen reader announces: a text or a control (`stop` = its keyboard stop), CSS px in the window.
#[derive(Clone, Debug)]
pub struct A11y {
    pub role: accesskit::Role,
    pub name: String,
    pub rect: [f32; 4],
    pub toggled: Option<bool>,
    pub value: Option<f32>,
    pub stop: Option<usize>,
}

#[derive(Clone, Copy)]
enum Kind {
    Button,
    Switch(bool),
    Slider(f32),
}

#[derive(Default, Debug)]
pub struct Input {
    pub cursor: (f32, f32),
    /// Left button held.
    pub down: bool,
    /// Where the current (or last) press started.
    pub press_at: Option<(f32, f32, Button)>,
    /// A press / release since the last frame.
    pub press: Option<(f32, f32, Button)>,
    pub release: Option<(f32, f32, Button)>,
    /// Wheel lines since the last frame (+ = away from the user).
    pub wheel: f32,
    pub keys: Vec<KeyIn>,
    /// The control holding the pointer (slider drag), by id.
    pub active: Option<u64>,
    /// Scroll offsets by id, CSS px.
    pub scroll: HashMap<u64, f32>,
    /// Switch positions (0 off .. 1 on) and when they were last drawn, keyed by place.
    pub anim: HashMap<u64, (f32, std::time::Instant)>,
    /// Keyboard focus: the n-th clickable control of the frame (Tab / Shift+Tab), how many the last frame had,
    /// Space / Enter on it this frame, and Left / Right on a focused slider (-1 / +1).
    pub kb_focus: Option<usize>,
    pub kb_total: usize,
    pub kb_activate: bool,
    pub kb_step: f32,
}

impl Input {
    pub fn pointer_down(&mut self, b: Button, p: (f32, f32)) {
        self.cursor = p;
        self.press = Some((p.0, p.1, b));
        // The mouse takes over: no focus ring.
        self.kb_focus = None;
        self.press_at = Some((p.0, p.1, b));
        if b == Button::Left {
            self.down = true;
        }
    }

    pub fn pointer_up(&mut self, b: Button, p: (f32, f32)) {
        self.cursor = p;
        self.release = Some((p.0, p.1, b));
        if b == Button::Left {
            self.down = false;
        }
    }

    /// A click or a key this frame: what it changed may already be painted above it, so one more frame is due (nothing
    /// else would draw it until the mouse moves).
    pub fn acted(&self) -> bool {
        self.release.is_some() || self.kb_activate || !self.keys.is_empty()
    }

    pub fn end_frame(&mut self) {
        self.press = None;
        self.release = None;
        self.wheel = 0.0;
        self.keys.clear();
        self.kb_activate = false;
        self.kb_step = 0.0;
        if !self.down {
            self.active = None;
        }
    }
}

/// Width of `text` in CSS px (measured at scale 1: sizing only, the frame measures at the real scale).
pub fn text_w(m: &mut dyn Measure, text: &str, size: f32, weight: u16) -> f32 {
    m.measure(text, lucent_render::TextStyle { size, weight, icons: false })[0]
}

/// uv of the part of a picture (image on `b` of its square layer) that fills `r`, `zoom` times closer, `at` 0..1 across
/// and down of what is left over.
pub fn crop_picture(r: [f32; 4], b: [f32; 4], zoom: f32, at: (f32, f32)) -> [f32; 4] {
    let (_, uv) = fit_picture(r, b, true);
    let (w, h) = ((uv[2] - uv[0]) / zoom, (uv[3] - uv[1]) / zoom);
    let (u, v) = (b[0] + (b[2] - b[0] - w) * at.0, b[1] + (b[3] - b[1] - h) * at.1);
    [u, v, u + w, v + h]
}

/// Rect and uv of a picture whose image covers `b` (u0 v0 u1 v1 of a square layer) drawn in `r`: cropped to fill
/// (`cover`) or shrunk to fit, centred.
pub fn fit_picture(r: [f32; 4], b: [f32; 4], cover: bool) -> ([f32; 4], [f32; 4]) {
    let (bw, bh) = (b[2] - b[0], b[3] - b[1]);
    let (a, t) = (bw / bh.max(1e-6), r[2] / r[3].max(1e-6));
    match (cover, a > t) {
        (true, true) => {
            let w = bh * t;
            let u0 = b[0] + (bw - w) / 2.0;
            (r, [u0, b[1], u0 + w, b[3]])
        }
        (true, false) => {
            let h = bw / t;
            let v0 = b[1] + (bh - h) / 2.0;
            (r, [b[0], v0, b[2], v0 + h])
        }
        (false, true) => {
            let h = r[2] / a;
            ([r[0], r[1] + (r[3] - h) / 2.0, r[2], h], b)
        }
        (false, false) => {
            let w = r[3] * a;
            ([r[0] + (r[2] - w) / 2.0, r[1], w, r[3]], b)
        }
    }
}

pub fn inside(r: [f32; 4], p: (f32, f32)) -> bool {
    p.0 >= r[0] && p.0 < r[0] + r[2] && p.1 >= r[1] && p.1 < r[1] + r[3]
}

/// The live glass behind the open cards.
#[derive(Clone, Copy, Debug, Default)]
pub struct CardGlass {
    /// How much of it shows, 0 (a near-opaque card: no capture yet, or a solid theme) .. 1.
    pub shown: f32,
    /// Smoke over it, 0..1: more on a bright desktop, so the white type holds.
    pub smoke: f32,
}

/// Quads `flyout_card` draws (shadow, body, sheen): `solid` is the body's opacity without glass. Over live glass the card
/// is only a smoke: the renderer draws the glass itself, with its own shadow, rim and sheen.
pub fn flyout_card(p: &mut Painter, t: &Theme, r: [f32; 4], a: f32, solid: f32, glass: CardGlass) {
    let [x, y, w, h] = r;
    let flat = 1.0 - glass.shown;
    p.quad(Quad::new(x, y + 6.0, w, h, [0.0, 0.0, 0.0, t.shadow.max(0.12) * flat]).radius(menu::RADIUS).soft(12.0).opacity(a));
    let fill = [t.menu[0], t.menu[1], t.menu[2], solid * flat + glass.smoke * glass.shown];
    let edge = [t.border[0], t.border[1], t.border[2], t.border[3] * (0.3 + 0.7 * flat)];
    p.quad(Quad::new(x, y, w, h, fill).radius(menu::RADIUS).border(1.0, edge).opacity(a));
    if t.sheen[0] * flat > 0.0 {
        let a = a * flat;
        let white = |v: f32| [1.0, 1.0, 1.0, v];
        p.quad(Quad::new(x, y, w, h, [1.0; 4]).radius(menu::RADIUS).ramp(0.0, [0.0, t.sheen[2], 1.0], [white(t.sheen[0]), white(t.sheen[1]), white(0.0)]).opacity(a));
    }
}

pub struct Ui<'a> {
    kb_n: std::cell::Cell<usize>,
    kb_last: std::cell::Cell<[f32; 4]>,
    kb_rect: std::cell::Cell<Option<[f32; 4]>>,
    a11y: std::cell::RefCell<Vec<A11y>>,
    a11y_name: std::cell::RefCell<String>,
    a11y_kind: std::cell::Cell<Kind>,
    p: &'a mut Painter,
    pub m: &'a mut dyn Measure,
    pub input: &'a mut Input,
    pub acts: &'a mut Vec<Act>,
    pub cx: &'a Cx<'a>,
    /// Fade of everything drawn (flyout in / out).
    pub alpha: f32,
    /// Input is answered (off while a flyout fades).
    pub enabled: bool,
    pub id_base: u64,
    /// This widget's flyout is open (tiles that open different lists from one flyout).
    pub open: bool,
    /// The tile asked to open / close its flyout; the flyout asked to close.
    pub toggle_flyout: bool,
    pub close_flyout: bool,
    /// The card already paints the cover behind (the notch's blurred cover): the media tile draws none of its own.
    pub backdrop_cover: bool,
    /// A control is animating: draw again.
    pub moving: bool,
    /// Draw again after this long (s).
    pub wake: Option<f32>,
    /// App icon keys drawn this frame (loaded on demand, kept fresh in the LRU).
    pub icons: Vec<String>,
    /// Pictures drawn this frame: key and source (empty once loaded).
    pub pictures: Vec<(String, String)>,
}

impl<'a> Ui<'a> {
    pub fn new(p: &'a mut Painter, m: &'a mut dyn Measure, input: &'a mut Input, acts: &'a mut Vec<Act>, cx: &'a Cx<'a>, alpha: f32) -> Ui<'a> {
        Ui { kb_n: Default::default(), kb_last: std::cell::Cell::new([f32::NAN; 4]), kb_rect: Default::default(), a11y: Default::default(), a11y_name: Default::default(), a11y_kind: std::cell::Cell::new(Kind::Button), p, m, input, acts, cx, alpha, enabled: true, id_base: 0, open: false, toggle_flyout: false, close_flyout: false, backdrop_cover: false, moving: false, wake: None, icons: Vec::new(), pictures: Vec::new() }
    }

    pub fn id(&self, n: u64) -> u64 {
        self.id_base + n
    }

    pub fn t(&self) -> &Theme {
        self.cx.theme
    }

    pub fn rtl(&self) -> bool {
        self.cx.rtl
    }

    pub fn act(&mut self, a: Act) {
        self.acts.push(a);
    }

    pub fn wake_in(&mut self, s: f32) {
        self.wake = Some(self.wake.map_or(s, |w| w.min(s)));
    }

    /// X of a box `w` wide placed `off` px from the reading start of `r`.
    pub fn at(&self, r: [f32; 4], off: f32, w: f32) -> f32 {
        if self.rtl() { r[0] + r[2] - off - w } else { r[0] + off }
    }

    // ------------------------------------------------------------------ input

    pub fn hovered(&self, r: [f32; 4]) -> bool {
        self.enabled && inside(r, self.input.cursor)
    }

    /// Counts `r` as the next keyboard stop of the frame (a repeat of the same rect is the same stop): true when
    /// it has the keyboard focus.
    pub fn kb_stop(&self, r: [f32; 4]) -> bool {
        if !self.enabled {
            return false;
        }
        if self.kb_last.get() != r {
            self.kb_last.set(r);
            self.kb_n.set(self.kb_n.get() + 1);
            let (role, toggled, value) = match self.a11y_kind.replace(Kind::Button) {
                Kind::Button => (accesskit::Role::Button, None, None),
                Kind::Switch(on) => (accesskit::Role::Switch, Some(on), None),
                Kind::Slider(v) => (accesskit::Role::Slider, None, Some(v)),
            };
            let name = self.a11y_name.borrow().clone();
            self.a11y.borrow_mut().push(A11y { role, name, rect: r, toggled, value, stop: Some(self.kb_n.get() - 1) });
        }
        let focused = self.input.kb_focus == Some(self.kb_n.get() - 1);
        if focused {
            self.kb_rect.set(Some(r));
        }
        focused
    }

    /// The focused control's rect this frame (for the ring and scrolling it into view).
    pub fn kb_rect(&self) -> Option<[f32; 4]> {
        self.kb_rect.get()
    }

    /// What this frame showed, for the screen reader.
    pub fn take_a11y(&self) -> Vec<A11y> {
        self.a11y.take()
    }

    /// A text the reader announces; it also names the controls drawn after it.
    fn a11y_text(&self, text: &str, x: f32, w: f32, cy: f32, size: f32) {
        let t = text.trim_start_matches(lucent_render::DISPLAY).trim();
        if t.is_empty() {
            return;
        }
        *self.a11y_name.borrow_mut() = t.to_string();
        self.a11y.borrow_mut().push(A11y { role: accesskit::Role::Label, name: t.to_string(), rect: [x, cy - size * 0.7, w, size * 1.4], toggled: None, value: None, stop: None });
    }

    pub fn kb_count(&self) -> usize {
        self.kb_n.get()
    }

    pub fn clicked_with(&self, r: [f32; 4], b: Button) -> bool {
        if b == Button::Left && self.kb_stop(r) && self.input.kb_activate {
            return true;
        }
        self.enabled
            && self.input.release.is_some_and(|(x, y, rb)| rb == b && inside(r, (x, y)))
            && self.input.press_at.is_some_and(|(x, y, pb)| pb == b && inside(r, (x, y)))
    }

    pub fn clicked(&self, r: [f32; 4]) -> bool {
        self.clicked_with(r, Button::Left)
    }

    /// Held down on `r` right now.
    pub fn held(&self, r: [f32; 4]) -> bool {
        self.enabled && self.input.down && self.input.press_at.is_some_and(|(x, y, b)| b == Button::Left && inside(r, (x, y))) && inside(r, self.input.cursor)
    }

    /// Wheel lines over `r` (taken: one control gets them).
    pub fn wheel(&mut self, r: [f32; 4]) -> f32 {
        if self.hovered(r) && self.input.wheel != 0.0 {
            std::mem::take(&mut self.input.wheel)
        } else {
            0.0
        }
    }

    pub fn keys(&mut self) -> Vec<KeyIn> {
        if self.enabled { std::mem::take(&mut self.input.keys) } else { Vec::new() }
    }

    // ------------------------------------------------------------------ paint

    pub fn quad(&mut self, q: Quad) {
        let a = q.shape[3] * self.alpha;
        self.p.quad(q.opacity(a));
    }

    fn fade(&self, c: Rgba) -> Rgba {
        with_alpha(c, self.alpha)
    }

    pub fn measure(&mut self, text: &str, size: f32, weight: u16) -> f32 {
        self.p.measure(self.m, text, size, weight, false)
    }

    /// `text` from `x` (its left edge), centred on `cy`. Returns its width.
    pub fn text(&mut self, text: &str, size: f32, weight: u16, x: f32, cy: f32, color: Rgba) -> f32 {
        let c = self.fade(color);
        self.p.text(self.m, text, size, weight, false, x, cy, false, c)
    }

    /// `text` in `[x, w]`, aligned by reading direction (`Start` = the reading start), ellipsized.
    #[allow(clippy::too_many_arguments)]
    pub fn label(&mut self, text: &str, size: f32, weight: u16, x: f32, w: f32, cy: f32, align: Align, color: Rgba) -> f32 {
        let align = match (align, self.rtl()) {
            (Align::Start, true) => Align::End,
            (Align::End, true) => Align::Start,
            (a, _) => a,
        };
        let c = self.fade(color);
        self.a11y_text(text, x, w, cy, size);
        self.p.label(self.m, text, size, weight, x, w, cy, align, c)
    }

    /// `text` word-wrapped in `[x, w]` from `top`, `line_h` per line, aligned to the reading start. Returns its height.
    #[allow(clippy::too_many_arguments)]
    pub fn wrapped(&mut self, text: &str, size: f32, weight: u16, x: f32, w: f32, top: f32, line_h: f32, color: Rgba) -> f32 {
        let mut lines: Vec<String> = Vec::new();
        for word in text.split_whitespace() {
            match lines.last_mut() {
                Some(l) if self.measure(&format!("{l} {word}"), size, weight) <= w => {
                    l.push(' ');
                    l.push_str(word);
                }
                _ => lines.push(word.to_string()),
            }
        }
        for (i, l) in lines.iter().enumerate() {
            self.label(l, size, weight, x, w, top + line_h * (i as f32 + 0.5), Align::Start, color);
        }
        lines.len() as f32 * line_h
    }

    /// The same, never mirrored (numbers, clocks, transport).
    #[allow(clippy::too_many_arguments)]
    pub fn label_ltr(&mut self, text: &str, size: f32, weight: u16, x: f32, w: f32, cy: f32, align: Align, color: Rgba) -> f32 {
        let c = self.fade(color);
        self.a11y_text(text, x, w, cy, size);
        self.p.label(self.m, text, size, weight, x, w, cy, align, c)
    }

    /// An app icon (`icon_key` of lucent-core) in `r`; a rounded placeholder until it is loaded.
    pub fn app_icon(&mut self, key: &str, r: [f32; 4]) {
        if key.is_empty() {
            return;
        }
        self.icons.push(key.to_string());
        match self.cx.icons.peek(key) {
            Some(layer) => self.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).icon(layer)),
            None => {
                let c = self.t().track;
                self.quad(Quad::new(r[0], r[1], r[2], r[3], c).radius(r[2] * 0.22));
            }
        }
    }

    pub fn native_png_icon(&mut self, key: &str, r: [f32; 4]) -> bool {
        let Some(edge) = crate::ui::icons::png_max_edge(key) else { return false };
        let rect = crate::ui::icons::native_icon_rect(r, edge, self.p.s);
        self.app_icon(key, rect);
        true
    }

    /// The icon layer `key` in `r` if it is loaded (asked of the loader either way). False: draw a stand-in.
    pub fn loaded_icon(&mut self, key: &str, r: [f32; 4]) -> bool {
        self.icons.push(key.to_string());
        let Some(layer) = self.cx.icons.peek(key) else { return false };
        self.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).icon(layer));
        true
    }

    /// A white mask icon (`key`) in `r`, tinted `color`; false until it is loaded.
    pub fn loaded_mask(&mut self, key: &str, r: [f32; 4], color: Rgba) -> bool {
        self.icons.push(key.to_string());
        let Some(layer) = self.cx.icons.peek(key) else { return false };
        let c = self.fade(color);
        self.quad(Quad::new(r[0], r[1], r[2], r[3], c).mask(layer));
        true
    }

    /// The glass music note standing in for a missing cover, centred in `art`.
    pub fn music_note(&mut self, art: [f32; 4], color: Rgba) {
        let s = art[2] * 0.7;
        let (cx, cy) = (art[0] + art[2] / 2.0, art[1] + art[3] / 2.0);
        if !self.loaded_mask("metric:music", [cx - s / 2.0, cy - s / 2.0, s, s], color) {
            self.glyph(glyph::MUSIC, s * 0.7, cx, cy, color);
        }
    }

    /// A picture (`src`: a data URL or an image-frame file) in `r` with corner `radius`: `cover` crops it to fill
    /// the rect, else it is letterboxed inside. False until it is loaded (the caller draws a placeholder).
    pub fn picture(&mut self, key: &str, src: &str, r: [f32; 4], cover: bool, radius: f32) -> bool {
        let Some((layer, b)) = self.cx.pictures.peek(key) else {
            self.pictures.push((key.to_string(), src.to_string()));
            return false;
        };
        self.pictures.push((key.to_string(), String::new()));
        let (rect, uv) = fit_picture(r, b, cover);
        self.quad(Quad::new(rect[0], rect[1], rect[2], rect[3], [0.0; 4]).radius(radius).picture(layer, uv));
        true
    }

    /// A picture always filling `r`: the part `at` (0..1 across and down), `zoom` times closer.
    pub fn picture_part(&mut self, key: &str, src: &str, r: [f32; 4], radius: f32, zoom: f32, at: (f32, f32)) -> bool {
        let Some((layer, b)) = self.cx.pictures.peek(key) else {
            self.pictures.push((key.to_string(), src.to_string()));
            return false;
        };
        self.pictures.push((key.to_string(), String::new()));
        self.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).radius(radius).picture(layer, crop_picture(r, b, zoom, at)));
        true
    }

    /// A picture filling `r`, but never cropped to less than `MIN_SHOWN` of its height (or width): a frame stretched
    /// far wider than the picture shows more of it, centred over its own blurred copy filling the rest.
    pub fn picture_framed(&mut self, key: &str, src: &str, r: [f32; 4], radius: f32) -> bool {
        const MIN_SHOWN: f32 = 0.6;
        let Some((layer, b)) = self.cx.pictures.peek(key) else {
            self.pictures.push((key.to_string(), src.to_string()));
            return false;
        };
        self.pictures.push((key.to_string(), String::new()));
        let a = (b[2] - b[0]) / (b[3] - b[1]).max(1e-6);
        let t = r[2] / r[3].max(1e-6);
        if (a / t).min(t / a) >= MIN_SHOWN {
            let (rect, uv) = fit_picture(r, b, true);
            self.quad(Quad::new(rect[0], rect[1], rect[2], rect[3], [0.0; 4]).radius(radius).picture(layer, uv));
            return true;
        }
        self.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).radius(radius).picture(layer, b).blurred(4.0));
        let inner = if t > a {
            let w = (r[3] * a / MIN_SHOWN).min(r[2]);
            [r[0] + (r[2] - w) / 2.0, r[1], w, r[3]]
        } else {
            let h = (r[2] / a * MIN_SHOWN).min(r[3]);
            [r[0], r[1] + (r[3] - h) / 2.0, r[2], h]
        };
        let (rect, uv) = fit_picture(inner, b, true);
        self.quad(Quad::new(rect[0], rect[1], rect[2], rect[3], [0.0; 4]).radius(radius).picture(layer, uv));
        true
    }

    /// A picture cropped to fill r, blurred lod mip levels down (Liner's cover backdrop).
    pub fn picture_blurred(&mut self, key: &str, src: &str, r: [f32; 4], radius: f32, lod: f32) -> bool {
        let Some((layer, b)) = self.cx.pictures.peek(key) else {
            self.pictures.push((key.to_string(), src.to_string()));
            return false;
        };
        self.pictures.push((key.to_string(), String::new()));
        // The whole cover stretched over the rect (no crop): blurred, every colour of it reaches the edges.
        self.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).radius(radius).picture(layer, b).blurred(lod));
        true
    }

    pub fn glyph(&mut self, g: char, size: f32, cx: f32, cy: f32, color: Rgba) {
        // « Mode Legacy »: the 2.x web bar's Lucide icon in place of the Segoe Fluent glyph (the glyph until it is loaded).
        if self.cx.settings.legacy_mode {
            if let Some(name) = lucide_for(g) {
                let s = size * 1.05;
                if self.loaded_mask(&crate::ui::icons::lucide_key(name), [cx - s / 2.0, cy - s / 2.0, s, s], color) {
                    return;
                }
            }
        }
        let c = self.fade(color);
        self.p.glyph(self.m, g, size, cx, cy, c);
    }

    /// A karaoke line at (`x`, `cy`): the whole `text` dimmed, then its sung share (`fill`, 0..1, from the reading
    /// start) over it in full `color`. Returns its width.
    #[allow(clippy::too_many_arguments)]
    pub fn karaoke(&mut self, text: &str, size: f32, weight: u16, x: f32, cy: f32, color: Rgba, fill: f32) -> f32 {
        let w = self.measure(text, size, weight);
        self.a11y_text(text, x, w, cy, size);
        self.text(text, size, weight, x, cy, [color[0], color[1], color[2], color[3] * 0.38]);
        if fill > 0.0 {
            let fw = w * fill.min(1.0);
            let from = if self.rtl() { x + w - fw } else { x };
            self.clipped([from, cy - size * 1.5, fw, size * 3.0], |ui| ui.text(text, size, weight, x, cy, color));
        }
        w
    }

    pub fn clipped<T>(&mut self, r: [f32; 4], f: impl FnOnce(&mut Ui) -> T) -> T {
        let old = self.p.push_clip(r);
        let out = f(self);
        self.p.pop_clip(old);
        out
    }

    // ------------------------------------------------------------------ controls

    /// The widget's card (`.lb-card`): hover tint when clickable. True on a click.
    pub fn card(&mut self, r: [f32; 4], clickable: bool) -> bool {
        let t = self.t();
        let hover = clickable && self.hovered(r);
        let (card, card_hover, radius) = (t.card, t.card_hover, self.cx.card_radius);
        let fill = if hover { card_hover } else { card };
        if t.body == Body::Live {
            // Inset glass: a 1 px white top lip and a faint hairline ring.
            let lip = (1.5 / r[3].max(1.0)).min(0.5);
            let w = |a: f32| [1.0, 1.0, 1.0, a];
            self.quad(Quad::new(r[0], r[1], r[2], r[3], fill).radius(radius).border(1.0, w(0.05)));
            self.quad(Quad::new(r[0], r[1], r[2], r[3], [1.0; 4]).radius(radius).ramp(0.0, [0.0, lip, 1.0], [w(0.1), w(0.0), w(0.0)]));
        } else {
            self.quad(Quad::new(r[0], r[1], r[2], r[3], fill).radius(radius).border(1.0, t.border));
        }
        clickable && self.clicked(r)
    }

    /// A list row with hover tint (concentric with the flyout). True on a click.
    pub fn row(&mut self, r: [f32; 4]) -> bool {
        let hover = self.hovered(r);
        if hover {
            let c = self.t().card_hover;
            self.quad(Quad::new(r[0], r[1], r[2], r[3], c).radius(8.0));
        }
        self.clicked(r)
    }

    /// A panel inside a flyout (`MonitorBlock`).
    pub fn panel(&mut self, r: [f32; 4]) {
        let c = self.t().card;
        self.quad(Quad::new(r[0], r[1], r[2], r[3], c).radius(8.0));
    }

    pub fn hairline(&mut self, x: f32, y: f32, w: f32) {
        let c = self.t().track;
        self.quad(Quad::new(x, y, w, 1.0, c));
    }

    /// Progress bar, `frac` 0..1 filled from the reading start.
    pub fn progress(&mut self, r: [f32; 4], frac: f32, color: Rgba) {
        let track = self.t().track;
        let f = frac.clamp(0.0, 1.0);
        self.quad(Quad::new(r[0], r[1], r[2], r[3], track).radius(r[3] / 2.0));
        if f > 0.0 {
            let w = (r[2] * f).max(r[3]);
            let x = if self.rtl() { r[0] + r[2] - w } else { r[0] };
            self.quad(Quad::new(x, r[1], w, r[3], color).radius(r[3] / 2.0));
        }
    }

    /// The same, never mirrored (media seek bar).
    pub fn progress_ltr(&mut self, r: [f32; 4], frac: f32, color: Rgba) {
        let track = self.t().track;
        let f = frac.clamp(0.0, 1.0);
        self.quad(Quad::new(r[0], r[1], r[2], r[3], track).radius(r[3] / 2.0));
        if f > 0.0 {
            self.quad(Quad::new(r[0], r[1], (r[2] * f).max(r[3]), r[3], color).radius(r[3] / 2.0));
        }
    }

    /// Switch, 34 x 20 (`x` = its start). True on a click. Same look as `glass_toggle`.
    pub fn toggle(&mut self, x: f32, cy: f32, on: bool) -> bool {
        self.lens_switch([x, cy - crate::widgets::ls(10.0), 34.0, 20.0], on, Self::SILVER_TRACK)
    }

    /// Keyed by a stable `id`: a scrolled row never takes over another row's travel.
    /// The Settings window's larger switch, 46 x 26 (`x` = its start): the 2.x gel (recessed track, emerald fill, white sphere thumb).
    pub fn toggle_large_id(&mut self, id: u64, x: f32, cy: f32, on: bool) -> bool {
        let r = [x, cy - crate::widgets::ls(13.0), 46.0, 26.0];
        let p = self.switch_travel(r, on, Some(id));
        let rad = r[3] / 2.0;
        let mix = |a: f32, b: f32| a + (b - a) * p;
        let gel = |k: f32| [mix(0.0, 0.2 * k), mix(0.0, 0.68 * k), mix(0.0, 0.42 * k), mix(0.3, 1.0)];
        self.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).radius(rad).ramp(0.0, [0.0, 0.5, 1.0], [gel(0.82), gel(1.0), gel(1.12)]).border(1.0, [1.0, 1.0, 1.0, mix(0.14, 0.22)]));
        // Inner shadow along the top edge: the track sits in the card.
        self.quad(Quad::new(r[0] + 2.0, r[1] + 1.0, r[2] - 4.0, 6.0, [0.0, 0.0, 0.0, 0.25]).radius(3.0).soft(2.0));
        let f = if self.rtl() { 1.0 - p } else { p };
        let k = r[3] - 4.0;
        let kx = r[0] + 2.0 + (r[2] - 4.0 - k) * f;
        self.quad(Quad::new(kx, r[1] + 3.5, k, k, [0.0, 0.0, 0.0, 0.35]).radius(k / 2.0).soft(3.0));
        self.quad(Quad::new(kx, r[1] + 2.0, k, k, [0.0; 4]).radius(k / 2.0).ramp(0.0, [0.0, 0.5, 1.0], [[1.0; 4], [0.96, 0.96, 0.97, 1.0], [0.86, 0.87, 0.89, 1.0]]));
        self.a11y_kind.set(Kind::Switch(on));
        self.clicked([r[0] - 4.0, r[1] - 4.0, r[2] + 8.0, r[3] + 8.0])
    }

    /// The Start menu's switch, 36 x 20.
    pub fn glass_toggle(&mut self, x: f32, cy: f32, on: bool) -> bool {
        let track = self.t().track;
        let off = [lighten(track, 0.06), track, lighten(track, -0.05)];
        self.lens_switch([x, cy - crate::widgets::ls(10.0), 36.0, 20.0], on, off)
    }

    /// A switch's eased travel 0..1 (~0.2 s), keyed by `id`, else by its place.
    fn switch_travel(&mut self, r: [f32; 4], on: bool, id: Option<u64>) -> f32 {
        // Keyed by place: a scrolled switch gets a new key and simply starts at rest.
        let key = self.id_base ^ id.unwrap_or_else(|| ((r[0].round() as i64 as u64) << 32) ^ (r[1].round() as i64 as u64)) ^ 0x5717_c400;
        let target = if on { 1.0 } else { 0.0 };
        let now = std::time::Instant::now();
        let mut p = match self.input.anim.get(&key) {
            Some(&(v, at)) if !crate::motion::reduced() => v + (target - v) * (1.0 - (-now.duration_since(at).as_secs_f32().min(0.1) * 14.0).exp()),
            _ => target,
        };
        if (p - target).abs() < 0.004 {
            p = target;
        } else {
            self.moving = true;
        }
        // Bounded: scrolling makes new keys; a cleared switch just starts at rest.
        if self.input.anim.len() > 256 {
            self.input.anim.clear();
        }
        self.input.anim.insert(key, (p, now));
        p
    }

    const SILVER_TRACK: [Rgba; 3] = [[0.93, 0.94, 0.96, 0.96], [0.84, 0.85, 0.88, 0.95], [0.76, 0.77, 0.81, 0.95]];

    /// Every switch: a smoky glass pill and a clear glass lens, taller than the pill, that slides over it and lights
    /// a glowing core when on (accent underglow beneath). The lens eases across in ~0.2 s.
    fn lens_switch(&mut self, r: [f32; 4], on: bool, off: [Rgba; 3]) -> bool {
        let p = self.switch_travel(r, on, None);
        let mix = |a: [f32; 4], b: [f32; 4]| [a[0] + (b[0] - a[0]) * p, a[1] + (b[1] - a[1]) * p, a[2] + (b[2] - a[2]) * p, a[3] + (b[3] - a[3]) * p];
        let rad = r[3] / 2.0;
        // On = the accent colour (any hue picked in Settings), shaded from lit top to deep bottom.
        let a = self.t().accent;
        let shade = |k: f32, alpha: f32| [a[0] * k, a[1] * k, a[2] * k, alpha];
        if p > 0.0 {
            self.quad(Quad::new(r[0] + 3.0, r[1] + 7.0, r[2] - 6.0, r[3], with_alpha(a, 0.45 * p)).radius(rad).soft(7.0));
        }
        // Soft shadow under the whole switch.
        self.quad(Quad::new(r[0] + 2.0, r[1] + 5.0, r[2] - 4.0, r[3], [0.0, 0.0, 0.0, 0.32]).radius(rad).soft(6.0));
        // The track follows its resting colours before blending into the accent.
        let top = mix(off[0], shade(1.0, 0.96));
        let mid = mix(off[1], shade(0.78, 0.96));
        let bot = mix(off[2], shade(0.58, 0.96));
        self.quad(
            Quad::new(r[0], r[1], r[2], r[3], [0.0; 4])
                .radius(rad)
                .ramp(0.0, [0.0, 0.5, 1.0], [top, mid, bot])
                .border_ramp(1.0, [[1.0, 1.0, 1.0, 0.55 - 0.4 * p], [1.0, 1.0, 1.0, 0.08], [0.0, 0.0, 0.0, 0.18]]),
        );
        // Travel 0..1 toward the reading end.
        let f = if self.rtl() { 1.0 - p } else { p };
        let k = r[3] - 4.0;
        let kx = r[0] + 2.0 + (r[2] - 4.0 - k) * f;
        let (cx, cy) = (kx + k / 2.0, r[1] + rad);
        // Inner knob: a solid disc that holds the light (pale off, dark on).
        let knob = [mix([1.0, 1.0, 1.0, 0.98], shade(0.62, 1.0)), mix([0.9, 0.91, 0.93, 0.98], shade(0.45, 1.0)), mix([0.82, 0.83, 0.86, 0.98], shade(0.32, 1.0))];
        self.quad(Quad::new(kx, r[1] + 2.0, k, k, [0.0; 4]).radius(k / 2.0).ramp(0.0, [0.0, 0.5, 1.0], knob));
        // The glowing core: a halo, then a bright dot.
        self.quad(Quad::new(cx - 6.0, cy - crate::widgets::ls(6.0), 12.0, 12.0, [1.0, 1.0, 1.0, 0.55]).radius(6.0).soft(4.0));
        self.quad(Quad::new(cx - 3.0, cy - crate::widgets::ls(3.0), 6.0, 6.0, [0.98, 0.98, 1.0, 1.0]).radius(3.0));
        // The lens: clear glass ~1.5x the pill's height over the knob; mid-travel it stretches like a moving drop.
        let stretch = (std::f32::consts::PI * p).sin();
        let lh = r[3] * 1.5 - 2.0 * stretch;
        let lw = r[3] * 1.3 + 10.0 * stretch;
        let lx = cx - lw / 2.0;
        let ly = cy - lh / 2.0;
        self.quad(Quad::new(lx + 1.0, ly + 3.0, lw - 2.0, lh - 1.0, [0.0, 0.0, 0.0, 0.16]).radius(lw.min(lh) / 2.0).soft(5.0));
        self.quad(
            Quad::new(lx, ly, lw, lh, [0.0; 4])
                .radius(lw.min(lh) / 2.0)
                .ramp(0.0, [0.0, 0.5, 1.0], [[1.0, 1.0, 1.0, 0.16], [1.0, 1.0, 1.0, 0.03], [1.0, 1.0, 1.0, 0.1]])
                // Bright top rim, faint sides, a cool / warm prism along the bottom edge.
                .border_ramp(1.2, [[1.0, 1.0, 1.0, 0.9], [0.85, 0.92, 1.0, 0.28], [1.0, 0.9, 0.82, 0.6]]),
        );
        self.quad(Quad::new(lx + lw * 0.22, ly + 2.5, lw * 0.56, 4.0, [1.0, 1.0, 1.0, 0.55]).radius(2.0).soft(1.5));
        self.quad(Quad::new(lx + lw * 0.3, ly + lh - 5.0, lw * 0.4, 2.5, [1.0, 1.0, 1.0, 0.3]).radius(1.25).soft(1.5));
        self.a11y_kind.set(Kind::Switch(on));
        self.clicked([r[0] - 4.0, ly, r[2] + 8.0, lh])
    }

    /// Horizontal slider, `value` 0..1. While dragged (or clicked, or wheeled by `step`), returns the new value.
    /// Right to left (`flip`), the value grows toward the left: `(right - cursor) / width`.
    pub fn slider(&mut self, n: u64, r: [f32; 4], value: f32, color: Rgba, flip: bool, step: f32) -> Option<f32> {
        let id = self.id(n);
        let hit = [r[0] - 6.0, r[1] - 8.0, r[2] + 12.0, r[3] + 16.0];
        if self.enabled && self.input.press.is_some_and(|(x, y, b)| b == Button::Left && inside(hit, (x, y))) {
            self.input.active = Some(id);
        }
        let mut out = None;
        if self.input.active == Some(id) {
            let x = self.input.cursor.0;
            let v = if flip { (r[0] + r[2] - x) / r[2] } else { (x - r[0]) / r[2] };
            out = Some(v.clamp(0.0, 1.0));
        }
        let wheel = self.wheel(hit);
        if wheel != 0.0 && out.is_none() {
            out = Some((value + wheel.signum() * step).clamp(0.0, 1.0));
        }
        self.a11y_kind.set(Kind::Slider(value));
        // Focused with the keyboard: Left / Right move it a step.
        if self.kb_stop(hit) && self.input.kb_step != 0.0 && out.is_none() {
            let k = if flip { -self.input.kb_step } else { self.input.kb_step };
            out = Some((value + k * step.max(0.01)).clamp(0.0, 1.0));
        }
        let v = out.unwrap_or(value).clamp(0.0, 1.0);
        let track = self.t().track;
        let cy = r[1] + r[3] / 2.0;
        self.quad(Quad::new(r[0], r[1], r[2], r[3], track).radius(r[3] / 2.0));
        let fw = r[2] * v;
        let fx = if flip { r[0] + r[2] - fw } else { r[0] };
        if fw > 0.5 {
            self.quad(Quad::new(fx, r[1], fw, r[3], color).radius(r[3] / 2.0));
        }
        let kx = if flip { r[0] + r[2] - fw } else { r[0] + fw };
        let k = 14.0;
        self.quad(Quad::new(kx - k / 2.0, cy - k / 2.0 + 1.0, k, k, [0.0, 0.0, 0.0, 0.3]).radius(k / 2.0).soft(3.0));
        self.quad(Quad::new(kx - k / 2.0, cy - k / 2.0, k, k, self.t().text).radius(k / 2.0));
        out.filter(|o| (o - value).abs() > 1e-4)
    }

    /// The media transport colour, with an accent override when « accent_controls » is on.
    pub fn media_ink(&self, foreground: Rgba) -> Rgba {
        if self.cx.settings.accent_controls { self.t().accent } else { foreground }
    }

    /// A round icon button (`lb-icon-btn`). True on a click.
    pub fn icon_button(&mut self, r: [f32; 4], g: char, size: f32, color: Rgba, filled: Option<Rgba>) -> bool {
        let hover = self.hovered(r);
        let pressed = self.held(r);
        match filled {
            Some(f) => self.quad(Quad::new(r[0], r[1], r[2], r[3], f).radius(r[3].min(r[2]) / 2.0).scaled(if pressed { 0.92 } else { 1.0 })),
            // No disc behind a plain button: the icon itself lights up (fully opaque, a touch larger).
            None => {}
        }
        let (size, color) = match (filled, hover) {
            (None, true) => (size * if pressed { 1.0 } else { 1.14 }, [color[0], color[1], color[2], 1.0]),
            _ => (size, color),
        };
        self.glyph(g, size, r[0] + r[2] / 2.0, r[1] + r[3] / 2.0, color);
        self.clicked(r)
    }

    /// A text button (`ClearRamButton`): small pill. True on a click.
    pub fn pill_button(&mut self, x: f32, cy: f32, text: &str, size: f32, from_end: bool) -> ([f32; 4], bool) {
        let w = self.measure(text, size, 600) + 16.0;
        let h = size + 9.0;
        let x0 = if from_end { x - w } else { x };
        let r = [x0, cy - h / 2.0, w, h];
        let hover = self.hovered(r);
        let (track, hover_c, text_c) = (self.t().track, self.t().card_hover, self.t().text);
        self.quad(Quad::new(r[0], r[1], r[2], r[3], if hover { hover_c } else { track }).radius(6.0));
        self.text(text, size, 600, x0 + 8.0, cy, text_c);
        (r, self.clicked(r))
    }

    /// `Sparkline`: an area chart (the newest sample at the right, never mirrored: time runs left to right like the
    /// WebView's SVG), straight segments from sample to sample as a 1.5 px line, and a fill under it fading to nothing.
    pub fn spark(&mut self, r: [f32; 4], values: &[f32], max: Option<f32>, color: Rgba) {
        if values.len() < 2 {
            return;
        }
        let hi = max.unwrap_or_else(|| values.iter().copied().fold(1e-9, f32::max));
        let lo = if max.is_some() { 0.0 } else { values.iter().copied().fold(0.0, f32::min) };
        let span = if hi - lo > 0.0 { hi - lo } else { 1.0 };
        let step = r[2] / (values.len() - 1) as f32;
        let pts: Vec<(f32, f32)> = values.iter().enumerate().map(|(i, v)| (r[0] + i as f32 * step, r[1] + r[3] - 1.0 - ((v - lo) / span).clamp(0.0, 1.0) * (r[3] - 2.0))).collect();
        let top = with_alpha(color, 0.35);
        let ramp = [top, with_alpha(color, 0.17), with_alpha(color, 0.0)];
        // Quads have no slant: the fill is 1 px columns, each as tall as the line above it.
        let last = (values.len() - 1) as f32;
        let mut x = r[0];
        while x < r[0] + r[2] {
            let f = ((x + 0.5 - r[0]) / step).clamp(0.0, last - 1e-4);
            let (k, t) = (f.floor() as usize, f.fract());
            let y = pts[k].1 + (pts[k + 1].1 - pts[k].1) * t;
            let w = (r[0] + r[2] - x).min(1.0);
            self.quad(Quad::new(x, y, w, r[1] + r[3] - y, top).ramp(0.0, [0.0, 0.5, 1.0], ramp));
            x += 1.0;
        }
        super::brand::polyline(self, &pts, 1.5, color);
    }

    /// A vertical list in `r` scrolled by the wheel: `f` gets the scroll offset and paints rows from `r[1] - offset`;
    /// `content_h` = the height of all rows.
    pub fn scroll<T>(&mut self, n: u64, r: [f32; 4], content_h: f32, f: impl FnOnce(&mut Ui, f32) -> T) -> T {
        let id = self.id(n);
        let max = (content_h - r[3]).max(0.0);
        let wheel = self.wheel(r);
        // The wheel moves a target; the list glides to it, redrawn every frame (smooth, at the cost of more frames).
        let fresh = !self.input.scroll.contains_key(&id);
        let target = self.input.scroll.entry(id).or_insert(0.0);
        *target = (*target - wheel * 60.0).clamp(0.0, max);
        let target = *target;
        let key = id ^ 0x5c40_11ed;
        let now = std::time::Instant::now();
        let mut off = match self.input.anim.get(&key) {
            Some(&(v, at)) if !fresh && !crate::motion::reduced() => v + (target - v) * (1.0 - (-now.duration_since(at).as_secs_f32().min(0.1) * 16.0).exp()),
            _ => target,
        };
        if (off - target).abs() < 0.3 {
            off = target;
        } else {
            self.moving = true;
        }
        let off = off.clamp(0.0, max);
        self.input.anim.insert(key, (off, now));
        let before = self.kb_rect.get();
        self.kb_rect.set(None);
        let out = self.clipped(r, |ui| f(ui, off));
        // The keyboard focus moved to a row out of view: scroll it in.
        if let Some(k) = self.kb_rect.get() {
            let shift = if k[1] < r[1] { k[1] - r[1] - 8.0 } else if k[1] + k[3] > r[1] + r[3] { k[1] + k[3] - r[1] - r[3] + 8.0 } else { 0.0 };
            if shift != 0.0 && self.input.kb_focus.is_some() {
                if let Some(t) = self.input.scroll.get_mut(&id) {
                    *t = (*t + shift).clamp(0.0, max);
                    self.moving = true;
                }
            }
        } else {
            self.kb_rect.set(before);
        }
        if max > 0.0 {
            // Thin scroll thumb at the reading end.
            let th = (r[3] * r[3] / content_h).max(16.0);
            let ty = r[1] + (r[3] - th) * off / max;
            let x = if self.rtl() { r[0] + 1.0 } else { r[0] + r[2] - 3.0 };
            let c = self.t().track;
            self.quad(Quad::new(x, ty, 2.0, th, c).radius(1.0));
        }
        out
    }

    /// Scroll list `n` to `offset` (clamped to the valid range on its next paint).
    pub fn scroll_to(&mut self, n: u64, offset: f32) {
        let id = self.id(n);
        self.input.scroll.insert(id, offset);
        self.moving = true;
    }

    /// A one-line text field showing `text` (or the placeholder); `caret` = focused, with its caret and selection.
    pub fn text_field(&mut self, r: [f32; 4], text: &str, placeholder: &str, caret: Option<&mut Caret>, size: f32) {
        let t = self.t();
        let (track, accent) = (t.track, t.accent);
        self.quad(Quad::new(r[0], r[1], r[2], r[3], track).radius(10.0).border(1.0, if caret.is_some() { with_alpha(accent, 0.8) } else { [0.0; 4] }));
        let pad = 12.0;
        self.edit_line([r[0] + pad, r[1], r[2] - 2.0 * pad, r[3]], text, placeholder, caret, size);
    }

    /// The text of a field in `r` (no frame): placeholder when empty; with a `caret`, the selection, the caret, the
    /// text scrolled to keep the caret in view, and a press placing the caret (a drag selects).
    pub fn edit_line(&mut self, r: [f32; 4], text: &str, placeholder: &str, caret: Option<&mut Caret>, size: f32) {
        // During layout a field can be narrower than its caret, reversing the clamp bounds.
        const CARET_WIDTH: f32 = 1.5;
        if !r[2].is_finite() || r[2] < CARET_WIDTH {
            return;
        }
        let t = self.t();
        let (text_c, faint, accent) = (t.text, t.faint, t.accent);
        let cy = r[1] + r[3] / 2.0;
        let Some(caret) = caret else {
            let (s, c) = if text.is_empty() { (placeholder, faint) } else { (text, text_c) };
            self.label(s, size, 400, r[0], r[2], cy, Align::Start, c);
            return;
        };
        caret.sync(text);
        let n = text.chars().count();
        let rtl_text = if text.is_empty() { self.rtl() } else { caret::is_rtl(text) };
        let full = self.measure(text, size, 400);
        // Distance of char `i` from the text's start edge. shortcut: logical prefixes, exact for text of one
        // direction; a line mixing Arabic and Latin places the caret by its logical order.
        let off = |ui: &mut Ui, i: usize| if i == 0 { 0.0 } else { ui.measure(&text[..caret::byte(text, i)], size, 400) };
        // The text's left edge on screen; a line longer than the field scrolls to keep the caret in view.
        let left = |ui: &mut Ui, at: usize| {
            if full <= r[2] {
                return if ui.rtl() { r[0] + r[2] - full } else { r[0] };
            }
            let scroll = (off(ui, at) - r[2] + 2.0).max(0.0);
            if rtl_text { r[0] + r[2] + scroll - full } else { r[0] - scroll }
        };
        let x_of = |ui: &mut Ui, l: f32, i: usize| if rtl_text { l + full - off(ui, i) } else { l + off(ui, i) };
        // Pointer: a press in the field places the caret, holding it down drags the selection's end.
        let press = self.input.press.filter(|&(x, y, b)| self.enabled && b == Button::Left && inside(r, (x, y)));
        // A drag goes on past the field's ends.
        let drag = press.is_none() && self.enabled && self.input.down && self.input.press_at.is_some_and(|(x, y, b)| b == Button::Left && inside(r, (x, y)));
        if let Some(px) = press.map(|p| p.0).or(drag.then_some(self.input.cursor.0)) {
            let l = left(self, caret.at);
            let target = if rtl_text { l + full - px } else { px - l };
            // The first char whose prefix reaches the pointer, or the one before when it is nearer (widths grow
            // with the prefix: binary search, a few measures per press).
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let mid = (lo + hi) / 2;
                if off(self, mid) < target { lo = mid + 1 } else { hi = mid }
            }
            if lo > 0 && target - off(self, lo - 1) < off(self, lo) - target {
                lo -= 1;
            }
            caret.point(lo, drag);
        }
        let l = left(self, caret.at);
        let h = (size * 1.3).min(r[3]);
        self.clipped(r, |ui| {
            if let Some((a, b)) = caret.selection() {
                let (xa, xb) = (x_of(ui, l, a), x_of(ui, l, b));
                ui.quad(Quad::new(xa.min(xb), cy - h / 2.0, (xa - xb).abs(), h, with_alpha(accent, 0.35)).radius(2.0));
            }
            if text.is_empty() {
                ui.label(placeholder, size, 400, r[0], r[2], cy, Align::Start, faint);
            } else {
                ui.text(text, size, 400, l, cy, text_c);
            }
            let x = caret_x(x_of(ui, l, caret.at), r[0], r[2]);
            ui.quad(Quad::new(x, cy - size * 0.6, 1.5, size * 1.2, accent));
        });
    }
}

/// A caret kept inside its field. Not `clamp`: a card's first frame can be too narrow for its view, the field's width
/// is then negative, and `clamp` panics on it.
pub fn caret_x(x: f32, left: f32, width: f32) -> f32 {
    x.min(left + width - 1.5).max(left)
}

#[cfg(test)]
mod caret_bounds {
    #[test]
    fn a_field_with_no_room_keeps_its_caret_at_the_start() {
        assert_eq!(super::caret_x(405.0, 405.0, -116.0), 405.0);
        assert_eq!(super::caret_x(50.0, 10.0, 100.0), 50.0);
        assert_eq!(super::caret_x(500.0, 10.0, 100.0), 108.5);
        assert_eq!(super::caret_x(0.0, 10.0, 100.0), 10.0);
    }
}

#[cfg(test)]
mod legacy_icons {
    #[test]
    fn every_legacy_glyph_has_its_lucide_icon() {
        for g in (0xE700u32..0xF900).filter_map(char::from_u32) {
            if let Some(name) = super::lucide_for(g) {
                assert!(crate::ui::lucide::ICONS.iter().any(|(n, _)| *n == name), "{name} is not in ui::lucide");
                assert!(crate::ui::icons::lucide_mips(name).is_some(), "{name} does not rasterize");
            }
        }
    }
}
