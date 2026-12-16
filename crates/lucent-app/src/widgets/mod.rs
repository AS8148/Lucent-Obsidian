//! The dock's widgets (src/widgets in the WebView app), drawn natively.
//!
//! * `Item` / `layout`: the stored strip (`kv.layout`, the same JSON as the Tauri app) and its spans.
//! * `DockWidget`: one widget kind. Immediate mode: each frame it paints its tile (and its flyout when open) through
//!   a `Ui`, which also answers the pointer, wheel and keyboard for the rects it draws; side effects come back as
//!   `Act`s that main.rs runs on worker threads through lucent-core.
//! * `Widgets`: the instances on one dock, the shared `Input`, the open flyout and its placement.
//!
//! Nothing here polls or animates on its own: a widget's tile changes only when its data arrives (core events and
//! the demand-driven poller, see `Need`), when it says so through `tick`, or under the pointer.

pub mod act;
pub mod answer;
pub mod say;
pub mod games;
pub mod caret;
pub mod data;
pub mod format;
pub mod ui;

mod activity;
pub mod ai;
pub(crate) mod audio;
pub mod brand;
mod calendar;
mod clipboard;
mod clock;
mod day;
mod dev;
pub mod devices;
mod folder;
pub(crate) mod media;
pub use media::{frame_file, frame_ratio, frame_with_ratio, FRAME_MAX_RATIO};
mod notifications;
pub mod prayer;
mod provider;
mod revenue;
mod search;
mod social;
mod start;
pub(crate) use start::has_location;
pub mod system;
pub(crate) mod tray;
mod utility;
mod weather;
mod workspace;

use lucent_core::i18n::Lang;
use lucent_core::storage::settings::Settings;
use serde::Deserialize;

pub use act::Act;
pub use data::Data;
use ui::{Input, Ui};

use crate::dock::Measure;
use crate::ui::theme::{Size, Theme};

/// Width of a widget tile, in grid units (`WidgetCard` / `spanCss`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    /// Sized by its content (hidden-icons chevron, USB, image frame).
    Auto,
    One,
    Two,
    Three,
}

impl Span {
    fn parse(s: &str) -> Option<Span> {
        Some(match s {
            "auto" => Span::Auto,
            "1x1" => Span::One,
            "2x1" => Span::Two,
            "3x1" => Span::Three,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Span::Auto => "auto",
            Span::One => "1x1",
            Span::Two => "2x1",
            Span::Three => "3x1",
        }
    }

    pub fn units(self) -> f32 {
        match self {
            Span::Auto => 0.0,
            Span::One => 1.0,
            Span::Two => 2.0,
            Span::Three => 3.0,
        }
    }
}

/// Widest tile on a left / right bar (CSS px).
pub const SIDE_TILE: f32 = 56.0;

/// The size a widget shows: its own, or one tile on a side bar.
fn span_on(span: Span, side: bool) -> Span {
    if side && matches!(span, Span::Two | Span::Three) { Span::One } else { span }
}

/// `--lb-unit` of each size preset (ThemeEngine `SIZES`).
static LINE_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);

fn set_line_scale(k: f32) {
    LINE_SCALE.store(k.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// A vertical offset written for the medium bar (font 13), scaled to the bar being painted.
pub fn ls(d: f32) -> f32 {
    d * f32::from_bits(LINE_SCALE.load(std::sync::atomic::Ordering::Relaxed))
}

pub fn unit(size: &Size) -> f32 {
    let h = size.height - size.extra;
    match h as u32 {
        34 => 76.0,
        40 => 86.0,
        48 => 100.0,
        58 => 116.0,
        // A dragged scale: the presets' line.
        _ => 16.0 + 1.75 * h,
    }
}

/// `calc(var(--lb-unit) * n + var(--lb-gap) * (n - 1))`.
pub fn span_width(size: &Size, span: Span) -> f32 {
    let n = span.units();
    if n == 0.0 { 0.0 } else { unit(size) * n + size.gap * (n - 1.0) }
}

/// Tile height (`calc(var(--lb-height) - 2 * var(--lb-padding))`).
pub fn tile_height(size: &Size) -> f32 {
    size.height - 2.0 * size.padding
}

/// Card corner radius: concentric with the capsule (`concentric(radius, padding)` = max(8, r − p − 1)).
pub fn card_radius(dock_radius: f32, size: &Size) -> f32 {
    (dock_radius - size.padding - 1.0).max(8.0)
}

/// One entry of the stored layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub instance: String,
    pub widget: String,
    pub span: Span,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredItem {
    instance_id: String,
    widget_id: String,
    span: String,
}

/// `DEFAULT_LAYOUT` of WidgetRegistry.ts.
const DEFAULT_LAYOUT: &[(&str, &str, &str)] = &[
    ("apps-default", "apps", "auto"),
    ("search-default", "search", "2x1"),
    ("media-default", "media", "2x1"),
    ("claude-default", "claude", "2x1"),
    ("calendar-default", "calendar", "2x1"),
    ("cpu-default", "cpu", "1x1"),
    ("weather-default", "weather", "2x1"),
    ("volume-default", "volume", "1x1"),
    ("hidden-tray-default", "hidden-tray", "auto"),
    ("clock-default", "clock", "1x1"),
];

/// Widgets whose only size is `auto`.
const AUTO_ONLY: &[&str] = &["apps", "media-frame", "hidden-tray", "usb", "folder"];

/// Widgets whose trailing edge drags their width smoothly (stored as `ratio` in their note `<widget>:<instance>`).
pub const FREE_WIDTH: &[&str] = &["media-frame", "folder"];

/// Width in tile heights of a free-width widget, from its note id.
pub fn note_ratio(data: &Data, id: &str) -> f32 {
    match id.split_once(':') {
        Some(("folder", _)) => folder::ratio(data.get(&format!("note:{id}")).as_str().unwrap_or_default()),
        Some((_, inst)) => frame_ratio(data, inst),
        None => 1.0,
    }
}

/// Its note with the width replaced (clamped to what that widget allows).
pub fn note_with_ratio(data: &Data, id: &str, ratio: f32) -> String {
    match id.split_once(':') {
        Some(("folder", _)) => folder::with_ratio(data.get(&format!("note:{id}")).as_str().unwrap_or_default(), ratio),
        Some((_, inst)) => frame_with_ratio(data, inst, ratio),
        None => String::new(),
    }
}

/// Every widget id of the registry, with its default span (`apps` is the dock's own app strip).
pub const KNOWN: &[(&str, &str)] = &[
    ("apps", "auto"), ("claude", "2x1"), ("chatgpt", "2x1"), ("gemini", "2x1"), ("antigravity", "2x1"), ("grok", "2x1"), ("deepseek", "2x1"), ("glm", "2x1"),
    ("media-frame", "auto"), ("media", "2x1"), ("screen-time", "2x1"), ("calendar", "2x1"), ("pomodoro", "2x1"), ("todos", "2x1"),
    ("day-timeline", "3x1"), ("clipboard", "2x1"), ("notes", "1x1"), ("stripe", "3x1"), ("polar", "2x1"), ("dodo", "2x1"),
    ("datafast", "2x1"), ("gmail", "2x1"), ("x", "1x1"), ("youtube", "1x1"), ("instagram", "1x1"), ("tiktok", "1x1"),
    ("github", "3x1"), ("leetcode", "2x1"), ("api-counter", "1x1"), ("quick-toggles", "2x1"), ("cpu", "1x1"), ("ram", "1x1"),
    ("mic", "2x1"), ("top-cpu", "2x1"), ("top-ram", "2x1"), ("gpu", "1x1"), ("cpu-temp", "1x1"), ("network", "2x1"),
    ("battery", "1x1"), ("device-battery", "2x1"), ("storage", "1x1"), ("hidden-tray", "auto"), ("usb", "auto"), ("brightness", "1x1"), ("volume", "1x1"),
    ("keyboard", "1x1"), ("clock", "1x1"), ("search", "2x1"), ("world-clocks", "3x1"), ("weather", "2x1"), ("prayer", "2x1"),
    ("recent", "2x1"), ("sun", "2x1"), ("folders", "2x1"), ("stopwatch", "1x1"), ("desktops", "2x1"), ("shelf", "1x1"), ("folder", "auto"), ("games", "2x1"), ("launcher", "1x1"), ("notifications", "1x1"), ("links", "1x1"), ("wifi", "1x1"), ("desk-widgets", "1x1"),
];

/// The stored layout (`kv.layout`, JSON) as `sanitizeLayout` reads it: unknown widgets and repeated instances
/// dropped, invalid spans replaced by the default, missing / unreadable -> `DEFAULT_LAYOUT`; then the modules turned
/// off in Settings (`disabledModules`) are left out, as the dock does (the stored layout keeps them).
pub fn layout(json: Option<&str>, disabled: &[String]) -> Vec<Item> {
    let stored: Option<Vec<StoredItem>> = json.and_then(|j| serde_json::from_str(j).ok());
    let raw: Vec<(String, String, String)> = match stored {
        Some(items) => items.into_iter().map(|i| (i.instance_id, i.widget_id, i.span)).collect(),
        None => DEFAULT_LAYOUT.iter().map(|&(a, b, c)| (a.into(), b.into(), c.into())).collect(),
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (instance, widget, span) in raw {
        let Some(&(_, default)) = KNOWN.iter().find(|(id, _)| *id == widget) else { continue };
        if instance.is_empty() || !seen.insert(instance.clone()) || disabled.contains(&widget) {
            continue;
        }
        let auto = AUTO_ONLY.contains(&widget.as_str());
        let span = match Span::parse(&span) {
            Some(Span::Auto) if auto => Span::Auto,
            Some(s) if !auto && s != Span::Auto => s,
            _ => Span::parse(default).unwrap_or(Span::One),
        };
        out.push(Item { instance, widget, span });
    }
    out
}

/// `kv.layout` as the Tauri app stores it: `[{ instanceId, widgetId, span }]`.
pub fn layout_json(items: &[Item]) -> String {
    let v: Vec<serde_json::Value> = items.iter().map(|i| serde_json::json!({ "instanceId": i.instance, "widgetId": i.widget, "span": i.span.as_str() })).collect();
    serde_json::Value::Array(v).to_string()
}

/// Data a widget reads beyond the core's push events: what main.rs starts or polls while it is on the dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Need {
    /// `telemetry:sample` (1 Hz while shown, parked otherwise).
    Telemetry,
    Audio,
    /// The per-app mixer (only while the volume flyout is open).
    Mixer,
    Media,
    Clipboard,
    /// The HTTPS providers (weather, prayer, calendar, AI usage, socials…).
    Providers,
    Usb,
    Brightness,
    Mic,
    TopProcesses,
    /// System monitor flyout snapshot.
    Details,
    Desktops,
    ScreenTime,
    /// The launcher index (search).
    AppIndex,
    Tray,
    /// Hidden icons kept on the bar: the same list, read rarely.
    TrayPinned,
    /// Windows' notification center.
    Notifications,
    Recent,
    KeyboardLayouts,
    Wifi,
    Bluetooth,
    /// Peripheral batteries (Bluetooth + Logitech HID++).
    Batteries,
    /// Sunrise / sunset from the weather location.
    Sun,
    /// The games installed on this PC (Gaming Hub).
    Games,
}

/// What a widget sees while it paints.
pub struct Cx<'a> {
    pub data: &'a Data,
    pub settings: &'a Settings,
    pub theme: &'a Theme,
    pub size: &'a Size,
    pub lang: Lang,
    pub rtl: bool,
    pub now: chrono::DateTime<chrono::Local>,
    pub instance: &'a str,
    pub card_radius: f32,
    /// The dock's icon layers (app icons a widget shows).
    pub icons: &'a crate::ui::icons::Layers,
    pub pictures: &'a crate::ui::icons::Pictures,
}

impl Cx<'_> {
    /// A webview string (`src/i18n`) in the dock's language.
    pub fn t(&self, key: &'static str) -> &'static str {
        lucent_core::i18n::ui(self.lang, key)
    }

    pub fn tf(&self, key: &'static str, args: &[(&str, &str)]) -> String {
        lucent_core::i18n::ui_fill(self.lang, key, args)
    }

    /// This instance's own choice for `key` (« Paramètres du widget »), None = the global setting.
    pub fn opt(&self, key: &str) -> Option<&str> {
        opt(self.settings, self.instance, key)
    }
}

/// Instance `instance`'s own choice for `key`, if it made one.
pub fn opt<'a>(s: &'a Settings, instance: &str, key: &str) -> Option<&'a str> {
    s.widget_options.get(instance)?.get(key).map(String::as_str)
}

/// Widgets with a « Paramètres du widget » panel (`DockWidget::options`).
pub fn has_options(widget: &str) -> bool {
    matches!(widget, "quick-toggles" | "cpu" | "ram" | "gpu" | "cpu-temp" | "storage")
}

/// Width of the options panel.
const OPTIONS_W: f32 = 300.0;

/// One option of the panel: its title, then a segmented choice of `(value, label)`; a pick is saved at once.
/// Returns the height used.
pub fn option_choice(ui: &mut Ui, r: [f32; 4], y: f32, key: &'static str, title: &str, choices: &[(&str, &str)], current: &str) -> f32 {
    let cx = ui.cx;
    ui.label(title, 12.0, 600, r[0], r[2], y + 8.0, crate::ui::paint::Align::Start, cx.theme.muted);
    let items: Vec<(String, Option<lucent_render::Rgba>, bool)> = choices.iter().map(|(v, l)| (l.to_string(), None, *v == current)).collect();
    if let Some(k) = crate::settings::pills_in(ui, [r[0], y + 22.0, r[2], 28.0], &items, false, true) {
        ui.act(Act::WidgetOption(cx.instance.to_string(), key, choices[k].0.to_string()));
    }
    56.0
}

/// One widget kind on the dock.
pub trait DockWidget {
    /// The large card a widget pulled off the bar switches to on a click (the media player); false = none.
    fn expanded(&mut self, _ui: &mut Ui, _r: [f32; 4]) -> bool {
        false
    }
    /// Tile width, CSS px (default: the span's fixed width). `fit` capsules measure their widest reading here, so
    /// their width never follows the live value.
    fn width(&mut self, _cx: &Cx, _m: &mut dyn Measure, span: Span, size: &Size) -> f32 {
        span_width(size, span)
    }
    /// Paint the tile in `r` (CSS px in the window) and answer its input.
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span);
    /// Width of its flyout, when it has one.
    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        None
    }
    /// Paint the flyout content in `r` (`[x, top, w, max height]`); returns the height used.
    fn flyout(&mut self, _ui: &mut Ui, _r: [f32; 4]) -> f32 {
        0.0
    }
    /// The flyout just opened (reset a query, ask for fresh data).
    fn opened(&mut self, _acts: &mut Vec<Act>) {}
    /// Data it reads, `open` = its flyout is open.
    fn needs(&self, _open: bool) -> Vec<Need> {
        Vec::new()
    }
    /// Seconds until its visible output changes with no event (a clock's next minute), if ever.
    fn tick(&self, _cx: &Cx, _open: bool) -> Option<f32> {
        None
    }
    /// A right click there is the widget's own (no dock menu).
    fn takes_right_click(&self, _p: (f32, f32)) -> bool {
        false
    }
    /// « Paramètres du widget »: paint its own options in `r` (`has_options` lists who has some); height used.
    fn options(&mut self, _ui: &mut Ui, _r: [f32; 4]) -> f32 {
        0.0
    }
    /// Its open flyout takes the keyboard (search).
    fn wants_focus(&self) -> bool {
        false
    }
}

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    system::make(id)
        .or_else(|| devices::make(id))
        .or_else(|| audio::make(id))
        .or_else(|| media::make(id))
        .or_else(|| clock::make(id))
        .or_else(|| search::make(id))
        .or_else(|| tray::make(id))
        .or_else(|| clipboard::make(id))
        .or_else(|| notifications::make(id))
        .or_else(|| weather::make(id))
        .or_else(|| prayer::make(id))
        .or_else(|| utility::make(id))
        .or_else(|| calendar::make(id))
        .or_else(|| day::make(id))
        .or_else(|| activity::make(id))
        .or_else(|| games::make(id))
        .or_else(|| workspace::make(id))
        .or_else(|| ai::make(id))
        .or_else(|| social::make(id))
        .or_else(|| revenue::make(id))
        .or_else(|| dev::make(id))
        .or_else(|| folder::make(id))
}

/// A flyout handed over from a neighbour glides there in this long (s).
const SLIDE_S: f32 = 0.28;

/// Fade-in / out rate of a flyout, 1/s (≈ 180 ms in, 120 ms out).
const FLYOUT_IN: f32 = 22.0;
const FLYOUT_OUT: f32 = 32.0;
/// Gap between a flyout and its tile, and to the window edges.
pub const FLYOUT_GAP: f32 = 10.0;
pub const EDGE: f32 = 8.0;
/// Inner padding of a flyout card.
pub const FLYOUT_PAD: f32 = 12.0;
/// A flyout never grows taller than this (its content scrolls).
pub const FLYOUT_MAX_H: f32 = 620.0;

/// `Popover` placement: centred over its tile, clamped inside the window with `EDGE` px to spare (the window spans
/// the monitor's work area, so this is the work-area clamp in both reading directions).
pub fn place_flyout(anchor: [f32; 4], w: f32, h: f32, window_w: f32, below: bool) -> [f32; 4] {
    let x = (anchor[0] + anchor[2] / 2.0 - w / 2.0).clamp(EDGE, (window_w - w - EDGE).max(EDGE));
    // A top dock opens its flyouts under the tile.
    let y = if below { anchor[1] + anchor[3] + FLYOUT_GAP } else { anchor[1] - FLYOUT_GAP - h };
    [x, y, w, h]
}

pub struct Flyout {
    pub index: usize,
    /// The card, CSS px in the window (last frame).
    pub rect: [f32; 4],
    pub alpha: f32,
    pub closing: bool,
    /// Its window had room for it (else it stays invisible for the frame the window grows).
    pub fits: bool,
    /// How much taller the window must grow for it (CSS px).
    pub need: f32,
    /// Opened from a neighbour's open flyout: the card glides from that card (rect) to its own place, t 0..1.
    pub slide: Option<([f32; 4], f32)>,
    /// Shows the widget's options (« Paramètres du widget ») instead of its flyout.
    pub options: bool,
}

/// Visible clip window for the scrolling widget strip (screen CSS px), fade widths at its two ends,
/// and the widget indices belonging to that contiguous scrolled run.
#[derive(Clone, Debug)]
pub struct TileClip {
    pub rect: [f32; 4],
    pub fades: [f32; 2],
    pub widgets: Vec<usize>,
}

/// The widgets of one dock.
pub struct Widgets {
    /// Tiles belonging to the scrolling widget strip are cut to this (screen CSS px), faded over these widths at its two ends.
    pub tile_clip: Option<TileClip>,
    pub items: Vec<Item>,
    inst: Vec<Box<dyn DockWidget>>,
    pub widths: Vec<f32>,
    pub data: Data,
    pub input: Input,
    pub flyout: Option<Flyout>,
    /// Tile rects of the last frame (flyout anchors).
    pub tiles: Vec<[f32; 4]>,
    /// Icon keys the widgets asked for and the loader has not answered.
    pub want_icons: Vec<String>,
    /// Pictures the widgets drew (key, source; empty source once loaded).
    pub want_pictures: Vec<(String, String)>,
    /// A left / right bar: every widget shows its one-tile size (its stored size is kept).
    pub side: bool,
    /// Acts of a flyout opened outside a frame (the Start menu from the Win key), sent with the next frame.
    pending: Vec<Act>,
    /// The live glass behind the open card (set by main.rs), and that card as drawn last frame (rect, opacity).
    pub glass: ui::CardGlass,
    pub card: Option<([f32; 4], f32)>,
}

/// The Start menu: the last instance of every dock, never on the strip; its anchor is the Start button.
pub const MENU: &str = "system-menu";

impl Widgets {
    pub fn new(items: Vec<Item>) -> Widgets {
        let (mut items, mut inst): (Vec<Item>, Vec<Box<dyn DockWidget>>) = items.into_iter().filter(|i| i.widget != "apps").filter_map(|i| make(&i.widget).map(|w| (i, w))).unzip();
        items.push(Item { instance: MENU.into(), widget: MENU.into(), span: Span::Auto });
        inst.push(start::make());
        Widgets { tile_clip: None, widths: vec![0.0; items.len()], tiles: vec![[0.0; 4]; items.len()], items, inst, data: Data::default(), input: Input::default(), flyout: None, want_icons: Vec::new(), want_pictures: Vec::new(), side: false, glass: ui::CardGlass::default(), card: None, pending: Vec::new() }
    }

    /// A new layout from the picker: instances that stay are kept (a running Pomodoro keeps running), the others
    /// are made or dropped; an open flyout closes.
    pub fn relayout(&mut self, items: Vec<Item>) {
        let menu = self.inst.pop();
        let menu_item = self.items.pop();
        let mut old: std::collections::HashMap<String, Box<dyn DockWidget>> = self.items.drain(..).map(|i| i.instance).zip(self.inst.drain(..)).collect();
        let (mut items, mut inst): (Vec<Item>, Vec<Box<dyn DockWidget>>) = items.into_iter().filter(|i| i.widget != "apps").filter_map(|i| old.remove(&i.instance).or_else(|| make(&i.widget)).map(|w| (i, w))).unzip();
        items.extend(menu_item);
        inst.extend(menu);
        self.widths = vec![0.0; items.len()];
        self.tiles = vec![[0.0; 4]; items.len()];
        self.items = items;
        self.inst = inst;
        self.flyout = None;
    }

    fn menu_index(&self) -> usize {
        self.inst.len() - 1
    }

    pub fn menu_open(&self) -> bool {
        self.open_index() == Some(self.menu_index())
    }

    /// The Start button moved (it glides with the layout): the menu opens over it.
    pub fn set_menu_anchor(&mut self, r: [f32; 4]) {
        let i = self.menu_index();
        self.tiles[i] = r;
    }

    /// Open or close the Start menu; true = now open.
    /// An action from outside the widgets (the wheel over an app icon), sent with the next frame.
    pub fn push_act(&mut self, a: Act) {
        self.pending.push(a);
    }

    pub fn toggle_menu(&mut self) -> bool {
        let i = self.menu_index();
        let mut acts = Vec::new();
        self.toggle(i, true, &mut acts);
        self.pending.extend(acts);
        self.menu_open()
    }

    fn search_index(&self) -> Option<usize> {
        self.items.iter().position(|it| it.widget == "search")
    }

    pub fn has_search(&self) -> bool {
        self.search_index().is_some()
    }

    /// True while this bar's Search widget flyout is open.
    pub fn search_open(&self) -> bool {
        self.search_index().is_some_and(|i| self.open_index() == Some(i))
    }

    /// Open or close the Search widget flyout; `None` when this bar has no Search widget.
    pub fn toggle_search(&mut self) -> Option<bool> {
        let i = self.search_index()?;
        let mut acts = Vec::new();
        self.toggle(i, true, &mut acts);
        self.pending.extend(acts);
        Some(self.open_index() == Some(i))
    }

    /// The strip with the dock's app list where `apps` sits in the stored layout.
    pub fn strip(all: &[Item], widgets: &Widgets) -> Vec<StripEntry> {
        let mut k = 0;
        let mut out = Vec::new();
        for it in all {
            if it.widget == "apps" {
                out.push(StripEntry::Apps);
            } else if widgets.items.get(k).is_some_and(|w| w.instance == it.instance) {
                out.push(StripEntry::Widget(k));
                k += 1;
            }
        }
        out
    }

    pub fn needs(&self) -> Vec<Need> {
        let mut v: Vec<Need> = self.inst.iter().enumerate().flat_map(|(i, w)| w.needs(self.open_index() == Some(i))).collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn open_index(&self) -> Option<usize> {
        self.flyout.as_ref().filter(|f| !f.closing).map(|f| f.index)
    }

    /// Widget id of the currently open (not closing) flyout, if any.
    pub fn open_widget_id(&self) -> Option<&str> {
        self.open_index().map(|i| self.items[i].widget.as_str())
    }

    pub fn takes_right_click(&self, i: usize, p: (f32, f32)) -> bool {
        self.inst.get(i).is_some_and(|w| w.takes_right_click(p))
    }

    /// Keyboard focus is wanted: a focus-taking flyout is open.
    pub fn wants_focus(&self) -> bool {
        self.open_index().is_some_and(|i| self.inst[i].wants_focus())
    }

    pub fn close(&mut self) -> bool {
        match &mut self.flyout {
            Some(f) if !f.closing => {
                f.closing = true;
                true
            }
            _ => false,
        }
    }

    fn toggle(&mut self, i: usize, has_flyout: bool, acts: &mut Vec<Act>) {
        if self.open_index() == Some(i) {
            self.close();
        } else if !has_flyout {
            self.close();
        } else {
            self.inst[i].opened(acts);
            // From a shown neighbour: no fade, the card slides over from where that one is.
            let slide = self.flyout.as_ref().filter(|f| !f.closing && f.alpha > 0.5 && f.rect[3] > 0.0).map(|f| (f.rect, 0.0));
            let (alpha, fits) = if slide.is_some() { (1.0, true) } else { (0.0, false) };
            self.flyout = Some(Flyout { index: i, rect: [0.0; 4], alpha, closing: false, fits, need: 0.0, slide, options: false });
            self.input.scroll.clear();
        }
    }

    /// « Paramètres du widget »: the flyout of widget `i` opens on its options.
    pub fn open_options(&mut self, i: usize) {
        if i >= self.menu_index() {
            return;
        }
        self.flyout = Some(Flyout { index: i, rect: [0.0; 4], alpha: 0.0, closing: false, fits: false, need: 0.0, slide: None, options: true });
        self.input.scroll.clear();
    }

    /// Open the flyout of the first `widget` instance (debug screenshots).
    #[cfg(any(debug_assertions, test))]
    pub fn open_widget(&mut self, widget: &str) {
        if let Some(i) = self.items.iter().position(|it| it.widget == widget) {
            self.toggle(i, true, &mut Vec::new());
        }
    }

    /// Ensure the first instance of `widget` has its flyout open without closing it when already open.
    /// Returns `(found, opened_now, acts)`.
    pub fn ensure_widget_open(&mut self, widget: &str) -> (bool, bool, Vec<Act>) {
        let Some(i) = self.items.iter().position(|it| it.widget == widget) else {
            return (false, false, Vec::new());
        };
        let mut acts = Vec::new();
        let opened_now = self.open_index() != Some(i);
        if opened_now {
            self.toggle(i, true, &mut acts);
        }
        (true, opened_now, acts)
    }

    /// Tile widths for this frame (CSS px).
    pub fn measure(&mut self, cx: &CxParts, m: &mut dyn Measure) -> &[f32] {
        for (i, w) in self.inst.iter_mut().enumerate() {
            let c = cx.cx(&self.data, &self.items[i].instance);
            let width = w.width(&c, m, span_on(self.items[i].span, self.side), cx.size).max(0.0);
            // A side column stays slim: a tile is at most `SIDE_TILE` wide there (its text is shortened).
            self.widths[i] = if self.side { width.min(SIDE_TILE) } else { width };
        }
        &self.widths
    }

    /// True when point `p` hits tile `i`'s visible (unclipped) area.
    pub fn tile_hit(&self, i: usize, p: (f32, f32)) -> bool {
        let Some(&r) = self.tiles.get(i) else { return false };
        if !ui::inside(r, p) {
            return false;
        }
        match &self.tile_clip {
            Some(c) if c.widgets.contains(&i) => ui::inside(c.rect, p),
            _ => true,
        }
    }

    /// Paint every tile (rects from the dock layout) and the open flyout. `window` = its size, CSS px.
    /// `flyout_theme` is used for the flyout card so adaptive dark bar ink never turns dark-on-dark inside
    /// a dark glass flyout.
    pub fn paint(&mut self, out: &mut Frame, cx: &CxParts, flyout_theme: &crate::ui::theme::Theme, m: &mut dyn Measure, tiles: &[(usize, [f32; 4])], window: (f32, f32), dt: f32) {
        out.acts.append(&mut self.pending);
        let mut toggles = Vec::new();
        let open = self.open_index();
        // Tiles of a resized bar: their line offsets grow with its font (flyouts keep theirs).
        set_line_scale((cx.size.font / 13.0).max(1.0));
        for &(i, r) in tiles {
            self.tiles[i] = r;
            let clipped = self.tile_clip.as_ref().filter(|c| c.widgets.contains(&i));
            let old_clip = clipped.map(|c| out.painter.push_clip(c.rect));
            let from = (out.painter.quads.len(), out.painter.texts.len());
            let c = cx.cx(&self.data, &self.items[i].instance);
            let mut ui = Ui::new(out.painter, m, &mut self.input, &mut out.acts, &c, 1.0);
            if let Some(tc) = clipped {
                // Scrolled-out tiles must not receive clicks, hovers, or wheel events outside their clip window.
                ui.enabled = ui::inside(tc.rect, ui.input.cursor);
            }
            ui.id_base = i as u64 * 1_000_003;
            ui.open = open == Some(i);
            self.inst[i].tile(&mut ui, r, span_on(self.items[i].span, self.side));
            out.moving |= ui.moving;
            self.want_icons.append(&mut ui.icons);
            self.want_pictures.append(&mut ui.pictures);
            if ui.toggle_flyout {
                toggles.push(i);
            }
            let wake = ui.wake;
            out.wake_at(wake);
            out.wake_at(self.inst[i].tick(&c, self.open_index() == Some(i)));
            if let Some(old) = old_clip {
                out.painter.pop_clip(old);
            }
            if let Some(tc) = clipped {
                out.painter.fade_ends(m, from, tc.rect, tc.fades);
            }
        }
        set_line_scale(1.0);
        // A click released on another tile that opened nothing: the open flyout closes.
        if toggles.is_empty() {
            if let (Some(o), Some((x, y, _))) = (self.open_index(), self.input.release) {
                if (0..self.tiles.len()).any(|j| j != o && self.tile_hit(j, (x, y))) {
                    self.close();
                }
            }
        }
        for i in toggles {
            let has = self.inst[i].flyout_width(&cx.cx(&self.data, &self.items[i].instance)).is_some();
            let mut acts = Vec::new();
            self.toggle(i, has, &mut acts);
            out.acts.extend(acts);
            out.moving = true;
        }
        let flyout_cx = CxParts { theme: flyout_theme, ..*cx };
        self.paint_flyout(out, &flyout_cx, m, window, dt);
        out.wake_at(self.input.acted().then_some(0.0));
    }

    fn paint_flyout(&mut self, out: &mut Frame, cx: &CxParts, m: &mut dyn Measure, window: (f32, f32), dt: f32) {
        self.card = None;
        let Some(f) = &mut self.flyout else { return };
        let i = f.index;
        let rate = if f.closing { FLYOUT_OUT } else { FLYOUT_IN };
        let target = if f.closing || !f.fits { 0.0 } else { 1.0 };
        f.alpha += (target - f.alpha) * (1.0 - (-dt * rate).exp());
        if (target - f.alpha).abs() < 0.01 {
            f.alpha = target;
        } else {
            out.moving = true;
        }
        if f.closing && f.alpha == 0.0 {
            self.flyout = None;
            out.moving = true;
            return;
        }
        if let Some((_, t)) = &mut f.slide {
            *t = (*t + dt / SLIDE_S).min(1.0);
            out.moving = true;
        }
        if f.slide.is_some_and(|(_, t)| t >= 1.0) {
            f.slide = None;
        }
        let slide = f.slide;
        let (old, alpha, closing, options) = (f.rect, f.alpha, f.closing, f.options);
        let c = cx.cx(&self.data, &self.items[i].instance);
        let Some(w) = (if options { Some(OPTIONS_W) } else { self.inst[i].flyout_width(&c) }) else {
            self.flyout = None;
            return;
        };
        let anchor = self.tiles[i];
        // Laid out where it was last frame (input hits what the user sees), then moved to its new place.
        // A left bar is laid out as a top strip (ui/fold.rs): its flyouts open "below" it too.
        let below = cx.settings.top() || cx.settings.position == "left";
        let origin = if old[3] > 0.0 {
            [old[0], old[1]]
        } else if below {
            [anchor[0], anchor[1] + anchor[3] + FLYOUT_GAP]
        } else {
            [anchor[0], anchor[1] - FLYOUT_GAP - 200.0]
        };
        let s = out.painter.s;
        let mut sub = crate::ui::paint::Painter::new(s, window);
        let input_ok = !closing && alpha > 0.5;
        let used = {
            let mut sink = Vec::new();
            let acts = if input_ok { &mut out.acts } else { &mut sink };
            let content = [origin[0] + FLYOUT_PAD, origin[1] + FLYOUT_PAD, w - 2.0 * FLYOUT_PAD, FLYOUT_MAX_H - 2.0 * FLYOUT_PAD];
            let inst = &mut self.inst[i];
            let input = &mut self.input;
            let want = &mut self.want_icons;
            let want_pics = &mut self.want_pictures;
            let (h, moving, close, wake) = sub.clipped([origin[0], origin[1], w, FLYOUT_MAX_H], |p| {
                // While sliding, the new content fades in over the first 60 %.
                let fade = slide.map_or(1.0, |(_, t)| (t / 0.6).min(1.0));
                let mut ui = Ui::new(p, m, input, acts, &c, alpha * fade);
                ui.id_base = i as u64 * 1_000_003 + 500_000;
                ui.enabled = input_ok;
                ui.open = true;
                let h = if options { inst.options(&mut ui, content) } else { inst.flyout(&mut ui, content) };
                want.append(&mut ui.icons);
                want_pics.append(&mut ui.pictures);
                (h, ui.moving, ui.close_flyout, ui.wake)
            });
            out.moving |= moving;
            out.wake_at(wake);
            if close {
                self.close();
            }
            h
        };
        let h = (used + 2.0 * FLYOUT_PAD).min(FLYOUT_MAX_H);
        let placed = place_flyout(anchor, w, h, window.0, below);
        let rise = (1.0 - alpha) * if below { -6.0 } else { 6.0 };
        // The card: its own place, or on its way there from the neighbour's card (ease-out cubic, size morphs too).
        let card = match slide {
            Some((from, t)) => {
                let e = 1.0 - (1.0 - t).powi(3);
                std::array::from_fn(|k| from[k] + ([placed[0], placed[1], w, h][k] - from[k]) * e)
            }
            None => [placed[0], placed[1] + rise, w, h],
        };
        // The content rides centred in the card, cut to it while the card is narrower.
        let cx0 = card[0] + (card[2] - w) / 2.0;
        let (dx, dy) = ((cx0 - origin[0]) * s, (card[1] - origin[1]) * s);
        let cut = [card[0] * s, card[1] * s, (card[0] + card[2]) * s, (card[1] + card[3]) * s];
        let clip = |r: &mut [f32; 4]| {
            if slide.is_some() {
                r[0] = r[0].max(cut[0]);
                r[1] = r[1].max(cut[1]);
                r[2] = r[2].min(cut[2]);
                r[3] = r[3].min(cut[3]);
            }
        };
        let shift = |r: &mut [f32; 4]| {
            r[0] += dx;
            r[1] += dy;
            r[2] += dx;
            r[3] += dy;
        };
        for q in &mut sub.quads {
            q.rect[0] += dx;
            q.rect[1] += dy;
            shift(&mut q.clip);
            clip(&mut q.clip);
        }
        for t in &mut sub.texts {
            t.x = (t.x + dx).round();
            t.y = (t.y + dy).round();
            shift(&mut t.clip);
            clip(&mut t.clip);
        }
        // The flyout is drawn over the tiles: it never overlaps them (it opens above the capsule), so the text-after-
        // quads order of the renderer cannot put a tile's label over it.
        ui::flyout_card(out.painter, cx.theme, card, alpha, cx.theme.menu[3].max(0.94), self.glass);
        self.card = Some((card, alpha));
        out.painter.quads.append(&mut sub.quads);
        out.painter.texts.append(&mut sub.texts);
        if let Some(f) = &mut self.flyout {
            if f.rect != placed {
                out.moving = true;
            }
            f.rect = placed;
            // A side bar's flyout goes beside the column (ui/fold.rs): the strip's window never has to grow for it.
            (f.fits, f.need) = if cx.settings.side() {
                (true, 0.0)
            } else if below {
                (placed[1] + h <= window.1 - EDGE + 0.5, (placed[1] + h + EDGE - window.1).max(0.0))
            } else {
                (placed[1] >= EDGE - 0.5, (EDGE - placed[1]).max(0.0))
            };
        }
    }

    /// The open flyout's card (hit test, window shape, growth).
    pub fn flyout_rect(&self) -> Option<[f32; 4]> {
        self.flyout.as_ref().filter(|f| f.rect[3] > 0.0).map(|f| f.rect)
    }

    /// Extra window height the open flyout needs above the dock's usual room (CSS px).
    pub fn room_needed(&self) -> f32 {
        self.flyout.as_ref().map_or(0.0, |f| f.need)
    }

    /// Run at the end of a frame: one-frame input is spent.
    pub fn end_frame(&mut self) {
        self.input.end_frame();
    }
}

/// What a frame of widgets writes into.
pub struct Frame<'p> {
    pub painter: &'p mut crate::ui::paint::Painter,
    pub acts: Vec<Act>,
    pub moving: bool,
    pub wake: Option<f32>,
}

impl Frame<'_> {
    /// Draw again in `t` seconds (the soonest asked wins).
    pub fn wake_at(&mut self, t: Option<f32>) {
        if let Some(t) = t {
            self.wake = Some(self.wake.map_or(t, |o| o.min(t)));
        }
    }
}

/// The dock-wide part of a `Cx` (one per frame).
pub struct CxParts<'a> {
    pub settings: &'a Settings,
    pub theme: &'a Theme,
    pub size: &'a Size,
    pub lang: Lang,
    pub now: chrono::DateTime<chrono::Local>,
    pub card_radius: f32,
    pub icons: &'a crate::ui::icons::Layers,
    pub pictures: &'a crate::ui::icons::Pictures,
}

impl<'a> CxParts<'a> {
    pub fn cx<'b>(&'b self, data: &'b Data, instance: &'b str) -> Cx<'b> {
        Cx { data, settings: self.settings, theme: self.theme, size: self.size, lang: self.lang, rtl: self.lang.is_rtl(), now: self.now, instance, card_radius: self.card_radius, icons: self.icons, pictures: self.pictures }
    }
}

/// Entries of the dock strip in stored order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StripEntry {
    Apps,
    Widget(usize),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_known_widget_has_a_native_implementation() {
        // "apps" is the dock's own icon strip (dock.rs), not a widget instance; "battery" has no implementation on
        // a desktop, which has no battery to report.
        let missing: Vec<&str> = KNOWN.iter().map(|&(id, _)| id).filter(|&id| id != "apps" && make(id).is_none()).collect();
        let allowed: Vec<&str> = if lucent_core::win32::power::has_battery() { Vec::new() } else { vec!["battery"] };
        assert_eq!(missing, allowed, "no native widget for {missing:?}");
        assert_eq!(KNOWN.len(), 64, "the WebView registry has 55 widgets, plus the native folder, device batteries, Gaming Hub, Games, Notifications, Lucent links, Wi-Fi, Desktop and Antigravity widgets");
    }

    #[test]
    fn the_stored_layout_is_sanitized_like_the_webview() {
        let json = r#"[{"instanceId":"a","widgetId":"apps","span":"auto"},{"instanceId":"s","widgetId":"search","span":"9x9"},
            {"instanceId":"s","widgetId":"volume","span":"1x1"},{"instanceId":"n","widgetId":"nope","span":"1x1"},
            {"instanceId":"c","widgetId":"clipboard","span":"2x1"},{"instanceId":"t","widgetId":"hidden-tray","span":"2x1"}]"#;
        let items = layout(Some(json), &["clipboard".to_string()]);
        let got: Vec<(&str, Span)> = items.iter().map(|i| (i.widget.as_str(), i.span)).collect();
        assert_eq!(got, [("apps", Span::Auto), ("search", Span::Two), ("hidden-tray", Span::Auto)]);
        assert_eq!(layout(None, &[]).len(), DEFAULT_LAYOUT.len());
        assert_eq!(layout(Some("{bad"), &[]).first().map(|i| i.widget.as_str()), Some("apps"));
    }

    #[test]
    fn spans_follow_the_unit_grid() {
        let s = crate::ui::theme::size("medium");
        assert_eq!(span_width(&s, Span::One), 100.0);
        assert_eq!(span_width(&s, Span::Two), 206.0);
        assert_eq!(span_width(&s, Span::Three), 312.0);
        assert_eq!(card_radius(22.0, &s), 16.0);
    }

    #[test]
    fn flyouts_stay_inside_the_window_both_ways() {
        // Centred over a tile in the middle.
        assert_eq!(place_flyout([500.0, 300.0, 100.0, 38.0], 300.0, 200.0, 1920.0, false), [400.0, 90.0, 300.0, 200.0]);
        // A tile at the right end (left to right: the clock) is clamped to the right edge…
        assert_eq!(place_flyout([1880.0, 300.0, 36.0, 38.0], 320.0, 100.0, 1920.0, false)[0], 1920.0 - 320.0 - EDGE);
        // …and one at the left end (right to left) to the left edge.
        assert_eq!(place_flyout([4.0, 300.0, 36.0, 38.0], 320.0, 100.0, 1920.0, false)[0], EDGE);
        // Wider than the window: pinned to the start edge.
        assert_eq!(place_flyout([4.0, 300.0, 36.0, 38.0], 400.0, 100.0, 300.0, false)[0], EDGE);
    }

    #[test]
    fn ensure_widget_open_is_idempotent() {
        let mut w = Widgets::new(vec![Item { instance: "t1".into(), widget: "hidden-tray".into(), span: Span::Auto }]);
        assert_eq!(w.open_widget_id(), None);
        assert_eq!(w.ensure_widget_open("missing").0, false);

        let (found, opened_now, _) = w.ensure_widget_open("hidden-tray");
        assert!(found && opened_now);
        assert_eq!(w.open_widget_id(), Some("hidden-tray"));

        // Second call keeps the flyout open instead of toggling it closed.
        let (found, opened_now, _) = w.ensure_widget_open("hidden-tray");
        assert!(found && !opened_now);
        assert_eq!(w.open_widget_id(), Some("hidden-tray"));
    }
}
