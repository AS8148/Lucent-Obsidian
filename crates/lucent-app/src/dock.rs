//! The dock's state and its scene, with no window, Win32 call or GPU in it: the app feeds it pointer events and the
//! app list, it answers with `Command`s (the side effects, run by main.rs through lucent-core) and, once per drawn
//! frame, with the glass placement plus the UI quads and strings for `lucent_render`.
//!
//! Coordinates are CSS px from the window's top-left corner; the scene is emitted in physical px. The capsule sits
//! at the bottom of a window as wide as the monitor's work area, so horizontal movement requires no resize.
//! Popups can temporarily increase the window height. Every item glides to its slot (exponential spring); the capsule width follows the row.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use lucent_core::i18n::{self, Dock as Str, Lang};
use lucent_core::storage::settings::{DockAnchor, Settings};
use lucent_core::win32::apps_enum::AppEntry;
use lucent_core::win32::jump_list;
use lucent_render::{Hover, Quad, Text, TextDraw, TextStyle};
use windows::Win32::Foundation::RECT;

#[path = "dock_attention.rs"]
pub mod attention;

use crate::hover::Droplet;
use crate::ui::icons::{Layers, Media};
use crate::ui::layout::{self, DockLayout, Node, Strip};
use crate::ui::fold::{Fold, Slot};
use crate::ui::paint::Painter;
use crate::widgets::{self, Act, CxParts, Item, Span, Widgets};
use crate::widgets::ui::{KeyIn, inside};
use crate::ui::magnify::{self, Magnifier, SlotMotion};
use crate::ui::menu::{self, Action, Menu, Target};
use crate::ui::preview::{self, Preview};
use crate::ui::theme::{self, Body, Size, Theme, with_alpha};
pub(crate) mod tray_pins;
use crate::preview_actions::{self, Action as PreviewAction};
use crate::ui::drag;

/// Transparent canvas around the pill (`MAG_HEADROOM` + the pill's 1 px border, as around the WebGL canvas).
pub const PAD: f32 = 23.0;
/// Leave space for hover labels, the magnified row and shadows without resizing.
const COMPACT_ROOM: f32 = 70.0;
/// The music's tallest crest, at « Intensité de la bulle » 200 % (CSS px): with the cursor's droplet and the glass's shadow it
/// stays inside the room the window keeps beyond the bar (`PAD + COMPACT_ROOM`).
pub const WAVE_MAX: f32 = 74.0;

/// Height of the music's crests (CSS px): the slider scales it, the beat (0..2) drives it.
fn wave_height(beat: f32, strength: f32) -> f32 {
    WAVE_MAX * strength.clamp(0.0, 2.0) / 2.0 * (beat / 2.0).clamp(0.0, 1.0).powf(0.8)
}

/// A player turned down low moves the glass as much as a loud one: `top` = its loudest level of the last seconds.
/// At most x5, so near silence stays still.
fn beat_gain(top: f32) -> f32 {
    (0.8 / top.max(0.01)).clamp(1.0, 5.0)
}

/// A preview card, its lift and shadow, or a widget drop.
const POPUP_ROOM: f32 = 198.0;
/// Keep the same swapchain across quick reopens of the Start menu.
const POPUP_GRACE: Duration = Duration::from_millis(1500);
/// A left / right bar's window width (CSS px): the column and its popups beside it.
pub const SIDE_ACROSS: f32 = 760.0;
/// The strip's window height behind a side bar (CSS px): room for any flyout above / below the strip, whatever the
/// real window's width (popups land beside the column, ui/fold.rs).
const SIDE_STRIP_ROOM: f32 = 2400.0;
/// Auto-hide slide rate, 1/s (settles in about `SLIDE_OUT`, 300 ms).
const SLIDE_RATE: f32 = 16.0;
const PREVIEW_RATE: f32 = 25.0;
/// Layout glide rate, 1/s (positions, capsule width, fades).
const LAYOUT_RATE: f32 = 20.0;
const LABEL_RATE: f32 = 25.0;
const MENU_FONT: f32 = 13.0;
const MENU_ICON: f32 = 15.0;
/// How long the app label shows the volume after a wheel notch on the icon (s).
const VOL_SHOWN: f32 = 1.4;

/// The app-name label's gap above the capsule (clears the magnified icon and the glass bulge).
const LABEL_GAP: f32 = 12.0;
const ATTENTION_HALF_PERIOD: Duration = Duration::from_millis(500);

/// Text shaping for layout; `lucent_render::Text` in the app, a stub in tests.
pub trait Measure {
    /// `[width, line height]`, physical px.
    fn measure(&mut self, text: &str, style: TextStyle) -> [f32; 2];
    fn has_icons(&self) -> bool;
}

impl Measure for Text {
    fn measure(&mut self, text: &str, style: TextStyle) -> [f32; 2] {
        Text::measure(self, text, style)
    }
    fn has_icons(&self) -> bool {
        Text::has_icons(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Start,
    App(String),
    Empty,
    Separator,
    Desktop,
    Widget(usize),
}

/// Side effects the app carries out.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Launch(String),
    /// Open the exact shortcut even if the app already has a window.
    LaunchDirect(String),
    NewWindow(String),
    RunAsAdmin(String),
    /// Taskbar semantics on this window: focus, minimize when focused, restore when minimized.
    Activate(i64),
    /// From a preview card: bring that window to the front (restoring it).
    Focus(i64),
    PreviewAction(preview_actions::Target, PreviewAction),
    Close(Vec<i64>),
    /// One of the Win+X tools (`menu::TOOLS`).
    Tool(usize),
    /// A row of an app's jump list: what its icon launches, and the row.
    Jump(String, jump_list::Item),
    /// Middle click on an app: end its processes (Task Manager's Â« End task Â»).
    Kill(Vec<i64>),
    Pin { target: String, name: String, icon_key: String },
    Unpin(String),
    /// The new `appOrder`.
    SaveOrder(Vec<String>),
    TrayOrder { order: Vec<String>, compact: String },
    Settings,
    /// Undo the last change to the bar (main.rs keeps the history).
    Undo,
    /// The widget picker (main.rs opens it).
    AddWidgets,
    Quit,
    ShowDesktop,
    /// Start button toggled (true = open).
    Start(bool),
    /// The dock changed a setting itself (bar dragged to a new place, Start button resized, widget removed): main.rs
    /// applies it to every dock and saves it.
    Apply(NewSettings),
    /// Move a widget next to another one (instance, anchor instance, after the anchor).
    MoveWidget(String, String, bool),
    /// Remove this widget instance from the stored layout (its drop already melted out of the capsule).
    RemoveWidget(String),
    /// A widget pulled off the bar and dropped at this point (CSS px in the dock window): it leaves the bar and floats
    /// there (`pinned.rs`; the media widget as the LiveIsland).
    FloatWidget(widgets::Item, (f32, f32)),
    /// Start button right-click Â« Image ou GIFâ€¦ Â»: pick a picture for it.
    PickStartPicture,
    /// Start button right-click Â« RÃ©initialiser l'image Â».
    ResetStartPicture,
    /// Image widget right-click: pick its picture (instance).
    PickFramePicture(String),
    /// Pick a picture for this dock app (app id), or go back to its own icon.
    PickAppIcon(String),
    ResetAppIcon(String),
    /// Float a copy of this `widget_media` file; or pick one to float.
    FloatPicture(String),
    FloatNew,
    /// Save a note (an Image widget's width after an edge drag).
    SaveNote(String, String),
    /// A widget's side dragged to a new size (instance, span).
    SetSpan(String, Span),
    /// An app pinned to Lucent's Start menu (Â« Ã‰pingler au menu DÃ©marrer Â»).
    PinStart { target: String, name: String, icon_key: String },
    UnpinStart(String),
    /// Run the app's uninstaller (launch target, name), confirmed in the menu.
    Uninstall(String, String),
    /// The app's folder, its path on the clipboard, its Windows properties page.
    Reveal(String),
    CopyPath(String),
    Properties(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy)]
pub struct ModifiedAppClick {
    /// Ctrl and Shift, used only to match the two clicks of a double click.
    pub modifiers: (bool, bool),
    pub double_click_time: Duration,
    pub double_click_radius: [f32; 2],
}

struct Press {
    /// None: the capsule's own background.
    key: Option<Key>,
    at: (f32, f32),
    button: Button,
    app_click: Option<ModifiedAppClick>,
}

struct LastModifiedClick {
    id: String,
    modifiers: (bool, bool),
    at: (f32, f32),
    time: Instant,
}

/// Settings a dock changed itself (compared by value, for tests).
#[derive(Clone, Debug)]
pub struct NewSettings(pub Box<Settings>);

impl PartialEq for NewSettings {
    fn eq(&self, other: &Self) -> bool {
        serde_json::to_value(&*self.0).ok() == serde_json::to_value(&*other.0).ok()
    }
}

/// The bar itself dragged away from (or toward) its edge: it stays where it is dropped.
struct Grab {
    /// `dock_offset` when the press started and the press's y (CSS px in the window).
    offset: f32,
    y: f32,
    /// `Dock::placed` then.
    win: f32,
    moved: bool,
    free: Option<FreeGrab>,
}

struct FreeGrab {
    left: f32,
    top: f32,
    press_x: f32,
    press_y: f32,
    width: f32,
    height: f32,
}

fn anchor_fraction(start: f32, delta: f32, span: f32, size: f32) -> f64 {
    let travel = (span - size).max(0.0);
    if travel > 0.0 { f64::from(((start + delta) / travel).clamp(0.0, 1.0)) } else { 0.5 }
}

fn anchored_position(span: f32, size: f32, anchor: f64) -> f32 {
    (span - size).max(0.0) * anchor.clamp(0.0, 1.0) as f32
}

/// The Start button's trailing edge dragged: its width in tiles follows.
struct Resize {
    tiles: f32,
    x: f32,
    /// An Image or Folder widget's trailing edge (its note id; `tiles` = its width in tile heights), else the Start button.
    frame: Option<String>,
    /// A sized widget's side (its index): `tiles` = its span when the drag started, snapped to 1x1 / 2x1 / 3x1.
    widget: Option<usize>,
    /// The bar itself: an end or its inner rim (see `BarDrag`).
    bar: Option<BarDrag>,
}

/// The whole bar resized by hand, from what it was when the press began.
#[derive(Clone, Copy)]
struct BarDrag {
    h: f32,
    w: f32,
    /// Ends: +1 right / -1 left. Rim: +1 grows downward (top bar) / -1 upward.
    sign: f32,
    /// The inner rim (the long edge facing the screen) rather than an end.
    rim: bool,
    y: f32,
    /// Window height then: a bottom bar's window grows upward, shifting local y.
    win_h: f32,
    /// The Start button's width then, CSS px.
    start: f32,
}

/// A widget pulled off the bar: past `PULL_OUT` from the capsule it floats where it is released.
struct Pull {
    k: usize,
    at: (f32, f32),
    out: bool,
}

/// How far (CSS px) beyond the capsule a pulled widget must go to leave the bar.
const PULL_OUT: f32 = 36.0;
/// Room (CSS px) above / below the capsule centre the pulled drop may travel; main.rs gives the glass this much reach.
pub const DROP_REACH: f32 = 140.0;
/// Height (CSS px) of the band along the capsule's top and bottom rims that grabs the bar to move it.
const GRAB_RIM: f32 = 6.0;
/// Half-width of a resize handle on a tile's trailing side (CSS px).
const EDGE: f32 = 10.0;
/// How close (CSS px) to either end of the resting capsule a press grabs it to resize the whole bar.
const BAR_END: f32 = 18.0;
/// How far inside the capsule the handles reach (its edge items keep their clicks past that).
const BAR_IN: f32 = 6.0;
/// How far beyond its inner rim.
const BAR_RIM: f32 = 9.0;

/// A widget melt: the liquid metaball that melts out of the capsule when a widget goes (and back in when one comes).
#[derive(Clone, Copy, Debug)]
pub struct Melt {
    /// Where it leaves from, CSS px from the pill centre (x) and its diameter (the tile height).
    pub x: f32,
    pub size: f32,
    /// 0..1 through the animation.
    pub t: f32,
    /// true: leaving the bar (removed); false: dropping in (added).
    pub out: bool,
    /// The widget it falls into (its slot may still be gliding into place).
    pub key: Option<usize>,
    /// A widget falling in (key set): how far above its slot it starts (CSS px) and its sideways offset from the slot.
    pub from: f32,
    /// Where it starts sideways (CSS px from the pill centre); NaN = straight above its slot.
    pub sx: f32,
}

/// Seconds a widget drop takes.
pub const MELT_TIME: f32 = 0.85;

impl Melt {
    /// 0..1: how flattened a landing drop is (peaks as it hits the capsule).
    pub fn squash(&self) -> f32 {
        if self.key.is_none() {
            return 0.0;
        }
        // Jelly: flattens on impact, springs up taller, flattens again, fading out.
        let x = ((self.t - 0.38) / 0.62).clamp(0.0, 1.0);
        (x * std::f32::consts::TAU * 1.5).sin().max(-0.6) * (1.0 - x).powf(1.3)
    }

    /// `[x, y, radius, smooth width]` from the pill centre, CSS px, y toward the screen centre (negative = up for a
    /// bottom dock). Out: the drop swells, pulls away on a neck that thins, then shrinks to nothing; in: the reverse.
    pub fn shape(&self, pill_h: f32, top: bool) -> [f32; 4] {
        let ease = |x: f32| 1.0 - (1.0 - x.clamp(0.0, 1.0)).powi(3);
        if self.key.is_some() {
            // The whole widget falls back in as a drop: a neck reaches for it, then it merges into its slot.
            // Falls with an elastic landing: it overshoots into the capsule, squashes, and settles.
            let t = self.t.clamp(0.0, 1.0);
            let back = 1.0 + 3.6 * (t - 1.0).powi(3) + 2.6 * (t - 1.0).powi(2);
            let left = 1.0 - back;
            let rise = left * self.from;
            let k = pill_h * 0.9 * (1.0 - (rise.max(0.0) / (pill_h + self.size)).min(1.0) * 0.85) + 2.0;
            let sx = if self.sx.is_nan() { self.x } else { self.sx };
            let r = self.size * 0.5 * (1.0 - 0.28 * self.squash());
            return [self.x + (sx - self.x) * (1.0 - ease(t)), if top { rise } else { -rise }, r, k];
        }
        let p = if self.out { self.t } else { 1.0 - self.t };
        let rise = ease(p / 0.75) * (pill_h * 1.15 + self.size * 0.4);
        let r = self.size * 0.5 * (1.0 + 0.12 * (p * std::f32::consts::PI).sin()) * (1.0 - ((p - 0.7) / 0.3).clamp(0.0, 1.0)).sqrt();
        let k = pill_h * 0.55 * (1.0 - (p / 0.8).clamp(0.0, 1.0)) + 2.0;
        [self.x, if top { rise } else { -rise }, r, k]
    }
}

/// A widget dragged sideways to a new place in the strip (index in `widgets.items`).
struct WidgetDrag {
    k: usize,
    /// Pointer minus the tile centre when the drag started, and the pointer X, both from the pill centre (CSS px).
    grab: f32,
    x: f32,
}

/// The open-apps group dragged along the strip by its separator, like a widget (pointer X from the pill centre).
struct AppsDrag {
    start: f32,
    x: f32,
}

struct Drag {
    from: usize,
    /// Pointer minus the slot centre when the drag started (CSS px).
    grab: f32,
    /// Pointer X from the pill centre.
    x: f32,
}

/// One frame to draw.
pub struct Frame {
    /// The capsule, `[x, y, w, h]` CSS px in the window.
    pub pill: [f32; 4],
    pub hover: Hover,
    /// Physical px.
    pub quads: Vec<Quad>,
    pub texts: Vec<TextDraw>,
    /// The first quad and text of the menu / preview layer, drawn over everything before it.
    pub over: (usize, usize),
    /// The open flyout and menu (window CSS px, opacity): live glass goes behind them.
    pub cards: Vec<([f32; 4], f32)>,
    /// Something is still animating: draw again next refresh.
    pub moving: bool,
    /// Nothing moves, but draw again after this long (s): the preview card's hover delay, a widget's clock.
    pub wake: Option<f32>,
    /// Widget side effects to run.
    pub acts: Vec<Act>,
    /// A widget flyout takes the keyboard (search).
    pub focus: bool,
    /// Icon keys widgets showed that no layer holds yet: main.rs loads them like app icons.
    pub load_icons: Vec<String>,
    /// Pictures (key, source) widgets showed that no layer holds yet.
    pub load_pictures: Vec<(String, String)>,
}

pub struct Dock {
    pub settings: Settings,
    pub lang: Lang,
    pub theme: Theme,
    pub size: Size,
    pub apps: Vec<AppEntry>,
    pub icons: Layers,
    pub pictures: crate::ui::icons::Pictures,
    pub media: Option<Media>,
    pub media_frame: usize,
    /// Â« Ambiance Musique Â»: the playing cover's palette (main.rs), it wins over the glass tint.
    pub ambient: Option<[[f32; 3]; 3]>,
    pub menu: Option<Menu>,
    /// Window size, CSS px.
    window: (f32, f32),
    cursor: (f32, f32),
    /// The wheel over an app icon: last volume sent (pid, %, when) and the last notch (fast spins).
    app_vol: Option<(u32, f64, std::time::Instant, String)>,
    app_vol_wheel: Option<std::time::Instant>,
    pill_w: f32,
    layout: DockLayout,
    /// Animated item centres, relative to the pill centre.
    pos: HashMap<Key, f32>,
    alpha: HashMap<Key, f32>,
    /// Animated running-indicator widths.
    dots: HashMap<String, f32>,
    mag: Magnifier,
    motion: Vec<SlotMotion>,
    best: Option<usize>,
    over_strip: bool,
    droplet: Droplet,
    /// Â« Onde sonore Â»: the playing app's eased level, 0..1, swelling the glass bulge.
    pub beat: f32,
    /// Whether this dock sits on the monitor currently hosting the active media source.
    pub media_active: bool,
    /// Slow average of the music level: a beat is the level jumping above it.
    beat_avg: f32,
    /// Its loudest level lately (`beat_gain`).
    beat_top: f32,
    /// Where the music's bulges are along the bar (radians).
    beat_phase: f32,
    label: f32,
    label_app: Option<String>,
    press: Option<Press>,
    last_modified_click: Option<LastModifiedClick>,
    /// Shift held: a right click opens the app's extended menu (main.rs feeds it the keyboard state).
    shift: bool,
    drag: Option<Drag>,
    tray_press: Option<tray_pins::TrayPress>,
    last_tray_click: Option<(String, std::time::Instant)>,
    /// Gap in the app strip for an incoming Explorer drop.
    pin_slot: Option<usize>,
    /// An app list that arrived mid-drag, applied on drop.
    pending: Option<Vec<AppEntry>>,
    /// The press that closed a menu: its release does nothing else.
    swallow: bool,
    /// Auto-hide: 0 = in place, 1 = slid below the window's bottom edge.
    slide: f32,
    slide_target: f32,
    /// The window preview card, its fade-in, the app hovered toward it (and for how long, s), a press on one of its
    /// items (index, on its close button), and an app list that changed under it.
    pub preview: Option<Preview>,
    preview_alpha: f32,
    hover_app: Option<(String, f32)>,
    preview_press: Option<PreviewPress>,
    preview_stale: bool,
    /// The jump list rows of the open app menu.
    jump: Vec<jump_list::Item>,
    /// The widgets on this dock, and the whole stored strip (apps included) for their order.
    pub widgets: Widgets,
    pub layout_items: Vec<Item>,
    /// Extra window height for a popup (CSS px), at most `max_room`.
    pub room: f32,
    popup_closed: Option<Instant>,
    pub max_room: f32,
    /// Left / right: the painted strip folded into a column (ui/fold.rs), from the last frame.
    fold: Option<Fold>,
    /// Apps scrolled past the strip's start (CSS px) when they do not all fit on screen.
    scroll: [f32; 2],
    /// The visible part of the app strip [0] and of the widget strip [1] while they scroll: (x, width in layout px,
    /// most scroll). None when it fits.
    views: [Option<(f32, f32, f32)>; 2],
    /// Widget indices belonging to the contiguous scrolled widget run (`views[1]`).
    widget_scroll_ids: Vec<usize>,
    /// Dragging the app strip's scroll bar: the pointer's offset from the thumb's start.
    sbar: Option<(usize, f32)>,
    /// The real window (CSS px); `window` is the strip's, turned a quarter on a side bar.
    screen: (f32, f32),
    /// Adaptive bar: 0 = floating capsule, 1 = stretched along the whole edge; `wide` = a maximized app is in front.
    full: f32,
    /// Eased width of the auto-balanced Search widget (0 = inactive / uninitialized).
    search_w: f32,
    pub wide: bool,
    grab: Option<Grab>,
    resize: Option<Resize>,
    pull: Option<Pull>,
    wdrag: Option<WidgetDrag>,
    adrag: Option<AppsDrag>,
    /// The Start button dragged along the bar.
    sdrag: Option<AppsDrag>,
    /// The widget drop playing now, if any (one at a time: a second one finishes the first).
    pub melt: Option<Melt>,
    /// The widget removed last (its index and instance), until the stored layout drops it.
    leaving: Option<(usize, String)>,
    /// A floating widget card being carried near this bar (CSS px in this window), for the liquid reach.
    pub lure: Option<[f32; 4]>,
    /// Lucent's Start menu pins (launch paths), for the Â« Ã‰pingler au menu DÃ©marrer Â» choice.
    pub start_pins: Vec<String>,
    start_list: Option<Vec<serde_json::Value>>,
    /// The window's distance from its edge as main.rs last placed it (CSS px, toward the screen centre).
    pub placed: f32,
    primary: bool,
    work_height: f32,
    window_y: f32,
    attention_apps: HashSet<String>,
    attention_phase: Option<(bool, Instant)>,
    /// A second command an action asked for (Â« Ã‰pingler au dock et au menu DÃ©marrer Â»).
    pub pending_cmd: Option<Command>,
    /// Widget side effects chosen in the dock's own menu (hidden icons, Start power): sent with the next frame.
    pending_acts: Vec<Act>,
    /// Eased adaptive foreground ink over bright live glass (0 = white, 1 = dark `#111113`).
    pub glass_ink: f32,
}

fn approach(v: &mut f32, target: f32, k: f32, eps: f32) -> bool {
    *v += (target - *v) * k;
    if (target - *v).abs() < eps {
        *v = target;
        false
    } else {
        true
    }
}

/// Inside the rounded capsule `r` (signed distance <= 0).
/// Â« Ambiance Musique Â» on live glass: a light cover tint (1.0 washed the desktop out) and a saturation boost.
pub const MUSIC_TINT: f32 = 0.55;

/// How much colour a cover really has, 0..1: a black / white / grey cover (its palette is noise) gives 0, and then
/// Â« Ambiance Musique Â» leaves the glass as it is (a B&W album had the red wallpaper pushed to pink).
pub fn music_weight(p: &[[f32; 3]; 3]) -> f32 {
    smoothstep01((saturation(music_colour(p)) - 0.15) / 0.35)
}

/// HSV saturation: a dark green is as colourful as a bright one; black, white and grey are 0.
fn saturation(c: [f32; 3]) -> f32 {
    let (hi, lo) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
    if hi < 0.06 { 0.0 } else { (hi - lo) / hi }
}

/// The cover's most colourful palette entry.
fn music_colour(p: &[[f32; 3]; 3]) -> [f32; 3] {
    *p.iter().max_by(|a, b| saturation(**a).total_cmp(&saturation(**b))).unwrap_or(&p[0])
}
pub fn music_tint(p: &[[f32; 3]; 3]) -> f32 {
    MUSIC_TINT * music_weight(p)
}

/// The glass veil leans toward the cover's mean colour, darkened, with a little more saturation, all in proportion to
/// how colourful the cover is.
pub fn music_veil(frost: &mut lucent_render::Frost, p: &[[f32; 3]; 3]) {
    let w = music_weight(p);
    // The most colourful entry brought to a visible brightness (a dark cover's green would read as black).
    let c = music_colour(p);
    let hi = c[0].max(c[1]).max(c[2]).max(1e-3);
    let m = |i: usize| c[i] / hi * 0.55;
    for i in 0..3 {
        frost.tint_rgb[i] += (m(i) - frost.tint_rgb[i]) * w;
    }
    frost.tint += (frost.tint.max(0.42) - frost.tint) * w;
    frost.vibrancy *= 1.0 + (MUSIC_VIBRANCY - 1.0) * w;
    // A dark cover keeps dark edges, colourful or not: the white rim / bevel fade with its brightness.
    let raw = |i: usize| (p[0][i] + p[1][i] + p[2][i]) / 3.0;
    let lum = 0.2126 * raw(0) + 0.7152 * raw(1) + 0.0722 * raw(2);
    frost.rim *= smoothstep01(lum / 0.45);
}

/// The thin dark outline the glass gets under a dark cover (black album: black edges), alpha 0..0.6.
pub fn music_edge(p: &[[f32; 3]; 3]) -> f32 {
    let raw = |i: usize| (p[0][i] + p[1][i] + p[2][i]) / 3.0;
    let lum = 0.2126 * raw(0) + 0.7152 * raw(1) + 0.0722 * raw(2);
    0.6 * (1.0 - smoothstep01(lum / 0.45))
}
fn smoothstep01(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
pub const MUSIC_VIBRANCY: f32 = 1.7;

/// Half-width of the separator's drag handle, CSS px.
const SEP_GRAB: f32 = 7.0;

pub fn in_capsule(r: [f32; 4], radius: f32, p: (f32, f32)) -> bool {
    let (hw, hh) = (r[2] / 2.0, r[3] / 2.0);
    let rr = radius.min(hw).min(hh).max(0.0);
    let qx = (p.0 - r[0] - hw).abs() - hw + rr;
    let qy = (p.1 - r[1] - hh).abs() - hh + rr;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rr <= 0.0
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewPress {
    Window(usize, bool),
    Control(PreviewAction),
}

impl Dock {
    pub fn new(settings: Settings, lang: Lang) -> Dock {
        let theme = theme::theme(&settings.theme, &settings.accent);
        let size = theme::size(&settings.size);
        let side = settings.side();
        let mut dock = Dock {
            droplet: Droplet::new(size.height),
            beat: 0.0,
            media_active: true,
            beat_avg: 0.0,
            beat_top: 0.0,
            beat_phase: 0.0,
            settings,
            lang,
            theme,
            size,
            apps: Vec::new(),
            icons: Layers::default(),
            pictures: Default::default(),
            media: None,
            media_frame: 0,
            ambient: None,
            menu: None,
            window: (1.0, 1.0),
            cursor: (-1.0e4, -1.0e4),
            app_vol: None,
            app_vol_wheel: None,
            pill_w: 0.0,
            search_w: 0.0,
            layout: DockLayout { width: 0.0, items: Vec::new() },
            pos: HashMap::new(),
            alpha: HashMap::new(),
            dots: HashMap::new(),
            mag: Magnifier::default(),
            motion: Vec::new(),
            best: None,
            over_strip: false,
            label: 0.0,
            label_app: None,
            press: None,
            last_modified_click: None,
            shift: false,
            drag: None,
            tray_press: None,
            last_tray_click: None,
            pin_slot: None,
            pending: None,
            swallow: false,
            slide: 0.0,
            slide_target: 0.0,
            preview: None,
            preview_alpha: 0.0,
            hover_app: None,
            preview_press: None,
            jump: Vec::new(),
            preview_stale: false,
            widgets: Widgets::new(Vec::new()),
            layout_items: vec![Item { instance: "apps-default".into(), widget: "apps".into(), span: Span::Auto }],
            room: 0.0,
            popup_closed: None,
            max_room: f32::MAX,
            full: 0.0,
            wide: false,
            grab: None,
            resize: None,
            pull: None,
            wdrag: None,
            adrag: None,
            sdrag: None,
            melt: None,
            leaving: None,
            lure: None,
            start_pins: Vec::new(),
            start_list: None,
            placed: 0.0,
            primary: false,
            work_height: 1.0,
            window_y: 0.0,
            attention_apps: HashSet::new(),
            attention_phase: None,
            pending_cmd: None,
            pending_acts: Vec::new(),
            fold: None,
            scroll: [0.0; 2],
            views: [None, None],
            widget_scroll_ids: Vec::new(),
            sbar: None,
            screen: (1.0, 1.0),
            glass_ink: 0.0,
        };
        dock.widgets.side = side;
        dock
    }

    pub fn set_primary(&mut self, primary: bool) {
        self.primary = primary;
    }

    /// Only the primary horizontal capsule can move freely.
    pub fn free_position(&self) -> bool {
        self.primary && !self.settings.dock_snap && !self.side() && !self.settings.full_bar()
    }

    fn free_anchor(&self) -> DockAnchor {
        self.settings.floating_dock_anchor.unwrap_or(DockAnchor { x: 0.5, y: if self.settings.top() { 0.0 } else { 1.0 } })
    }

    /// Keep the transparent strip monitor-wide and give popups room toward the screen centre.
    pub fn placement(&self, work: RECT, scale: f64) -> RECT {
        if !self.free_position() {
            return crate::overlay::bar_rect(work, scale, f64::from(self.window_height()), f64::from(PAD), self.settings.edge_offset(), &self.settings.position);
        }
        let span = work.bottom - work.top;
        let height = ((f64::from(self.window_height()) * scale).round() as i32).clamp(1, span.max(1));
        let pill_h = (f64::from(self.size.height) * scale).round() as f32;
        let pill_y = anchored_position(span as f32, pill_h, self.free_anchor().y);
        let pad = (f64::from(PAD) * scale).round() as f32;
        let before = if self.top() { pad } else { height as f32 - pill_h - pad };
        let y = ((pill_y - before).round() as i32).clamp(0, (span - height).max(0));
        RECT { top: work.top + y, bottom: work.top + y + height, ..work }
    }

    /// Record the actual native strip origin so subsequent pointer moves remain in work-area coordinates.
    pub fn set_placement(&mut self, work: RECT, rect: RECT, scale: f64) {
        self.placed = self.settings.edge_offset() as f32;
        self.work_height = ((work.bottom - work.top) as f64 / scale) as f32;
        self.window_y = ((rect.top - work.top) as f64 / scale) as f32;
    }

    /// A top dock opens menus and flyouts downward.
    pub fn top(&self) -> bool {
        // A left bar is folded from a top strip (its popups open away from the edge), a right one from a bottom strip.
        if self.free_position() { self.free_anchor().y <= 0.5 } else { self.settings.top() || self.settings.position == "left" }
    }

    /// Left / right: a column (ui/fold.rs).
    pub fn side(&self) -> bool {
        self.settings.side()
    }

    /// A screen point (CSS px in the window) -> the strip the dock lays out (itself on a top / bottom bar).
    fn unfold(&self, p: (f32, f32)) -> (f32, f32) {
        self.fold.as_ref().map_or(p, |f| f.to_virtual(p))
    }

    /// A strip rect -> the window (None: not drawn).
    fn to_window(&self, r: [f32; 4]) -> Option<[f32; 4]> {
        self.fold.as_ref().map_or(Some(r), |f| f.rect(r))
    }

    /// The capsule as drawn in the window (the column on a side bar).
    pub fn screen_pill(&self) -> [f32; 4] {
        self.fold.as_ref().map_or(self.pill(), |f| f.col)
    }

    /// Where the capsule rests in the window (what the capture covers).
    pub fn screen_target_pill(&self) -> [f32; 4] {
        let Some(f) = &self.fold else { return self.target_pill() };
        let rest = self.target_pill();
        let mut c = f.col;
        c[0] = if self.top() { rest[1] } else { rest[1] + rest[3] - c[2] };
        c
    }

    /// Left / right: the strip as painted now folded into a column; None on a top / bottom bar.
    fn make_fold(&self, tiles: &[(usize, [f32; 4])]) -> Option<Fold> {
        if !self.side() {
            return None;
        }
        let pill = self.pill();
        let slots: Vec<Slot> = self
            .layout
            .items
            .iter()
            .filter_map(|it| {
                let v = match it.node {
                    Node::Widget(k) => tiles.iter().find(|t| t.0 == k)?.1,
                    node => self.rect_of(&self.key(node), it.w),
                };
                Some(Slot { v, hidden: matches!(it.node, Node::Separator | Node::Empty) })
            })
            .collect();
        let popups: Vec<[f32; 4]> = self.menu.as_ref().map(|m| m.rect).into_iter().chain(self.widgets.flyout_rect()).chain(self.preview.as_ref().map(|pv| pv.rect)).collect();
        Some(Fold::new(self.top(), pill, &slots, &popups, self.screen, self.window.1, self.size.padding + 2.0, self.size.gap.max(4.0)))
    }

    /// 1 while the bar should span its whole edge (Â« Pleine largeur Â», or adaptive with a maximized app in front).
    fn full_target(&self) -> f32 {
        let s = &self.settings;
        if s.side() || self.free_position() {
            return 0.0;
        }
        if s.full_bar() || (s.adaptive_bar && !s.side() && self.wide) { 1.0 } else { 0.0 }
    }

    /// Settings saved from the Settings panel (or a recipe): theme, size and language take effect on the next frame;
    /// an open menu closes (its labels and size are stale).
    pub fn apply_settings(&mut self, settings: Settings, lang: Lang) {
        self.theme = theme::theme(&settings.theme, &settings.accent);
        if settings.size != self.settings.size {
            self.size = theme::size(&settings.size);
            self.droplet = Droplet::new(self.size.height);
        }
        if lang != self.lang {
            self.lang = lang;
            self.menu = None;
        }
        if self.settings.app_preview_controls && !settings.app_preview_controls {
            if let Some(preview) = &mut self.preview {
                preview.set_controls(Vec::new());
            }
            self.preview_press.take_if(|press| matches!(press, PreviewPress::Control(_)));
        }
        self.widgets.side = settings.side();
        self.settings = settings;
        if !self.side() {
            self.fold = None;
        }
    }

    /// The stored layout (`widgets::layout`): the widgets in it replace the current ones (their data is kept).
    /// The picker changed the layout: the widgets that stay keep their state.
    pub fn reload_layout(&mut self, items: Vec<Item>) {
        // Glide positions are keyed by widget index, which a reorder reshuffles: carry each one over by instance, or
        // every tile jumps to its old neighbour's place before gliding (the Â« they go back when I let go Â» report).
        let old: Vec<(String, f32)> = self.widgets.items.iter().enumerate().filter_map(|(k, it)| Some((it.instance.clone(), *self.pos.get(&Key::Widget(k))?))).collect();
        self.widgets.relayout(items.clone());
        self.layout_items = items;
        self.pos.retain(|k, _| !matches!(k, Key::Widget(_)));
        for (k, it) in self.widgets.items.iter().enumerate() {
            if let Some((_, x)) = old.iter().find(|(inst, _)| *inst == it.instance) {
                self.pos.insert(Key::Widget(k), *x);
            }
        }
    }

    pub fn set_layout(&mut self, items: Vec<Item>) {
        let data = std::mem::take(&mut self.widgets.data);
        self.widgets = Widgets::new(items.clone());
        self.widgets.data = data;
        self.widgets.side = self.side();
        self.layout_items = items;
        // Debug builds: `LUCENT_OPEN_FLYOUT=<widget id>` opens that widget's flyout at start (screenshots without
        // driving the user's mouse).
        #[cfg(debug_assertions)]
        if let Ok(id) = std::env::var("LUCENT_OPEN_FLYOUT") {
            self.widgets.open_widget(&id);
        }
    }

    /// The strip entries with this frame's widget widths.
    fn strip(&self) -> Vec<Strip> {
        Widgets::strip(&self.layout_items, &self.widgets)
            .into_iter()
            .filter_map(|e| match e {
                widgets::StripEntry::Apps => Some(Strip::Apps(self.apps.len())),
                widgets::StripEntry::Widget(k) => {
                    let w = self.widgets.widths[k];
                    (w > 0.0).then_some(Strip::Widget(k, w))
                }
            })
            .collect()
    }

    /// Wheel delta over the dock (`dx`: horizontal, where winit negates Win32 `WM_MOUSEHWHEEL` so right < 0;
    /// `dy`: vertical, + = away from the user). Horizontal touchpad/wheel input scrolls the strip directly without
    /// changing app or widget volume; vertical input keeps its existing routing.
    pub fn wheel(&mut self, dx: f32, dy: f32) {
        if dx != 0.0 && dx.abs() >= dy.abs() {
            if !in_capsule(self.pill(), self.radius(), self.cursor) || self.widgets.flyout_rect().is_some_and(|r| inside(r, self.cursor)) {
                return;
            }
            // Prefer the scrolling strip under the pointer; otherwise scroll whichever strip is overflowing so
            // two-finger horizontal swipes work anywhere along a crowded dock.
            let strip = (0..2)
                .find(|&k| self.strip_window(k).is_some_and(|(x, w)| self.cursor.0 >= x && self.cursor.0 <= x + w))
                .or_else(|| (0..2).find(|&k| self.views[k].is_some()));
            if let Some(k) = strip {
                // Win32 WM_MOUSEHWHEEL (+right) is negated by winit (dx < 0 = right). In LTR, scrolling right
                // increases `scroll`; in RTL, scrolling left (dx > 0) reveals items further to the left.
                let dir = if self.rtl() { dx } else { -dx };
                self.scroll[k] = (self.scroll[k] + dir * 60.0).clamp(0.0, self.max_scroll(k));
            }
            return;
        }
        if dy == 0.0 {
            return;
        }
        // Over an app that plays sound the vertical wheel sets its volume; elsewhere on a scrolling strip it scrolls it.
        if let Some(Key::App(id)) = self.key_at(self.cursor) {
            if self.app_volume(&id, dy) {
                return;
            }
        }
        for k in 0..2 {
            let Some((x, w)) = self.strip_window(k) else { continue };
            if self.cursor.0 < x || self.cursor.0 > x + w || !in_capsule(self.pill(), self.radius(), self.cursor) {
                continue;
            }
            // Widgets that take the wheel themselves keep it.
            if let Some(Key::Widget(i)) = self.key_at(self.cursor) {
                if self.widgets.items.get(i).is_some_and(|it| matches!(it.widget.as_str(), "volume" | "brightness" | "media" | "desktops")) {
                    break;
                }
            }
            self.scroll[k] = (self.scroll[k] - dy * 60.0).clamp(0.0, self.max_scroll(k));
            return;
        }
        self.widgets.input.wheel += dy;
    }

    /// The wheel over an app icon sets that app's own volume (its mixer session, matched by exe). False when the
    /// app plays no sound (no session): the wheel then does what it did before.
    fn app_volume(&mut self, id: &str, lines: f32) -> bool {
        use crate::widgets::media::{exe_key, same_app};
        let Some(app) = self.apps.iter().find(|a| a.id == id) else { return false };
        let key = exe_key(app.exe_path.as_deref().unwrap_or(&app.id));
        let mixer = self.widgets.data.get("mixer");
        let Some(s) = mixer.as_array().into_iter().flatten().find(|s| !s.get("isSystem").and_then(serde_json::Value::as_bool).unwrap_or(false) && same_app(&key, &exe_key(s.get("exe").and_then(serde_json::Value::as_str).unwrap_or("")))) else {
            return false;
        };
        let pid = s.get("pid").and_then(serde_json::Value::as_u64).unwrap_or(0) as u32;
        let real = s.get("volume").and_then(serde_json::Value::as_f64).unwrap_or(0.0);
        // Several notches before the mixer reports back: build on the last value sent.
        let current = match self.app_vol {
            Some((p, v, at, _)) if p == pid && at.elapsed().as_secs_f32() < 2.0 => v,
            _ => real,
        };
        let v = (current + crate::widgets::audio::wheel_step(lines, &mut self.app_vol_wheel, self.settings.app_volume_step as f64) as f64).clamp(0.0, 100.0);
        self.app_vol = Some((pid, v, std::time::Instant::now(), id.to_string()));
        self.widgets.push_act(crate::widgets::Act::AppVolume(pid, v.round() as u32));
        true
    }

    /// A key for the focused widget.
    pub fn key_input(&mut self, k: KeyIn) {
        self.widgets.input.keys.push(k);
    }

    /// The dock lost the keyboard (a click elsewhere): a focus-taking flyout closes.
    pub fn focus_lost(&mut self) -> bool {
        self.widgets.wants_focus() && self.widgets.close()
    }

    pub fn rtl(&self) -> bool {
        self.lang.is_rtl()
    }

    /// The window's height, CSS px.
    pub fn window_height(&self) -> f32 {
        if self.side() {
            return SIDE_ACROSS;
        }
        self.compact_height() + self.room
    }

    fn compact_height(&self) -> f32 {
        2.0 * PAD + self.size.height + self.settings.adaptive_lift() as f32 + COMPACT_ROOM
    }

    fn needs_popup_space(&self) -> bool {
        self.menu.is_some() || self.preview.is_some() || self.widgets.flyout.is_some() || self.dropping()
    }

    fn reserve_popup_space(&mut self) {
        if self.side() || !self.needs_popup_space() {
            return;
        }
        self.popup_closed = None;
        // Measure from the actual client area. A delayed WM_SIZE must not add
        // the same missing height twice.
        let mut extra = POPUP_ROOM - COMPACT_ROOM;
        if let Some(menu) = &self.menu {
            // Match the menu's 4 px cursor gap and 8 px outer margin.
            extra = extra.max(menu.rect[3] + 12.0 - COMPACT_ROOM);
        }
        let need = self.widgets.room_needed();
        if need > 0.5 {
            extra = extra.max((self.screen.1 + need - self.compact_height()).ceil());
        }
        self.room = self.room.max(extra).min(self.max_room.max(0.0));
    }

    /// Called by the monitor tick even when the last animation has settled.
    pub fn compact_if_idle(&mut self, now: Instant) -> bool {
        if self.room == 0.0 || self.side() || self.holds() || self.dropping() {
            self.popup_closed = None;
            return false;
        }
        if now.duration_since(*self.popup_closed.get_or_insert(now)) < POPUP_GRACE {
            return false;
        }
        self.popup_closed = None;
        self.room = 0.0;
        true
    }

    pub fn set_window(&mut self, w: f32, h: f32) {
        // Keep the pointer, hit targets and the animation's origin at the same
        // desktop position when a bottom window grows upwards.
        if !self.side() && self.screen.1 > 1.0 && h != self.screen.1 {
            let dy = if self.top() { 0.0 } else { h - self.screen.1 };
            self.cursor.1 += dy;
            if let Some(press) = &mut self.press {
                press.at.1 += dy;
            }
            if let Some(pull) = &mut self.pull {
                pull.at.1 += dy;
            }
            self.widgets.input.cursor.1 += dy;
            if let Some((_, y, _)) = &mut self.widgets.input.press_at {
                *y += dy;
            }
            if let Some(f) = &mut self.widgets.flyout {
                f.rect[1] += dy;
                if let Some((from, _)) = &mut f.slide {
                    from[1] += dy;
                }
            }
            if let Some(p) = &mut self.preview {
                p.translate_y(dy);
            }
            if let Some(menu) = self.menu.take() {
                self.menu = Some(menu.resized(dy, (w, h), self.rtl(), self.top()));
            }
        }
        // A side bar lays out the strip in its window turned a quarter (the screen's height is the strip's width).
        self.screen = (w.max(1.0), h.max(1.0));
        let (w, h) = if self.side() { (h, SIDE_STRIP_ROOM) } else { (w, h) };
        self.window = (w.max(1.0), h.max(1.0));
    }

    /// Capsule corner radius (the setting, clamped to a full pill); square corners once stretched edge to edge.
    pub fn radius(&self) -> f32 {
        (self.settings.dock_radius as f32).clamp(0.0, self.size.height / 2.0) * (1.0 - self.full)
    }

    /// How far an adaptive capsule floats above its window's edge now (0 once stretched).
    fn lift(&self) -> f32 {
        if self.free_position() { 0.0 } else { self.settings.adaptive_lift() as f32 * (1.0 - self.full) }
    }

    /// The capsule at its resting place (no auto-hide slide): centred, stretched toward the window's width as it fills.
    fn rest_pill(&self, w: f32) -> [f32; 4] {
        let h = self.size.height;
        if self.free_position() {
            let a = self.free_anchor();
            let y = anchored_position(self.work_height, h, a.y) - self.window_y;
            return [anchored_position(self.window.0, w, a.x), y, w, h];
        }
        let w = w + (self.window.0 - w).max(0.0) * self.full;
        let y = if self.top() { PAD + self.lift() } else { self.window.1 - PAD - h - self.lift() };
        [(self.window.0 - w) / 2.0, y, w, h]
    }

    fn pill_of(&self, w: f32) -> [f32; 4] {
        let mut r = self.rest_pill(w);
        // Â« Glissement Â» slides all the way out; Â« Moderne Â» sinks a third of the way while it shrinks and fades;
        // Â« Fondu Â» stays in place and only fades.
        let travel = match self.settings.auto_hide_style.as_str() {
            "fade" => 0.0,
            "scale" => 0.35,
            _ => 1.0,
        };
        let d = self.slide * travel * (PAD + r[3] + self.lift());
        r[1] += if self.top() { -d } else { d };
        if self.settings.auto_hide_style == "scale" {
            let k = 1.0 - 0.12 * self.slide;
            let (cx, cy) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            r = [cx - r[2] * k / 2.0, cy - r[3] * k / 2.0, r[2] * k, r[3] * k];
        }
        r
    }

    /// The whole dock's opacity (auto-hide Â« Fondu Â» / Â« Moderne Â»).
    pub fn opacity(&self) -> f32 {
        match self.settings.auto_hide_style.as_str() {
            "fade" | "scale" => 1.0 - self.slide,
            _ => 1.0,
        }
    }

    /// The capsule as drawn now.
    /// Auto-hide progress, 0 = at rest, 1 = fully away (the perf log and the tests read it).
    pub fn slide_amount(&self) -> f32 {
        self.slide
    }

    pub fn pill(&self) -> [f32; 4] {
        self.pill_of(self.pill_w)
    }

    /// Where the capsule is heading, at rest (what the capture should cover: a slide never moves the capture).
    pub fn target_pill(&self) -> [f32; 4] {
        self.rest_pill(self.layout.width.max(self.pill_w))
    }

    /// The parts of the window that take the mouse: the capsule, an open menu, the preview card and its bridge.
    pub fn interactive_at(&self, p: (f32, f32)) -> bool {
        let p = self.unfold(p);
        self.menu.as_ref().is_some_and(|m| m.contains(p))
            || self.preview.as_ref().is_some_and(|pv| pv.contains(p))
            || self.widgets.flyout_rect().is_some_and(|r| inside(r, p))
            || in_capsule(self.pill(), self.radius(), p)
            || self.bar_handle(p).is_some()
    }

    /// A press or a drag holds the mouse whatever is under it.
    pub fn holds_pointer(&self) -> bool {
        self.tray_press.is_some() || self.sbar.is_some() || self.press.is_some() || self.drag.is_some() || self.preview_press.is_some() || self.widgets.input.active.is_some() || self.grab.is_some() || self.resize.is_some() || self.pull.is_some() || self.wdrag.is_some() || self.adrag.is_some() || self.sdrag.is_some()
    }

    /// Something open keeps an auto-hiding dock on screen: a menu, a preview card, a press or a drag.
    pub fn holds(&self) -> bool {
        self.menu.is_some() || self.preview.is_some() || self.widgets.flyout.is_some() || self.pin_slot.is_some() || self.holds_pointer()
    }

    /// Auto-hide has it slid away, or on its way out.
    pub fn slid_away(&self) -> bool {
        self.slide_target > 0.5
    }

    /// Auto-hide: slide out (true) or back in.
    pub fn set_hidden(&mut self, hidden: bool) {
        self.slide_target = if hidden { 1.0 } else { 0.0 };
        if hidden {
            self.dismiss();
        }
    }

    /// Something is animating that the scene must keep drawing (a widget drop).
    pub fn dropping(&self) -> bool {
        self.melt.is_some() || self.pull.is_some() || self.lure.is_some()
    }

    /// The app icon's resting rect (no magnification, no slide), CSS px in the window: the genie's target.
    pub fn icon_rect(&self, app_id: &str) -> Option<[f32; 4]> {
        let pill = self.rest_pill(self.pill_w);
        let cx = pill[0] + pill[2] / 2.0 + self.pos.get(&Key::App(app_id.to_string())).copied()?;
        let cy = pill[1] + pill[3] / 2.0;
        let s = self.size.icon;
        self.to_window([cx - s / 2.0, cy - s / 2.0, s, s])
    }

    /// Every listed window with its app's icon rect (`icon_rect`).
    pub fn window_icons(&self) -> Vec<(i64, [f32; 4])> {
        self.apps.iter().filter_map(|a| Some((a, self.icon_rect(&a.id)?))).flat_map(|(a, r)| a.windows.iter().map(move |w| (w.hwnd, r))).collect()
    }

    pub fn on_shelf(&self, p: (f32, f32)) -> bool {
        let p = self.unfold(p);
        let w = &self.widgets;
        let open = w.open_index().filter(|&i| w.items[i].widget == "shelf").and(w.flyout_rect());
        open.is_some_and(|r| inside(r, p)) || w.items.iter().zip(&w.tiles).any(|(it, r)| it.widget == "shelf" && inside(*r, p))
    }

    // Use resting positions so opening the gap cannot change its own hit test.
    fn pin_center(&self, slot: &layout::Placed) -> Option<f32> {
        if self.side() {
            let r = self.to_window(self.rect_of(&self.key(slot.node), slot.w))?;
            Some(r[1] + r[3] / 2.0)
        } else {
            let pill = self.pill();
            Some(pill[0] + (pill[2] - self.layout.width) / 2.0 + slot.x + slot.w / 2.0)
        }
    }

    pub fn pin_destination(&self, p: (f32, f32)) -> Option<usize> {
        if !in_capsule(self.screen_pill(), self.radius(), p) || self.on_shelf(p) {
            return None;
        }
        // A bar without the apps widget has nowhere to show pins.
        self.layout.get(Node::Separator)?;
        let at = if self.side() { p.1 } else { p.0 };
        let index = self.layout.items.iter().filter(|s| matches!(s.node, Node::App(_)))
            .filter_map(|s| self.pin_center(s))
            .filter(|&c| if self.rtl() { c > at } else { c < at }).count();
        let max = self.settings.apps_max as usize;
        Some(if max > 0 { index.min(max - 1) } else { index })
    }

    pub fn preview_pin(&mut self, slot: Option<usize>) -> bool {
        if self.pin_slot == slot {
            return false;
        }
        self.pin_slot = slot;
        if slot.is_some() {
            self.close_preview();
        }
        true
    }

    /// Draw in screen coordinates after folding a side bar into its column.
    fn pin_marker(&self) -> Option<[f32; 4]> {
        let slot = self.pin_slot?;
        let [x, y, w, h] = self.screen_pill();
        let len = self.size.icon * 0.85;
        let after = slot >= self.apps.len();
        let mut at = if self.apps.is_empty() {
            if self.side() { y + h / 2.0 } else { self.pin_center(&self.layout.get(Node::Empty)?)? }
        } else {
            let node = self.layout.get(Node::App(slot.min(self.apps.len() - 1)))?;
            let step = if self.side() { self.tile() + self.size.gap.max(4.0) } else { node.w + layout::SLOT_GAP };
            self.pin_center(&node)? + if after != self.rtl() { step / 2.0 } else { -step / 2.0 }
        };
        if self.side() {
            Some([x + (w - len) / 2.0, at - 1.5, len, 3.0])
        } else {
            if let Some((left, width)) = self.strip_window(0) {
                // A strip narrower than 4 px would give `clamp` its bounds the wrong way round, and that panics.
                at = at.clamp(left + 2.0, (left + width - 2.0).max(left + 2.0));
            }
            Some([at - 1.5, y + (h - len) / 2.0, 3.0, len])
        }
    }

    /// The app window a drag held over `p` brings forward: the icon's last active window.
    pub fn drag_hover_window(&self, p: (f32, f32)) -> Option<i64> {
        let Some(Key::App(id)) = self.key_at(self.unfold(p)) else { return None };
        let app = self.apps.iter().find(|a| a.id == id)?;
        app.windows.first().map(|w| w.hwnd)
    }

    /// The window a left press on an app icon would activate (its genie snapshot can start on the press).
    pub fn pressed_window(&self) -> Option<i64> {
        let Some(Press { key: Some(Key::App(id)), button: Button::Left, app_click: None, .. }) = &self.press else { return None };
        match self.click_target(id)? {
            Command::Activate(h) => Some(h),
            _ => None,
        }
    }

    /// Live DWM thumbnail boxes of the preview card, once it has faded in.
    pub fn live_thumbs(&self) -> Vec<(i64, [f32; 4])> {
        match &self.preview {
            Some(pv) if self.preview_alpha > 0.98 => pv.live().into_iter().filter_map(|(h, r)| Some((h, self.to_window(r)?))).collect(),
            _ => Vec::new(),
        }
    }

    pub fn preview_target(&self) -> Option<&preview_actions::Target> {
        if !self.settings.app_preview_controls {
            return None;
        }
        self.preview.as_ref()?.target.as_ref()
    }

    pub fn set_preview_controls(&mut self, target: &preview_actions::Target, actions: Vec<PreviewAction>) -> bool {
        if !self.settings.app_preview_controls {
            return false;
        }
        let Some(pv) = self.preview.as_mut().filter(|pv| pv.target.as_ref() == Some(target)) else { return false };
        if pv.controls == actions {
            return false;
        }
        pv.set_controls(actions);
        true
    }

    fn close_preview(&mut self) {
        self.preview = None;
        self.preview_alpha = 0.0;
        self.preview_press = None;
    }

    /// The card for `app_id` over its icon (titles shortened with `m`).
    fn open_preview(&mut self, app_id: &str, m: &mut dyn Measure, s: f32) {
        let Some(i) = self.apps.iter().position(|a| a.id == app_id) else { return self.close_preview() };
        let Some(node) = self.layout.get(Node::App(i)) else { return self.close_preview() };
        let anchor = self.rect_of(&Key::App(app_id.to_string()), node.w);
        let style = TextStyle { size: preview::TITLE_FONT * s, weight: 400, icons: false };
        let title_of = |t: &str, max: f32| preview::ellipsize(t, max, |x| m.measure(x, style)[0] / s);
        let pill = self.pill();
        let below = self.top().then_some(pill[1] + pill[3]);
        let mut fresh = Preview::new(&self.apps[i], anchor, pill[1], below, self.window.0, self.rtl(), title_of);
        let same = self.preview.as_ref().is_some_and(|p| p.app == app_id);
        if let (Some(old), Some(new)) = (&self.preview, &mut fresh) {
            if same && old.target == new.target {
                new.set_controls(old.controls.clone());
            } else {
                self.preview_press = None;
            }
        }
        self.preview = fresh;
        if !same {
            self.preview_alpha = 0.0;
            self.preview_press = None;
        }
    }

    fn key(&self, node: Node) -> Key {
        match node {
            Node::Start => Key::Start,
            Node::App(i) => Key::App(self.apps.get(i).map(|a| a.id.clone()).unwrap_or_default()),
            Node::Empty => Key::Empty,
            Node::Separator => Key::Separator,
            Node::Desktop => Key::Desktop,
            Node::Widget(k) => Key::Widget(k),
        }
    }

    fn tile(&self) -> f32 {
        layout::start_tile(&self.size)
    }

    /// An item's rect now (slot, before magnification), CSS px in the window.
    fn rect_of(&self, key: &Key, w: f32) -> [f32; 4] {
        let pill = self.pill();
        let cx = pill[0] + pill[2] / 2.0 + self.pos.get(key).copied().unwrap_or(0.0);
        let grow = if *key == Key::Start { self.start_room(w) } else { 0.0 };
        [cx - w / 2.0, pill[1] + 1.0 + self.size.padding - grow / 2.0, w, self.tile() + grow]
    }

    /// The Start button's width (tiles) while the bar is scaled, from `tiles` (`px` wide) at the press: a picture cut
    /// at the top and bottom keeps its width, hence its zoom, so a thicker button shows more of it. Once whole, the
    /// button scales with the bar.
    fn kept_start(&self, tiles: f32, px: f32) -> f32 {
        let Some(m) = self.media.as_ref().filter(|_| self.settings.start_button_fit != "contain") else { return tiles };
        let whole = ((self.tile() + self.size.extra - 2.0) * m.w as f32 / m.h.max(1) as f32 + 2.0) / self.tile();
        if tiles <= whole {
            return tiles;
        }
        (px / self.tile()).max(whole).clamp(1.0, lucent_core::storage::settings::MAX_START_WIDTH as f32)
    }

    /// Height a « cover » picture gives the Start button (`w` wide) out of the room the pulled rim added: never more
    /// than what it takes to show the whole picture.
    fn start_room(&self, w: f32) -> f32 {
        match &self.media {
            // Round: as tall as its tile, or the circle would become an upright pill.
            Some(m) if !self.side() && !self.settings.start_button_round && self.settings.start_button_fit != "contain" => {
                let whole = (w - 2.0) * m.h as f32 / m.w.max(1) as f32 + 2.0;
                (whole - self.tile()).clamp(0.0, self.size.extra)
            }
            _ => 0.0,
        }
    }

    /// On the separator after the open apps (Â±`SEP_GRAB` px): its handle, which drags the whole group.
    fn separator_at(&self, p: (f32, f32)) -> bool {
        let Some(node) = self.layout.get(Node::Separator) else { return false };
        let r = self.rect_of(&Key::Separator, node.w);
        (p.0 - (r[0] + r[2] / 2.0)).abs() <= SEP_GRAB
    }

    /// The apps group dropped `dx` px from its place: it lands before the first widget whose centre is past its own
    /// (after the last one otherwise), the move saved like a widget's.
    /// The Start button let go `dx` from its slot: it takes the place before the first bar entry past its centre.
    fn drop_start(&mut self, dx: f32) -> Option<Command> {
        let half = self.layout.width / 2.0;
        let start = self.layout.get(Node::Start)?;
        let centre = start.x + start.w / 2.0 - half + dx;
        let past = |c: f32| if self.rtl() { c < centre } else { c > centre };
        let strip = self.strip();
        let centre_of = |e: &Strip| -> Option<f32> {
            match *e {
                Strip::Apps(_) => {
                    let xs: Vec<f32> = self.layout.items.iter().filter(|p| matches!(p.node, Node::App(_) | Node::Empty)).map(|p| p.x + p.w / 2.0 - half).collect();
                    (!xs.is_empty()).then(|| xs.iter().sum::<f32>() / xs.len() as f32)
                }
                Strip::Widget(k, _) => self.layout.get(Node::Widget(k)).map(|p| p.x + p.w / 2.0 - half),
            }
        };
        let slot = strip.iter().position(|e| centre_of(e).is_some_and(past)).unwrap_or(strip.len()) as u32;
        if slot == self.settings.start_slot {
            return None;
        }
        self.settings.start_slot = slot;
        Some(Command::Apply(NewSettings(Box::new(self.settings.clone()))))
    }

    fn drop_apps(&mut self, dx: f32) -> Option<Command> {
        let apps = self.layout_items.iter().find(|it| it.widget == "apps")?.instance.clone();
        let xs: Vec<f32> = self.layout.items.iter().filter(|p| matches!(p.node, Node::App(_) | Node::Separator)).map(|p| p.x + p.w / 2.0).collect();
        let centre = xs.iter().sum::<f32>() / xs.len().max(1) as f32 - self.layout.width / 2.0 + dx;
        let slots = self.widget_slots();
        let inst = |k: usize| self.widgets.items.get(k).map(|it| it.instance.clone());
        let past = |c: f32| if self.rtl() { c < centre } else { c > centre };
        let (anchor, after) = match slots.iter().find(|s| past(s.1)) {
            Some(s) => (inst(s.0)?, false),
            None => (inst(slots.last()?.0)?, true),
        };
        // Applied here at once: the items glide on from where the drag left them instead of jumping back to their old
        // places until the saved layout comes back.
        if let Some(from) = self.layout_items.iter().position(|it| it.instance == apps) {
            let moved = self.layout_items.remove(from);
            match self.layout_items.iter().position(|it| it.instance == anchor) {
                Some(a) => self.layout_items.insert(if after { a + 1 } else { a }, moved),
                None => self.layout_items.insert(from, moved),
            }
        }
        Some(Command::MoveWidget(apps, anchor, after))
    }

    /// What is under `p` inside the capsule; None = its background or outside it.
    fn key_at(&self, p: (f32, f32)) -> Option<Key> {
        if !in_capsule(self.pill(), self.radius(), p) {
            return None;
        }
        let views = [self.strip_window(0), self.strip_window(1)];
        self.layout.items.iter().map(|it| (self.key(it.node), it.w)).find(|(k, w)| {
            let r = self.rect_of(k, *w);
            let view = match k {
                Key::App(_) => views[0],
                Key::Widget(idx) if self.widget_scroll_ids.contains(idx) => views[1],
                _ => None,
            };
            if let Some((x, vw)) = view {
                if p.0 < x || p.0 > x + vw {
                    return false;
                }
            }
            // Slots take the capsule's whole height, and the 2 px between apps belong to them.
            p.0 >= r[0] - 1.0 && p.0 < r[0] + r[2] + 1.0
        }).map(|(k, _)| k).filter(|k| *k != Key::Separator && *k != Key::Empty)
    }

    /// Returns whether an attention change needs a redraw. The app list and drag order stay intact.
    pub fn set_attention_apps(&mut self, apps: HashSet<String>) -> bool {
        if self.attention_apps == apps {
            return false;
        }
        self.attention_apps = apps;
        true
    }

    fn attention_frame(&mut self, now: Instant, slots: &[(usize, f32, f32)]) -> (f32, Option<f32>) {
        let active = self.settings.app_attention_flash && !self.attention_apps.is_empty() && self.slide_target == 0.0
            && slots.iter().any(|&(i, _, _)| self.apps.get(i).is_some_and(|a| self.attention_apps.contains(&a.id)));
        if !active {
            self.attention_phase = None;
            return (1.0, None);
        }
        let (dim, due) = self.attention_phase.get_or_insert((true, now + ATTENTION_HALF_PERIOD));
        if now >= *due {
            *dim = !*dim;
            *due = now + ATTENTION_HALF_PERIOD;
        }
        (if *dim { 0.2 } else { 1.0 }, Some((*due - now).as_secs_f32()))
    }

    /// Apply a fresh app list (saved order first); returns the icon keys the loader must fetch.
    pub fn set_apps(&mut self, list: Vec<AppEntry>) -> Vec<String> {
        if self.drag.is_some() {
            self.pending = Some(list);
            return Vec::new();
        }
        self.apps = drag::order_by(list, |a| a.id.as_str(), &self.settings.app_order, self.settings.apps_max as usize);
        // The user's own pictures replace the app icons (`media:` keys, loaded like the others).
        for a in &mut self.apps {
            if let Some(name) = self.settings.app_icons.get(&a.id) {
                a.icon_key = format!("media:{name}");
            }
        }
        // A live dock stays hidden until its first capture, which needs the pill's width before any `frame` ran
        // (the Â« no apps Â» label width is measured there; the capture margin covers it meanwhile).
        // A side column keeps the Start button square.
        let start_w = if self.side() { 1.0 } else { self.settings.start_button_width as f32 };
        let strip = self.strip();
        self.layout = self.fit_layout(start_w, &strip, 0.0);
        self.preview_stale = self.preview.is_some();
        if let Some(Menu { target: Target::App(id), .. }) = &self.menu {
            if !self.apps.iter().any(|a| &a.id == id) {
                self.menu = None;
            }
        }
        self.publish_start_pins();
        let keys: Vec<String> = self.apps.iter().map(|a| a.icon_key.clone()).collect();
        keys.into_iter().filter(|k| self.icons.should_load(k)).collect()
    }

    /// The Start menu's Â« Pinned Â» grid: Lucent's own Start pins once the user chose any (`kv.start_pins`), else the
    /// dock pins in dock order (as before the choice existed).
    fn publish_start_pins(&mut self) {
        // Whatever the list holds, an app that is not installed any more is not a tile.
        let alive = |p: &serde_json::Value| p.get("path").and_then(|v| v.as_str()).is_some_and(lucent_core::win32::apps_enum::target_alive);
        let pins: Vec<serde_json::Value> = match &self.start_list {
            Some(list) => list.iter().filter(|p| alive(p)).cloned().collect(),
            None => self.apps.iter().filter_map(|a| a.pinned_path.as_ref().map(|p| serde_json::json!({ "name": a.name, "path": p, "iconKey": a.icon_key }))).collect(),
        };
        self.start_pins = pins.iter().filter_map(|p| p.get("path").and_then(|v| v.as_str()).map(str::to_string)).collect();
        self.widgets.data.apply("dock:pins", serde_json::Value::Array(pins));
    }

    /// The Start grid as it is now (to start Lucent's own list from it).
    pub fn start_pin_values(&self) -> Vec<serde_json::Value> {
        self.widgets.data.get("dock:pins").as_array().cloned().unwrap_or_default()
    }

    /// Lucent's own Start pins changed (None: follow the dock pins).
    pub fn set_start_list(&mut self, list: Option<Vec<serde_json::Value>>) {
        self.start_list = list;
        self.publish_start_pins();
    }

    /// The bar's layout. Wider than the screen: the app strip keeps its icon size and scrolls (`scroll[0]`) inside
    /// the room left, then the widest contiguous widget run scrolls (`scroll[1]`) without crossing over apps.
    fn fit_layout(&mut self, start_w: f32, strip: &[layout::Strip], empty_w: f32) -> layout::DockLayout {
        let mut l = layout::dock(&self.size, start_w, self.settings.start_slot as usize, strip, empty_w, self.rtl());
        self.views = [None, None];
        self.widget_scroll_ids.clear();
        let mut excess = l.width - (self.window.0 - 16.0);
        // Compute contiguous widget runs and pre-scroll screen positions before strip 0 shifts scrolled-out apps.
        let orig_x: Vec<f32> = l.items.iter().map(|p| p.x).collect();
        let orig_end: Vec<f32> = l.items.iter().map(|p| p.x + p.w).collect();
        let widget_run = widest_widget_run(&l.items);
        let apps_orig_start = l.items.iter().filter(|p| matches!(p.node, Node::App(_))).map(|p| p.x).fold(f32::MAX, f32::min);
        // The apps give way first, then the widest contiguous run of widgets; each keeps a little of itself on show.
        let keep = [2.0 * layout::slot_width(&self.size), 120.0];
        for k in 0..2 {
            let in_k = |n: Node| match (k, n) {
                (0, Node::App(_)) => true,
                (1, Node::Widget(idx)) => widget_run.contains(&idx),
                _ => false,
            };
            let span: Vec<(f32, f32)> = l.items.iter().filter(|p| in_k(p.node)).map(|p| (p.x, p.x + p.w)).collect();
            if self.side() || excess <= 0.0 || span.is_empty() {
                self.scroll[k] = 0.0;
                continue;
            }
            let start = span.iter().map(|a| a.0).fold(f32::MAX, f32::min);
            let end = span.iter().map(|a| a.1).fold(f32::MIN, f32::max);
            let orig_run_end = l
                .items
                .iter()
                .enumerate()
                .filter(|(_, p)| in_k(p.node))
                .map(|(i, _)| orig_end[i])
                .fold(f32::MIN, f32::max);
            let e = excess.min(end - start - keep[k]);
            if e <= 0.0 {
                self.scroll[k] = 0.0;
                continue;
            }
            self.scroll[k] = self.scroll[k].clamp(0.0, e);
            // Right to left: a strip starts at its right end, so the scroll runs the other way.
            let shift = if self.rtl() { e - self.scroll[k] } else { self.scroll[k] };
            for (i, p) in l.items.iter_mut().enumerate() {
                if in_k(p.node) {
                    p.x -= shift;
                } else if orig_x[i] >= orig_run_end - 0.01 {
                    p.x -= e;
                }
            }
            if k == 1 {
                // Keep the app strip's clip window aligned if the scrolled widget run sits to its left.
                if let Some(v0) = &mut self.views[0] {
                    if apps_orig_start >= orig_run_end - 0.01 {
                        v0.0 -= e;
                    }
                }
                self.widget_scroll_ids = widget_run.clone();
            }
            l.width -= e;
            excess -= e;
            self.views[k] = Some((start, end - start - e, e));
        }
        l
    }

    /// Strip `k`'s scroll bar: (track rect, thumb x, thumb width), screen px.
    fn sbar_geom(&self, k: usize) -> Option<([f32; 4], f32, f32)> {
        let (x, w) = self.strip_window(k)?;
        let (_, vw, max) = self.views[k]?;
        let pill = self.pill();
        let bw = (w * vw / (vw + max)).max(24.0);
        let t = if max > 0.0 { self.scroll[k] / max } else { 0.0 };
        let t = if self.rtl() { 1.0 - t } else { t };
        Some(([x, pill[1] + pill[3] - 7.0, w, 5.0], x + (w - bw) * t, bw))
    }

    /// The scroll bar under `p` (its band is taller than drawn, easy to grab).
    fn on_sbar(&self, p: (f32, f32)) -> Option<usize> {
        (0..2).find(|&k| self.sbar_geom(k).is_some_and(|(r, ..)| p.0 >= r[0] && p.0 <= r[0] + r[2] && p.1 >= r[1] - 5.0 && p.1 <= r[1] + r[3] + 5.0))
    }

    /// Strip `k`'s thumb starting at `thumb_x` (screen px): the scroll it means.
    fn sbar_to(&mut self, k: usize, thumb_x: f32) {
        let Some((r, _, bw)) = self.sbar_geom(k) else { return };
        let t = ((thumb_x - r[0]) / (r[2] - bw).max(1.0)).clamp(0.0, 1.0);
        let t = if self.rtl() { 1.0 - t } else { t };
        self.scroll[k] = t * self.max_scroll(k);
    }

    fn max_scroll(&self, k: usize) -> f32 {
        self.views[k].map_or(0.0, |v| v.2)
    }

    /// Strip `k`'s visible part on screen (x, width), while it scrolls.
    fn strip_window(&self, k: usize) -> Option<(f32, f32)> {
        self.views[k].map(|(x, w, _)| (self.pill()[0] + x, w))
    }

    /// Strip `k`'s fades at its left and right ends: up to `FADE` px, as much as is scrolled out of sight there.
    fn fades(&self, k: usize) -> [f32; 2] {
        const FADE: f32 = 28.0;
        let before = self.scroll[k].clamp(0.0, FADE);
        let after = (self.max_scroll(k) - self.scroll[k]).clamp(0.0, FADE);
        if self.rtl() { [after, before] } else { [before, after] }
    }

    fn paint_sbars(&self, p: &mut Painter) {
        for k in 0..2 {
            let Some((track, bx, bw)) = self.sbar_geom(k) else { continue };
            let hot = self.sbar.is_some_and(|s| s.0 == k) || self.on_sbar(self.cursor) == Some(k);
            p.quad(Quad::new(track[0], track[1], track[2], track[3], with_alpha(self.theme.text, 0.14)).radius(track[3] / 2.0));
            p.quad(Quad::new(bx, track[1], bw, track[3], with_alpha(self.theme.text, if hot { 0.75 } else { 0.5 })).radius(track[3] / 2.0));
        }
    }

    /// The shown widgets in strip order: (index in `widgets.items`, centre from the pill centre, width).
    fn widget_slots(&self) -> Vec<(usize, f32, f32)> {
        self.layout.items.iter().filter_map(|p| match p.node {
            Node::Widget(k) if p.w > 0.0 => Some((k, p.x + p.w / 2.0 - self.layout.width / 2.0, p.w)),
            _ => None,
        }).collect()
    }

    /// Where the dragged widget would land: (its position, the target position) among `widget_slots`.
    fn widget_target(&self) -> Option<(usize, usize)> {
        let d = self.wdrag.as_ref()?;
        let slots = self.widget_slots();
        let from = slots.iter().position(|s| s.0 == d.k)?;
        let centers: Vec<f32> = slots.iter().map(|s| s.1).collect();
        Some((from, drag::target(&centers, from, d.x - d.grab, self.rtl())))
    }

    /// Where the dragged app would land.
    fn drag_target(&self) -> Option<(usize, usize)> {
        let d = self.drag.as_ref()?;
        let centers: Vec<f32> = (0..self.apps.len()).map(|i| self.layout.get(Node::App(i)).map_or(0.0, |p| p.x + p.w / 2.0 - self.layout.width / 2.0)).collect();
        Some((d.from, drag::target(&centers, d.from, d.x - d.grab, self.rtl())))
    }

    /// Advance the animations by `dt` seconds and build the frame. `s`: CSS -> physical px.
    pub fn frame(&mut self, dt: f32, m: &mut dyn Measure, s: f32) -> Frame {
        // Over the cover backdrop the tiles and the Start button turn see-through (the theme's opaque cards hid it);
        // over bright live glass the bar foreground eases to dark ink while menus/flyouts keep the base theme.
        // The real theme is restored at the end of the frame (and for flyouts/menus inside `frame_inner`).
        let music = self.music_theme();
        let inked = music.is_none() && self.theme.body == Body::Live && !self.settings.clear_mode && self.glass_ink > 0.001;
        let base_theme = music.unwrap_or_else(|| self.theme.clone());
        let mut bar = if inked { theme::adapt_glass_ink(&base_theme, self.glass_ink) } else { base_theme.clone() };
        // The user's own text colour, on the bar only: the flyouts have a background of their own.
        if let Some(c) = theme::hex(&self.settings.bar_text) {
            (bar.text, bar.muted, bar.faint) = (c, theme::with_alpha(c, 0.82), theme::with_alpha(c, 0.62));
        }
        let saved = std::mem::replace(&mut self.theme, bar);
        let frame = self.frame_inner(dt, m, s, &base_theme);
        self.theme = saved;
        frame
    }

    /// The theme the tiles take over the cover backdrop (the floating widgets too); None = no backdrop playing.
    pub fn music_theme(&self) -> Option<Theme> {
        if !self.has_music_backdrop() {
            return None;
        }
        let mut t = self.theme.clone();
        {
            let t = &mut t;
            // Tiles clear: they show the very glass (the refracted cover) under them, same colour as the capsule.
            t.card[3] = 0.0;
            // Hover: a white lift whatever the theme (its own hover colour over the cover read pink).
            t.card_hover = [1.0, 1.0, 1.0, 0.2];
            t.track[3] *= 0.5;
            // The cover is dimmed (`cover_frame`): white type on it, whatever the cover.
            {
                t.text = [1.0, 1.0, 1.0, 1.0];
                t.muted = [1.0, 1.0, 1.0, 0.9];
                t.faint = [1.0, 1.0, 1.0, 0.72];
                // A faint smoke under the tiles so the type holds over the cover's bright patches.
                t.card = [0.0, 0.0, 0.0, 0.24];
                // Menus and flyouts keep their own background: a dark one under the white type, never white on white.
                t.menu = [0.09, 0.09, 0.1, 0.94];
            }
            // The Start tile is see-through like the tiles: the cover's colour, not white over red (pink).
            t.surface = t.card;
        }
        Some(t)
    }

    /// Â« Onde sonore Â»: the level of the app playing the current media (never the rest of the PC's sound) swells the
    /// glass bulge in the middle of the capsule, no bars. Returns the next redraw (~60 Hz while it moves).
    fn step_beat(&mut self, dt: f32) -> Option<f32> {
        let m = self.widgets.data.get("media:state");
        let text = |k: &str| m.get(k).and_then(serde_json::Value::as_str).unwrap_or_default();
        let on = self.settings.sound_wave && self.media_active && self.slide <= 0.5 && text("status") == "Playing";
        if !on && self.beat < 0.003 {
            self.beat = 0.0;
            return None;
        }
        let dt = dt.clamp(0.0, 0.05);
        // Perceptual curve. The level alone only breathes: the bulge jumps on each kick (the level rising above its
        // own ~0.5 s average) on top of a body that follows the loudness, and can swell past the cursor droplet.
        // A bar without the media, easing out, must not overwrite the shared source with "".
        let v = if on {
            let source = lucent_core::win32::meter::exe_key(text("sourceApp"));
            lucent_core::win32::meter::level(&source).sqrt()
        } else {
            0.0
        };
        self.beat_top = v.max(self.beat_top * (-dt / 8.0).exp());
        let v = v * beat_gain(self.beat_top);
        self.beat_avg += (v - self.beat_avg) * (1.0 - (-dt * 4.0).exp());
        let kick = (v - self.beat_avg).max(0.0);
        let target = if on { (1.1 * v + 10.0 * kick).min(2.0) } else { 0.0 };
        let rate = if target > self.beat { 70.0 } else { 14.0 };
        self.beat += (target - self.beat) * (1.0 - (-dt * rate).exp());
        // The bulges travel along the bar, faster on each kick.
        self.beat_phase = (self.beat_phase + dt * (1.6 + 30.0 * kick)) % (100.0 * std::f32::consts::TAU); // 0.37 x 100 turns: the slow sway wraps seamlessly too
        Some(if v < 0.003 && self.beat < 0.003 { 0.25 } else { 1.0 / 60.0 })
    }

    /// The glass droplet under the cursor, and the music's bulges all along the capsule.
    fn hover(&self) -> Hover {
        Hover { wave: wave_height(self.beat, self.settings.music_bulge as f32), phase: self.beat_phase, ..self.droplet.hover() }
    }

    /// Â« Mode Clear Â»: the bar's own capsule is gone (main.rs draws it at opacity 0); the Start button, the open-apps
    /// group and every widget get a capsule of their own instead.
    fn paint_clear_capsules(&self, p: &mut Painter) {
        if !self.settings.clear_mode {
            return;
        }
        let pill = self.pill();
        let th = widgets::tile_height(&self.size);
        let mut caps = Vec::new();
        if let Some(n) = self.layout.get(Node::Start) {
            caps.push(self.rect_of(&Key::Start, n.w));
        }
        let apps: Vec<[f32; 4]> = self.layout.items.iter().filter_map(|it| if let Node::App(i) = it.node { self.apps.get(i).map(|a| self.rect_of(&Key::App(a.id.clone()), it.w)) } else { None }).collect();
        if let Some(first) = apps.first() {
            let b = apps.iter().fold(*first, |u, r| [u[0].min(r[0]), u[1].min(r[1]), (u[0] + u[2]).max(r[0] + r[2]) - u[0].min(r[0]), (u[1] + u[3]).max(r[1] + r[3]) - u[1].min(r[1])]);
            caps.push([b[0] - 6.0, b[1], b[2] + 12.0, b[3]]);
        }
        for it in &self.layout.items {
            if let Node::Widget(k) = it.node {
                let w = if self.settings.auto_balance_search && self.search_w > 0.0 && self.widgets.items.get(k).is_some_and(|w| w.widget == "search") {
                    self.search_w
                } else {
                    it.w
                };
                let r = self.rect_of(&Key::Widget(k), w);
                caps.push([r[0], pill[1] + (pill[3] - th) / 2.0, w, th]);
            }
        }
        let t = &self.theme;
        let fill = [t.menu[0], t.menu[1], t.menu[2], 0.78];
        let radius = widgets::card_radius(self.radius(), &self.size);
        for c in caps {
            p.quad(Quad::new(c[0], c[1] + 3.0, c[2], c[3], [0.0, 0.0, 0.0, 0.22]).radius(radius).soft(6.0));
            p.quad(Quad::new(c[0], c[1], c[2], c[3], fill).radius(radius).border(1.0, t.border));
        }
    }

    /// The playing cover, when Â« Ambiance Musique Â» paints it behind a solid / matte theme's capsule.
    pub fn has_music_backdrop(&self) -> bool {
        self.ambient.is_some() && self.settings.ambiance_cover && !matches!(self.theme.id.as_str(), "liquid-glass" | "matte-glass" | "transparent")
    }

    pub fn backdrop_thumb(&self) -> Option<String> {
        let thumb = widgets::data::text(self.widgets.data.get("media:state"), "thumbnail");
        (self.has_music_backdrop() && !thumb.is_empty()).then(|| thumb.to_string())
    }

    fn frame_inner(&mut self, dt: f32, m: &mut dyn Measure, s: f32, base_theme: &Theme) -> Frame {
        let rtl = self.rtl();
        let first = self.pill_w == 0.0;
        let k = 1.0 - (-dt * LAYOUT_RATE).exp();
        let font = TextStyle { size: self.size.font * s, weight: 400, icons: false };
        let empty_w = if self.apps.is_empty() { m.measure(i18n::dock(self.lang, Str::NoApps), font)[0] / s } else { 0.0 };
        let card_radius = widgets::card_radius(self.radius(), &self.size);
        let parts = CxParts { settings: &self.settings, theme: &self.theme, size: &self.size, lang: self.lang, now: chrono::Local::now(), card_radius, icons: &self.icons, pictures: &self.pictures };
        self.widgets.measure(&parts, m);
        let mut strip = self.strip();
        let start_w = if self.side() { 1.0 } else { self.settings.start_button_width as f32 };
        let mut moving = false;
        if self.settings.auto_balance_search && !self.side() {
            let apps_pos = strip.iter().position(|e| matches!(e, Strip::Apps(_)));
            let search_pos = strip.iter().position(|e| {
                matches!(e, Strip::Widget(k, _) if self.widgets.items.get(*k).is_some_and(|it| it.widget == "search"))
            });
            if let (Some(si), Some(ai)) = (search_pos, apps_pos) {
                if si < ai && ai + 1 < strip.len() {
                    let probe = layout::dock(&self.size, start_w, self.settings.start_slot as usize, &strip, empty_w, self.rtl());
                    if let Some(sep) = probe.items.iter().find(|p| matches!(p.node, Node::Separator)) {
                        let left_w = sep.x;
                        let right_w = probe.width - (sep.x + sep.w);
                        let delta = if self.rtl() { left_w - right_w } else { right_w - left_w };
                        if let Strip::Widget(wi, ref mut w) = strip[si] {
                            let target = (*w + delta).clamp(40.0, 260.0);
                            if first || self.search_w == 0.0 {
                                self.search_w = target;
                            } else {
                                moving |= approach(&mut self.search_w, target, k, 0.05);
                            }
                            *w = target;
                            self.widgets.widths[wi] = target;
                        }
                    }
                }
            }
        } else {
            self.search_w = 0.0;
        }
        let _ = rtl;
        self.layout = self.fit_layout(start_w, &strip, empty_w);
        if first {
            self.pill_w = self.layout.width;
        }
        moving |= approach(&mut self.pill_w, self.layout.width, k, 0.05);
        moving |= approach(&mut self.slide, self.slide_target, 1.0 - (-dt * SLIDE_RATE).exp(), 0.002);
        let full = self.full_target();
        if first {
            self.full = full;
        }
        moving |= approach(&mut self.full, full, 1.0 - (-dt * 18.0).exp(), 0.002);
        if let Some(d) = &mut self.melt {
            if let Some(x) = d.key.and_then(|k| self.pos.get(&Key::Widget(k))) {
                d.x = *x;
            }
            d.t += dt / MELT_TIME;
            if d.t >= 1.0 {
                self.melt = None;
            }
            moving = true;
        }

        // Item glides; the dragged icon follows the pointer, its neighbours make room.
        let drag_to = self.drag_target();
        let wslots = self.widget_slots();
        let wdrag_to = self.widget_target();
        let wstep = wdrag_to.and_then(|(f, _)| wslots.get(f)).map_or(0.0, |s| s.2 + self.size.gap);
        let step = self.size.icon + 12.0 + layout::SLOT_GAP;
        let items = self.layout.items.clone();
        // The open-apps group (centre from the pill centre, width with its gaps) while it is dragged.
        let apps_block = self.adrag.as_ref().and_then(|_| {
            let span: Vec<_> = items.iter().filter(|p| matches!(p.node, Node::App(_) | Node::Empty | Node::Separator)).collect();
            let (l, r) = (span.iter().map(|p| p.x).fold(f32::MAX, f32::min), span.iter().map(|p| p.x + p.w).fold(f32::MIN, f32::max));
            (l < r).then(|| ((l + r) / 2.0 - self.layout.width / 2.0, r - l + 2.0 * self.size.gap + 2.0))
        });
        let mut seen = Vec::with_capacity(items.len());
        for p in &items {
            let key = self.key(p.node);
            let mut target = p.x + p.w / 2.0 - self.layout.width / 2.0;
            let mut dragged = false;
            if let (Some(a), Node::Start) = (&self.sdrag, p.node) {
                target += a.x - a.start;
                dragged = true;
            }
            if let (Some(a), Node::App(_) | Node::Separator | Node::Empty) = (&self.adrag, p.node) {
                target += a.x - a.start;
                dragged = true;
            }
            // The widgets the group passes over slide the other way into its old room, live.
            if let (Some(a), Node::Widget(_), Some((ac, aw))) = (&self.adrag, p.node, apps_block) {
                let now = ac + a.x - a.start;
                let after = if rtl { target < ac } else { target > ac };
                let passed = if rtl { (after && target >= now) || (!after && target < now) } else { (after && target <= now) || (!after && target > now) };
                if passed {
                    target += if after != rtl { -aw } else { aw };
                }
            }
            if let (Some(slot), Node::App(i)) = (self.pin_slot, p.node) {
                if !self.side() && !crate::motion::reduced() {
                    target += if (i < slot) != rtl { -4.0 } else { 4.0 };
                }
            }
            if let (Some(d), Some((from, to)), Node::App(i)) = (&self.drag, drag_to, p.node) {
                if i == from {
                    target = d.x - d.grab;
                    dragged = true;
                } else {
                    target += drag::sibling_offset(i, from, to, step, rtl);
                }
            }
            if let (Some(d), Some((from, to)), Node::Widget(k)) = (&self.wdrag, wdrag_to, p.node) {
                if k == d.k {
                    target = d.x - d.grab;
                    dragged = true;
                } else if let Some(i) = wslots.iter().position(|s| s.0 == k) {
                    target += drag::sibling_offset(i, from, to, wstep, rtl);
                }
            }
            let pos = self.pos.entry(key.clone()).or_insert(target);
            if dragged {
                *pos = target;
            } else {
                moving |= approach(pos, target, k, 0.05);
            }
            let a = self.alpha.entry(key.clone()).or_insert(if first { 1.0 } else { 0.0 });
            moving |= approach(a, 1.0, k, 0.003);
            seen.push(key);
        }
        self.pos.retain(|key, _| seen.contains(key));
        self.alpha.retain(|key, _| seen.contains(key));

        // Magnification over the app strip, then the droplet that follows the cursor.
        let pill = self.pill();
        let (cx, cy) = (self.cursor.0 - pill[0], self.cursor.1 - pill[1]);
        let over = in_capsule(pill, self.radius(), self.cursor);
        let slots: Vec<(usize, f32, f32)> = self.layout.slots();
        let (attention_opacity, attention_wake) = self.attention_frame(Instant::now(), &slots);
        let strip: Vec<(f32, f32)> = slots.iter().map(|&(i, _, w)| (pill[2] / 2.0 + self.pos.get(&self.key(Node::App(i))).copied().unwrap_or(0.0) - w / 2.0, w)).collect();
        let bulge = if self.settings.glass_bulge { magnify::GLASS_BULGE } else { 0.0 };
        let cap = magnify::max_icon_scale(self.size.height / 2.0, self.size.icon / 2.0, 0.0, self.size.height, bulge, magnify::MAG_LIFT);
        let km = 1.0 - (-dt * magnify::SPRING).exp();
        let calm = self.drag.is_none() && self.pin_slot.is_none() && self.wdrag.is_none() && self.menu.is_none();
        let app_view = self.strip_window(0);
        let over_apps = over && app_view.is_none_or(|(x, w)| self.cursor.0 >= x && self.cursor.0 <= x + w);
        let mut st = self.mag.step(km, &strip, cx, over_apps && calm && !crate::motion::reduced() && !self.side(), cap);
        if !self.settings.icon_magnify {
            // « Icons grow on hover » off: the icons stay put, the name label and the droplet still follow the cursor.
            st.slots.fill(SlotMotion { shift: 0.0, scale: 1.0, lift: 0.0 });
        }
        moving |= st.moving;
        self.motion = st.slots;
        self.best = st.best;
        self.over_strip = st.radius.is_some();
        // The droplet swells toward the screen centre: a top dock's cursor is mirrored.
        let cy = if self.top() { pill[3] - cy } else { cy };
        moving |= self.droplet.step(dt, (cx, cy), over && !self.side(), self.size.height, st.radius);

        // Window preview card: after `DELAY` on an app icon with windows, at once when moving from one card's icon to
        // another; closed once the pointer leaves the icon, the bridge and the card.
        let hovered = if over && self.drag.is_none() && self.pin_slot.is_none() { self.key_at(self.cursor) } else { None };
        let mut wake = None;
        let quiet = calm && self.press.is_none() && self.slide_target == 0.0;
        let on_app = match &hovered {
            Some(Key::App(id)) if quiet => self.apps.iter().find(|a| &a.id == id && !a.windows.is_empty()).map(|a| a.id.clone()),
            _ => None,
        };
        // Heading diagonally for the open card over a neighbour icon: the card stays (no switch).
        let aiming = self.preview.as_ref().is_some_and(|pv| on_app.as_ref().is_some_and(|id| *id != pv.app) && pv.in_aim(self.cursor));
        if let Some(pv) = self.preview.as_mut().filter(|pv| on_app.as_deref() == Some(pv.app.as_str())) {
            pv.aim = Some(self.cursor);
        }
        if aiming {
            self.hover_app = None;
        } else if let Some(id) = on_app {
            let t = match &mut self.hover_app {
                Some((h, t)) if *h == id => {
                    *t += dt;
                    *t
                }
                _ => {
                    self.hover_app = Some((id.clone(), 0.0));
                    0.0
                }
            };
            let shown = self.preview.as_ref().map(|p| p.app.clone());
            if shown.as_deref() != Some(id.as_str()) {
                if t >= preview::DELAY || shown.is_some() {
                    self.open_preview(&id, m, s);
                } else {
                    wake = Some(preview::DELAY - t);
                }
            }
        } else {
            self.hover_app = None;
            let keep = self.preview.as_ref().is_some_and(|pv| pv.contains(self.cursor)) && quiet;
            if self.preview.is_some() && !keep && self.preview_press.is_none() {
                self.close_preview();
            }
        }
        if std::mem::take(&mut self.preview_stale) {
            if let Some(id) = self.preview.as_ref().map(|p| p.app.clone()) {
                if self.apps.iter().any(|a| a.id == id && !a.windows.is_empty()) {
                    self.open_preview(&id, m, s);
                } else {
                    self.close_preview();
                }
            }
        }
        if self.preview.is_some() {
            moving |= approach(&mut self.preview_alpha, 1.0, 1.0 - (-dt * PREVIEW_RATE).exp(), 0.003);
        }

        // The volume shown in the label goes back to the name on its own.
        if let Some((_, _, at, _)) = &self.app_vol {
            let left = VOL_SHOWN - at.elapsed().as_secs_f32();
            if left > 0.0 {
                wake = Some(wake.map_or(left, |o: f32| o.min(left)));
            }
        }
        // App-name label over the largest icon (not under an open preview card).
        let label_on = !self.side() && self.over_strip && calm && self.press.is_none() && self.preview.is_none() && self.widgets.flyout.is_none();
        if label_on {
            self.label_app = self
                .best
                .and_then(|b| slots.get(b))
                .and_then(|&(i, _, w)| self.apps.get(i).map(|a| (a, w)))
                .filter(|(a, w)| {
                    app_view.is_none_or(|(x, vw)| {
                        let r = self.rect_of(&Key::App(a.id.clone()), *w);
                        let mid = r[0] + r[2] / 2.0;
                        mid >= x && mid <= x + vw
                    })
                })
                .map(|(a, _)| a.id.clone());
        }
        moving |= approach(&mut self.label, if label_on && self.label_app.is_some() { 1.0 } else { 0.0 }, 1.0 - (-dt * LABEL_RATE).exp(), 0.003);

        // Running dots; the icons on show stay the most recently used layers.
        for a in &self.apps {
            self.icons.get(&a.icon_key);
            let target = if a.is_active { 14.0 } else if a.windows.is_empty() { 0.0 } else { 4.0 };
            let w = self.dots.entry(a.id.clone()).or_insert(target);
            moving |= approach(w, target, k, 0.05);
        }

        // An app-icon theme's Start button shows that theme's own Lucent capsule (loaded like an app icon).
        let rims = widgets::brand::GLASS_RIMS.iter().filter(|_| is_glass(&self.theme)).map(|id| widgets::brand::capsule_key(id));
        let capsule = (!self.settings.start_button_windows_logo).then(|| start_capsule(&self.theme)).flatten();
        for key in capsule.into_iter().chain(rims).filter(|_| self.media.is_none()) {
            if self.icons.get(&key).is_none() {
                self.widgets.want_icons.push(key);
            }
        }
        if let Some(menu) = &self.menu {
            for e in &menu.entries {
                let Some(name) = e.action.lucide() else { continue };
                let key = crate::ui::icons::lucide_key(name);
                if self.icons.get(&key).is_none() {
                    self.widgets.want_icons.push(key);
                }
            }
        }
        let wave_wake = self.step_beat(dt);
        let mut p = Painter::new(s, self.window);
        self.paint_clear_capsules(&mut p);
        self.paint_start(&mut p, hovered.as_ref());
        match self.strip_window(0) {
            Some((x, w)) => {
                let pill = self.pill();
                let (r, from) = ([x, pill[1] - 200.0, w, pill[3] + 400.0], (p.quads.len(), p.texts.len()));
                p.clipped(r, |p| self.paint_apps(p, m, &slots, hovered.as_ref(), attention_opacity));
                p.fade_ends(m, from, r, self.fades(0));
            }
            None => self.paint_apps(&mut p, m, &slots, hovered.as_ref(), attention_opacity),
        }
        self.paint_end(&mut p, m, hovered.as_ref());
        // Widget tiles: their slot, the card height centred in the capsule.
        let th = widgets::tile_height(&self.size);
        let pill = self.pill();
        let drop = match (&self.melt, &self.pull) {
            (Some(d), _) => d.key,
            (None, Some(pl)) if self.pull_blob().is_some() => Some(pl.k),
            _ => None,
        };
        let tiles: Vec<(usize, [f32; 4])> = self
            .layout
            .items
            .iter()
            .filter_map(|it| if let Node::Widget(k) = it.node { Some((k, it.w)) } else { None })
            .map(|(k, w)| {
                let w = if self.settings.auto_balance_search && self.search_w > 0.0 && self.widgets.items.get(k).is_some_and(|it| it.widget == "search") {
                    self.search_w
                } else {
                    w
                };
                let r = self.rect_of(&Key::Widget(k), w);
                let mut y = pill[1] + (pill[3] - th) / 2.0;
                let mut x = r[0];
                // The widget riding its glass drop (pulled off, or flowing back in) is drawn inside it.
                if drop == Some(k) {
                    let b = self.melt_shape();
                    y += b[1];
                    x = pill[0] + pill[2] / 2.0 + b[0] - w / 2.0;
                }
                (k, [x, y, w, th])
            })
            .collect();
        if let Some(node) = self.layout.get(Node::Start) {
            let r = self.rect_of(&Key::Start, node.w);
            self.widgets.set_menu_anchor(r);
        }
        // A free dock: the flyouts open in the capsule's direction, the saved snap edge untouched.
        let free_settings = (self.widgets.flyout.is_some() && self.free_position() && self.top() != self.settings.top()).then(|| {
            let mut settings = self.settings.clone();
            settings.position = if self.top() { "top" } else { "bottom" }.into();
            settings
        });
        let parts = CxParts { settings: free_settings.as_ref().unwrap_or(&self.settings), theme: &self.theme, size: &self.size, lang: self.lang, now: chrono::Local::now(), card_radius, icons: &self.icons, pictures: &self.pictures };
        // A scrolling widget strip: tiles in that contiguous run are cut to its visible part (flyouts are not).
        self.widgets.tile_clip = self.strip_window(1).map(|(x, w)| widgets::TileClip {
            rect: [x, pill[1] - 200.0, w, pill[3] + 400.0],
            fades: self.fades(1),
            widgets: self.widget_scroll_ids.clone(),
        });
        let mut wf = widgets::Frame { painter: &mut p, acts: Vec::new(), moving: false, wake: None };
        // Flyouts paint over opaque dark `menu` surfaces, so the bar's own ink stays on the bar only.
        self.widgets.paint(&mut wf, &parts, base_theme, m, &tiles, self.window, dt);
        let (mut acts, wmoving, wwake) = (wf.acts, wf.moving, wf.wake);
        // A widget asked for the glass menu (a hidden icon's right click, Start's power button): opened at the cursor.
        if let Some(req) = acts.iter().position(|a| matches!(a, Act::TrayMenu(..) | Act::PowerMenu)).map(|i| acts.remove(i)) {
            self.open_popup(req, m, s);
            // One more frame: its icons load on this one.
            moving = true;
        }
        acts.retain(|a| !matches!(a, Act::TrayMenu(..) | Act::PowerMenu));
        acts.append(&mut self.pending_acts);
        moving |= wmoving;
        if let Some(w) = wwake {
            wake = Some(wake.map_or(w, |o: f32| o.min(w)));
        }
        self.reserve_popup_space();
        self.widgets.end_frame();
        self.paint_sbars(&mut p);
        match self.strip_window(0) {
            Some((x, w)) => p.clipped([x, pill[1] - 200.0, w, pill[3] + 400.0], |p| self.paint_icon_volume(p, m, &slots)),
            None => self.paint_icon_volume(&mut p, m, &slots),
        }
        // From here on, a layer of its own: these cards hide the texts of an open flyout under them.
        // Tooltips, previews and context menus sit on `menu` cards: `base_theme`, without the bar's own ink.
        let (mut quads, mut texts) = (std::mem::take(&mut p.quads), std::mem::take(&mut p.texts));
        let bar_theme = std::mem::replace(&mut self.theme, base_theme.clone());
        if !self.tray_dragging() { self.paint_label(&mut p, m, &slots); }
        self.paint_preview(&mut p, m);
        self.paint_menu(&mut p, m);
        self.theme = bar_theme;
        self.paint_pull(&mut p, &tiles);
        self.fold = self.make_fold(&tiles);
        if let Some(f) = &self.fold {
            let vwin = p.window;
            let screen = [0.0, 0.0, self.screen.0 * s, self.screen.1 * s];
            f.apply(&mut quads, &mut texts, s, vwin, screen);
            f.apply(&mut p.quads, &mut p.texts, s, vwin, screen);
        }
        if let Some([x, y, w, h]) = self.pin_marker() {
            p.quad(Quad::new(x, y, w, h, self.theme.accent).radius(1.5));
        }
        let over = (quads.len(), texts.len());
        quads.append(&mut p.quads);
        texts.append(&mut p.texts);
        if self.tray_dragging() {
            let mut feedback = Painter::new(s, self.screen);
            self.paint_tray_drag(&mut feedback, m);
            quads.append(&mut feedback.quads);
            texts.append(&mut feedback.texts);
        }
        let focus = self.widgets.wants_focus();
        let mut load_icons = Vec::new();
        for k in std::mem::take(&mut self.widgets.want_icons) {
            // `get` keeps the icons on show the most recently used layers.
            if self.icons.get(&k).is_none() && self.icons.should_load(&k) {
                load_icons.push(k);
            }
        }
        let mut load_pictures = Vec::new();
        for (k, src) in std::mem::take(&mut self.widgets.want_pictures) {
            if self.pictures.layers.get(&k).is_none() && !src.is_empty() && self.pictures.layers.should_load(&k) {
                load_pictures.push((k, src));
            }
        }
        // Â« Ambiance Musique Â» on a solid / matte theme (no liquid glass to tint): the floating player's backdrop under everything,
        // the whole cover stretched over the capsule and blurred, nothing over it.
        let fade = self.opacity();
        if fade < 1.0 {
            for q in &mut quads {
                q.shape[3] *= fade;
            }
            for t in &mut texts {
                t.color[3] *= fade;
            }
        }
        let wake = [wake, wave_wake, attention_wake].into_iter().flatten().reduce(f32::min);
        // A menu over a flyout is opaque (`paint_menu`): no glass of its own.
        let menu = self.menu.as_ref().filter(|_| self.widgets.flyout.is_none()).map(|m| (m.rect, 1.0));
        let cards = self.widgets.card.into_iter().chain(menu).filter_map(|(r, a)| Some((self.to_window(r)?, a * fade))).collect();
        Frame { cards, pill: self.screen_pill(), hover: if self.side() { Hover::default() } else { self.hover() }, quads, texts, over, moving, wake: if moving { None } else { wake }, acts, focus, load_icons, load_pictures }
    }

    fn pressed(&self, key: &Key) -> bool {
        self.press.as_ref().is_some_and(|pr| pr.button == Button::Left && pr.key.as_ref() == Some(key)) && self.drag.is_none() && self.key_at(self.cursor).as_ref() == Some(key)
    }

    fn paint_start(&self, p: &mut Painter, hovered: Option<&Key>) {
        let Some(node) = self.layout.get(Node::Start) else { return };
        let t = &self.theme;
        let a = self.alpha.get(&Key::Start).copied().unwrap_or(1.0);
        let mut r = self.rect_of(&Key::Start, node.w);
        let k = if self.pressed(&Key::Start) { 0.94 } else { 1.0 };
        r = [r[0] + r[2] * (1.0 - k) / 2.0, r[1] + r[3] * (1.0 - k) / 2.0, r[2] * k, r[3] * k];
        // The widget cards' corners (concentric with the capsule), squarer while the button is small.
        let round = self.settings.start_button_round;
        let most = if round { r[2].min(r[3]) / 2.0 } else { start_radius(r[2], r[3]) };
        let radius = if round { most } else { (widgets::card_radius(self.radius() + self.start_room(node.w) / 2.0, &self.size) * k).min(most) };
        // The glass tile's rim is a picture: its corners follow in steps, one picture each.
        // « Mode Legacy »: the 2.x button (card, thin border, vector capsule), not the glass stone.
        let legacy = self.settings.legacy_mode;
        let glass = is_glass(t) && self.media.is_none() && !legacy;
        let (rim, rim_radius) = rim_step(most / r[2].min(r[3]).max(1.0));
        let radius = if glass { rim_radius * r[2].min(r[3]) } else { radius };
        let hover = hovered == Some(&Key::Start);
        let base = if t.icon_theme {
            // ICON_TILE_BACKGROUND: the surface with the icon's diagonal light.
            let s = t.surface;
            let d = if hover { 0.02 } else { 0.0 };
            Quad::new(r[0], r[1], r[2], r[3], s).ramp(2.0, [0.0, 0.5, 1.0], [theme::lighten(s, 0.039 + d), theme::lighten(s, d), theme::lighten(s, -0.039 + d)])
        } else if glass {
            // Smoke, so the light of the glass reads over a bright desktop too.
            Quad::new(r[0], r[1], r[2], r[3], [0.0, 0.0, 0.0, 0.36])
        } else {
            Quad::new(r[0], r[1], r[2], r[3], if hover { t.card_hover } else { t.card }).border(1.0, t.track)
        };
        let mut base = base.radius(radius).opacity(a);
        if self.widgets.menu_open() {
            base = base.border(1.5, t.accent);
        }
        p.quad(base);
        if let Some(media) = &self.media {
            // Â« cover Â» crops the picture to the button, Â« contain Â» letterboxes it.
            let (bw, bh) = (r[2] - 2.0, r[3] - 2.0);
            let (iw, ih) = (media.w as f32, media.h as f32);
            if self.settings.start_button_fit == "contain" {
                let z = (bw / iw).min(bh / ih);
                let (w, h) = (iw * z, ih * z);
                p.quad(Quad::new(r[0] + (r[2] - w) / 2.0, r[1] + (r[3] - h) / 2.0, w, h, [0.0; 4]).radius((radius - 1.0).max(0.0)).media(0.0, [0.0, 0.0, 1.0, 1.0]).opacity(a));
            } else {
                let (ba, ia) = (bw / bh, iw / ih);
                let uv = if ia > ba { let u = ba / ia; [(1.0 - u) / 2.0, 0.0, (1.0 + u) / 2.0, 1.0] } else { let v = ia / ba; [0.0, (1.0 - v) / 2.0, 1.0, (1.0 + v) / 2.0] };
                p.quad(Quad::new(r[0] + 1.0, r[1] + 1.0, bw, bh, [0.0; 4]).radius((radius - 1.0).max(0.0)).media(0.0, uv).opacity(a));
            }
            return;
        }
        if glass || (t.icon_theme && widgets::brand::stone_image(&t.id).is_some()) {
            let face = |q: Quad| q.radius(radius).opacity(a);
            p.quad(face(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).media(0.0, stone_uv(r[2] / r[3].max(1.0)))));
            // The polished face: a soft box's reflection cut along the diagonal, and a bevel lit from the top left.
            let w = |a| [1.0, 1.0, 1.0, a];
            p.quad(face(Quad::new(r[0], r[1], r[2], r[3], w(0.0)).ramp(2.0, [0.0, 0.5, 0.51], [w(if hover { 0.2 } else { 0.13 }), w(if hover { 0.1 } else { 0.05 }), w(if hover { 0.04 } else { 0.0 })]).border_ramp(1.0, [w(0.42), w(0.12), w(0.26)])));
            if let Some(layer) = self.icons.peek(&widgets::brand::capsule_key(widgets::brand::GLASS_RIMS[rim])).filter(|_| glass) {
                for (q, uv, clip) in rim_slices(r, p.s) {
                    p.quad(Quad { uv, ..Quad::new(q[0], q[1], q[2], q[3], [0.0; 4]).icon(layer).opacity(a) }.clipped(clip));
                }
            }
            if self.widgets.menu_open() {
                p.quad(face(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).border(1.5, t.accent)));
            }
        }
        if self.settings.start_button_windows_logo {
            for quad in windows_logo(r, a) {
                p.quad(quad);
            }
            return;
        }
        if let Some(key) = start_capsule(t).filter(|_| !legacy || t.icon_theme) {
            if let Some(layer) = self.icons.peek(&key) {
                // The capsule at the tile's own size, centred: a wider button only stretches its tile.
                let side = r[3];
                p.quad(Quad::new(r[0] + (r[2] - side) / 2.0, r[1], side, side, [0.0; 4]).icon(layer).opacity(a));
                return;
            }
        }
        for q in brand_glyph(r, t.text, a) {
            p.quad(q);
        }
    }

    fn paint_apps(&self, p: &mut Painter, m: &mut dyn Measure, slots: &[(usize, f32, f32)], hovered: Option<&Key>, attention_opacity: f32) {
        let t = &self.theme;
        let pill = self.pill();
        let pill_cy = pill[1] + pill[3] / 2.0;
        let dragged = self.drag.as_ref().map(|d| d.from);
        let mut on_top = Vec::new();
        for (si, &(i, _, w)) in slots.iter().enumerate() {
            let Some(app) = self.apps.get(i) else { continue };
            let key = Key::App(app.id.clone());
            let mo = if self.drag.is_some() { SlotMotion { shift: 0.0, scale: 1.0, lift: 0.0 } } else { self.motion.get(si).copied().unwrap_or(SlotMotion { shift: 0.0, scale: 1.0, lift: 0.0 }) };
            let a = self.alpha.get(&key).copied().unwrap_or(1.0);
            let mut r = self.rect_of(&key, w);
            r[0] += mo.shift;
            let press = if self.pressed(&key) { 0.92 } else { 1.0 };
            let mut quads = Vec::new();
            if hovered == Some(&key) || dragged == Some(i) {
                quads.push(Quad::new(r[0], r[1], r[2], r[3], t.card_hover).radius(12.0).scaled(press).opacity(a));
            }
            let size = self.size.icon * mo.scale * press;
            let (icx, icy) = (r[0] + r[2] / 2.0, if self.top() { pill_cy - mo.lift } else { pill_cy + mo.lift });
            let all_min = !app.windows.is_empty() && app.windows.iter().all(|w| w.is_minimized);
            let glyph_alpha = if self.attention_apps.contains(&app.id) { a * attention_opacity } else { a };
            let icon = Quad::new(icx - size / 2.0, icy - size / 2.0, size, size, [0.0; 4]).opacity(glyph_alpha * if all_min && self.settings.dim_minimized { self.settings.minimized_opacity as f32 } else { 1.0 });
            let layers = self.icons.peek(&app.icon_key);
            quads.push(match layers {
                Some(layer) => icon.icon(layer),
                None => Quad::new(icx - size / 2.0, icy - size / 2.0, size, size, t.track).radius(size * 0.22).opacity(glyph_alpha),
            });
            // Running / focused indicator under the icon, with a soft accent glow on the focused app.
            let dw = self.dots.get(&app.id).copied().unwrap_or(0.0);
            if dw > 0.3 {
                let color = if app.is_active { t.accent } else { t.muted };
                let (dx, dy) = (icx - dw / 2.0, r[1] + r[3] - 5.0);
                if app.is_active {
                    quads.push(Quad::new(dx, dy, dw, 3.0, with_alpha(t.accent, 0.45)).radius(1.5).soft(3.0).opacity(a));
                }
                quads.push(Quad::new(dx, dy, dw, 3.0, color).radius(1.5).opacity(a));
            }
            if dragged == Some(i) {
                on_top = quads;
            } else {
                for q in quads {
                    p.quad(q);
                }
            }
        }
        for q in on_top {
            p.quad(q);
        }
        if let Some(node) = self.layout.get(Node::Empty).filter(|_| self.pin_slot.is_none()) {
            let r = self.rect_of(&Key::Empty, node.w);
            p.text(m, i18n::dock(self.lang, Str::NoApps), self.size.font, 400, false, r[0] + 8.0, pill_cy, false, t.muted);
        }
    }

    fn paint_end(&self, p: &mut Painter, _m: &mut dyn Measure, hovered: Option<&Key>) {
        let t = &self.theme;
        if let Some(node) = self.layout.get(Node::Separator) {
            let r = self.rect_of(&Key::Separator, node.w);
            let h = r[3] * 0.55;
            p.quad(Quad::new(r[0], r[1] + (r[3] - h) / 2.0, 1.0, h, t.track));
        }
        if let Some(node) = self.layout.get(Node::Desktop) {
            let r = self.rect_of(&Key::Desktop, node.w);
            if hovered == Some(&Key::Desktop) {
                p.quad(Quad::new(r[0], r[1], r[2], r[3], t.card_hover).radius(6.0));
            }
            // A faint rounded tick so the corner reads as a button, not empty glass.
            let (w, h) = (2.0, r[3] * 0.4);
            p.quad(Quad::new(r[0] + (r[2] - w) / 2.0, r[1] + (r[3] - h) / 2.0, w, h, t.track).radius(1.0));
        }
    }

    /// Right after a wheel notch on an app icon: its volume on the icon, a dark disc with the number.
    fn paint_icon_volume(&self, p: &mut Painter, m: &mut dyn Measure, slots: &[(usize, f32, f32)]) {
        let Some((_, v, at, id)) = &self.app_vol else { return };
        let left = VOL_SHOWN - at.elapsed().as_secs_f32();
        if left <= 0.0 {
            return;
        }
        let Some(si) = slots.iter().position(|&(i, _, _)| self.apps.get(i).is_some_and(|a| &a.id == id)) else { return };
        let (_, _, w) = slots[si];
        let r = self.rect_of(&Key::App(id.clone()), w);
        let shift = self.motion.get(si).map_or(0.0, |mo| mo.shift);
        let a = (left / 0.25).min(1.0);
        let side = self.size.icon.min(r[3]);
        let (cx, cy) = (r[0] + shift + w / 2.0, r[1] + r[3] / 2.0);
        p.quad(Quad::new(cx - side / 2.0, cy - side / 2.0, side, side, [0.0, 0.0, 0.0, 0.62]).radius(side * 0.28).opacity(a));
        let label = format!("{}", v.round());
        let size = (side * 0.42).max(10.0);
        let tw = m.measure(&label, TextStyle { size: size * p.s, weight: 700, icons: false })[0] / p.s;
        p.text(m, &label, size, 700, false, cx - tw / 2.0, cy, false, [1.0, 1.0, 1.0, a]);
    }

    fn paint_label(&self, p: &mut Painter, m: &mut dyn Measure, slots: &[(usize, f32, f32)]) {
        if self.label < 0.003 {
            return;
        }
        let Some(id) = &self.label_app else { return };
        let Some(si) = slots.iter().position(|&(i, _, _)| self.apps.get(i).is_some_and(|a| &a.id == id)) else { return };
        let (i, _, w) = slots[si];
        let app = &self.apps[i];
        let t = &self.theme;
        let name = app.name.clone();
        let style = TextStyle { size: self.size.small * p.s, weight: 600, icons: false };
        let [tw, th] = m.measure(&name, style);
        let (lw, lh) = (tw / p.s + 18.0, th / p.s + 6.0);
        let shift = self.motion.get(si).map_or(0.0, |mo| mo.shift);
        let r = self.rect_of(&Key::App(app.id.clone()), w);
        let cx = r[0] + shift + w / 2.0;
        // A label wider than the window would give `clamp` its bounds the wrong way round, and that panics.
        let x = (cx - lw / 2.0).clamp(4.0, (self.window.0 - lw - 4.0).max(4.0));
        let pill = self.pill();
        let y = if self.top() { pill[1] + pill[3] + LABEL_GAP } else { pill[1] - LABEL_GAP - lh };
        let a = self.label;
        p.quad(Quad::new(x, y + 6.0, lw, lh, [0.0, 0.0, 0.0, 0.28]).radius(lh / 2.0).soft(9.0).opacity(a));
        p.quad(Quad::new(x, y, lw, lh, t.menu).radius(lh / 2.0).border(1.0, t.border).opacity(a));
        p.text(m, &name, self.size.small, 600, false, x + 9.0, y + lh / 2.0, false, with_alpha(t.text, a));
    }

    fn paint_preview(&self, p: &mut Painter, m: &mut dyn Measure) {
        let Some(pv) = &self.preview else { return };
        let t = &self.theme;
        let a = self.preview_alpha;
        let rtl = self.rtl();
        let [x, y, w, h] = pv.rect;
        p.quad(Quad::new(x, y + 6.0, w, h, [0.0, 0.0, 0.0, t.shadow.max(0.12)]).radius(preview::CARD_RADIUS).soft(12.0).opacity(a));
        let fill = [t.menu[0], t.menu[1], t.menu[2], t.menu[3].max(0.94)];
        p.quad(Quad::new(x, y, w, h, fill).radius(preview::CARD_RADIUS).border(1.0, t.border).opacity(a));
        if t.sheen[0] > 0.0 {
            p.quad(Quad::new(x, y, w, h, [1.0; 4]).radius(preview::CARD_RADIUS).ramp(0.0, [0.0, t.sheen[2], 1.0], [[1.0, 1.0, 1.0, t.sheen[0]], [1.0, 1.0, 1.0, t.sheen[1]], [1.0, 1.0, 1.0, 0.0]]).opacity(a));
        }
        let layer = self.icons.peek(&pv.icon_key);
        let icon = |p: &mut Painter, r: [f32; 4]| match layer {
            Some(l) => p.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).icon(l).opacity(a)),
            None => p.quad(Quad::new(r[0], r[1], r[2], r[3], t.track).radius(r[2] * 0.22).opacity(a)),
        };
        for (i, it) in pv.items.iter().enumerate() {
            let [ix, iy, iw, _] = it.rect;
            let hovered = pv.hover == Some(i);
            if hovered {
                p.quad(Quad::new(ix, iy, iw, preview::ITEM_H, t.card_hover).radius(preview::ITEM_RADIUS).opacity(a));
            }
            // Title row: app icon, title, then the close button while hovered (mirrored right to left).
            let cy = iy + preview::ITEM_PAD + preview::TITLE_H / 2.0;
            let s = preview::TITLE_ICON;
            let ic = if rtl { ix + iw - preview::ITEM_PAD - s } else { ix + preview::ITEM_PAD };
            icon(p, [ic, cy - s / 2.0, s, s]);
            let color = with_alpha(t.text, a);
            if rtl {
                p.text(m, &it.title, preview::TITLE_FONT, 400, false, ic - preview::GAP, cy, true, color);
            } else {
                p.text(m, &it.title, preview::TITLE_FONT, 400, false, ic + s + preview::GAP, cy, false, color);
            }
            if hovered {
                let c = it.close;
                let on = self.preview_press == Some(PreviewPress::Window(i, true)) || preview::inside(c, self.cursor);
                p.quad(Quad::new(c[0], c[1], c[2], c[3], if on { t.track } else { t.card_hover }).radius(c[2] / 2.0).opacity(a));
                let style = TextStyle { size: 13.0 * p.s, weight: 600, icons: false };
                let gw = m.measure("\u{00D7}", style)[0] / p.s;
                p.text(m, "\u{00D7}", 13.0, 600, false, c[0] + (c[2] - gw) / 2.0, c[1] + c[3] / 2.0, false, color);
            }
            // Thumbnail box: DWM draws the live window over it; a minimized window shows its app icon instead.
            let th = it.thumb;
            p.quad(Quad::new(th[0], th[1], th[2], th[3], t.card).radius(preview::THUMB_RADIUS).border(1.0, t.border).opacity(a));
            if it.minimized {
                let s = 36.0;
                let (tcx, tcy) = (th[0] + th[2] / 2.0, th[1] + th[3] / 2.0 - 9.0);
                icon(p, [tcx - s / 2.0, tcy - s / 2.0, s, s]);
                let label = i18n::dock(self.lang, Str::Minimized);
                let style = TextStyle { size: preview::TITLE_FONT * p.s, weight: 400, icons: false };
                let lw = m.measure(label, style)[0] / p.s;
                p.text(m, label, preview::TITLE_FONT, 400, false, tcx - lw / 2.0, tcy + s / 2.0 + 10.0, false, with_alpha(t.muted, a));
            }
        }
        for (action, r) in pv.control_buttons(rtl) {
            use widgets::ui::glyph;
            let hovered = preview::inside(r, self.cursor);
            let active = self.preview_press == Some(PreviewPress::Control(action));
            let fill = if hovered || active { t.card_hover } else { t.card };
            p.quad(Quad::new(r[0], r[1], r[2], r[3], fill).radius(preview::ITEM_RADIUS.min(r[3] / 2.0)).opacity(a));
            let cy = r[1] + r[3] / 2.0;
            let color = with_alpha(t.text, a);
            let glyph = match action {
                PreviewAction::Previous => glyph::PREV,
                PreviewAction::Next => glyph::NEXT,
                PreviewAction::Play => glyph::PLAY,
                PreviewAction::Pause => glyph::PAUSE,
            };
            p.glyph(m, glyph, 16.0, r[0] + r[2] / 2.0, cy, color);
        }
    }

    /// A pulled widget: a glass card of its size follows the pointer, rimmed once release takes it off
    /// the bar (accent: it floats there; red: an auto-width widget, removed).
    fn paint_pull(&self, p: &mut Painter, tiles: &[(usize, [f32; 4])]) {
        let Some(pl) = &self.pull else { return };
        let Some(&(_, r)) = tiles.iter().find(|(k, _)| *k == pl.k) else { return };
        let (dx, dy) = (self.cursor.0 - pl.at.0, self.cursor.1 - pl.at.1);
        let t = &self.theme;
        let auto = self.widgets.items.get(pl.k).is_some_and(|it| it.span == Span::Auto);
        let rim = match (pl.out, auto) {
            (true, true) => [0.94, 0.33, 0.31, 0.9],
            (true, false) => t.accent,
            _ => t.track,
        };
        let radius = widgets::card_radius(self.radius(), &self.size);
        // The glass drop is the widget now; the card only shows once it has let go of the bar.
        if pl.out {
            p.quad(Quad::new(r[0] + dx, r[1] + dy, r[2], r[3], with_alpha(t.menu, 0.82)).radius(radius).border(1.5, rim));
        }
    }

    fn paint_menu(&self, p: &mut Painter, m: &mut dyn Measure) {
        let Some(menu) = &self.menu else { return };
        let t = &self.theme;
        let rtl = self.rtl();
        // Over an open flyout: opaque, or its white texts show through faintly.
        let (solid, glass) = if self.widgets.flyout.is_some() { (1.0, Default::default()) } else { (t.menu[3].max(0.94), self.widgets.glass) };
        widgets::ui::flyout_card(p, t, menu.rect, 1.0, solid, glass);
        // The header of an app's menu: its icon and name, as the Windows taskbar's app menu has.
        if let Some(title) = &menu.title {
            let r = menu.title_rect;
            let cy = r[1] + r[3] / 2.0;
            let size = 18.0;
            let ix = if rtl { r[0] + r[2] - 10.0 - size } else { r[0] + 10.0 };
            match self.icons.peek(&title.icon_key) {
                Some(layer) => p.quad(Quad::new(ix, cy - size / 2.0, size, size, [0.0; 4]).icon(layer)),
                None => p.quad(Quad::new(ix, cy - size / 2.0, size, size, t.track).radius(4.0)),
            }
            let lx = menu::LABEL_X - menu::ROW_INSET;
            let (x, align) = if rtl { (r[0] + 10.0, crate::ui::paint::Align::End) } else { (r[0] + lx, crate::ui::paint::Align::Start) };
            p.label(m, title.label, MENU_FONT + 1.0, 600, x, r[2] - lx - 10.0, cy, align, t.text);
        }
        for s in &menu.seps {
            p.quad(Quad::new(s[0], s[1], s[2], s[3], t.track));
        }
        let icons = m.has_icons();
        for (i, (e, r)) in menu.entries.iter().zip(&menu.rows).enumerate() {
            if e.action.is_edge() {
                // A small screen (18 x 13) with a bar on its edge; the current edge sits on a filled cell.
                let current = e.icon == '';
                if current || menu.hover == Some(i) {
                    p.quad(Quad::new(r[0] + 2.0, r[1], r[2] - 4.0, r[3], t.card_hover).radius(menu::RADIUS - menu::ROW_INSET));
                }
                let tint = if !e.enabled { t.faint } else if current { t.text } else { t.muted };
                let (sx, sy) = ((r[0] + r[2] / 2.0 - 9.0).round(), (r[1] + r[3] / 2.0 - 6.5).round());
                p.quad(Quad::new(sx, sy, 18.0, 13.0, [0.0; 4]).radius(3.0).border(1.5, tint));
                let bar = match e.action {
                    Action::PosTop => [sx + 3.0, sy + 3.0, 12.0, 2.0],
                    Action::PosLeft => [sx + 3.0, sy + 3.0, 2.0, 7.0],
                    Action::PosRight => [sx + 13.0, sy + 3.0, 2.0, 7.0],
                    _ => [sx + 3.0, sy + 8.0, 12.0, 2.0],
                };
                p.quad(Quad::new(bar[0], bar[1], bar[2], bar[3], tint).radius(1.0));
                continue;
            }
            if menu.hover == Some(i) {
                p.quad(Quad::new(r[0], r[1], r[2], r[3], t.card_hover).radius(menu::RADIUS - menu::ROW_INSET));
            }
            let color = if e.enabled { t.text } else { t.faint };
            let cy = r[1] + r[3] / 2.0;
            // Row: 8 px, a 16 px icon box, 8 px, the label; mirrored in right-to-left languages.
            let tint = if e.enabled { t.muted } else { t.faint };
            if let Some(layer) = e.action.lucide().and_then(|n| self.icons.peek(&crate::ui::icons::lucide_key(n))) {
                let gx = if rtl { r[0] + r[2] - 24.0 } else { r[0] + 8.0 };
                p.quad(Quad::new(gx, cy - 8.0, 16.0, 16.0, tint).mask(layer));
            } else if icons {
                let glyph = e.icon.to_string();
                let gw = m.measure(&glyph, TextStyle { size: MENU_ICON * p.s, weight: 400, icons: true })[0] / p.s;
                let gx = if rtl { r[0] + r[2] - 16.0 + (16.0 - gw) / 2.0 - 8.0 } else { r[0] + 8.0 + (16.0 - gw) / 2.0 };
                p.text(m, &glyph, MENU_ICON, 400, true, gx, cy, false, if e.enabled { t.muted } else { t.faint });
            }
            let lx = menu::LABEL_X - menu::ROW_INSET;
            if rtl {
                p.text(m, e.label, MENU_FONT, 400, false, r[0] + r[2] - lx, cy, true, color);
            } else {
                p.text(m, e.label, MENU_FONT, 400, false, r[0] + lx, cy, false, color);
            }
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Pointer
    // ---------------------------------------------------------------------------------------------

    pub fn pointer_move(&mut self, p: (f32, f32)) {
        self.cursor = self.unfold(p);
        self.widgets.input.cursor = self.cursor;
        if self.move_tray(p) { return; }
        let p = self.cursor;
        if let Some((k, off)) = self.sbar {
            self.sbar_to(k, p.0 - off);
            return;
        }
        if let Some(menu) = &mut self.menu {
            menu.hover = menu.row_at(p);
        }
        if let Some(pv) = &mut self.preview {
            pv.hover = pv.item_at(p).map(|(i, _)| i);
        }
        let pill = self.pill();
        let rel = p.0 - (pill[0] + pill[2] / 2.0);
        if let Some(rz) = &self.resize {
            // Start edge: its trailing side follows the pointer, one tile = the square button.
            if let Some(b) = rz.bar {
                let tiles = rz.tiles;
                let grow = if b.rim {
                    // A bottom bar's window grows upward: the same screen point sits lower in it by that much.
                    let shift = if self.top() { 0.0 } else { self.window.1 - b.win_h };
                    b.sign * (p.1 - shift - b.y)
                } else {
                    // The bar stays centred, so its width grows twice the pull: the height follows in proportion.
                    b.sign * (p.0 - rz.x) * 2.0 * b.h / b.w.max(1.0)
                };
                let old_size = self.settings.size.clone();
                let height = (b.h + grow).round() as f64;
                // The rim only adds room (the content keeps its size); the ends scale everything.
                if b.rim {
                    self.settings.set_dock_extra_height(height);
                } else {
                    self.settings.set_dock_content_height(height);
                }
                if self.settings.size != old_size {
                    self.size = theme::size(&self.settings.size);
                    self.droplet = Droplet::new(self.size.height);
                    self.settings.start_button_width = self.kept_start(tiles, b.start) as f64;
                }
                return;
            }
            let dx = if self.rtl() { rz.x - p.0 } else { p.0 - rz.x };
            if let Some(k) = rz.widget {
                let step = widgets::unit(&self.size) + self.size.gap;
                let span = match (rz.tiles + dx / step).round().clamp(1.0, 3.0) as u8 { 1 => Span::One, 2 => Span::Two, _ => Span::Three };
                if let Some(it) = self.widgets.items.get_mut(k) {
                    it.span = span;
                    let inst = it.instance.clone();
                    if let Some(li) = self.layout_items.iter_mut().find(|li| li.instance == inst) {
                        li.span = span;
                    }
                }
                return;
            }
            if let Some(id) = &rz.frame {
                let note = widgets::note_with_ratio(&self.widgets.data, id, rz.tiles + dx / widgets::tile_height(&self.size));
                self.widgets.data.apply(&format!("note:{id}"), serde_json::Value::String(note));
                return;
            }
            let tiles = (rz.tiles + dx / self.tile()).clamp(1.0, lucent_core::storage::settings::MAX_START_WIDTH as f32);
            self.settings.start_button_width = ((tiles * 4.0).round() / 4.0) as f64;
            return;
        }
        if let Some(g) = &mut self.grab {
            if let Some(free) = &g.free {
                let dx = p.0 - free.press_x;
                let dy = p.1 + self.window_y - free.press_y;
                if g.moved || dx.hypot(dy) >= 3.0 {
                    g.moved = true;
                    self.settings.floating_dock_anchor = Some(DockAnchor {
                        x: anchor_fraction(free.left, dx, self.window.0, free.width),
                        y: anchor_fraction(free.top, dy, self.work_height, free.height),
                    });
                    self.close_preview();
                }
                return;
            }
            // The window follows the offset (main.rs re-places it), and a window-local y moves with it: the pointer's
            // screen travel is its local travel plus how far the window itself moved since the press.
            let moved = self.placed - g.win;
            let dy = p.1 - g.y + if self.settings.top() { moved } else { -moved };
            if !g.moved && dy.abs() < 6.0 {
                return;
            }
            g.moved = true;
            let off = if self.settings.top() { g.offset + dy } else { g.offset - dy };
            self.settings.dock_offset = off.clamp(0.0, (self.max_room + self.room + PAD).max(0.0)).round() as f64;
            self.menu = None;
            self.close_preview();
            return;
        }
        if self.pull.is_some() {
            let pill = self.pill();
            let away = if self.top() { p.1 - (pill[1] + pill[3]) } else { pill[1] - p.1 };
            if let Some(pl) = &mut self.pull {
                pl.out = away > PULL_OUT;
            }
            return;
        }
        // A widget pressed and dragged away from the bar (not a slider it captured): it is pulled off.
        let locked = self.settings.lock_widgets;
        if let Some(Press { key: Some(Key::Widget(k)), at, button: Button::Left, .. }) = self.press.as_ref().filter(|_| !locked) {
            let dy = if self.top() { p.1 - at.1 } else { at.1 - p.1 };
            if self.widgets.input.active.is_none() && dy > 12.0 && dy > (p.0 - at.0).abs() && !self.settings.side() {
                // The pull takes over from a sideways drag of the same press: one gesture, one drag.
                self.wdrag = None;
                self.pull = Some(Pull { k: *k, at: *at, out: false });
                self.widgets.close();
                return;
            }
        }
        if let Some(d) = &mut self.wdrag {
            d.x = rel;
            return;
        }
        if let Some(a) = &mut self.adrag {
            a.x = rel;
            return;
        }
        if let Some(a) = &mut self.sdrag {
            a.x = rel;
            return;
        }
        // The Start button dragged sideways: it moves along the bar.
        if let Some(Press { key: Some(Key::Start), at, button: Button::Left, .. }) = &self.press {
            if drag::starts(p.0 - at.0, p.1 - at.1) && !self.settings.side() {
                self.sdrag = Some(AppsDrag { start: at.0 - (pill[0] + pill[2] / 2.0), x: rel });
                self.menu = None;
                self.close_preview();
                self.widgets.close();
                return;
            }
        }
        // The separator dragged sideways: the whole open-apps group moves along the strip.
        if let Some(Press { key: Some(Key::Separator), at, button: Button::Left, .. }) = &self.press {
            if drag::starts(p.0 - at.0, p.1 - at.1) && !self.settings.side() {
                self.adrag = Some(AppsDrag { start: at.0 - (pill[0] + pill[2] / 2.0), x: rel });
                self.close_preview();
                self.widgets.close();
                return;
            }
        }
        // A widget dragged sideways (not a slider it captured): it moves along the strip.
        if let Some(Press { key: Some(Key::Widget(k)), at, button: Button::Left, .. }) = self.press.as_ref().filter(|_| !locked) {
            if self.widgets.input.active.is_none() && drag::starts(p.0 - at.0, p.1 - at.1) && !self.settings.side() {
                let k = *k;
                let slot = self.pos.get(&Key::Widget(k)).copied().unwrap_or(rel);
                self.wdrag = Some(WidgetDrag { k, grab: (at.0 - (pill[0] + pill[2] / 2.0)) - slot, x: rel });
                self.widgets.input.press_at = None;
                self.widgets.close();
                return;
            }
        }
        if self.drag.is_none() {
            if let Some(Press { key: Some(Key::App(id)), at, button: Button::Left, .. }) = &self.press {
                if drag::starts(p.0 - at.0, p.1 - at.1) && !self.settings.side() {
                    if let Some(from) = self.apps.iter().position(|a| &a.id == id) {
                        let slot = self.pos.get(&Key::App(id.clone())).copied().unwrap_or(rel);
                        self.drag = Some(Drag { from, grab: (at.0 - (pill[0] + pill[2] / 2.0)) - slot, x: rel });
                        self.mag.reset();
                    }
                }
            }
        }
        if let Some(d) = &mut self.drag {
            d.x = rel;
        }
    }

    pub fn pointer_down(&mut self, button: Button, p: (f32, f32), app_click: Option<ModifiedAppClick>) {
        let screen = p;
        let p = self.unfold(p);
        let app_click = app_click.filter(|_| {
            button == Button::Left && matches!(self.key_at(p), Some(Key::App(id))
                if self.apps.iter().any(|a| a.id == id && a.launch_path.is_some()))
        });
        if app_click.is_none() {
            self.last_modified_click = None;
        }
        self.cursor = p;
        self.widgets.input.cursor = p;
        // A press the widgets do not see must not pair with an older one into a click.
        self.widgets.input.press_at = None;
        if let Some(menu) = &self.menu {
            if !menu.contains(p) {
                // A press outside the menu only closes it.
                self.menu = None;
                self.swallow = true;
            }
            return;
        }
        if let Some(k) = self.on_sbar(p).filter(|_| button == Button::Left) {
            // The thumb is grabbed where pressed; the track jumps the thumb's centre there.
            let (_, bx, bw) = self.sbar_geom(k).unwrap_or_default();
            let off = if p.0 >= bx && p.0 <= bx + bw { p.0 - bx } else { bw / 2.0 };
            self.sbar = Some((k, off));
            self.sbar_to(k, p.0 - off);
            return;
        }
        if button == Button::Left {
            if let Some(rz) = self.bar_handle(p) {
                self.resize = Some(rz);
                return;
            }
        }
        if let Some(pv) = self.preview.as_ref().filter(|pv| preview::inside(pv.rect, p)) {
            // On the card: an item (or its close button); the card's own padding takes the press and does nothing.
            self.preview_press = pv.control_at(p, self.rtl()).map(PreviewPress::Control)
                .or_else(|| pv.item_at(p).map(|(i, close)| PreviewPress::Window(i, close)));
            return;
        }
        if let Some(r) = self.widgets.flyout_rect() {
            if inside(r, p) {
                if button == Button::Left && self.press_tray(p, screen) {
                    return;
                }
                self.widgets.input.pointer_down(button, p);
                return;
            }
            // Outside the flyout and any widget tile: it closes. On a tile the release decides (its own: toggle;
            // another: the flyout slides over to it, or closes if that tile has none).
            if !(0..self.widgets.tiles.len()).any(|j| self.widgets.tile_hit(j, p)) {
                self.widgets.close();
            }
        }
        self.widgets.input.pointer_down(button, p);
        if in_capsule(self.pill(), self.radius(), p) {
            let mut key = self.key_at(p).or_else(|| self.separator_at(p).then_some(Key::Separator));
            if button == Button::Left {
                // Its top and bottom rims grab the bar too: icons and widgets fill the whole height otherwise.
                let pill = self.pill();
                if !self.settings.full_bar() && !self.settings.side() && (p.1 < pill[1] + GRAB_RIM || p.1 > pill[1] + pill[3] - GRAB_RIM) {
                    key = None;
                    // The widget under the rim must not read this press as its own click.
                    self.widgets.input.press_at = None;
                    self.widgets.input.press = None;
                }
                if let Some(rz) = self.edge_at(p).filter(|rz| (key.is_some() || rz.bar.is_some()) && !self.settings.side()) {
                    self.resize = Some(rz);
                    return;
                }
                // The bar's own background (not a full-width taskbar): grab it to move the dock.
                if key.is_none() && !self.settings.full_bar() {
                    let free = self.free_position().then(|| FreeGrab {
                        left: pill[0],
                        top: pill[1] + self.window_y,
                        press_x: p.0,
                        press_y: p.1 + self.window_y,
                        width: pill[2],
                        height: pill[3],
                    });
                    self.grab = Some(Grab { offset: self.settings.dock_offset as f32, y: p.1, win: self.placed, moved: false, free });
                }
            }
            self.press = Some(Press { key, at: p, button, app_click });
        }
    }

    /// The resize handle under `p`: the trailing side (Â±`EDGE` px) of the Start button, an Image widget (free width)
    /// or any sized widget (1x1 / 2x1 / 3x1).
    fn edge_at(&self, p: (f32, f32)) -> Option<Resize> {
        let near = |r: [f32; 4]| {
            let edge = if self.rtl() { r[0] } else { r[0] + r[2] };
            (p.0 - edge).abs() <= EDGE && p.1 >= r[1] && p.1 <= r[1] + r[3]
        };
        if let Some(node) = self.layout.get(Node::Start).filter(|_| !self.settings.lock_bar_size) {
            if near(self.rect_of(&Key::Start, node.w)) {
                return Some(Resize { tiles: self.settings.start_button_width as f32, x: p.0, frame: None, widget: None, bar: None });
            }
        }
        if self.settings.lock_widgets {
            return None;
        }
        let (k, it) = self.widgets.items.iter().enumerate().find(|(k, it)| {
            (widgets::FREE_WIDTH.contains(&it.widget.as_str()) || it.span != Span::Auto)
                && self.widgets.tiles.get(*k).is_some_and(|r| {
                    let edge = if self.rtl() { r[0] } else { r[0] + r[2] };
                    let visible = !self.widget_scroll_ids.contains(k) || self.strip_window(1).is_none_or(|(x, w)| edge >= x && edge <= x + w);
                    visible && near(*r)
                })
        })?;
        Some(if widgets::FREE_WIDTH.contains(&it.widget.as_str()) {
            let id = format!("{}:{}", it.widget, it.instance);
            Resize { tiles: widgets::note_ratio(&self.widgets.data, &id), x: p.0, frame: Some(id), widget: None, bar: None }
        } else {
            Resize { tiles: it.span.units(), x: p.0, frame: None, widget: Some(k), bar: None }
        })
    }

    /// A handle that resizes the whole bar: either end or the inner rim of the resting capsule (the bulge and the
    /// magnified icons move the drawn one, so the resting shape is used, with a generous band on both sides).
    fn bar_handle(&self, p: (f32, f32)) -> Option<Resize> {
        if self.settings.side() || self.settings.full_bar() || self.settings.lock_bar_size {
            return None;
        }
        let r = self.target_pill();
        let (x0, x1, y0, y1) = (r[0], r[0] + r[2], r[1], r[1] + r[3]);
        let d = |sign: f32, rim: bool| Some(Resize { tiles: self.settings.start_button_width as f32, x: p.0, frame: None, widget: None, bar: Some(BarDrag { start: self.settings.start_button_width as f32 * self.tile(), h: if rim { self.size.extra } else { self.size.height - self.size.extra }, w: r[2], sign, rim, y: p.1, win_h: self.window.1 }) });
        if p.1 >= y0 - BAR_END && p.1 <= y1 + BAR_END {
            // Mostly outside the end: a press on the icon at the very end still clicks it.
            if p.0 >= x0 - BAR_END && p.0 <= x0 + BAR_IN {
                return d(-1.0, false);
            }
            if p.0 >= x1 - BAR_IN && p.0 <= x1 + BAR_END {
                return d(1.0, false);
            }
        }
        // The inner rim: the top edge of a bottom bar, the bottom edge of a top one.
        let rim = if self.top() { y1 } else { y0 };
        let out = if self.top() { p.1 - rim } else { rim - p.1 };
        if p.0 > x0 + BAR_IN && p.0 < x1 - BAR_IN && out <= BAR_RIM && out >= -BAR_IN / 2.0 {
            return d(if self.top() { 1.0 } else { -1.0 }, true);
        }
        None
    }

    /// The pointer shows a resize cursor: over a handle, or while one is dragged.
    pub fn resize_cursor(&self) -> bool {
        self.resize.is_some() || (self.press.is_none() && self.menu.is_none() && (self.bar_handle(self.cursor).is_some() || self.edge_at(self.cursor).is_some()))
    }

    /// A pulled widget past `PULL_OUT` leaves the bar at once: its floating window takes over and follows the pointer
    /// (main.rs starts Windows' move loop on it), instead of a ghost clipped to the dock window. Auto-width widgets
    /// cannot stand alone: they keep the ghost and are removed on release.
    pub fn tear_off(&mut self) -> Option<Command> {
        let pl = self.pull.as_ref().filter(|pl| pl.out)?;
        let item = self.widgets.items.get(pl.k).filter(|it| it.span != Span::Auto)?.clone();
        let pl = self.pull.take()?;
        let p = self.cursor;
        self.press = None;
        self.widgets.input.press_at = None;
        // Where the widget sits on the bar, read before it leaves (after, its slot is gone and the card jumped up).
        let r = self.rect_of(&Key::Widget(pl.k), self.widgets.widths.get(pl.k).copied().unwrap_or(0.0));
        let _ = self.remove_widget(pl.k);
        Some(Command::FloatWidget(item, (r[0] + p.0 - pl.at.0, r[1] + p.1 - pl.at.1)))
    }

    pub fn pointer_up(&mut self, button: Button, p: (f32, f32), m: &mut dyn Measure, s: f32) -> Option<Command> {
        if button == Button::Left && self.tray_press.is_some() {
            return self.release_tray(p);
        }
        if self.grab.as_ref().is_some_and(|g| g.free.is_some()) {
            if button != Button::Left {
                return None;
            }
            self.pointer_move(p);
        }
        let p = self.unfold(p);
        self.cursor = p;
        self.widgets.input.pointer_up(button, p);
        if self.sbar.take().is_some() {
            return None;
        }
        if std::mem::take(&mut self.swallow) {
            self.press = None;
            return None;
        }
        if let Some(a) = self.adrag.take() {
            self.press = None;
            return self.drop_apps(a.x - a.start);
        }
        if let Some(a) = self.sdrag.take() {
            self.press = None;
            return self.drop_start(a.x - a.start);
        }
        if self.wdrag.is_some() {
            self.press = None;
            self.widgets.input.press_at = None;
            let target = self.widget_target();
            let d = self.wdrag.take()?;
            let (from, to) = target?;
            if from == to {
                return None;
            }
            let slots = self.widget_slots();
            let inst = |k: usize| self.widgets.items.get(k).map(|it| it.instance.clone());
            return Some(Command::MoveWidget(inst(d.k)?, inst(slots.get(to)?.0)?, to > from));
        }
        if let Some(pl) = self.pull.take() {
            self.press = None;
            self.widgets.input.press_at = None;
            if !pl.out {
                // Let go near the bar: the drop flows back into its slot.
                let lift = if self.top() { p.1 - pl.at.1 } else { pl.at.1 - p.1 };
                if lift > 2.0 {
                    let th = widgets::tile_height(&self.size);
                    let from = lift.min(DROP_REACH - self.size.height * 0.5 - th * 0.5);
                    let x = self.pos.get(&Key::Widget(pl.k)).copied().unwrap_or(0.0);
                    self.melt = Some(Melt { x, size: th, t: 0.0, out: false, key: Some(pl.k), from, sx: x + p.0 - pl.at.0 });
                }
                return None;
            }
            // The app strip, tray and other auto-width widgets cannot stand alone: pulling them off removes them.
            let item = self.widgets.items.get(pl.k)?.clone();
            let removed = self.remove_widget(pl.k);
            // The card lands where its ghost was drawn: the tile moved by the pointer travel.
            let r = self.widgets.tiles.get(pl.k).copied().unwrap_or([p.0, p.1, 0.0, 0.0]);
            let at = (r[0] + p.0 - pl.at.0, r[1] + p.1 - pl.at.1);
            return if item.span == Span::Auto { removed } else { Some(Command::FloatWidget(item, at)) };
        }
        if let Some(rz) = self.resize.take() {
            self.press = None;
            if let Some(k) = rz.widget {
                let it = self.widgets.items.get(k)?;
                return (it.span.units() != rz.tiles).then(|| Command::SetSpan(it.instance.clone(), it.span));
            }
            if let Some(id) = rz.frame {
                let note = self.widgets.data.get(&format!("note:{id}")).as_str().unwrap_or_default().to_string();
                return Some(Command::SaveNote(id, note));
            }
            return Some(Command::Apply(NewSettings(Box::new(self.settings.clone()))));
        }
        if let Some(g) = self.grab.take() {
            if g.moved {
                self.press = None;
                // Dropped past the middle of the screen: it snaps to the other edge, as far from it as it was from the
                // middle (Lucent's Â« faire glisser le dock verticalement pour l'ancrer en haut ou en bas Â»).
                let span = self.max_room + self.room + self.window_height() - self.room;
                let off = self.settings.dock_offset as f32;
                if g.free.is_none() && off + self.size.height / 2.0 > span / 2.0 {
                    self.settings.position = if self.top() { "bottom" } else { "top" }.into();
                    self.settings.dock_offset = (span - off - self.size.height - 2.0 * PAD).clamp(0.0, lucent_core::storage::settings::MAX_DOCK_OFFSET as f32) as f64;
                }
                return Some(Command::Apply(NewSettings(Box::new(self.settings.clone()))));
            }
        }
        if let Some(press) = self.preview_press.take() {
            let PreviewPress::Window(i, close) = press else {
                let PreviewPress::Control(action) = press else { return None };
                let pv = self.preview.as_ref()?;
                if button == Button::Left && pv.control_at(p, self.rtl()) == Some(action) {
                    return pv.target.clone().map(|target| Command::PreviewAction(target, action));
                }
                return None;
            };
            let pv = self.preview.as_mut()?;
            if button != Button::Left || pv.item_at(p) != Some((i, close)) {
                return None;
            }
            let item = pv.items.get(i)?.clone();
            if close {
                // Optimistic: the item goes now, the app list confirms on its next refresh.
                pv.items.remove(i);
                if pv.items.is_empty() {
                    self.close_preview();
                }
                return Some(Command::Close(vec![item.hwnd]));
            }
            self.close_preview();
            // A minimized window comes back out of its icon (genie); a shown one is brought to the front.
            return Some(if item.minimized { Command::Activate(item.hwnd) } else { Command::Focus(item.hwnd) });
        }
        if let Some(menu) = &self.menu {
            if menu.contains(p) {
                let row = menu.row_at(p)?;
                let (target, action) = (menu.target.clone(), menu.entries[row].action);
                // First click on Â« DÃ©sinstaller Â»: the row asks for confirmation and the menu stays open.
                if action == menu::Action::Uninstall {
                    let name = match &target {
                        Target::App(id) => self.apps.iter().find(|a| &a.id == id).map(|a| a.name.clone()).unwrap_or_default(),
                        _ => String::new(),
                    };
                    // shortcut: the confirm label is leaked (a few bytes per confirmation); give Entry an owned label if menus grow dynamic text.
                    let label: &'static str = Box::leak(lucent_core::i18n::ui_fill(self.lang, "apps.uninstallConfirm", &[("name", &name)]).into_boxed_str());
                    if let Some(m) = self.menu.as_mut() {
                        m.entries[row].action = menu::Action::UninstallConfirm;
                        m.entries[row].label = label;
                    }
                    return None;
                }
                // Restart / Shut down: the row asks first (« Restart now? »), the menu stays open.
                if matches!(action, Action::Restart | Action::Shutdown) {
                    let label = Self::confirm_label(self.lang, action);
                    if let Some(m) = self.menu.as_mut() {
                        m.entries[row].action = if action == Action::Restart { Action::RestartConfirm } else { Action::ShutdownConfirm };
                        m.entries[row].label = label;
                    }
                    return None;
                }
                if action == Action::Tools {
                    let entries = menu::tool_entries(self.lang);
                    let style = TextStyle { size: MENU_FONT * s, weight: 400, icons: false };
                    let label_w = entries.iter().map(|e| m.measure(e.label, style)[0] / s).fold(0.0, f32::max);
                    let at = menu.anchor();
                    self.menu = Some(Menu::placed(target, entries, label_w, at, self.window, self.rtl(), self.top(), None));
                    return None;
                }
                self.menu = None;
                return self.act(target, action);
            }
            self.menu = None;
            return None;
        }
        let press = self.press.take()?;
        if press.button != button {
            return None;
        }
        if let Some(d) = self.drag.take() {
            return self.drop_drag(d);
        }
        match button {
            Button::Right => {
                if let Some(Key::Widget(k)) = press.key.as_ref().filter(|_| self.key_at(p) == press.key) {
                    if self.widgets.takes_right_click(*k, p) {
                        return None;
                    }
                }
                // Shift + right click on an icon: the shell's own menu, in the bar's style.
                if self.shift {
                    if let Some(Key::App(id)) = press.key.clone() {
                        self.open_shell_menu(&id, p, m, s);
                        return None;
                    }
                }
                self.open_menu(press.key, p, m, s);
                None
            }
            Button::Left if self.key_at(p) == press.key => match (press.key?, press.app_click) {
                (Key::App(id), Some(click)) => self.modified_app_click(id, click, press.at),
                (key, _) => self.click(key),
            },
            Button::Left => None,
            Button::Middle => match press.key? {
                Key::App(id) if self.key_at(p) == Some(Key::App(id.clone())) => {
                    let a = self.apps.iter().find(|a| a.id == id)?;
                    (!a.windows.is_empty()).then(|| Command::Kill(a.windows.iter().map(|w| w.hwnd).collect()))
                }
                // Middle click on a widget: it melts out of the bar, like « Retirer ».
                Key::Widget(k) if self.key_at(p) == Some(Key::Widget(k)) && !self.settings.lock_widgets => self.remove_widget(k),
                _ => None,
            },
        }
    }

    /// Whether the Win-key target (Start menu, or Search when `win_key_opens_search` is on) is open.
    pub fn win_target_open(&self) -> bool {
        if self.settings.win_key_opens_search { self.search_open() } else { self.widgets.menu_open() }
    }

    /// Open or close the Start menu (clicking the Lucent/Start mark); true = now open.
    pub fn toggle_start(&mut self) -> bool {
        self.close_preview();
        self.menu = None;
        self.widgets.toggle_menu()
    }

    /// True while the surface `toggle_search` controls (Search widget when present, else Start) is open.
    pub fn search_open(&self) -> bool {
        if self.widgets.has_search() { self.widgets.search_open() } else { self.widgets.menu_open() }
    }

    /// Open or close Lucent search (Alt+Space): uses the Search widget when present, else falls back to Start.
    pub fn toggle_search(&mut self) -> bool {
        self.close_preview();
        self.menu = None;
        self.widgets.toggle_search().unwrap_or_else(|| self.widgets.toggle_menu())
    }

    /// Open or close the Windows-key target (Search when `win_key_opens_search` is on, else Start menu).
    pub fn toggle_win_key(&mut self) -> bool {
        if self.settings.win_key_opens_search {
            self.widgets.input.release = None;
            self.toggle_search()
        } else {
            self.toggle_start()
        }
    }

    /// Escape, or a click in another window.
    pub fn dismiss(&mut self) -> bool {
        self.press = None;
        self.drag = None;
        let tray = self.tray_press.take().is_some();
        if tray { self.preview_pin(None); }
        self.pull = None;
        self.wdrag = None;
        self.adrag = None;
        self.sdrag = None;
        self.sbar = None;
        self.grab = None;
        self.resize = None;
        let had = self.preview.is_some();
        self.close_preview();
        let flyout = self.widgets.close();
        self.widgets.input.active = None;
        self.menu.take().is_some() || had || flyout || tray
    }

    fn drop_drag(&mut self, d: Drag) -> Option<Command> {
        let to = drag::target(
            &(0..self.apps.len()).map(|i| self.layout.get(Node::App(i)).map_or(0.0, |p| p.x + p.w / 2.0 - self.layout.width / 2.0)).collect::<Vec<_>>(),
            d.from,
            d.x - d.grab,
            self.rtl(),
        );
        let ids: Vec<String> = self.apps.iter().map(|a| a.id.clone()).collect();
        let mut order = drag::move_id(&ids, d.from, to);
        self.preserve_tray_slots(&mut order);
        self.settings.app_order = order.clone();
        let apps = std::mem::take(&mut self.apps);
        self.apps = drag::order_by(apps, |a| a.id.as_str(), &order, 0);
        if let Some(list) = self.pending.take() {
            self.set_apps(list);
        }
        (to != d.from).then_some(Command::SaveOrder(order))
    }

    fn click(&mut self, key: Key) -> Option<Command> {
        match key {
            Key::Start => Some(Command::Start(self.toggle_start())),
            Key::App(id) => {
                self.close_preview();
                self.hover_app = None;
                if self.click_tray(&id) { return None; }
                self.click_target(&id)
            }
            Key::Desktop => Some(Command::ShowDesktop),
            // Widgets answer their own clicks (immediate mode, next frame).
            Key::Empty | Key::Separator | Key::Widget(_) => None,
        }
    }

    /// Win + `n`: a click on the `n`th icon of the strip.
    pub fn click_nth(&mut self, n: usize) -> Option<Command> {
        let id = self.apps.get(n.checked_sub(1)?)?.id.clone();
        self.click(Key::App(id))
    }

    /// What a left click on `id`'s icon does.
    fn click_target(&self, id: &str) -> Option<Command> {
        let app = self.apps.iter().find(|a| a.id == id)?;
        if app.windows.is_empty() {
            return app.launch_path.clone().map(Command::Launch);
        }
        // The focused window (minimizes), else the first one still on screen, else the first (restores).
        let w = app.windows.iter().find(|w| w.is_active).or_else(|| app.windows.iter().find(|w| !w.is_minimized)).unwrap_or(&app.windows[0]);
        Some(Command::Activate(w.hwnd))
    }

    fn modified_app_click(&mut self, id: String, click: ModifiedAppClick, at: (f32, f32)) -> Option<Command> {
        self.close_preview();
        self.hover_app = None;
        let now = Instant::now();
        if self.last_modified_click.take().is_some_and(|last| {
            last.id == id && last.modifiers == click.modifiers && now.duration_since(last.time) <= click.double_click_time
                && (last.at.0 - at.0).abs() <= click.double_click_radius[0]
                && (last.at.1 - at.1).abs() <= click.double_click_radius[1]
        }) {
            return None;
        }
        let Some(target) = self.apps.iter().find(|app| app.id == id).and_then(|app| app.launch_path.clone()) else {
            return self.click_target(&id);
        };
        // The launcher reads the held keys itself. Start the configured target even when it has a window open.
        self.last_modified_click = Some(LastModifiedClick { id, modifiers: click.modifiers, at, time: now });
        Some(Command::LaunchDirect(target))
    }

    /// The glass menu for a widget's own popup (`Act::TrayMenu`, `Act::PowerMenu`), at the cursor, over its flyout.
    fn open_popup(&mut self, req: Act, m: &mut dyn Measure, s: f32) {
        let ui = |key: &'static str| i18n::ui(self.lang, key);
        let e = |action: Action, label: &'static str, sep: bool| menu::Entry { action, label, icon: ' ', enabled: true, separator_before: sep };
        let (target, entries, extra) = match req {
            Act::TrayMenu(id, pin, pinned, has_menu) => {
                let pinned = pinned || self.tray_on_strip(&id);
                let mut v = vec![if pinned { e(Action::Unpin, ui("tray.unpin"), false) } else { e(Action::Pin, ui("tray.pin"), false) }];
                if has_menu {
                    v.push(e(Action::AppMenu, ui("tray.appMenu"), true));
                }
                v.push(e(Action::Open, ui("tray.open"), !has_menu));
                v.push(e(Action::Settings, ui("tray.settings"), false));
                v.push(e(Action::Quit, ui("tray.quit"), true));
                (Target::Tray { id, pin }, v, Vec::new())
            }
            Act::PowerMenu => {
                let v = vec![
                    e(Action::Lock, ui("sysmenu.lock"), false),
                    e(Action::Sleep, ui("sysmenu.sleep"), false),
                    e(Action::Restart, ui("sysmenu.restart"), true),
                    e(Action::Shutdown, ui("sysmenu.shutdown"), false),
                ];
                (Target::Power, v, vec![Self::confirm_label(self.lang, Action::Restart), Self::confirm_label(self.lang, Action::Shutdown)])
            }
            _ => return,
        };
        self.close_preview();
        let style = TextStyle { size: MENU_FONT * s, weight: 400, icons: false };
        let label_w = entries.iter().map(|e| e.label).chain(extra).map(|l| m.measure(l, style)[0] / s).fold(0.0, f32::max);
        self.menu = Some(Menu::placed(target, entries, label_w, self.cursor, self.window, self.rtl(), self.top(), None));
    }

    /// The question a Restart / Shut down row turns into: « Restart now? » (the first sentence of the confirmation).
    fn confirm_label(lang: Lang, action: Action) -> &'static str {
        let full = i18n::ui(lang, if action == Action::Restart { "sysmenu.confirmRestart" } else { "sysmenu.confirmShutdown" });
        match full.find(['?', '？', '؟']) {
            Some(i) => menu::intern(full[..i + full[i..].chars().next().map_or(1, char::len_utf8)].to_string()),
            None => full,
        }
    }

    fn open_menu(&mut self, key: Option<Key>, at: (f32, f32), m: &mut dyn Measure, s: f32) {
        self.close_preview();
        if let Some(Key::App(id)) = &key {
            if self.tray_menu(id, m, s) {
                return;
            }
        }
        let app = key.as_ref().and_then(|k| if let Key::App(id) = k { self.apps.iter().find(|a| &a.id == id) } else { None });
        let (target, mut entries) = match (app, &key) {
            (Some(app), _) => {
                let in_start = app.launch_path.as_ref().map(|p| self.start_pins.iter().any(|s| s == p));
                let mut e = menu::app_entries_with(self.lang, app.windows.len(), app.launch_path.is_some(), Self::shell_target(app).is_some_and(|t| widgets::has_location(&t)), app.pinned_path.is_some(), in_start);
                let at = e.iter().position(|x| x.action == menu::Action::Uninstall).unwrap_or(e.len());
                let custom = self.settings.app_icons.contains_key(&app.id);
                let mut icons = vec![menu::Entry { action: menu::Action::AppIcon, label: lucent_core::i18n::bi(self.lang, "Changer l'icône…", "Change icon…"), icon: '\u{EB9F}', enabled: true, separator_before: true }];
                if custom {
                    icons.push(menu::Entry { action: menu::Action::AppIconReset, label: lucent_core::i18n::bi(self.lang, "Icône d'origine", "Original icon"), icon: '\u{E7A7}', enabled: true, separator_before: false });
                }
                e.splice(at..at, icons);
                (Target::App(app.id.clone()), e)
            }
            (None, Some(Key::Widget(k))) => {
                let name = self.widgets.items.get(*k).map_or("", |it| crate::picker::widget_name(self.lang, &it.widget));
                let frame = self.widgets.items.get(*k).filter(|it| it.widget == "media-frame").map(|it| widgets::frame_file(&self.widgets.data, &it.instance).is_some());
                (Target::Widget(*k), menu::widget_entries(self.lang, menu::intern(i18n::ui_fill(self.lang, "menu.removeWidget", &[("name", name)])), frame, self.settings.lock_widgets, self.widgets.items.get(*k).is_some_and(|it| widgets::has_options(&it.widget))))
            }
            (None, Some(Key::Start)) => {
                let mut e = menu::start_entries(self.lang, self.settings.start_button_image_path.is_some() || self.settings.start_button_windows_logo);
                let at = e.iter().position(|x| x.action == menu::Action::Undo).unwrap_or(e.len());
                e.splice(at..at, menu::shape_entries(self.lang, self.settings.start_button_round, self.settings.start_button_width, self.side()));
                (Target::Start, e)
            }
            _ => (Target::Dock, menu::dock_entries(self.lang)),
        };
        // Every bar menu but an app's (widget, Start, empty bar): the four edges, before Settings.
        if !matches!(target, Target::App(_)) {
            if let Some(i) = entries.iter().position(|x| x.action == menu::Action::Settings) {
                entries.splice(i..i, menu::position_entries(self.lang, &self.settings.position));
                entries[i + 4].separator_before = true;
            }
        }
        let style = TextStyle { size: MENU_FONT * s, weight: 400, icons: false };
        let label_w = entries.iter().map(|e| m.measure(e.label, style)[0] / s).fold(0.0, f32::max);
        let title = app.map(|a| menu::Title { label: menu::intern(a.name.clone()), icon_key: a.icon_key.clone() });
        self.menu = Some(Menu::placed(target, entries, label_w, at, self.window, self.rtl(), self.top(), title));
    }

    /// Shift pressed or released over the bar: the next right click on an icon opens the app's extended menu.
    pub fn set_shift(&mut self, on: bool) {
        self.shift = on;
    }

    /// Shift + right click: the rows of the shell's own menu (Open, file location, run as administrator, copy as path,
    /// properties), drawn in Lucent's style, plus the close row and the pin.
    fn open_shell_menu(&mut self, id: &str, at: (f32, f32), m: &mut dyn Measure, s: f32) {
        let Some(app) = self.apps.iter().find(|a| a.id == id) else { return };
        let title = menu::Title { label: menu::intern(app.name.clone()), icon_key: app.icon_key.clone() };
        let target = Target::App(app.id.clone());
        let has_target = app.launch_path.is_some() || app.exe_path.is_some();
        // The rows that work on a file need one: a web app's Start entry is `shell:AppsFolder\<AUMID>`.
        let on_disk = Self::shell_target(app).is_some_and(|t| widgets::has_location(&t));
        let entries = menu::shell_entries(self.lang, app.windows.len(), has_target, on_disk, app.pinned_path.is_some());
        let style = TextStyle { size: MENU_FONT * s, weight: 400, icons: false };
        // The header may be wider than any row: the panel sizes itself to the wider of the two.
        let head_w = m.measure(title.label, TextStyle { size: MENU_FONT * s + 4.0, weight: 600, icons: false })[0] / s + menu::LABEL_X;
        let label_w = entries.iter().map(|e| m.measure(e.label, style)[0] / s).fold(head_w, f32::max);
        self.close_preview();
        self.menu = Some(Menu::placed(target, entries, label_w, at, self.window, self.rtl(), self.top(), Some(title)));
    }

    /// The app whose menu just opened, to read its jump list off the UI thread: its id, what its icon launches, its exe
    /// and one of its windows.
    pub fn jump_request(&self) -> Option<(String, String, Option<String>, Option<i64>)> {
        let menu = self.menu.as_ref().filter(|m| m.entries.iter().any(|e| e.action == Action::AppIcon))?;
        let Target::App(id) = &menu.target else { return None };
        let app = self.apps.iter().find(|a| &a.id == id)?;
        Some((id.clone(), Self::shell_target(app)?, app.exe_path.clone(), app.windows.first().map(|w| w.hwnd)))
    }

    /// The jump list of `id` was read: it joins its menu, if that is still open, on the side away from the bar (no row
    /// moves under the pointer).
    pub fn show_jump_list(&mut self, id: &str, groups: &[jump_list::Group], m: &mut dyn Measure, s: f32) {
        let Some(menu) = self.menu.as_ref().filter(|m| m.target == Target::App(id.into()) && m.entries.iter().any(|e| e.action == Action::AppIcon)) else { return };
        if menu.entries.iter().any(|e| matches!(e.action, Action::Jump(_))) {
            return;
        }
        let height = if self.side() { self.window.1 } else { self.max_room + COMPACT_ROOM };
        // Its own margins, and up to four rules between the lists.
        let room = ((height - menu.rect[3] - 16.0 - 4.0 * menu::SEP_H) / menu::ROW_H).max(0.0) as usize;
        let (mut entries, items) = menu::jump_entries(self.lang, groups, room.min(14));
        if entries.is_empty() {
            return;
        }
        if self.top() {
            entries[0].separator_before = true;
            entries.splice(0..0, menu.entries.iter().copied());
        } else {
            let first = entries.len();
            entries.extend(menu.entries.iter().copied());
            entries[first].separator_before = true;
        }
        let style = TextStyle { size: MENU_FONT * s, weight: 400, icons: false };
        let label_w = entries.iter().map(|e| m.measure(e.label, style)[0] / s).fold(0.0, f32::max);
        let (target, at, title) = (menu.target.clone(), menu.anchor(), menu.title.clone());
        self.jump = items;
        self.menu = Some(Menu::placed(target, entries, label_w, at, self.window, self.rtl(), self.top(), title));
    }

    /// What the shell rows of the extended menu work on: the pin, the exe, or a web app's Start entry.
    fn shell_target(app: &AppEntry) -> Option<String> {
        app.launch_path.clone().or_else(|| app.exe_path.clone())
    }

    /// Take widget `k` off the bar: its drop melts out of the capsule while the slot closes, then main.rs drops it
    /// from the stored layout (`Command::RemoveWidget`).
    fn remove_widget(&mut self, k: usize) -> Option<Command> {
        let item = self.widgets.items.get(k)?.clone();
        let pill = self.pill();
        let r = self.rect_of(&Key::Widget(k), self.widgets.widths.get(k).copied().unwrap_or(0.0));
        let th = widgets::tile_height(&self.size);
        self.melt = Some(Melt { x: r[0] + r[2] / 2.0 - (pill[0] + pill[2] / 2.0), size: th, t: 0.0, out: true, key: None, from: 0.0, sx: f32::NAN });
        self.leaving = Some((k, item.instance.clone()));
        Some(Command::RemoveWidget(item.instance))
    }

    /// A widget just joined the bar (picker): its drop falls in and merges where its slot opens.
    pub fn widget_added(&mut self, instance: &str) {
        let Some(k) = self.widgets.items.iter().position(|it| it.instance == instance) else { return };
        let th = widgets::tile_height(&self.size);
        let top = DROP_REACH - self.size.height * 0.5 - th * 0.5;
        // Dragged back from the screen: it falls in from where the floating card was.
        let (from, sx) = match self.lure.take() {
            // A bar taller than the drop reach puts `top` below zero, and a clamp with its bounds the wrong way round panics.
            Some(l) => (self.lure_rise(l).clamp(0.0, top.max(0.0)), l[0] + l[2] / 2.0 - (self.pill()[0] + self.pill()[2] / 2.0)),
            None => (top, f32::NAN),
        };
        self.melt = Some(Melt { x: 0.0, size: th, t: 0.0, out: false, key: Some(k), from, sx });
    }

    /// The glass drop for this frame: `[x, y, r, k]` from the pill centre (CSS px), zeros when none plays.
    pub fn melt_shape(&self) -> [f32; 4] {
        if let Some(d) = self.melt {
            return d.shape(self.size.height, self.top());
        }
        self.pull_blob().or_else(|| self.lure_blob()).map_or([0.0; 4], |(b, _)| b)
    }

    /// The widget a floating card carried over this bar would land in front of (its instance); None = at the end.
    pub fn drop_before(&self) -> Option<String> {
        let l = self.lure?;
        let cx = l[0] + l[2] / 2.0;
        self.widgets.items.iter().enumerate().find(|(k, _)| {
            let r = self.rect_of(&Key::Widget(*k), self.widgets.widths.get(*k).copied().unwrap_or(0.0));
            r[2] > 0.0 && r[0] + r[2] / 2.0 > cx
        }).map(|(_, it)| it.instance.clone())
    }

    /// How far a floating card at `l` (CSS px in this window) sits off the capsule, toward the screen centre.
    fn lure_rise(&self, l: [f32; 4]) -> f32 {
        let pill = self.pill();
        let d = (pill[1] + pill[3] / 2.0) - (l[1] + l[3] / 2.0);
        if self.top() { -d } else { d }
    }

    /// A floating widget carried near the bar: the capsule reaches for it with a liquid neck, under the card.
    fn lure_blob(&self) -> Option<([f32; 4], f32)> {
        let l = self.lure?;
        let pill = self.pill();
        let h = self.size.height;
        let r = l[3] * 0.5;
        let rise = self.lure_rise(l);
        let gap = rise - h * 0.5 - r;
        if gap > 90.0 || rise > DROP_REACH - r {
            return None;
        }
        let k = h * 0.95 * (1.0 - (gap.max(0.0) / 90.0)).powf(0.7) + 2.0;
        let x = l[0] + l[2] / 2.0 - (pill[0] + pill[2] / 2.0);
        Some(([x, if self.top() { rise } else { -rise }, r, k], (l[2] * 0.5 - r).max(0.0)))
    }

    /// Extra half-width of the drop (CSS px): a pulled widget keeps its own width, a melt is round.
    pub fn melt_ext(&self) -> f32 {
        if let Some(d) = self.melt {
            let w = d.key.and_then(|k| self.widgets.widths.get(k)).copied().unwrap_or(0.0);
            return (w * 0.5 - d.size * 0.5).max(0.0) + d.size * 0.5 * d.squash();
        }
        self.pull_blob().or_else(|| self.lure_blob()).map_or(0.0, |(_, e)| e)
    }

    /// While a widget is dragged off the bar: a drop under the pointer, joined to the capsule by a neck that thins as it
    /// stretches and lets go past `PULL_OUT` (the widget card then floats on its own).
    fn pull_blob(&self) -> Option<([f32; 4], f32)> {
        let pl = self.pull.as_ref()?;
        let pill = self.pill();
        let h = self.size.height;
        let dy = self.cursor.1 - pl.at.1;
        let lift = if self.top() { dy } else { -dy }.max(0.0);
        if lift < 2.0 {
            return None;
        }
        // The whole widget is the drop: its own size, following the grab point, merged into the bar by a neck that
        // thins as it stretches and lets go past `PULL_OUT`.
        let card = self.rect_of(&Key::Widget(pl.k), self.widgets.widths.get(pl.k).copied().unwrap_or(0.0));
        let p = (lift / (h * 0.5 + PULL_OUT)).min(1.0);
        // Stretched, the drop thins (its volume goes into the neck).
        let r = card[3] * 0.5 * (1.0 - 0.1 * p);
        let ext = (card[2] * 0.5 - card[3] * 0.5).max(0.0) * (1.0 - 0.06 * p);
        let rise = lift.min(DROP_REACH - h * 0.5 - r);
        let k = if pl.out { 0.0 } else { h * 0.9 * (1.0 - p * 0.75) + 2.0 };
        let x = card[0] + card[2] / 2.0 + (self.cursor.0 - pl.at.0) - (pill[0] + pill[2] / 2.0);
        let y = card[1] + card[3] / 2.0 - (pill[1] + pill[3] / 2.0);
        Some(([x, y + if self.top() { rise } else { -rise }, r, k], ext))
    }

    fn act(&mut self, target: Target, action: Action) -> Option<Command> {
        // A hidden icon's menu: run by the widgets' side effects, never the dock's own Open / Settings / Quit.
        if let Target::Tray { id, pin } = &target {
            use lucent_core::win32::tray_icons::Action as T;
            let act = match action {
                Action::Pin => Act::TrayPin(pin.clone(), true),
                Action::Unpin if self.tray_on_strip(id) => return Some(self.unpin_tray(id, pin)),
                Action::Unpin => Act::TrayPin(pin.clone(), false),
                Action::AppMenu => Act::Tray(id.clone(), T::Menu),
                Action::Open => Act::Tray(id.clone(), T::Open),
                Action::Settings => Act::Tray(id.clone(), T::Settings),
                Action::Quit => Act::Tray(id.clone(), T::Quit),
                _ => return None,
            };
            // The card stays open under the app's own menu (it closes with the next click elsewhere, as any menu), and
            // after Quit (several apps can be quit in a row) or a pin change; Open / Settings are done with it.
            if matches!(action, Action::Open | Action::Settings) {
                self.widgets.close();
            }
            self.pending_acts.push(act);
            return None;
        }
        if target == Target::Power {
            use lucent_core::win32::power::PowerAction as P;
            let a = match action {
                Action::Lock => P::Lock,
                Action::Sleep => P::Sleep,
                Action::RestartConfirm => P::Restart,
                Action::ShutdownConfirm => P::Shutdown,
                _ => return None,
            };
            self.widgets.close();
            self.pending_acts.push(Act::Power(a));
            return None;
        }
        if let Target::Widget(k) = &target {
            let inst = self.widgets.items.get(*k).map(|it| it.instance.clone());
            match action {
                Action::RemoveWidget => return self.remove_widget(*k),
                Action::WidgetOptions => {
                    self.widgets.open_options(*k);
                    return None;
                }
                Action::FramePicture => return inst.map(Command::PickFramePicture),
                Action::FloatPicture => return inst.and_then(|i| widgets::frame_file(&self.widgets.data, &i)).map(Command::FloatPicture),
                _ => {}
            }
        }
        if action == Action::FloatNew {
            return Some(Command::FloatNew);
        }
        let app = match &target {
            Target::App(id) => Some(self.apps.iter().find(|a| &a.id == id)?),
            _ => None,
        };
        match (action, app) {
            (Action::StartPicture, _) => return Some(Command::PickStartPicture),
            (Action::StartPictureReset, _) => return Some(Command::ResetStartPicture),
            (Action::PinStart, Some(a)) => return a.launch_path.clone().map(|target| Command::PinStart { target, name: a.name.clone(), icon_key: a.icon_key.clone() }),
            (Action::UnpinStart, Some(a)) => return a.launch_path.clone().map(Command::UnpinStart),
            // Both: the dock pin now, the Start pin right after it (main.rs runs them in order).
            (Action::PinBoth, Some(a)) => {
                let target = a.launch_path.clone()?;
                self.pending_cmd = Some(Command::PinStart { target: target.clone(), name: a.name.clone(), icon_key: a.icon_key.clone() });
                return Some(Command::Pin { target, name: a.name.clone(), icon_key: a.icon_key.clone() });
            }
            _ => {}
        }
        match (action, app) {
            (Action::Open, Some(a)) => a.launch_path.clone().map(Command::Launch),
            (Action::NewWindow, Some(a)) => a.launch_path.clone().map(Command::NewWindow),
            (Action::RunAsAdmin, Some(a)) => a.launch_path.clone().map(Command::RunAsAdmin),
            (Action::Close, Some(a)) => Some(Command::Close(a.windows.iter().map(|w| w.hwnd).collect())),
            (Action::Jump(i), Some(a)) => Self::shell_target(a).zip(self.jump.get(i).cloned()).map(|(target, item)| Command::Jump(target, item)),
            (Action::EndTask, Some(a)) => (!a.windows.is_empty()).then(|| Command::Kill(a.windows.iter().map(|w| w.hwnd).collect())),
            (Action::Pin, Some(a)) => a.launch_path.clone().map(|target| Command::Pin { target, name: a.name.clone(), icon_key: a.icon_key.clone() }),
            (Action::Unpin, Some(a)) => a.pinned_path.clone().map(Command::Unpin),
            (Action::UninstallConfirm, Some(a)) => a.launch_path.clone().map(|t| Command::Uninstall(t, a.name.clone())),
            // The shell's own rows: they run on what the app launches, or on its exe.
            (Action::Reveal, Some(a)) => Self::shell_target(a).map(Command::Reveal),
            (Action::CopyPath, Some(a)) => Self::shell_target(a).map(Command::CopyPath),
            (Action::Properties, Some(a)) => Self::shell_target(a).map(Command::Properties),
            (Action::AppIcon, Some(a)) => Some(Command::PickAppIcon(a.id.clone())),
            (Action::AppIconReset, Some(a)) => Some(Command::ResetAppIcon(a.id.clone())),
            (Action::Settings, _) => Some(Command::Settings),
            (Action::AddWidgets, _) => Some(Command::AddWidgets),
            (Action::Quit, _) => Some(Command::Quit),
            (Action::Undo, _) => Some(Command::Undo),
            (Action::PosBottom | Action::PosTop | Action::PosLeft | Action::PosRight, _) => {
                let edge = match action { Action::PosTop => "top", Action::PosLeft => "left", Action::PosRight => "right", _ => "bottom" };
                if self.settings.position == edge {
                    return None;
                }
                self.settings.position = edge.into();
                Some(Command::Apply(NewSettings(Box::new(self.settings.clone()))))
            }
            (Action::StartSquare | Action::StartCircle | Action::StartOval, _) => {
                let s = &mut self.settings;
                let was_round = std::mem::replace(&mut s.start_button_round, action != Action::StartSquare);
                s.start_button_width = match action {
                    Action::StartOval => s.start_button_width.max(1.75),
                    // Already square: the width the user gave it stays.
                    Action::StartSquare if !was_round => s.start_button_width,
                    _ => 1.0,
                };
                Some(Command::Apply(NewSettings(Box::new(self.settings.clone()))))
            }
            (Action::LockWidgets, _) => {
                self.settings.lock_widgets ^= true;
                Some(Command::Apply(NewSettings(Box::new(self.settings.clone()))))
            }
            (Action::Tool(i), _) => Some(Command::Tool(i)),
            (Action::TaskManager, _) => {
                let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
                Some(Command::Launch(format!(r"{root}\System32\Taskmgr.exe")))
            }
            _ => None,
        }
    }

    /// Hit areas for the cursor thread: the capsule (and its radius) and the open popups (menu, widget flyout), CSS
    /// px. Plus the preview card (and its bridge), which auto-hide counts as part of the dock.
    pub fn shape(&self) -> ([f32; 4], f32, Vec<[f32; 4]>, Vec<[f32; 4]>) {
        let popups = self.menu.as_ref().map(|m| m.rect).into_iter().chain(self.widgets.flyout_rect());
        if self.fold.is_some() {
            // The preview card's funnel bridges a horizontal strip only: a side card stands alone.
            let card = self.preview.as_ref().and_then(|pv| self.to_window(pv.rect)).into_iter().collect();
            return (self.screen_pill(), self.radius(), popups.filter_map(|r| self.to_window(r)).collect(), card);
        }
        (self.pill(), self.radius(), popups.collect(), self.preview.as_ref().map_or(Vec::new(), |pv| vec![pv.rect, pv.funnel_box()]))
    }

    /// The body the capsule is painted with (live capture only where the theme wants it and Windows allows it).
    pub fn body(&self, live_ok: bool) -> Body {
        body_of(&self.settings, live_ok)
    }
}

/// The roundest corner of the Start button: an app-icon squircle up to 1.75 times as wide as tall, easing to a pill at 2.75.
fn start_radius(w: f32, h: f32) -> f32 {
    let (short, long) = (w.min(h), w.max(h));
    short * (0.3 + 0.2 * (long / short.max(1.0) - 1.75).clamp(0.0, 1.0))
}

/// Width / height of the stone pictures (`brand::stone_image`).
const STONE_ASPECT: f32 = 20.0;

/// The middle of the stone at its own proportions, for a button of this `aspect`: a wider one shows more stone, never
/// a stretched or repeated one (past the slab's ends it zooms in).
fn stone_uv(aspect: f32) -> [f32; 4] {
    let (u, v) = ((aspect / STONE_ASPECT).min(1.0) / 2.0, (STONE_ASPECT / aspect).min(1.0) / 2.0);
    [0.5 - u, 0.5 - v, 0.5 + u, 0.5 + v]
}

/// BrandGlyph (SystemMenu.tsx): the liquid-glass capsule mark, 24 x 12 units, in `ink`, centred in the tile `r`
/// (Start button, wizard header and theme tiles).
/// The Lucent capsule picture of the Start button: an app-icon theme's own. None: the vector mark.
fn start_capsule(t: &Theme) -> Option<String> {
    (t.icon_theme || is_glass(t)).then(|| widgets::brand::capsule_key(&t.id))
}

/// The theme whose Start button is the see-through glass tile.
fn is_glass(t: &Theme) -> bool {
    t.id == "liquid-glass"
}

/// The rim picture (`GLASS_RIMS`) nearest to a corner radius given as a share of the button's short side, and its own.
fn rim_step(share: f32) -> (usize, f32) {
    let i = ((share - 0.3) / 0.05).round().clamp(0.0, 4.0);
    (i as usize, 0.3 + 0.05 * i)
}

/// The square glass rim over a button of any width, as (rect, uv, clip in device px): both halves keep their shape, the plain
/// stretch of edge at the picture's middle fills between them. Each slice runs `LAP` px past its cut and is clipped
/// there, so no antialiased edge shows between two slices. A narrower button squeezes the whole rim.
fn rim_slices([x, y, w, h]: [f32; 4], s: f32) -> [([f32; 4], [f32; 4], [f32; 4]); 3] {
    const LAP: f32 = 2.0;
    let half = (w.min(h) / 2.0).min(w / 2.0);
    // Cuts on whole device px: a px centre on a cut would be drawn by both slices.
    let cut = |v: f32| (v * s).round() / s;
    let (a, b) = (cut(x + half), cut(x + w - half));
    let u = |v: f32| 0.5 * v / half.max(1.0);
    let (l, r) = (a + LAP, b - LAP);
    let clip = |from: f32, to: f32| [from * s, (y - LAP) * s, to * s, (y + h + LAP) * s];
    [
        ([x, y, l - x, h], [0.0, 0.0, u(l - x), 1.0], clip(x - LAP, a)),
        ([a - LAP, y, b - a + 2.0 * LAP, h], [0.5, 0.0, 0.5, 1.0], clip(a, b)),
        ([r, y, x + w - r, h], [1.0 - u(x + w - r), 0.0, 1.0, 1.0], clip(b, x + w + LAP)),
    ]
}

pub fn brand_glyph(r: [f32; 4], ink: [f32; 4], a: f32) -> [Quad; 3] {
    let gw = r[2].min(r[3]) * 0.7;
    let u = gw / 24.0;
    let (gx, gy) = (r[0] + (r[2] - gw) / 2.0, r[1] + (r[3] - 12.0 * u) / 2.0);
    let prism = [theme::rgba(0xFF, 0xB8, 0x6B, 0.0), theme::rgba(0xFF, 0xD9, 0xA0, 0.85), theme::rgba(0x9F, 0xDC, 0xFF, 0.0)];
    [
        Quad::new(gx + 0.6 * u, gy + 0.6 * u, 22.8 * u, 10.8 * u, ink)
            .radius(5.4 * u)
            .ramp(0.0, [0.0, 0.55, 1.0], [with_alpha(ink, 0.24), with_alpha(ink, 0.1465), with_alpha(ink, 0.07)])
            .border_ramp((1.1 * u).max(1.0), [with_alpha(ink, 0.95), with_alpha(ink, 0.32), with_alpha(ink, 0.6)])
            .opacity(a),
        Quad::new(gx + 3.0 * u, gy + 2.3 * u, 18.0 * u, 3.6 * u, [1.0, 1.0, 1.0, 0.26]).radius(1.8 * u).opacity(a),
        Quad::new(gx + 6.05 * u, gy + 10.7 * u, 11.9 * u, (0.9 * u).max(1.0), prism[1]).radius(0.45 * u).ramp(1.0, [0.15, 0.5, 0.85], prism).opacity(a),
    ]
}

/// Windows 11 Start uses four square panes, centred in the button at any aspect ratio.
fn windows_logo([x, y, w, h]: [f32; 4], opacity: f32) -> [Quad; 4] {
    let side = w.min(h) * 0.56;
    let gap = side / 12.0;
    let pane = (side - gap) / 2.0;
    let x = x + (w - side) / 2.0;
    let y = y + (h - side) / 2.0;
    let step = pane + gap;
    let blue = theme::rgba(0x00, 0x78, 0xD4, 1.0);
    [(x, y), (x + step, y), (x, y + step), (x + step, y + step)].map(|(x, y)| {
        Quad::new(x, y, pane, pane, blue).opacity(opacity)
    })
}

/// The body `settings` paint the capsule with (live capture only where the theme wants it and Windows allows it).
pub fn body_of(settings: &Settings, live_ok: bool) -> Body {
    match theme::theme(&settings.theme, &settings.accent).body {
        Body::Live if !live_ok || settings.clear_mode => Body::Solid,
        b => b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucent_core::win32::apps_enum::AppWindow;
    mod tray_drag;

    struct Fixed;
    impl Measure for Fixed {
        fn measure(&mut self, text: &str, style: TextStyle) -> [f32; 2] {
            [text.chars().count() as f32 * style.size * 0.5, style.size * 1.3]
        }
        fn has_icons(&self) -> bool {
            true
        }
    }

    fn app(id: &str, windows: &[(i64, bool, bool)]) -> AppEntry {
        AppEntry {
            id: id.into(),
            name: id.to_uppercase(),
            exe_path: None,
            icon_key: format!("{id}.exe"),
            pinned_path: Some(format!("{id}.lnk")),
            launch_path: Some(format!("{id}.lnk")),
            windows: windows.iter().map(|&(hwnd, is_active, is_minimized)| AppWindow { hwnd, title: String::new(), is_minimized, is_active }).collect(),
            is_active: windows.iter().any(|w| w.1),
        }
    }

    fn dock(lang: Lang) -> Dock {
        let mut settings = Settings::default();
        settings.size = "medium".into();
        settings.start_button_width = 1.0;
        settings.app_order = Vec::new();
        settings.apps_max = 0;
        let mut d = Dock::new(settings, lang);
        d.set_window(1920.0, d.window_height());
        assert_eq!(d.set_apps(vec![app("a", &[]), app("b", &[(7, true, false)]), app("c", &[(8, false, true), (9, false, false)])]).len(), 3);
        d.frame(1.0 / 60.0, &mut Fixed, 1.0);
        d
    }

    fn centre(d: &Dock, id: &str) -> (f32, f32) {
        let r = d.rect_of(&Key::App(id.into()), layout::slot_width(&d.size));
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }

    fn click(d: &mut Dock, b: Button, p: (f32, f32)) -> Option<Command> {
        d.pointer_move(p);
        d.pointer_down(b, p, None);
        d.pointer_up(b, p, &mut Fixed, 1.0)
    }

    #[test]
    fn the_music_wave_follows_its_slider_and_stays_in_the_window() {
        // A loud beat: four times the crest from 50 % to 200 %, where every setting used to level off at 18 px.
        assert!((wave_height(2.0, 2.0) / wave_height(2.0, 0.5) - 4.0).abs() < 1e-3);
        assert!(wave_height(2.0, 2.0) > 4.0 * 18.0 && wave_height(0.5, 2.0) > 18.0);
        assert!(wave_height(0.2, 1.0) < wave_height(0.6, 1.0) && wave_height(0.0, 2.0) == 0.0);
        // A player at 15 % volume (0.39 after the square root) swells the glass like a loud one; a loud one is untouched.
        assert!((0.39 * beat_gain(0.39) - 0.8).abs() < 1e-3 && beat_gain(0.95) == 1.0 && beat_gain(0.0) == 5.0);
        // Tallest crest, the droplet on it (its 13.71 - 5.21 px peak) and the soft shadow: nothing cut at the window top.
        assert!(WAVE_MAX + 8.5 + 8.0 <= PAD + COMPACT_ROOM);
    }

    #[test]
    fn modified_app_clicks_launch_the_original_shortcut_once() {
        let mut d = dock(Lang::En);
        let p = centre(&d, "b");
        for modifiers in [(true, false), (false, true), (true, true)] {
            let click = ModifiedAppClick { modifiers, double_click_time: Duration::from_secs(2), double_click_radius: [2.0; 2] };
            d.pointer_down(Button::Left, p, Some(click));
            assert!(d.pressed_window().is_none());
            assert_eq!(d.pointer_up(Button::Left, p, &mut Fixed, 1.0), Some(Command::LaunchDirect("b.lnk".into())));
            d.pointer_down(Button::Left, p, Some(click));
            assert!(d.pointer_up(Button::Left, p, &mut Fixed, 1.0).is_none());
        }
        assert_eq!(click(&mut d, Button::Left, p), Some(Command::Activate(7)));
    }

    #[test]
    fn modified_click_can_still_focus_a_window_without_a_launch_target() {
        let mut d = dock(Lang::En);
        let p = centre(&d, "b");
        d.apps.iter_mut().find(|app| app.id == "b").unwrap().launch_path = None;
        let control = ModifiedAppClick { modifiers: (true, false), double_click_time: Duration::from_secs(2), double_click_radius: [2.0; 2] };
        d.pointer_down(Button::Left, p, Some(control));
        assert_eq!(d.pointer_up(Button::Left, p, &mut Fixed, 1.0), Some(Command::Activate(7)));
    }

    #[test]
    fn cmd_in_start_and_search_shows_admin_and_only_elevates_on_request() {
        let target = r"C:\Windows\System32\cmd.exe";
        for (start, lang) in [(true, Lang::Fr), (false, Lang::En)] {
            for elevated in [true, false] {
                let mut d = dock(lang);
                d.set_window(1920.0, 1080.0);
                if start {
                    assert!(d.toggle_start());
                } else {
                    d.reload_layout(vec![Item { instance: "search-test".into(), widget: "search".into(), span: Span::One }]);
                    d.frame(0.05, &mut Fixed, 1.0);
                    d.widgets.open_widget("search");
                }
                for _ in 0..10 {
                    d.frame(0.05, &mut Fixed, 1.0);
                }
                d.key_input(KeyIn::Text("cmd".into()));
                d.frame(0.05, &mut Fixed, 1.0);
                d.widgets.data.apply("search", serde_json::json!({
                    "query":"cmd", "hits":[{"name":"cmd.exe","path":target,"kind":"app"}], "files":[]
                }));
                let f = d.frame(0.05, &mut Fixed, 1.0);
                let label = i18n::ui(lang, "menu.runAsAdmin");
                assert!(f.texts.iter().any(|t| t.text == label), "missing {label} (start={start}) {:?}", f.texts.iter().map(|t| &t.text).collect::<Vec<_>>());
                d.key_input(if elevated { KeyIn::AdminEnter } else { KeyIn::Enter });
                let f = d.frame(0.05, &mut Fixed, 1.0);
                let launches: Vec<_> = f.acts.into_iter().filter(|a| matches!(a, Act::Launch(_) | Act::RunAsAdmin(_))).collect();
                let expected = if elevated { Act::RunAsAdmin(target.into()) } else { Act::Launch(target.into()) };
                assert_eq!(launches, [expected], "start={start}");
            }
        }
    }

    #[test]
    fn shift_right_click_opens_the_shells_menu_in_the_bars_style() {
        let mut d = dock(Lang::En);
        d.set_shift(true);
        let file = r"C:\Apps\b.lnk".to_string();
        for a in d.apps.iter_mut() {
            a.launch_path = Some(file.clone());
        }
        let p = centre(&d, "b");
        assert_eq!(click(&mut d, Button::Right, p), None, "the menu is Lucent's, nothing leaves the bar yet");
        let menu = d.menu.as_ref().expect("a menu opens on Shift + right click");
        let actions = menu.entries.iter().map(|e| e.action).collect::<Vec<_>>();
        assert_eq!(
            actions,
            [Action::Open, Action::Reveal, Action::RunAsAdmin, Action::CopyPath, Action::Properties, Action::Close, Action::Unpin],
            "the shell's rows, in the shell's order, plus the pin"
        );
        assert_eq!(menu.title.as_ref().map(|t| t.label), Some("B"), "the app's own name heads it");
        // « File location » runs the shell's reveal on what Open launches.
        let row = menu.rows[1];
        let at = (row[0] + row[2] / 2.0, row[1] + row[3] / 2.0);
        let cmd = click(&mut d, Button::Left, at);
        assert_eq!(cmd, Some(Command::Reveal(file)));
    }

    #[test]
    fn the_shells_rows_are_greyed_out_without_a_target() {
        let mut d = dock(Lang::En);
        d.set_shift(true);
        for app in d.apps.iter_mut() {
            app.launch_path = None;
        }
        let p = centre(&d, "c");
        click(&mut d, Button::Right, p);
        let rows: Vec<(Action, bool)> = d.menu.as_ref().unwrap().entries.iter().map(|e| (e.action, e.enabled)).collect();
        assert!(rows.iter().take(5).all(|(_, on)| !on), "no target: the shell rows cannot run: {rows:?}");
    }

    #[test]
    fn right_click_without_shift_keeps_the_apps_own_menu() {
        let mut d = dock(Lang::En);
        let p = centre(&d, "c");
        click(&mut d, Button::Right, p);
        let actions = d.menu.as_ref().unwrap().entries.iter().map(|e| e.action).collect::<Vec<_>>();
        assert!(actions.contains(&Action::EndTask), "the plain app menu: {actions:?}");
        assert!(!actions.contains(&Action::Properties), "the extended rows belong to Shift only: {actions:?}");
        assert!(d.menu.as_ref().unwrap().title.is_some(), "the plain app menu is headed by the app too");
    }

    #[test]
    fn free_primary_drag_retains_its_position_without_changing_the_snap_edge() {
        let mut d = dock(Lang::En);
        d.settings.position = "bottom".into();
        d.settings.dock_snap = false;
        assert!(!d.free_position());
        d.set_primary(true);
        let work = RECT { left: -1600, top: -100, right: 0, bottom: 800 };
        let place = |d: &mut Dock| {
            let r = d.placement(work, 1.0);
            d.set_placement(work, r, 1.0);
            d.set_window((r.right - r.left) as f32, (r.bottom - r.top) as f32);
        };
        place(&mut d);
        let [x, y, w, h] = d.pill();
        let press = (x + w / 2.0, y + h - 2.0);
        d.pointer_down(Button::Left, press, None);
        assert!(d.grab.as_ref().is_some_and(|g| g.free.is_some()));
        let release_y = press.1 + d.window_y - 500.0;
        d.pointer_move((press.0 + 150.0, release_y - d.window_y));
        place(&mut d);
        let command = d.pointer_up(Button::Left, (press.0 + 150.0, release_y - d.window_y), &mut Fixed, 1.0);
        let Some(Command::Apply(settings)) = command else { panic!("expected a saved free position") };
        assert_eq!(settings.0.position, "bottom");
        let anchor = settings.0.floating_dock_anchor.unwrap();
        assert!(anchor.x > 0.5 && anchor.y < 0.5);
        assert!(d.top());
        assert_eq!(d.pill()[0].round(), (x + 150.0).round());
        assert_eq!((d.pill()[1] + d.window_y).round(), (900.0 - h - 500.0).round());
    }

    #[test]
    fn free_anchor_stays_in_bounds_after_a_resize() {
        assert_eq!(anchor_fraction(200.0, -900.0, 1000.0, 250.0), 0.0);
        assert_eq!(anchor_fraction(200.0, 900.0, 1000.0, 250.0), 1.0);
        assert_eq!(anchor_fraction(0.0, 10.0, 200.0, 250.0), 0.5);
        assert_eq!(anchored_position(650.0, 250.0, 1.0), 400.0);
        assert_eq!(anchored_position(200.0, 250.0, 1.0), 0.0);
    }

    #[test]
    fn attention_only_wakes_while_a_listed_icon_needs_it() {
        let mut d = dock(Lang::En);
        d.settings.app_attention_flash = true;
        let slots = d.layout.slots();
        let now = Instant::now();
        assert!(d.set_attention_apps(HashSet::from(["a".to_string()])));
        assert_eq!(d.attention_frame(now, &slots), (0.2, Some(0.5)));
        assert_eq!(d.attention_frame(now + ATTENTION_HALF_PERIOD, &slots), (1.0, Some(0.5)));
        assert!(!d.set_attention_apps(HashSet::from(["a".to_string()])));
        assert!(d.set_attention_apps(HashSet::from(["absent".to_string()])));
        assert_eq!(d.attention_frame(now, &slots), (1.0, None));
    }

    #[test]
    fn a_sideways_drag_lets_go_when_the_widget_is_pulled_off_the_bar() {
        let mut d = dock(Lang::En);
        // The default layout is all auto-width; make the first tile a widget that can stand alone.
        d.widgets.items[0].span = Span::One;
        d.frame(1.0 / 60.0, &mut Fixed, 1.0);
        let k = 0;
        let p = d.target_pill();
        let at = (p[0] + p[2] / 2.0, p[1] + p[3] / 2.0);
        d.press = Some(Press { key: Some(Key::Widget(k)), at, button: Button::Left, app_click: None });
        // Along the bar first, then up and out: the pull takes over from the sideways drag.
        d.pointer_move((at.0 + 40.0, at.1));
        assert!(d.wdrag.is_some(), "the sideways drag starts");
        d.pointer_move((at.0 + 40.0, at.1 - 100.0));
        assert!(d.pull.is_some(), "dragging up pulls the widget off");
        d.pointer_move((at.0 + 40.0, at.1 - 400.0));
        assert!(d.pull.as_ref().is_some_and(|pl| pl.out), "past the rim it leaves the bar");
        assert!(d.tear_off().is_some(), "the widget floats");
        assert!(d.wdrag.is_none(), "the sideways drag went with it, it cannot keep the next widget");
        assert!(!d.holds_pointer(), "nothing holds the bar open");
    }

    #[test]
    fn the_stone_covers_the_button_without_stretching() {
        for aspect in [1.0, 2.5, 20.0, 30.0] {
            let [u0, v0, u1, v1] = stone_uv(aspect);
            assert!(u0 >= 0.0 && v0 >= 0.0 && u1 <= 1.0 && v1 <= 1.0);
            assert!(((u1 - u0) * STONE_ASPECT / (v1 - v0) - aspect).abs() < 1e-3);
        }
        assert_eq!((start_radius(40.0, 40.0), start_radius(70.0, 40.0), start_radius(110.0, 40.0)), (12.0, 12.0, 20.0));
        assert_eq!((rim_step(0.3).0, rim_step(0.41).0, rim_step(0.5)), (0, 2, (4, 0.5)));
        let [l, m, e] = rim_slices([0.0, 0.0, 100.0, 40.0], 1.5).map(|s| s.2);
        assert_eq!((l[2], m[0], m[2], e[0]), (30.0, 30.0, 120.0, 120.0));
        // The pictures really have that shape, for every app-icon theme.
        for id in ["beige", "obsidian", "cobalt", "purple", "teal", "frost", "rose", "orange", "cerulean", "black", "liquid-glass"] {
            let m = crate::ui::icons::load_media(widgets::brand::stone_image(id).unwrap(), 128).unwrap();
            assert!((m.w as f32 / m.h as f32 - STONE_ASPECT).abs() < 0.01, "{id}");
        }
    }

    #[test]
    fn weather_follows_the_dock_palette_when_switching_themes() {
        let mut d = dock(Lang::En);
        d.set_layout(vec![Item { instance: "weather".into(), widget: "weather".into(), span: Span::Two }]);
        d.widgets.data.apply("provider:update", serde_json::json!({
            "id": "weather", "status": "ok", "data": {"current": 23, "city": "Oslo", "isDay": true}
        }));
        for theme in ["frost", "obsidian", "liquid-glass"] {
            d.apply_settings(Settings { theme: theme.into(), ..d.settings.clone() }, Lang::En);
            let frame = d.frame(1.0, &mut Fixed, 1.0);
            for (label, color) in [("23°", d.theme.text), ("Oslo", d.theme.muted)] {
                let t = frame.texts.iter().find(|t| t.text.contains(label)).expect("weather label");
                assert_eq!(&t.color[..3], &color[..3], "{theme} {label}");
            }
        }
    }

    #[test]
    fn the_capsule_shape_is_rounded() {
        let r = [0.0, 0.0, 200.0, 48.0];
        assert!(in_capsule(r, 24.0, (100.0, 24.0)));
        assert!(in_capsule(r, 24.0, (24.0, 1.0)));
        assert!(!in_capsule(r, 24.0, (2.0, 2.0)), "the rounded corner is outside");
        assert!(in_capsule(r, 0.0, (1.0, 1.0)));
        assert!(!in_capsule(r, 24.0, (100.0, 49.0)));
    }

    #[test]
    fn clicks_launch_focus_minimize_and_restore() {
        let mut d = dock(Lang::En);
        assert_eq!({ let p = centre(&d, "a"); click(&mut d, Button::Left, p) }, Some(Command::Launch("a.lnk".into())));
        // Focused window: the click minimizes it (taskbar semantics live in lucent-core's `activation`).
        assert_eq!({ let p = centre(&d, "b"); click(&mut d, Button::Left, p) }, Some(Command::Activate(7)));
        // Not focused: the first window still on screen.
        assert_eq!({ let p = centre(&d, "c"); click(&mut d, Button::Left, p) }, Some(Command::Activate(9)));
        let start = d.rect_of(&Key::Start, layout::start_tile(&d.size));
        assert_eq!(click(&mut d, Button::Left, (start[0] + 5.0, start[1] + 5.0)), Some(Command::Start(true)));
        // Outside the capsule nothing happens (the window is click-through there anyway).
        assert_eq!(click(&mut d, Button::Left, (10.0, 10.0)), None);
    }

    #[test]
    fn a_cropped_start_picture_takes_the_room_of_a_taller_bar() {
        let mut d = dock(Lang::En);
        let h = |d: &Dock| d.rect_of(&Key::Start, 102.0)[3];
        let tile = d.tile();
        d.size = theme::size("medium/20");
        assert_eq!(h(&d), tile, "no picture: the button keeps its size");
        // 100 px wide inside: a square picture wants 102 px of height, a 2:1 one 52, a 10:1 one fits already.
        for (w, ph, want) in [(100, 100, tile + 20.0), (200, 100, 52.0), (1000, 100, tile)] {
            d.media = Some(Media { w, h: ph, frames: Vec::new() });
            assert_eq!(h(&d), want);
        }
        d.media = Some(Media { w: 100, h: 100, frames: Vec::new() });
        d.settings.start_button_fit = "contain".into();
        assert_eq!(h(&d), tile);
    }

    #[test]
    fn locked_widgets_stay_where_they_are() {
        for locked in [false, true] {
            for to in [(60.0, 0.0), (0.0, -60.0)] {
                let mut d = dock(Lang::En);
                d.settings.lock_widgets = locked;
                let p = d.target_pill();
                let at = (p[0] + p[2] / 2.0, p[1] + p[3] / 2.0);
                d.press = Some(Press { key: Some(Key::Widget(0)), at, button: Button::Left, app_click: None });
                d.pointer_move((at.0 + to.0, at.1 + to.1));
                assert_eq!(d.wdrag.is_some() || d.pull.is_some(), !locked, "{to:?}");
            }
            let menu = menu::widget_entries(Lang::En, "Remove Clock", None, locked, false);
            assert_eq!(menu.iter().any(|e| e.action == Action::RemoveWidget), !locked);
        }
    }

    #[test]
    fn pulling_the_bars_end_shows_more_of_a_cropped_start_picture() {
        let mut d = dock(Lang::En);
        d.media = Some(Media { w: 200, h: 100, frames: Vec::new() });
        d.settings.start_button_width = 10.0;
        d.frame(1.0 / 60.0, &mut Fixed, 1.0);
        let (px, tile, r) = (10.0 * d.tile(), d.tile(), d.target_pill());
        let at = (r[0] + r[2], r[1] + r[3] / 2.0);
        d.pointer_move(at);
        d.pointer_down(Button::Left, at, None);
        d.pointer_move((at.0 + 120.0, at.1));
        assert!(d.tile() > tile, "the bar grew");
        assert!((d.settings.start_button_width as f32 * d.tile() - px).abs() < 0.1, "same width, so same zoom");
        // A picture already whole scales with the bar; a cut one never gets narrower than its whole self.
        assert_eq!(d.kept_start(1.5, 54.0), 1.5);
        d.size = theme::size("96");
        assert!((d.kept_start(3.0, 60.0) * d.tile() - ((d.tile() - 2.0) * 2.0 + 2.0)).abs() < 0.1);
    }

    #[test]
    fn temporary_popup_space_keeps_the_dock_and_click_targets_anchored() {
        for position in ["bottom", "top"] {
            let mut d = dock(Lang::En);
            d.settings.position = position.into();
            d.settings.adaptive_bar = true;
            d.settings.dock_offset = 48.0;
            let h = d.window_height();
            d.set_window(1920.0, h);
            d.frame(1.0, &mut Fixed, 1.0);
            assert_eq!(h, 2.0 * PAD + d.size.height + 48.0 + COMPACT_ROOM);
            let p = centre(&d, "c");
            d.pointer_move(p);
            d.open_preview("c", &mut Fixed, 1.0);
            let close = d.preview.as_ref().unwrap().items[0].close;
            d.reserve_popup_space();
            let grown = d.window_height();
            assert!(grown > h);
            d.set_window(1920.0, grown);
            let dy = if d.top() { 0.0 } else { grown - h };
            assert_eq!(d.cursor, (p.0, p.1 + dy));
            assert_eq!(centre(&d, "c"), d.cursor);
            assert_eq!(d.preview.as_ref().unwrap().items[0].close[1], close[1] + dy);
            let now = Instant::now();
            assert!(!d.compact_if_idle(now));
            d.close_preview();
            assert!(!d.compact_if_idle(now));
            // Even a reopen entirely between monitor ticks restarts the delay.
            d.open_preview("c", &mut Fixed, 1.0);
            d.reserve_popup_space();
            d.close_preview();
            assert!(!d.compact_if_idle(now + POPUP_GRACE));
            assert!(d.compact_if_idle(now + POPUP_GRACE * 2));
            assert_eq!(d.window_height(), h);
            d.set_window(1920.0, h);
            assert_eq!(d.cursor, p);
            click(&mut d, Button::Right, p);
            d.frame(0.016, &mut Fixed, 1.0);
            d.set_window(1920.0, d.window_height());
            let menu = d.menu.as_ref().unwrap();
            assert!(menu.rect[1] >= 0.0 && menu.rect[1] + menu.rect[3] <= d.screen.1);
            let row = menu.rows[2];
            assert_eq!(click(&mut d, Button::Left, (row[0] + 10.0, row[1] + 10.0)), Some(Command::Close(vec![8, 9])));
        }
    }

    #[test]
    fn tall_flyout_does_not_accumulate_room_while_waiting_for_resize() {
        let mut d = dock(Lang::En);
        let h = d.window_height();
        d.widgets.flyout = Some(widgets::Flyout {
            index: 0, rect: [0.0; 4], alpha: 0.0, closing: false, fits: false, need: 540.0, slide: None, options: false,
        });
        for _ in 0..3 {
            d.reserve_popup_space();
            assert_eq!(d.window_height(), h + 540.0);
        }
        d.set_window(1920.0, h + 540.25);
        d.widgets.flyout.as_mut().unwrap().need = 0.0;
        d.reserve_popup_space();
        assert_eq!(d.window_height(), h + 540.0);
        let now = Instant::now();
        assert!(!d.compact_if_idle(now));
        d.widgets.flyout = None;
        assert!(!d.compact_if_idle(now));
        d.settings.position = "right".into();
        assert_eq!(d.window_height(), SIDE_ACROSS);
        assert!(!d.compact_if_idle(now + POPUP_GRACE));
    }

    /// The mouse stays still after the click: only the frames the dock asks for are drawn.
    #[test]
    fn a_right_click_on_a_found_app_shows_its_actions_at_once() {
        let mut d = dock(Lang::En);
        d.set_window(1920.0, 1080.0);
        d.reload_layout(vec![Item { instance: "search-test".into(), widget: "search".into(), span: Span::One }]);
        d.frame(0.05, &mut Fixed, 1.0);
        d.widgets.open_widget("search");
        d.frame(0.05, &mut Fixed, 1.0);
        d.key_input(KeyIn::Text("cmd".into()));
        d.frame(0.05, &mut Fixed, 1.0);
        d.widgets.data.apply("search", serde_json::json!({ "query": "cmd", "hits": [{ "name": "cmd.exe", "path": r"C:\Windows\System32\cmd.exe", "kind": "app" }], "files": [] }));
        for _ in 0..30 {
            d.frame(0.1, &mut Fixed, 1.0);
        }
        let f = d.frame(0.1, &mut Fixed, 1.0);
        let row = f.texts.iter().find(|t| t.text == "cmd.exe").map(|t| (t.x + 2.0, t.y + 2.0)).expect("the app");
        let shown = |f: &Frame| f.texts.iter().any(|t| t.text == i18n::ui(Lang::En, "apps.openLocation"));
        assert!(!shown(&f));
        d.pointer_move(row);
        d.pointer_down(Button::Right, row, None);
        d.pointer_up(Button::Right, row, &mut Fixed, 1.0);
        let mut f = d.frame(0.1, &mut Fixed, 1.0);
        for _ in 0..5 {
            if f.moving || f.wake == Some(0.0) {
                f = d.frame(0.1, &mut Fixed, 1.0);
            }
        }
        assert!(shown(&f), "{:?}", f.texts.iter().map(|t| &t.text).collect::<Vec<_>>());
    }

    #[test]
    fn the_bars_own_text_colour_stays_on_the_bar() {
        let red = [1.0, 0.0, 0.0, 1.0];
        let mut d = dock(Lang::En);
        d.settings.bar_text = "#FF0000".into();
        let theme = d.theme.text;
        // No widget, no app: the bar only writes « no apps ».
        d.set_apps(Vec::new());
        let texts = d.frame(0.016, &mut Fixed, 1.0).texts;
        assert!(!texts.is_empty() && texts.iter().all(|t| t.color[..3] == red[..3]), "{:?}", texts.iter().map(|t| t.color).collect::<Vec<_>>());
        assert_eq!(d.theme.text, theme, "the theme itself is untouched");
    }

    #[test]
    fn an_apps_jump_list_joins_its_open_menu() {
        use jump_list::{Group, Item, Kind};
        let item = |title: &str, recent: bool| Item { title: title.into(), file: "c.exe".into(), args: title.into(), recent };
        let groups = [
            Group { kind: Kind::Named("Most visited".into()), items: (0..9).map(|i| item(&format!("Page {i}"), false)).collect() },
            Group { kind: Kind::Recent, items: vec![item("notes.txt", true)] },
            Group { kind: Kind::Tasks, items: vec![item("New window", false), item("Private", false)] },
        ];
        let mut d = dock(Lang::En);
        d.max_room = 900.0;
        { let p = centre(&d, "c"); click(&mut d, Button::Right, p) };
        let (id, target, _, window) = d.jump_request().expect("an app menu asks for its jump list");
        assert_eq!((id.as_str(), window), ("c", Some(8)));
        d.frame(0.016, &mut Fixed, 1.0);
        d.set_window(1920.0, d.window_height());
        let before = d.menu.clone().unwrap();
        // Another app's list never lands in this menu.
        d.show_jump_list("a", &groups, &mut Fixed, 1.0);
        assert_eq!(d.menu.as_ref().unwrap().entries.len(), before.entries.len());
        d.show_jump_list(&id, &groups, &mut Fixed, 1.0);
        d.frame(0.016, &mut Fixed, 1.0);
        d.set_window(1920.0, d.window_height());
        let menu = d.menu.clone().unwrap();
        let labels: Vec<&str> = menu.entries.iter().map(|e| e.label).collect();
        assert_eq!(labels[..10], ["Most visited", "Page 0", "Page 1", "Page 2", "Page 3", "Page 4", "Recent files", "notes.txt", "New window", "Private"]);
        assert_eq!(menu.entries.len(), before.entries.len() + 10);
        assert!(menu.rect[1] >= 8.0, "the whole list fits");
        // A name is not a button; a row runs its own command, once.
        d.show_jump_list(&id, &groups, &mut Fixed, 1.0);
        assert_eq!(d.menu.as_ref().unwrap().entries.len(), menu.entries.len());
        assert_eq!(menu.row_at((menu.rows[0][0] + 10.0, menu.rows[0][1] + 10.0)), None);
        let row = menu.rows[9];
        assert_eq!(click(&mut d, Button::Left, (row[0] + 10.0, row[1] + 10.0)), Some(Command::Jump(target, item("Private", false))));
        assert!(d.menu.is_none() && d.jump_request().is_none());
        // Little room: the tasks stay, the lists go.
        assert_eq!(menu::jump_entries(Lang::En, &groups, 2).1, [item("New window", false), item("Private", false)]);
        assert!(menu::jump_entries(Lang::En, &groups, 0).0.is_empty());
    }

    #[test]
    fn the_context_menu_acts_on_its_app_and_closes() {
        let mut d = dock(Lang::En);
        assert_eq!({ let p = centre(&d, "c"); click(&mut d, Button::Right, p) }, None);
        // Apply the resize the window normally handles before the next click.
        d.frame(0.016, &mut Fixed, 1.0);
        d.set_window(1920.0, d.window_height());
        let menu = d.menu.clone().expect("open");
        assert_eq!(menu.entries.iter().map(|e| e.action).collect::<Vec<_>>(), [Action::NewWindow, Action::RunAsAdmin, Action::Close, Action::EndTask, Action::Unpin, Action::UnpinStart, Action::AppIcon, Action::Uninstall]);
        let row = menu.rows[menu.entries.iter().position(|e| e.action == Action::Close).expect("a close row")];
        assert_eq!(click(&mut d, Button::Left, (row[0] + 10.0, row[1] + 10.0)), Some(Command::Close(vec![8, 9])));
        assert!(d.menu.is_none());
        // Start button menu: its picture, then the dock entries (Â« Add Widgetsâ€¦ Â», Â« Restore and quit Â»).
        let start = d.rect_of(&Key::Start, layout::start_tile(&d.size));
        let row_of = |d: &Dock, a: Action| { let m = d.menu.as_ref().expect("start menu"); m.rows[m.entries.iter().position(|e| e.action == a).expect("entry")] };
        click(&mut d, Button::Right, (start[0] + 5.0, start[1] + 5.0));
        assert_eq!(d.menu.as_ref().unwrap().entries[0].action, Action::StartPicture);
        let add = row_of(&d, Action::AddWidgets);
        assert_eq!(click(&mut d, Button::Left, (add[0] + 10.0, add[1] + 10.0)), Some(Command::AddWidgets));
        // Windows' own tools take the menu's place, and a row opens one.
        click(&mut d, Button::Right, (start[0] + 5.0, start[1] + 5.0));
        let tools = row_of(&d, Action::Tools);
        assert_eq!(click(&mut d, Button::Left, (tools[0] + 10.0, tools[1] + 10.0)), None);
        d.frame(0.016, &mut Fixed, 1.0);
        d.set_window(1920.0, d.window_height());
        assert_eq!(d.menu.as_ref().unwrap().entries.len(), menu::TOOLS.len());
        let terminal = row_of(&d, Action::Tool(8));
        assert_eq!(click(&mut d, Button::Left, (terminal[0] + 10.0, terminal[1] + 10.0)), Some(Command::Tool(8)));
        assert_eq!((menu::TOOLS[8].2, menu::TOOLS[8].3, menu::TOOLS[9].2), ("open", "wt.exe", "runas"));
        let start = d.rect_of(&Key::Start, layout::start_tile(&d.size));
        click(&mut d, Button::Right, (start[0] + 5.0, start[1] + 5.0));
        let quit = row_of(&d, Action::Quit);
        assert_eq!(click(&mut d, Button::Left, (quit[0] + 10.0, quit[1] + 10.0)), Some(Command::Quit));
        // A press outside closes the menu and does nothing else.
        { let p = centre(&d, "a"); click(&mut d, Button::Right, p) };
        assert_eq!({ let p = centre(&d, "b"); click(&mut d, Button::Left, p) }, None);
        assert!(d.menu.is_none());
        { let p = centre(&d, "a"); click(&mut d, Button::Right, p) };
        assert!(d.dismiss() && d.menu.is_none());
    }

    #[test]
    fn explorer_pin_marker_tracks_the_gap_on_every_edge() {
        for lang in [Lang::En, Lang::Ar] {
            for position in ["bottom", "top", "left", "right"] {
                let mut d = dock(lang);
                d.apply_settings(Settings { position: position.into(), ..d.settings.clone() }, lang);
                d.set_window(if d.side() { SIDE_ACROSS } else { 1920.0 }, 960.0);
                d.frame(1.0, &mut Fixed, 1.0);
                let a = d.icon_rect("a").unwrap();
                let b = d.icon_rect("b").unwrap();
                let gap = ((a[0] + b[0] + a[2]) / 2.0, (a[1] + b[1] + a[3]) / 2.0);
                assert_eq!(d.pin_destination(gap), Some(1), "{position} {lang:?}");
                assert!(d.preview_pin(Some(1)));
                d.frame(1.0, &mut Fixed, 1.0);
                let [x, y, w, h] = d.pin_marker().unwrap();
                assert!((x + w / 2.0 - gap.0).abs() < 1.0 && (y + h / 2.0 - gap.1).abs() < 1.0, "{position} {lang:?}");
                assert_eq!(d.pin_destination(gap), Some(1));
                assert_eq!(d.pin_destination((0.0, 0.0)), None);
                assert!(d.preview_pin(None));
                assert!(d.pin_marker().is_none());
            }
        }
    }

    #[test]
    fn explorer_pin_works_on_an_empty_strip_and_leaves_the_shelf_alone() {
        let mut d = dock(Lang::En);
        d.set_apps(vec![]);
        let item = |widget: &str| Item { instance: widget.into(), widget: widget.into(), span: Span::One };
        d.set_layout(vec![item("apps"), item("shelf")]);
        d.frame(1.0, &mut Fixed, 1.0);
        let center = |[x, y, w, h]: [f32; 4]| (x + w / 2.0, y + h / 2.0);
        let p = center(d.rect_of(&Key::Empty, d.layout.get(Node::Empty).unwrap().w));
        assert_eq!(d.pin_destination(p), Some(0));
        let shelf = center(d.widgets.tiles[0]);
        assert!(d.on_shelf(shelf));
        assert_eq!(d.pin_destination(shelf), None);
        d.set_layout(vec![item("clock")]);
        d.frame(1.0, &mut Fixed, 1.0);
        assert_eq!(d.pin_destination(center(d.pill())), None);
    }

    #[test]
    fn dragging_reorders_and_saves_the_order() {
        for lang in [Lang::En, Lang::Ar] {
            let mut d = dock(lang);
            let (a, c) = (centre(&d, "a"), centre(&d, "c"));
            d.pointer_move(a);
            d.pointer_down(Button::Left, a, None);
            // Past c's centre, in steps (the drag starts after 6 px).
            let dir = if lang.is_rtl() { -1.0 } else { 1.0 };
            for k in 1..=20 {
                let x = a.0 + (c.0 - a.0 + dir * 6.0) * k as f32 / 20.0;
                d.pointer_move((x, a.1));
                d.frame(1.0 / 60.0, &mut Fixed, 1.0);
            }
            let end = (c.0 + dir * 6.0, a.1);
            assert_eq!(d.pointer_up(Button::Left, end, &mut Fixed, 1.0), Some(Command::SaveOrder(vec!["b".into(), "c".into(), "a".into()])), "{lang:?}");
            assert_eq!(d.apps.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["b", "c", "a"]);
            // The saved order survives the next refresh.
            d.set_apps(vec![app("a", &[]), app("b", &[]), app("c", &[])]);
            assert_eq!(d.apps.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["b", "c", "a"]);
        }
    }

    #[test]
    fn hovering_an_icon_opens_its_window_preview_after_the_delay() {
        let mut d = dock(Lang::En);
        let c = centre(&d, "c");
        d.pointer_move(c);
        // Opens once the pointer has rested `DELAY` on the icon, not before.
        let mut t = 0.0;
        while d.preview.is_none() {
            d.frame(1.0 / 240.0, &mut Fixed, 1.0);
            t += 1.0 / 240.0;
            assert!(t < preview::DELAY + 0.01, "still closed at {t}");
        }
        assert!(t >= preview::DELAY - 0.01, "opened at {t}");
        let pv = d.preview.clone().expect("open after the delay");
        assert_eq!(pv.items.iter().map(|i| i.hwnd).collect::<Vec<_>>(), [8, 9]);
        assert!(d.holds() && d.interactive_at((pv.rect[0] + 20.0, pv.rect[1] + 20.0)));
        // Up the bridge onto the card: still open. Clicking the minimized window restores it, the other focuses.
        let item = pv.items[0].thumb;
        for k in 0..=10 {
            d.pointer_move((c.0, c.1 + (item[1] + 10.0 - c.1) * k as f32 / 10.0));
            d.frame(1.0 / 60.0, &mut Fixed, 1.0);
            assert!(d.preview.is_some(), "step {k}");
        }
        assert_eq!(click(&mut d, Button::Left, (item[0] + 20.0, item[1] + 20.0)), Some(Command::Activate(8)));
        assert!(d.preview.is_none());
        // Re-open, close the second window from its Ã— button: it leaves the card at once.
        d.pointer_move(c);
        d.frame(0.35, &mut Fixed, 1.0);
        d.frame(0.35, &mut Fixed, 1.0);
        let x = d.preview.as_ref().expect("reopened").items[1].close;
        assert_eq!(click(&mut d, Button::Left, (x[0] + 5.0, x[1] + 5.0)), Some(Command::Close(vec![9])));
        assert_eq!(d.preview.as_ref().map(|p| p.items.len()), Some(1));
        // Away from the icon and the card: closed.
        d.pointer_move((10.0, 10.0));
        d.frame(1.0 / 60.0, &mut Fixed, 1.0);
        assert!(d.preview.is_none() && !d.holds());
        // An app with no window never opens one.
        let a = centre(&d, "a");
        d.pointer_move(a);
        d.frame(0.5, &mut Fixed, 1.0);
        d.frame(0.5, &mut Fixed, 1.0);
        assert!(d.preview.is_none());
    }

    #[test]
    fn the_capture_rect_is_known_before_the_first_frame() {
        // A live dock stays hidden (no frame drawn) until its first capture, which needs this rect.
        let mut d = Dock::new(Settings::default(), Lang::En);
        d.set_window(1920.0, d.window_height());
        assert!(d.target_pill()[2] < 4.0);
        d.set_apps(vec![app("a", &[]), app("b", &[])]);
        let before = d.target_pill();
        d.frame(1.0 / 60.0, &mut Fixed, 1.0);
        assert!(before[2] > 4.0 && before == d.target_pill(), "{before:?} vs {:?}", d.target_pill());
    }

    #[test]
    fn dismiss_lets_go_of_everything_that_holds_the_bar() {
        let mut d = dock(Lang::En);
        d.toggle_start();
        d.sbar = Some((0, 0.0));
        d.preview_press = Some(PreviewPress::Window(0, false));
        assert!(d.holds());
        d.dismiss();
        for _ in 0..240 {
            d.frame(1.0 / 60.0, &mut Fixed, 1.0);
        }
        assert!(!d.holds());
    }

    #[test]
    fn the_start_menu_picks_a_circle_an_oval_or_the_square() {
        let mut d = dock(Lang::En);
        let mut pick = |a: Action| {
            let start = d.rect_of(&Key::Start, layout::start_tile(&d.size));
            click(&mut d, Button::Right, (start[0] + 5.0, start[1] + 5.0));
            let m = d.menu.clone().expect("start menu");
            let row = m.rows[m.entries.iter().position(|e| e.action == a).expect("entry")];
            assert!(matches!(click(&mut d, Button::Left, (row[0] + 10.0, row[1] + 10.0)), Some(Command::Apply(_))));
            let checked: Vec<_> = menu::shape_entries(Lang::En, d.settings.start_button_round, d.settings.start_button_width, false).iter().filter(|e| e.icon == '\u{E73E}').map(|e| e.action).collect();
            assert_eq!(checked, [a]);
            (d.settings.start_button_round, d.settings.start_button_width)
        };
        assert_eq!(pick(Action::StartOval), (true, 1.75));
        assert_eq!(pick(Action::StartCircle), (true, 1.0));
        assert_eq!(pick(Action::StartSquare), (false, 1.0));
    }

    #[test]
    fn auto_hide_slides_the_capsule_below_the_window() {
        let mut d = dock(Lang::En);
        let rest = d.pill();
        d.set_hidden(true);
        while d.frame(1.0 / 60.0, &mut Fixed, 1.0).moving {}
        assert!(d.pill()[1] >= d.window_height() - 0.5, "fully below the window");
        // The capture and the genie target keep the resting place.
        assert_eq!(d.target_pill()[1], rest[1]);
        assert!(d.icon_rect("b").is_some_and(|r| r[1] > rest[1] && r[1] < rest[1] + rest[3]));
        d.set_hidden(false);
        while d.frame(1.0 / 60.0, &mut Fixed, 1.0).moving {}
        assert_eq!(d.pill(), rest);
    }

    #[test]
    fn right_to_left_puts_start_on_the_right_and_settles() {
        let mut d = dock(Lang::Ar);
        let start = d.rect_of(&Key::Start, layout::start_tile(&d.size));
        assert!(start[0] > centre(&d, "a").0 && centre(&d, "a").0 > centre(&d, "c").0);
        // Hover then leave: animations stop, so the app stops drawing.
        d.pointer_move(centre(&d, "b"));
        for _ in 0..60 {
            d.frame(1.0 / 60.0, &mut Fixed, 1.0);
        }
        d.pointer_move((10.0, 10.0));
        let mut frames = 0;
        while d.frame(1.0 / 60.0, &mut Fixed, 1.5).moving {
            frames += 1;
            assert!(frames < 120, "settles");
        }
    }

    #[test]
    fn app_volume_wheel_uses_app_volume_step() {
        let mut d = dock(Lang::En);
        d.widgets.data.apply("mixer", serde_json::json!([{ "pid": 42, "exe": "b.exe", "volume": 50.0, "isSystem": false }]));
        d.settings.volume_step = 10.0;
        for step in [1u32, 2, 5] {
            d.settings.app_volume_step = step;
            d.app_vol = None;
            d.app_vol_wheel = None;
            assert!(d.app_volume("b", 1.0));
            assert_eq!(d.app_vol.as_ref().map(|x| (x.0, x.1)), Some((42, 50.0 + step as f64)));
        }
    }

    #[test]
    fn toggle_search_opens_search_widget_or_falls_back_to_start() {
        let mut d = dock(Lang::En);
        d.reload_layout(vec![widgets::Item { instance: "search-1".into(), widget: "search".into(), span: widgets::Span::One }]);
        assert!(d.toggle_search());
        assert!(d.widgets.search_open() && !d.widgets.menu_open());
        assert!(!d.toggle_search());
        assert!(!d.widgets.search_open());

        d.reload_layout(Vec::new());
        assert!(d.toggle_search());
        assert!(d.widgets.menu_open());
        assert!(!d.toggle_search());
        assert!(!d.widgets.menu_open());
    }

    #[test]
    fn horizontal_wheel_scrolls_crowded_app_strip_without_changing_app_volume() {
        for lang in [Lang::En, Lang::Ar] {
            let mut d = Dock::new(Settings::default(), lang);
            d.set_window(420.0, d.window_height());
            let apps: Vec<AppEntry> = (0..12)
                .map(|i| {
                    let mut a = app(&format!("app{i}"), &[]);
                    a.exe_path = Some(format!(r"C:\Apps\app{i}.exe"));
                    a
                })
                .collect();
            d.set_apps(apps);
            d.widgets.data.apply("mixer", serde_json::json!([{ "pid": 42, "exe": "app0.exe", "volume": 50.0, "isSystem": false }]));
            d.frame(1.0 / 60.0, &mut Fixed, 1.0);
            assert!(d.max_scroll(0) > 0.0, "app strip overflows");

            // Point at the visible app0 icon inside the app strip.
            let p = centre(&d, "app0");
            d.pointer_move(p);
            let forward = if d.rtl() { 1.0 } else { -1.0 };
            d.wheel(forward, 0.0);
            assert!(d.scroll[0] > 0.0, "horizontal wheel scrolls the app strip ({lang:?})");
            assert!(d.app_vol.is_none(), "horizontal wheel must not change per-app volume");

            d.wheel(-forward, 0.0);
            assert_eq!(d.scroll[0], 0.0, "opposite horizontal wheel scrolls back to start");

            // Vertical wheel over app0 still adjusts its volume.
            d.wheel(0.0, 1.0);
            assert!(d.app_vol.is_some(), "vertical wheel over an audio-playing app still sets its volume");

            // Horizontal wheel over Start (outside strip_window(0) but inside the capsule) still scrolls the strip.
            let start = d.rect_of(&Key::Start, layout::start_tile(&d.size));
            d.pointer_move((start[0] + start[2] / 2.0, start[1] + start[3] / 2.0));
            d.wheel(forward, 0.0);
            assert!(d.scroll[0] > 0.0, "horizontal swipe anywhere on a crowded bar scrolls the strip");
        }
    }

    #[test]
    fn scrolling_widgets_around_apps_never_overlap_the_app_strip() {
        let make_apps = |n: usize| (0..n).map(|i| app(&format!("a{i}"), &[])).collect::<Vec<_>>();
        let items = |left: &[&str], right: &[&str]| {
            let mut v = Vec::new();
            for (i, w) in left.iter().enumerate() {
                v.push(Item { instance: format!("l{i}"), widget: (*w).into(), span: Span::Two });
            }
            v.push(Item { instance: "apps".into(), widget: "apps".into(), span: Span::Auto });
            for (i, w) in right.iter().enumerate() {
                v.push(Item { instance: format!("r{i}"), widget: (*w).into(), span: Span::Two });
            }
            v
        };

        // Case 1: one widget before Apps, wide widget run after Apps -> only the wide right run scrolls.
        let mut d = Dock::new(Settings::default(), Lang::En);
        d.set_window(480.0, d.window_height());
        d.set_layout(items(&["clock"], &["cpu", "ram", "search", "volume", "pomodoro", "notes"]));
        d.set_apps(make_apps(8));
        d.frame(1.0 / 60.0, &mut Fixed, 1.0);
        let v0 = d.views[0].expect("apps scroll");
        let v1 = d.views[1].expect("widgets scroll");
        assert!(v0.0 + v0.1 <= v1.0 + 0.01, "app clip {v0:?} and widget clip {v1:?} must not overlap");
        assert!(!d.widget_scroll_ids.contains(&0), "lone widget before apps stays outside scrolled widget run");
        assert_eq!(d.widget_scroll_ids.len(), 6);
        let lone_before = d.layout.get(Node::Widget(0)).unwrap().x;
        d.scroll[1] = d.max_scroll(1);
        d.frame(1.0 / 60.0, &mut Fixed, 1.0);
        assert_eq!(d.layout.get(Node::Widget(0)).unwrap().x, lone_before, "lone widget does not shift when right widgets scroll");

        // Case 2: wide widget run BEFORE Apps -> shrinking left widgets also shifts views[0] to stay aligned with Apps.
        let mut d2 = Dock::new(Settings::default(), Lang::En);
        d2.set_window(480.0, d2.window_height());
        d2.set_layout(items(&["cpu", "ram", "search", "volume", "pomodoro", "notes"], &["clock"]));
        d2.set_apps(make_apps(8));
        d2.frame(1.0 / 60.0, &mut Fixed, 1.0);
        let a0 = d2.views[0].expect("apps scroll");
        let w1 = d2.views[1].expect("left widgets scroll");
        assert!(w1.0 + w1.1 <= a0.0 + 0.01, "left widget clip {w1:?} and app clip {a0:?} must not overlap");
        let first_app_x = d2.layout.get(Node::App(0)).unwrap().x;
        assert!((first_app_x - a0.0).abs() < 1.0, "app clip start {} stays aligned with shifted App(0) at {}", a0.0, first_app_x);
        // Even with both strips scrolled simultaneously, the app block shifts coherently as a whole.
        d2.scroll[0] = d2.max_scroll(0);
        d2.scroll[1] = d2.max_scroll(1);
        d2.frame(1.0 / 60.0, &mut Fixed, 1.0);
        let a0_s = d2.views[0].unwrap();
        let last_app = d2.layout.get(Node::App(7)).unwrap();
        assert!(((last_app.x + last_app.w) - (a0_s.0 + a0_s.1)).abs() < 1.0, "scrolled last app stays aligned with app clip end");
    }

    #[test]
    fn hovering_widgets_next_to_scrolling_apps_does_not_show_clipped_app_label() {
        let mut d = Dock::new(Settings::default(), Lang::En);
        d.set_window(520.0, d.window_height());
        d.set_layout(vec![
            Item { instance: "apps".into(), widget: "apps".into(), span: Span::Auto },
            Item { instance: "w0".into(), widget: "clock".into(), span: Span::Two },
            Item { instance: "w1".into(), widget: "volume".into(), span: Span::Two },
        ]);
        d.set_apps((0..12).map(|i| app(&format!("app{i}"), &[])).collect());
        for _ in 0..120 {
            d.frame(1.0 / 60.0, &mut Fixed, 1.0);
        }
        let (ax, aw) = d.strip_window(0).expect("app strip scrolls");
        // Move cursor onto the first widget (to the right of the app clip window, where scrolled-out apps logically sit).
        let w0 = d.layout.get(Node::Widget(0)).expect("clock widget");
        let w0_rect = d.rect_of(&Key::Widget(0), w0.w);
        assert!(w0_rect[0] >= ax + aw - 0.5);
        d.pointer_move((w0_rect[0] + w0_rect[2] / 2.0, w0_rect[1] + w0_rect[3] / 2.0));
        for _ in 0..30 {
            d.frame(1.0 / 60.0, &mut Fixed, 1.0);
        }
        assert!(!d.over_strip, "hovering a widget must not activate app-strip magnification");
        assert!(d.label_app.is_none(), "hovering a widget must not show a clipped app's label");
    }
}

/// Widest contiguous screen-order run of `Node::Widget` items (`fit_layout`).
/// Keeping scrolling within a single contiguous run ensures widgets placed on opposite sides of the app strip
/// never scroll across the apps.
fn widest_widget_run(items: &[layout::Placed]) -> Vec<usize> {
    let mut order: Vec<&layout::Placed> = items.iter().collect();
    order.sort_by(|a, b| a.x.total_cmp(&b.x));
    let mut best: Vec<usize> = Vec::new();
    let mut best_span = -1.0f32;
    let mut cur: Vec<usize> = Vec::new();
    let mut cur_start = 0.0f32;
    let mut cur_end = 0.0f32;
    let finish = |cur: &mut Vec<usize>, cur_start: f32, cur_end: f32, best: &mut Vec<usize>, best_span: &mut f32| {
        if !cur.is_empty() {
            let span = cur_end - cur_start;
            if span > *best_span {
                *best_span = span;
                *best = std::mem::take(cur);
            } else {
                cur.clear();
            }
        }
    };
    for p in order {
        if let Node::Widget(idx) = p.node {
            if cur.is_empty() {
                cur_start = p.x;
            }
            cur_end = p.x + p.w;
            cur.push(idx);
        } else {
            finish(&mut cur, cur_start, cur_end, &mut best, &mut best_span);
        }
    }
    finish(&mut cur, cur_start, cur_end, &mut best, &mut best_span);
    best
}
