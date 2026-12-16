//! lucent-obsidian: the Lucent dock without a WebView. Step 2a: Start button, pinned + running apps, hover
//! magnification, click / drag / context menu, native text, right-to-left mirroring. Step 2b: a dock on every monitor,
//! fullscreen hide and auto-hide, window preview cards, the GPU genie, single instance, the emergency hotkey and
//! (opt-in) the Windows taskbar hidden with crash-proof restore.
//!
//! Event-driven (`ControlFlow::Wait`); a dock draws a frame only when
//!   * DXGI publishes a new desktop frame behind its pill (`glass:frame` through the core's EventSink),
//!   * the cursor moves over it, or a spring (magnification, layout, droplet, luminance, slide) is still settling,
//!   * the app list or an icon changes, an animated Start picture reaches its next frame, a hover delay ends,
//!   * its window is resized, changes monitor or DPI.
//! Otherwise nothing is submitted to the GPU. Step 3a: the widgets of the stored layout (`widgets`), fed by the
//! core's push events and a demand-driven poller; a frame whose scene is identical to the last one is not presented.
//!
//! Usage: `lucent-obsidian [--monitor <index>] [--keep-taskbar] [--frost <0..1>] [--theme <id>] [--lang <code>]
//! [--snapshot] [--test-pill] [--cpu-genie]`
//! (`--monitor 0` = only the primary, then the others left to right; without it, one dock per monitor when
//! « Dock sur tous les écrans » is on; Lucent's taskbar mode (hidden by default) applies unless `--keep-taskbar`;
//! `--snapshot` = « Visible dans les captures »; `--test-pill` = a flat orange capsule and no capture;
//! `--cpu-genie` = the layered-window genie instead of the GPU one). Everything else comes from Lucent's own
//! settings in `%APPDATA%\lucent\lucent.db`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Signals RivaTuner Statistics Server (RTSS) not to hook this process or draw its OSD overlay
/// over the dock's DirectComposition/DX12 swapchain. Users can still override with `ForceHooking=1`
/// in RTSS if desired.
#[used]
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
pub static RTSSHooksCompatibility: u32 = 0;

mod ambiance;
mod automations;
mod diag;
mod dock;
mod floating;
mod genie_gpu;
mod motion;
mod a11y;
mod hover;
mod island;
mod preview_actions;
mod pinned;

/// `kv` key of the media widget floating as the LiveIsland (its layout item; empty = closed).
const KV_ISLAND: &str = "island_widget";
/// Set once the notch got its notification hub page.
const KV_NOTCH_HUB: &str = "notch_hub_added";

/// The centre of this floating card lies in the dynamic notch's zone (top centre of its screen).
fn in_notch_zone(p: &panel::Panel) -> bool {
    let s = p.scale;
    let c = (p.pos.0 + (p.card.0 as f64 * s / 2.0) as i32, p.pos.1 + (p.card.1 as f64 * s / 2.0) as i32);
    pinned::in_notch_zone(c, pinned::monitor_at(c), s)
}
mod overlay;
mod panel;
mod picker;
mod settings;
mod wizard;
mod shell;
mod switcher;
mod toast;
mod ui;
mod update;
mod widgets;
mod watch;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lucent_core::events::{EventSink, Sink};
use lucent_core::host::{HostRef, SimpleHost};
use lucent_core::providers::api_poller;
use lucent_core::win32::{app_search, audio, clipboard, media_smtc, screen_time, telemetry};
use lucent_core::graphics::{self, dxgi_capture};
use lucent_core::i18n::{self, Lang};
use lucent_core::storage::db::Db;
use lucent_core::storage::media;
use lucent_core::storage::settings::Settings;
use lucent_core::win32::apps_enum::{self, AppEntry};
use lucent_core::win32::dock::{AutoHideEffect, DockEdge, MonitorRect, monitor_rect_of, set_overlays_hidden};
use lucent_core::win32::taskbar::TaskbarMode;
use lucent_core::win32::file_drag::{self, Dropped};
use lucent_core::win32::{admin_keys, genie, jump_list, sentinel, set_last_external_foreground, win_key, window_previews};
use lucent_render::{GlassDraw, GlassRenderer, Gpu, Look, bright_diffusion, frost_preset};
use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WKey, ModifiersState, NamedKey};
use winit::monitor::MonitorHandle;
use winit::platform::windows::{MonitorHandleExtWindows, WindowAttributesExtWindows};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId, WindowLevel};

use dock::{Button, Command, Dock, PAD};
use ui::icons::Media;
use ui::theme::Body;
use widgets::act::{Poller, Runner};
use widgets::ui::KeyIn;
use widgets::{Act, Need};

/// Eased-luminance time constant (s), as `LUM_TAU` in LiquidGlassCanvas.
const LUM_TAU: f32 = 0.35;
/// Cursor polling: fast while it is near the dock (or a menu is open), slow otherwise.
/// Room above and below the capsule for the music's swell (CSS px).
const WAVE_REACH: f32 = 70.0;
/// How long after a keyboard flyout opened the keyboard is asked for again when another window has it.
const FOCUS_SETTLE: Duration = Duration::from_millis(600);
/// The least frost (« Clair ↔ Givré », 0..1) behind a flyout or a menu, and how fast the glass comes in (s).
const CARD_FROST: f32 = 0.55;
const CARD_GLASS_IN: f32 = 0.12;
const POLL_NEAR: Duration = Duration::from_millis(8);
const POLL_FAR: Duration = Duration::from_millis(100);
/// How close (physical px) the cursor must come to the window for fast polling.
const NEAR_PX: i32 = 48;
/// App list refresh (the Tauri dock polls every 1.5 s, plus a refresh after each foreground change it hears of).
const APPS_POLL: Duration = Duration::from_millis(1000);
/// The Start picture is decoded at most this tall (px): crisp on a 58 px bar at 200 %.
const MEDIA_MAX_H: u32 = 128;
/// Room the widget drop may travel above / below the capsule (CSS px).
const MELT_REACH: f32 = dock::DROP_REACH;
/// The Settings window's live-glass capture slot (`glass:frame` target).
const SETTINGS_GLASS: &str = "settings";
/// The primary dock's window label: the one that drives the main capture (extra docks are `dock-1`, `dock-2`…).
const MAIN: &str = "dock";

#[derive(Debug)]
enum UserEvent {
    PreviewActions { bar: WindowId, target: preview_actions::Target, actions: Vec<preview_actions::Action>, result: Option<bool> },
    /// DXGI published a new frame behind the pill of the dock with that label.
    Frame(String),
    /// The cursor moved near dock `0` (screen physical px).
    Cursor(usize, i32, i32),
    /// Escape or a click in another window while a menu of dock `0` is open.
    Dismiss(usize),
    Apps(Vec<AppEntry>, HashSet<String>),
    /// An icon decoded (None: no icon for that key).
    Icon(String, Option<Vec<Vec<u8>>>),
    /// A widget picture decoded: mips and the box its image covers.
    Picture(String, Option<(Vec<Vec<u8>>, [f32; 4])>),
    /// Every frame of an animated widget picture (GIF), with its display time.
    PictureFrames(String, Vec<(Vec<Vec<u8>>, Duration)>),
    /// The playing cover's colors (`ambient:<hash>` key), for « Ambiance Musique ».
    Ambient(String, Option<ambiance::Cover>),
    Shell(shell::Event),
    Watch(watch::Event),
    /// A core event or a poll result for the widgets (`audio:state`, `telemetry:sample`, `usb`…).
    Data(String, serde_json::Value),
    /// Files dropped from Explorer on a dock window: HWND, client point (physical px), paths.
    Drop(isize, i32, i32, Dropped),
    /// A drag over a dock window (client physical px), None once it left.
    DragHover(isize, Option<(i32, i32)>, bool),
    /// Explorer items resolved off the UI thread, in drop order.
    PinsDropped(usize, Vec<apps_enum::Pin>),
    /// The jump list of the app whose menu opened on this bar (its window, the app's id).
    JumpList(isize, String, Vec<jump_list::Group>),
    /// A lone Windows key press the helper process took (its number, answered through `win_key::answered`).
    WinKey(u64),
    /// Win + a digit: that app of the bar, from 1.
    WinNumber(usize),
    /// An Alt+Tab key, the windows when it opens the switcher, and when it came.
    AltTab(win_key::AltKey, Option<Vec<switcher::Win>>, Instant),
    /// User picked a destination JSON file for portable layout/config export.
    PortableExport(std::path::PathBuf),
    /// User picked a source JSON file for portable layout/config import.
    PortableImport(std::path::PathBuf),
}

impl From<shell::Event> for UserEvent {
    fn from(e: shell::Event) -> Self {
        UserEvent::Shell(e)
    }
}

impl From<watch::Event> for UserEvent {
    fn from(e: watch::Event) -> Self {
        UserEvent::Watch(e)
    }
}

/// Core events -> winit user events (the Windows proxy is Send, not Sync, hence the lock).
struct ProxySink(Mutex<EventLoopProxy<UserEvent>>);

impl EventSink for ProxySink {
    fn emit(&self, event: &str, payload: serde_json::Value) {
        let _ = self.0.lock().send_event(UserEvent::Data(event.to_string(), payload));
    }
    fn emit_to(&self, target: &str, event: &str, _: serde_json::Value) {
        if event == "glass:frame" {
            let _ = self.0.lock().send_event(UserEvent::Frame(target.to_string()));
        }
    }
}

#[derive(Default)]
struct Options {
    monitor: Option<usize>,
    hide_taskbar: bool,
    frost: Option<f64>,
    theme: Option<String>,
    lang: Option<String>,
    snapshot: bool,
    test_pill: bool,
    cpu_genie: bool,
    /// Live check of the toast overlay: four sample toasts once the dock shows.
    demo_toasts: bool,
    /// Live check of the widget picker: open it once the dock shows.
    open_picker: bool,
    /// `--open-settings [tab]`: Settings once the dock shows.
    open_settings: Option<settings::Tab>,
    /// `--setup-wizard`, or a profile that never finished it: the guide once the dock shows.
    setup_wizard: bool,
}

/// Failed attempts at making the bars, one a second, before Lucent gives up (`App::retry_bars`).
const BARS_TRIES: u32 = 15;

/// Start, closing the running copy first (see `quit_running`).
const RESTART_FLAG: &str = "--restart";
/// How long « Visible dans les captures » stays on.
const CAPTURE_VISIBLE_FOR: Duration = Duration::from_secs(5 * 60);

fn parse_args() -> Result<Options, String> {
    // Lucent replaces the taskbar: it hides it unless told not to (live checks, benchmarks).
    let mut o = Options { hide_taskbar: true, ..Options::default() };
    let mut args = std::env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--monitor" => o.monitor = Some(value("--monitor")?.parse().map_err(|_| "--monitor <index>")?),
            "--hide-taskbar" => o.hide_taskbar = true,
            "--keep-taskbar" => o.hide_taskbar = false,
            "--frost" => o.frost = Some(value("--frost")?.parse().map_err(|_| "--frost <0..1>")?),
            "--theme" => o.theme = Some(value("--theme")?),
            "--lang" => o.lang = Some(value("--lang")?),
            "--snapshot" => o.snapshot = true,
            "--test-pill" => o.test_pill = true,
            "--cpu-genie" => o.cpu_genie = true,
            "--demo-toasts" => o.demo_toasts = true,
            "--open-picker" => o.open_picker = true,
            "--setup-wizard" => o.setup_wizard = true,
            RESTART_FLAG => {}
            "--open-settings" => {
                let tab = args.peek().and_then(|a| settings::Tab::parse(a));
                if tab.is_some() {
                    args.next();
                }
                o.open_settings = Some(tab.unwrap_or(settings::Tab::General));
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(o)
}

/// Primary first, then the others from left to right.
fn ordered_monitors(event_loop: &ActiveEventLoop) -> Vec<MonitorHandle> {
    let primary = event_loop.primary_monitor();
    let mut others: Vec<MonitorHandle> = event_loop.available_monitors().filter(|m| Some(m) != primary.as_ref()).collect();
    others.sort_by_key(|m| m.position().x);
    primary.into_iter().chain(others).collect()
}

fn hmonitor(m: &MonitorHandle) -> HMONITOR {
    HMONITOR(m.hmonitor() as *mut core::ffi::c_void)
}

/// What the cursor thread needs: the window rect and the interactive shapes (screen physical px).
#[derive(Default)]
struct Shape {
    pill: [f32; 4],
    radius: f32,
    /// Open menu / widget flyout cards.
    popups: Vec<[f32; 4]>,
}

impl Shape {
    fn contains(&self, p: (i32, i32)) -> bool {
        let p = (p.0 as f32, p.1 as f32);
        self.popups.iter().any(|&m| ui::menu::inside(m, p)) || dock::in_capsule(self.pill, self.radius, p)
    }

    /// Within `margin` px of the capsule or an open menu or card (the window itself is as wide as the screen).
    fn near(&self, p: (i32, i32), margin: i32) -> bool {
        let (x, y, m) = (p.0 as f32, p.1 as f32, margin as f32);
        let hit = |r: [f32; 4]| r[2] > 0.0 && r[3] > 0.0 && x >= r[0] - m && x < r[0] + r[2] + m && y >= r[1] - m && y < r[1] + r[3] + m;
        hit(self.pill) || self.popups.iter().any(|&r| hit(r))
    }
}

#[derive(Default)]
struct Shared {
    window: [AtomicI32; 4],
    shape: Mutex<Shape>,
    menu_open: AtomicBool,
    /// The dock has the keyboard (a focus-taking flyout): Escape reaches it as a key, the poll leaves it alone.
    keyboard: AtomicBool,
    /// Cleared when the dock is dropped (monitor change): its cursor thread ends.
    gone: AtomicBool,
}

impl Shared {
    fn set_window(&self, r: RECT) {
        for (slot, v) in self.window.iter().zip([r.left, r.top, r.right, r.bottom]) {
            slot.store(v, Ordering::Relaxed);
        }
    }
    fn window(&self) -> RECT {
        let [l, t, r, b] = [0, 1, 2, 3].map(|i| self.window[i].load(Ordering::Relaxed));
        RECT { left: l, top: t, right: r, bottom: b }
    }
}

fn dock_client_rect(placed: RECT, size: PhysicalSize<u32>) -> RECT {
    if size.width == 0 || size.height == 0 {
        return placed;
    }
    RECT { right: placed.left + size.width as i32, bottom: placed.top + size.height as i32, ..placed }
}

fn pill_on_monitor([x, y, w, h]: [f32; 4], monitor: RECT) -> bool {
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    w > 0.0 && h > 0.0 && (monitor.left as f32..monitor.right as f32).contains(&cx)
        && (monitor.top as f32..monitor.bottom as f32).contains(&cy)
}

fn key_down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

fn modified_app_click(scale: f32) -> Option<dock::ModifiedAppClick> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetDoubleClickTime, VK_CONTROL, VK_SHIFT};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDOUBLECLK, SM_CYDOUBLECLK};

    let modifiers = (key_down(VK_CONTROL.0), key_down(VK_SHIFT.0));
    if modifiers == (false, false) {
        return None;
    }
    Some(dock::ModifiedAppClick {
        modifiers,
        double_click_time: Duration::from_millis(unsafe { GetDoubleClickTime() } as u64),
        double_click_radius: [SM_CXDOUBLECLK, SM_CYDOUBLECLK].map(|metric| unsafe { GetSystemMetrics(metric) } as f32 / (2.0 * scale)),
    })
}

/// Polls the cursor for dock `index` (no hook): every 100 ms while it is away, every 8 ms near the dock or while a
/// menu is open, and only sends positions while near (plus the one that leaves). A resting cursor sends nothing.
/// While a menu is open it also watches Escape and presses outside Lucent: the dock never takes the keyboard focus
/// (WS_EX_NOACTIVATE), and a press on another window never reaches it.
fn start_cursor_thread(index: usize, proxy: EventLoopProxy<UserEvent>, shared: Arc<Shared>) {
    let _ = std::thread::Builder::new().name(format!("lucent-cursor-{index}")).spawn(move || {
        let mut last = (i32::MIN, i32::MIN);
        let (mut was_near, mut was_down, mut was_esc) = (false, true, true);
        while !shared.gone.load(Ordering::Relaxed) {
            let p = overlay::cursor();
            let menu = shared.menu_open.load(Ordering::Relaxed);
            let r = shared.window();
            let in_window = p.is_some_and(|p| r.right > r.left && p.0 >= r.left - NEAR_PX && p.0 < r.right + NEAR_PX && p.1 >= r.top - NEAR_PX && p.1 < r.bottom + NEAR_PX);
            // Watched over the whole window (as wide as the screen), told to the bar only near what it draws: no redraw for a
            // pointer working just above it. All of it before the first layout, and while something is dragged off the bar.
            let is_near = in_window && p.is_some_and(|p| {
                let shape = shared.shape.lock();
                shape.pill[2] <= 0.0 || shape.near(p, NEAR_PX) || (was_near && key_down(VK_LBUTTON.0))
            });
            if let Some(p) = p {
                if p != last && (is_near || was_near) {
                    last = p;
                    if proxy.send_event(UserEvent::Cursor(index, p.0, p.1)).is_err() {
                        return;
                    }
                }
            }
            was_near = is_near;
            if menu {
                let down = key_down(VK_LBUTTON.0) || key_down(VK_RBUTTON.0) || key_down(VK_MBUTTON.0);
                let esc = key_down(VK_ESCAPE.0) && !shared.keyboard.load(Ordering::Relaxed);
                if (esc && !was_esc) || (down && !was_down && p.is_some_and(|p| !shared.shape.lock().contains(p))) {
                    let _ = proxy.send_event(UserEvent::Dismiss(index));
                }
                (was_down, was_esc) = (down, esc);
            } else {
                (was_down, was_esc) = (true, true);
            }
            std::thread::sleep(if in_window || menu { POLL_NEAR } else { POLL_FAR });
        }
    });
}

/// The app list (`apps_enum::list_apps`, the same as the Tauri dock's), sent only when it changed. Also records the
/// last foreground window outside Lucent.
fn start_apps_thread(proxy: EventLoopProxy<UserEvent>, wake: Receiver<()>) {
    let _ = std::thread::Builder::new().name("lucent-apps".into()).spawn(move || {
        let own = unsafe { GetCurrentProcessId() };
        let mut last: Option<(Vec<AppEntry>, HashSet<String>)> = None;
        loop {
            note_foreground(own);
            let list = apps_enum::list_apps();
            let attention = dock::attention::app_ids(&list);
            if last.as_ref().is_none_or(|(l, a)| *l != list || *a != attention) {
                last = Some((list.clone(), attention.clone()));
                if proxy.send_event(UserEvent::Apps(list, attention)).is_err() {
                    return;
                }
            }
            match wake.recv_timeout(APPS_POLL) {
                Err(RecvTimeoutError::Disconnected) => return,
                // Woken by an action: give the window a moment to change state.
                Ok(()) => std::thread::sleep(Duration::from_millis(150)),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    });
}

fn note_foreground(own_pid: u32) {
    let fg = unsafe { GetForegroundWindow() };
    if !fg.is_invalid() && apps_enum::window_pid(fg) != own_pid {
        set_last_external_foreground(fg.0 as isize);
    }
}

/// Decodes icons off the UI thread: lucent-core's PNG (disk cache or a fresh HICON / shell extraction) -> mips.
fn start_icon_thread(proxy: EventLoopProxy<UserEvent>) -> Sender<String> {
    let (tx, rx) = mpsc::channel::<String>();
    let _ = std::thread::Builder::new().name("lucent-icons".into()).spawn(move || {
        for key in rx {
            // Tray icons and clipboard thumbnails come as PNG data URLs: the key is the image itself.
            let mips = if key.starts_with("brand:") {
                widgets::brand::icon_mips(&key)
            } else if let Some(name) = key.strip_prefix("lucide:") {
                ui::icons::lucide_mips(name)
            } else if let Some(theme) = key.strip_prefix("lucent:") {
                widgets::brand::capsule_png(theme).and_then(ui::icons::icon_mips)
            } else if let Some(path) = key.strip_prefix("file:") {
                // An image or .ico read as is (Gaming Hub: Steam and Riot ship their game icons as files).
                std::fs::read(path).ok().and_then(|b| ui::icons::icon_mips(&b))
            } else if let Some(name) = key.strip_prefix("media:") {
                ui::icons::picture_bytes(name).and_then(|b| ui::icons::icon_mips(&b))
            } else if key.starts_with("settings:") {
                settings::nav_png(&key).and_then(ui::icons::icon_mips)
            } else if key.starts_with("metric:") {
                widgets::system::metric_png(&key).and_then(ui::icons::icon_mips)
            } else if key.starts_with("devices:") {
                widgets::devices::glyph_png(&key).and_then(ui::icons::icon_mips)
            } else if key.starts_with("picker:") {
                picker::icon_png(&key).and_then(ui::icons::icon_mips)
            } else {
                let png = if key.starts_with("data:") { ui::icons::picture_bytes(&key) } else { apps_enum::icon_png(&key) };
                png.and_then(|png| ui::icons::icon_mips(&png))
            };
            if proxy.send_event(UserEvent::Icon(key, mips)).is_err() {
                return;
            }
        }
    });
    tx
}

/// Decodes widget pictures (album art, image frames) off the UI thread.
fn start_picture_thread(proxy: EventLoopProxy<UserEvent>) -> Sender<(String, String)> {
    let (tx, rx) = mpsc::channel::<(String, String)>();
    let _ = std::thread::Builder::new().name("lucent-pictures".into()).spawn(move || {
        for (key, src) in rx {
            if key.starts_with("ambient:") {
                if proxy.send_event(UserEvent::Ambient(key, ambiance::Cover::decode(&src))).is_err() {
                    return;
                }
                continue;
            }
            let bytes = ui::icons::picture_bytes(&src);
            let pic = bytes.as_deref().and_then(ui::icons::picture_mips);
            if proxy.send_event(UserEvent::Picture(key.clone(), pic)).is_err() {
                return;
            }
            if let Some(frames) = bytes.as_deref().and_then(ui::icons::picture_frames) {
                if proxy.send_event(UserEvent::PictureFrames(key, frames)).is_err() {
                    return;
                }
            }
        }
    });
    tx
}

/// Side of the square the playing cover is decoded to once per track.
const COVER_SIDE: u32 = 96;

const COVER_STEP: Duration = Duration::from_millis(50);

/// A 4:1 band of the square cover (never the whole cover squashed into the bar), drifting slowly over it with `t`
/// seconds, and dimmed so a white cover never blinds: mean luminance at most `COVER_MAX_LUM`. BGRA, 128x32.
fn cover_frame(img: &image::RgbaImage, t: f32) -> (u32, u32, Vec<u8>) {
    const COVER_MAX_LUM: f32 = 0.34;
    let (w, h) = (128u32, 32u32);
    let n = COVER_SIDE as f32;
    let (bw, bh) = (n * 0.9, n * 0.9 / 4.0);
    let wave = |period: f32| 0.5 + 0.5 * (t * std::f32::consts::TAU / period).sin();
    let (x0, y0) = ((n - bw) * wave(31.0), (n - bh) * wave(23.0));
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    let mut lum = 0.0f32;
    for y in 0..h {
        for x in 0..w {
            let sx = (x0 + (x as f32 + 0.5) / w as f32 * bw).min(n - 1.0) as u32;
            let sy = (y0 + (y as f32 + 0.5) / h as f32 * bh).min(n - 1.0) as u32;
            let p = img.get_pixel(sx, sy).0;
            lum += 0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32;
            px.extend_from_slice(&[p[2], p[1], p[0], 255]);
        }
    }
    let mean = lum / (w * h) as f32 / 255.0;
    if mean > COVER_MAX_LUM {
        let k = COVER_MAX_LUM / mean;
        for p in px.chunks_exact_mut(4) {
            for c in &mut p[..3] {
                *c = (*c as f32 * k) as u8;
            }
        }
    }
    (w, h, px)
}

/// Mean luminance `(gamma, wcag_relative)` (0..1) of the pill area of a BGRA frame, every 4th pixel each way.
/// `gamma` uses Rec.709 weights on sRGB bytes (matching `glass.wgsl` and `bright_diffusion`); `wcag_relative`
/// linearises sRGB per WCAG 2.x for foreground dark-ink switching (`ink_target`).
fn pill_luminance(bgra: &[u8], width: u32, inner: [u32; 4]) -> (f32, f32) {
    static SRGB_LINEAR: std::sync::LazyLock<[f32; 256]> = std::sync::LazyLock::new(|| {
        std::array::from_fn(|v| {
            let c = v as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        })
    });
    let lut = &*SRGB_LINEAR;
    let [x0, y0, w, h] = inner;
    let (mut sum, mut rel, mut n) = (0.0f32, 0.0f32, 0u32);
    for y in (y0..y0 + h).step_by(4) {
        for x in (x0..x0 + w).step_by(4) {
            let i = ((y * width + x) * 4) as usize;
            if let Some(px) = bgra.get(i..i + 3) {
                sum += 0.2126 * px[2] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[0] as f32;
                rel += 0.2126 * lut[px[2] as usize] + 0.7152 * lut[px[1] as usize] + 0.0722 * lut[px[0] as usize];
                n += 1;
            }
        }
    }
    if n == 0 { (0.0, 0.0) } else { (sum / n as f32 / 255.0, rel / n as f32) }
}

/// Dark ink of Frost White (`#111113`), the foreground the dock switches to over bright desktops.
const INK_L: f32 = 0.0056;

fn contrast_ratio(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Whether the foreground should switch to dark ink (`1.0`) or stay white (`0.0`) over a backdrop of WCAG
/// relative luminance `bg`. Ink wins once it out-contrasts white (crossover `L ≈ 0.19`); `±0.02` hysteresis
/// keeps backdrops near the crossover from flickering.
pub(crate) fn ink_target(bg: f32, current: f32) -> f32 {
    let margin = if current >= 0.5 { 0.02 } else { -0.02 };
    if contrast_ratio(INK_L, bg + margin) > contrast_ratio(1.0, bg + margin) { 1.0 } else { 0.0 }
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Side effects off the UI thread (launching waits on the shell, closing posts, pins hit SQLite). `icon`: the dock
/// icon's screen rect for an activation, which then runs the genie (None: Windows' own animation).
fn run(cmd: Command, icon: Option<[i32; 4]>, wake: Sender<()>) {
    let _ = std::thread::Builder::new().name("lucent-action".into()).spawn(move || {
        let result = match &cmd {
            Command::Launch(target) => apps_enum::launch(target),
            Command::LaunchDirect(target) => apps_enum::launch_direct(target),
            Command::NewWindow(target) => apps_enum::launch_new_window(target),
            Command::RunAsAdmin(target) => apps_enum::launch_elevated(target),
            Command::Activate(hwnd) => genie::activate_window(*hwnd, icon.filter(|_| !motion::reduced())),
            Command::Focus(hwnd) => window_previews::focus(*hwnd),
            Command::Close(hwnds) => hwnds.iter().map(|&h| apps_enum::close_window(h)).collect(),
            Command::Kill(hwnds) => kill_windows(hwnds),
            Command::Reveal(target) => app_search::open_path(target),
            // Quoted, as Explorer's own « Copy as path » gives it.
            Command::CopyPath(target) => clipboard::copy_text(&format!("\"{target}\"")),
            Command::Properties(target) => apps_enum::show_properties(target),
            Command::Jump(target, item) => jump_list::open(target, item),
            Command::Tool(i) => ui::menu::TOOLS.get(*i).map_or(Ok(()), |&(_, _, verb, target, args)| {
                let open = |target| apps_enum::shell_exec_sta(verb, target, args, windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL);
                // A PC without Windows Terminal (Windows 10): PowerShell.
                open(target).or_else(|e| if target == "wt.exe" { open("powershell.exe") } else { Err(e) })
            }),
            Command::Pin { target, name, icon_key } => {
                let stable = apps_enum::stable_target(target);
                let icon_key = if icon_key == target { stable.clone() } else { icon_key.clone() };
                let exe = apps_enum::target_exe(&stable);
                Db::open()
                    .map_err(|e| e.to_string())
                    .and_then(|db| apps_enum::save_pins(&db, apps_enum::with_pin(apps_enum::pins(), stable, name.clone(), icon_key, exe)))
            }
            Command::Uninstall(target, name) => {
                widgets::act::uninstall(target.clone(), name.clone());
                Ok(())
            }
            Command::Unpin(target) => Db::open().map_err(|e| e.to_string()).and_then(|db| apps_enum::save_pins(&db, apps_enum::without_pin(apps_enum::pins(), target))),
            Command::SaveOrder(order) => Db::open().map_err(|e| e.to_string()).and_then(|db| {
                // Re-read first: only `appOrder` changes, whatever else the Tauri app saved meanwhile.
                let mut s = Settings::load(&db);
                s.app_order = order.clone();
                s.save(&db)
            }),
            Command::ShowDesktop => apps_enum::toggle_desktop(),
            // The Start menu is drawn by the dock (widgets/start.rs); Settings come with Step 4.
            Command::Start(_) | Command::TrayOrder { .. } => Ok(()),
            Command::Quit | Command::AddWidgets | Command::Settings | Command::Undo => Ok(()),
            Command::Apply(_) | Command::RemoveWidget(_) | Command::FloatWidget(..) | Command::MoveWidget(..) | Command::PickStartPicture | Command::ResetStartPicture => Ok(()),
            Command::PinStart { .. } | Command::UnpinStart(_) => Ok(()),
            Command::PickFramePicture(_) | Command::PickAppIcon(_) | Command::ResetAppIcon(_) | Command::FloatPicture(_) | Command::FloatNew | Command::SaveNote(..) | Command::SetSpan(..)
            | Command::PreviewAction(..) => Ok(()),
        };
        if matches!(cmd, Command::RunAsAdmin(_)) {
            widgets::act::report("run as administrator", result);
        } else if let Err(e) = result {
            eprintln!("lucent-obsidian: {cmd:?} failed: {e}");
        }
        let _ = wake.send(());
    });
}

/// One dock: its window on one monitor, its renderer, its UI state.
struct Bar {
    /// `dock` (primary, main capture) or `dock-<n>` (extra capture of that label).
    label: String,
    monitor: MonitorHandle,
    dock: Dock,
    // Dropped before the window it presents to.
    renderer: GlassRenderer,
    window: Arc<Window>,
    hwnd: HWND,
    shared: Arc<Shared>,
    window_rect: RECT,
    monitor_rect: RECT,
    scale: f64,
    cursor: (i32, i32),
    preview_pending: bool,
    preview_checked: Option<(preview_actions::Target, Instant)>,
    interactive: bool,
    body: Body,
    test_pill: bool,
    /// Screen position of the last uploaded frame's top-left pixel (live capture).
    origin: Option<[i32; 2]>,
    frame_size: (u32, u32),
    capture_rect: Option<RECT>,
    /// Open flyout / menu: what the capture must cover besides the capsule (screen px; it only grows while one is open),
    /// and the brightness behind it.
    card_area: Option<RECT>,
    card_lum: f32,
    lum: f32,
    lum_target: f32,
    rel_lum_target: f32,
    ink: f32,
    last_frame: Option<Instant>,
    /// ShowWindow done (a hidden window's swapchain only ever reports Occluded).
    shown: bool,
    /// Hidden behind a fullscreen app on its monitor / slid away by auto-hide.
    full: bool,
    auto_hidden: bool,
    /// Shown over a fullscreen app for the Lucent menu (Windows key); hidden again once nothing holds it.
    peek: bool,
    /// Live DWM thumbnails registered for its preview card.
    thumbs: Vec<(i64, [f32; 4])>,
    /// A hover delay ends then: draw again.
    wake_at: Option<Instant>,
    made: Instant,
    /// Current blend of the cover art and when its drifting band was last uploaded.
    cover: Option<Arc<image::RgbaImage>>,
    cover_at: Instant,
    /// Where the window sits (work area or whole monitor): a flyout grows the window inside it.
    base: RECT,
    /// A rect Windows kept the window at after it was placed again (a size it refuses): not fought every tick.
    refused: Option<RECT>,
    /// When the open keyboard flyout asked for the keyboard (asked again until it has it).
    focus_at: Option<Instant>,
    /// WS_EX_NOACTIVATE is off for a keyboard flyout.
    focused: bool,
    /// Explorer drops are accepted (a File Shelf is on this dock).
    accepts_files: bool,
    /// The GPU side changed (capture, icon, picture, size): present even if the scene is the same.
    dirty: bool,
    /// Inputs of the last presented scene.
    last_scene: Option<SceneKey>,
    /// Theme whose stone is in the Start picture's texture (None: the user's picture, or none).
    stone: Option<String>,
}

impl Drop for Bar {
    fn drop(&mut self) {
        self.shared.gone.store(true, Ordering::Relaxed);
        if !self.thumbs.is_empty() {
            let _ = window_previews::set_live(self.hwnd.0 as isize, self.scale, Vec::new());
        }
    }
}

impl Bar {
    fn main(&self) -> bool {
        self.label == MAIN
    }

    fn live(&self) -> bool {
        self.body == Body::Live
    }

    fn visible(&self) -> bool {
        (!self.full || self.peek) && !self.auto_hidden
    }

    fn redraw(&self) {
        self.window.request_redraw();
    }

    /// Draw and present, whatever the scene (a texture or the window changed under it).
    fn force(&mut self) {
        self.dirty = true;
        self.redraw();
    }

    /// Place the window on `base` (the monitor's work area, or the whole monitor while the taskbar is hidden).
    fn layout(&mut self, base: RECT) {
        self.scale = self.monitor.scale_factor();
        self.base = base;
        // A flyout may grow the window up to the top of its area.
        let base_h = (base.bottom - base.top) as f32 / self.scale as f32;
        // 2 px short of the whole area: a window exactly the size of the screen reads as a fullscreen app to Windows and
        // to live wallpapers, which stopped drawing (black desktop until Win+D).
        self.dock.max_room = (base_h - 2.0 / self.scale as f32 - (self.dock.window_height() - self.dock.room)).max(0.0);
        // Room kept from a taller screen (sleep, resolution switch) would make the window taller than this one: the bar
        // ended below the screen with only the top of Start showing.
        self.dock.room = self.dock.room.min(self.dock.max_room);
        let r = self.dock.placement(base, self.scale);
        self.dock.set_placement(base, r, self.scale);
        self.window_rect = r;
        overlay::place(self.hwnd, r);
        self.sync_client_size();
        self.capture_rect = None;
        self.sync_capture();
        self.force();
    }

    /// During fullscreen startup Windows may queue a temporary size before the
    /// final placement. Use the current client area for layout, input and rendering
    /// together, even when it has returned to the planned size.
    fn sync_client_size(&mut self) {
        let size = self.window.inner_size();
        let r = self.window_rect;
        let client = dock_client_rect(r, size);
        self.shared.set_window(client);
        let (w, h) = ((client.right - r.left) as u32, (client.bottom - r.top) as u32);
        self.renderer.resize(w, h);
        self.dock.set_window(w as f32 / self.scale as f32, h as f32 / self.scale as f32);
    }

    /// CSS px in the window -> screen physical px.
    fn to_screen(&self, r: [f32; 4]) -> [f32; 4] {
        let s = self.scale as f32;
        [self.window_rect.left as f32 + (r[0] * s).round(), self.window_rect.top as f32 + (r[1] * s).round(), (r[2] * s).round(), (r[3] * s).round()]
    }

    fn rect_of(r: [f32; 4]) -> RECT {
        RECT { left: r[0] as i32, top: r[1] as i32, right: (r[0] + r[2]) as i32, bottom: (r[1] + r[3]) as i32 }
    }

    fn cursor_local(&self) -> (f32, f32) {
        let s = self.scale as f32;
        ((self.cursor.0 - self.window_rect.left) as f32 / s, (self.cursor.1 - self.window_rect.top) as f32 / s)
    }

    /// Hit shapes for the cursor thread and the watcher, and click-through on / off for where the cursor is now.
    fn sync_hit(&mut self, index: usize, watch: &watch::Watch) {
        let (pill, radius, popups, card) = self.dock.shape();
        let s = self.scale as f32;
        self.shared.menu_open.store(!popups.is_empty() || self.dock.tray_dragging(), Ordering::Relaxed);
        let rects: Vec<RECT> = std::iter::once(pill).chain(popups.iter().copied()).chain(card).map(|r| Self::rect_of(self.to_screen(r))).collect();
        *self.shared.shape.lock() = Shape { pill: self.to_screen(pill), radius: radius * s, popups: popups.into_iter().map(|m| self.to_screen(m)).collect() };
        let hold = self.dock.holds();
        watch.update(index, |d| (d.rects, d.hold, d.window, d.scale) = (rects, hold, self.window_rect, self.scale));
        let interactive = self.visible() && (self.dock.holds_pointer() || self.dock.interactive_at(self.cursor_local()));
        if interactive != self.interactive || overlay::is_click_through(self.hwnd) == interactive {
            self.interactive = interactive;
            overlay::set_click_through(self.hwnd, !interactive);
        }
    }

    fn show(&mut self) {
        if !self.shown || !overlay::is_visible(self.hwnd) {
            // A fullscreen game can deny desktop duplication on another output, too.
            // Draw the theme immediately. Replace it in place once capture succeeds.
            if self.frame_size == (0, 0) {
                self.upload_flat();
            }
            overlay::show_no_activate(self.hwnd);
            self.sync_client_size();
            self.sync_capture();
            self.shown = true;
            self.dirty = true;
        }
        if self.main() && self.live() {
            graphics::set_paused(false);
        }
        self.redraw();
    }

    fn hide(&mut self) {
        self.shown = false;
        overlay::hide(self.hwnd);
        if self.main() && self.live() {
            graphics::set_paused(true);
        }
        self.sync_thumbs();
    }

    /// Solid / pure themes and the frosted fallback: the glass refracts a flat frame of the surface colour.
    fn upload_flat(&mut self) {
        self.origin = None;
        // Under the cover backdrop the frame is the cover itself, stretched over the capsule: the glass blurs and refracts
        // it, and the bulge past the capsule shows the cover's own edges.
        if self.dock.has_music_backdrop() && !self.test_pill {
            if let Some(img) = &self.cover {
                let t = if motion::reduced() { 0.0 } else { self.made.elapsed().as_secs_f32() };
                let (w, h, bgra) = cover_frame(img, t);
                self.renderer.upload(w, h, &bgra);
                self.frame_size = (w, h);
                self.cover_at = Instant::now();
                return;
            }
        }
        let c = self.dock.theme.surface;
        let px = |v: f32| ((v * c[3] + 0.25 * (1.0 - c[3])).clamp(0.0, 1.0) * 255.0).round() as u8;
        let flat: Vec<u8> = if self.test_pill { [0x30u8, 0x80, 0xF0, 0xFF] } else { [px(c[2]), px(c[1]), px(c[0]), 0xFF] }.repeat(32 * 16);
        self.renderer.upload(32, 16, &flat);
        self.frame_size = (32, 16);
    }

    fn on_frame(&mut self) {
        // Hidden behind a fullscreen app: nothing draws, so nothing is uploaded either (the last picture stays).
        if !self.shown || !self.live() {
            return;
        }
        let pill = Self::rect_of(self.to_screen(self.dock.screen_pill()));
        let card = self.card_area;
        let renderer = &mut self.renderer;
        let mut card_lum = None;
        let read = |f: &graphics::FrameBuffer| {
            renderer.upload(f.width, f.height, &f.bgra);
            let lum = |r: RECT| {
                let x = (r.left - f.origin[0]).clamp(0, f.width as i32) as u32;
                let y = (r.top - f.origin[1]).clamp(0, f.height as i32) as u32;
                pill_luminance(&f.bgra, f.width, [x, y, ((r.right - r.left).max(0) as u32).min(f.width - x), ((r.bottom - r.top).max(0) as u32).min(f.height - y)])
            };
            card_lum = card.map(|r| lum(r).0);
            (f.origin, (f.width, f.height), lum(pill))
        };
        let got = if self.label == MAIN { dxgi_capture::with_latest(read) } else { dxgi_capture::with_extra(&self.label, read) };
        if let Some((origin, size, (lum, rel_lum))) = got {
            // Live glass is excluded from screenshots: this line is the proof a dock gets its capture.
            if cfg!(debug_assertions) && self.origin.is_none() {
                eprintln!("lucent-obsidian: {} first frame {}x{}", self.label, size.0, size.1);
            }
            (self.origin, self.frame_size, self.lum_target, self.rel_lum_target) = (Some(origin), size, lum, rel_lum);
            self.card_lum = card_lum.unwrap_or(self.card_lum);
            self.force();
        }
    }

    fn look(&self) -> Look {
        let d = &self.dock;
        let t = &d.theme;
        let mut frost = frost_preset(&t.id, d.settings.glass_frost_level as f32);
        frost.refraction *= d.settings.glass_refraction as f32;
        let mut frost = bright_diffusion(frost, (10.0 * smoothstep(0.4, 0.8, self.lum)).round() / 10.0);
        let mut body = [0.0; 3];
        if self.test_pill {
            frost.pure = 1.0;
            body = [0.94, 0.5, 0.19];
        } else if self.body == Body::Pure {
            frost.pure = 1.0;
            body = [t.surface[0], t.surface[1], t.surface[2]];
        }
        // The cover backdrop (« Ambiance Musique » on a solid theme): the glass refracts the cover itself (`upload_flat`),
        // bulge included, with no white veil / rim lifting it (Frost White's glass did).
        let colours = !d.settings.ambiance_cover && d.ambient.is_some() && !self.live();
        if d.has_music_backdrop() || colours {
            frost.pure = 0.0;
            frost.tint = 0.0;
            frost.rim *= 0.3;
        }
        // « Ambiance Musique » (the playing cover) wins over « Teinte du verre »; both colour the live glass only, and the
        // cover's colours a solid theme that does not show the cover.
        let tint = if self.live() || colours { d.ambient.or_else(|| ui::theme::tint_palette(&d.settings.glass_tint)) } else { None };
        Look {
            frost,
            radius: d.radius(),
            pad: PAD,
            dpr: self.scale as f32,
            lum: self.lum.max(0.0),
            body,
            // Lucent's own switch decides: Windows' « Animation effects » is off on many tuned PCs and silently killed it.
            bulge: if d.settings.glass_bulge { 1.0 } else { 0.0 },
            edge_dir: if d.top() { -1.0 } else { 1.0 },
            ambient: tint.unwrap_or([[1.0; 3]; 3]),
            ambient_mix: if tint.is_some() { 1.0 } else { 0.0 },
            // A solid theme keeps its own colour under the glow.
            tint_fill: if tint.is_some() && !colours { 1.0 } else { 0.0 },
            // « Mode Clear »: no bar background, the items carry their own capsules (dock.rs).
            opacity: if d.settings.clear_mode { 0.0 } else { d.opacity() },
            hollow: t.id == "transparent",
            blob: d.melt_shape(),
            blob_ext: d.melt_ext(),
            reach: if d.dropping() { MELT_REACH } else if d.beat > 0.0 { WAVE_REACH } else { 0.0 },
        }
    }

    /// The glass behind an open flyout / menu: the bar's, frosted deeper so a page of text reads over it.
    fn card_look(&self) -> Look {
        let s = &self.dock.settings;
        let mut frost = frost_preset(&self.dock.theme.id, (s.glass_frost_level as f32).max(CARD_FROST));
        frost.refraction *= s.glass_refraction as f32;
        let frost = bright_diffusion(frost, (10.0 * smoothstep(0.4, 0.8, self.card_lum)).round() / 10.0);
        Look { frost, radius: ui::menu::RADIUS, lum: self.card_lum, bulge: 0.0, edge_dir: 1.0, hollow: false, blob: [0.0; 4], blob_ext: 0.0, reach: 0.0, ..self.look() }
    }

    /// The last captured frame holds everything behind the open card.
    fn card_captured(&self) -> bool {
        let (Some(a), Some(o), true) = (self.card_area, self.origin, self.live()) else { return false };
        a.left >= o[0] && a.top >= o[1] && a.right <= o[0] + self.frame_size.0 as i32 && a.bottom <= o[1] + self.frame_size.1 as i32
    }

    /// The capture follows where the capsule is heading (the wider of now / target, so a growing pill is covered).
    /// Also called from `layout`: a live dock draws nothing before its first frame, so it must ask for one first.
    fn sync_capture(&mut self) {
        if !self.live() {
            return;
        }
        let mut pill = self.dock.screen_target_pill();
        // The music's crests refract what is beyond the capsule's own margin.
        if self.dock.beat > 0.0 {
            pill[1] -= if self.dock.top() { 0.0 } else { dock::WAVE_MAX };
            pill[3] += dock::WAVE_MAX;
        }
        let mut target = Self::rect_of(self.to_screen(pill));
        if let Some(c) = self.card_area {
            target = RECT { left: target.left.min(c.left), top: target.top.min(c.top), right: target.right.max(c.right), bottom: target.bottom.max(c.bottom) };
        }
        // Before the first layout the bar has no size, or sits off its screen: nothing to capture there yet.
        if target.right <= target.left || target.bottom <= target.top || !dxgi_capture::intersects(&target, &self.monitor_rect) {
            return;
        }
        if self.capture_rect != Some(target) {
            self.capture_rect = Some(target);
            if self.main() {
                graphics::set_rect(target);
            } else {
                dxgi_capture::set_extra_rect(&self.label, self.hwnd.0 as isize, target);
            }
        }
    }

    /// The Start button's stone follows the theme; the user's own picture takes the same texture over.
    fn sync_stone(&mut self) {
        let want = (self.dock.media.is_none() && widgets::brand::stone_image(&self.dock.theme.id).is_some()).then(|| self.dock.theme.id.clone());
        if want == self.stone {
            return;
        }
        if let Some(m) = want.as_deref().and_then(widgets::brand::stone_image).and_then(|b| ui::icons::load_media(b, MEDIA_MAX_H)) {
            self.renderer.set_media(m.w, m.h, &m.frames[0].0);
        }
        self.stone = want;
        self.dirty = true;
    }

    /// Draw one frame; true once everything has settled (the genie icon rects may be measured). Widget side
    /// effects of the frame go to `acts`.
    fn draw(&mut self, index: usize, watch: &watch::Watch, acts: &mut Vec<Act>, load_icons: &mut Vec<String>, load_pictures: &mut Vec<(String, String)>) -> bool {
        if !self.shown || self.frame_size == (0, 0) {
            return false;
        }
        let now = Instant::now();
        let dt = self.last_frame.map_or(1.0 / 60.0, |t| (now - t).as_secs_f32()).min(0.1);
        self.last_frame = Some(now);
        let s = self.scale as f32;
        self.sync_stone();
        // The open card turns to glass once the capture reaches behind it.
        let captured = self.card_captured();
        let g = &mut self.dock.widgets.glass;
        g.shown = if captured { (g.shown + dt / CARD_GLASS_IN).min(1.0) } else { 0.0 };
        g.smoke = 0.58 + 0.1 * smoothstep(0.3, 0.8, self.card_lum);
        let shown = g.shown;
        // The bar's writing eases to dark ink over a bright desktop (the first frame jumps straight to it).
        let ink_goal = if self.live() { ink_target(self.rel_lum_target, self.ink) } else { 0.0 };
        self.ink = if self.ink < 0.0 { ink_goal } else { self.ink + (ink_goal - self.ink) * (1.0 - (-dt / LUM_TAU).exp()) };
        self.dock.glass_ink = if self.live() { self.ink } else { 0.0 };
        let frame = self.dock.frame(dt, self.renderer.text(), s);
        let r = self.dock.placement(self.base, self.scale);
        // A newly opened card needs a taller surface. Preserve its actions
        // and present the new layout without flashing a clipped first frame.
        if r.bottom - r.top > self.window_rect.bottom - self.window_rect.top {
            acts.extend(frame.acts);
            load_icons.extend(frame.load_icons);
            load_pictures.extend(frame.load_pictures);
            self.layout(self.base);
            self.sync_hit(index, watch);
            return false;
        }
        // Adaptive luminance, eased like the WebGL version (the first frame jumps straight to it).
        self.lum = if self.lum < 0.0 { self.lum_target } else { self.lum + (self.lum_target - self.lum) * (1.0 - (-dt / LUM_TAU).exp()) };
        let moving = frame.moving || (self.lum_target - self.lum).abs() > 0.004 || (ink_goal - self.ink).abs() > 0.002 || (captured && shown < 1.0);

        self.card_area = frame.cards.iter().map(|c| Self::rect_of(self.to_screen(c.0))).fold(self.card_area.filter(|_| !frame.cards.is_empty()), |area, r| {
            let a = area.unwrap_or(r);
            let w = self.window_rect;
            Some(RECT { left: a.left.min(r.left).max(w.left), top: a.top.min(r.top).max(w.top), right: a.right.max(r.right).min(w.right), bottom: a.bottom.max(r.bottom).min(w.bottom) })
        });
        self.sync_capture();
        // The cover backdrop drifts: a new band about 20 times a second (a texture change alone presents nothing).
        let drifting = !self.test_pill && !self.live() && self.cover.is_some() && !motion::reduced() && self.dock.has_music_backdrop();
        if drifting && self.cover_at.elapsed() >= COVER_STEP {
            self.upload_flat();
            self.dirty = true;
        }
        let pill = frame.pill;
        let screen = self.to_screen(pill);
        let inner = if let Some(origin) = self.origin {
            [screen[0] - origin[0] as f32, screen[1] - origin[1] as f32, screen[2], screen[3]]
        } else {
            [0.0, 0.0, self.frame_size.0 as f32, self.frame_size.1 as f32]
        };
        let glass = GlassDraw {
            look: self.look(),
            hover: frame.hover,
            viewport: {
                let reach = if self.dock.dropping() { MELT_REACH } else if self.dock.beat > 0.0 { WAVE_REACH } else { 0.0 };
                [(pill[0] - PAD) * s, (pill[1] - PAD - reach) * s, (pill[2] + 2.0 * PAD) * s, (pill[3] + 2.0 * (PAD + reach)) * s]
            },
            inner,
        };
        let cards: Vec<GlassDraw> = match self.origin.filter(|_| shown > 0.0 && self.live()) {
            Some(o) => {
                let look = self.card_look();
                let one = |&([x, y, w, h], alpha): &([f32; 4], f32)| {
                    let r = self.to_screen([x, y, w, h]);
                    GlassDraw {
                        look: Look { opacity: alpha * shown, ..look },
                        hover: Default::default(),
                        viewport: [(x - PAD) * s, (y - PAD) * s, (w + 2.0 * PAD) * s, (h + 2.0 * PAD) * s],
                        inner: [r[0] - o[0] as f32, r[1] - o[1] as f32, r[2], r[3]],
                    }
                };
                frame.cards.iter().map(one).collect()
            }
            None => Vec::new(),
        };
        // A widget redrawn by an event that changed nothing visible (the same CPU %) presents nothing.
        let scene = SceneKey { glass, over: frame.over, content: content_hash(&frame.quads, &frame.texts), cards: cards.clone() };
        // A genie owns the graphics device while a window pours into (or out of) the bar. Its own redraws are held
        // back meanwhile: measured on the RTX 5070, the bar's 16-49 ms frames cost the genie eight of its
        // forty-five frames (33-67 ms gaps), and holding them put every frame back on 16.7 ms.
        let genie = lucent_core::win32::genie::busy();
        let changed = self.dirty || self.last_scene.as_ref() != Some(&scene);
        if changed && !genie {
            self.dirty = false;
            self.last_scene = Some(scene);
            self.window.pre_present_notify();
            let started = Instant::now();
            // The scene cache is valid only after the swapchain accepts the frame.
            if !self.renderer.render(&glass, &cards, &frame.quads, &frame.texts, frame.over) {
                self.dirty = true;
                if cfg!(debug_assertions) {
                    eprintln!("lucent-obsidian: {} frame not presented", self.label);
                }
            }
            // LUCENT_PERF=1: a dock frame that took long enough to compete with a genie on the same device.
            let took = started.elapsed().as_secs_f32() * 1e3;
            if took > 4.0 {
                lucent_core::perf::log(&format!("dock {} render {took:.1}ms genie={}", self.label, lucent_core::win32::genie::busy()));
            }
        }
        acts.extend(frame.acts);
        load_icons.extend(frame.load_icons);
        load_pictures.extend(frame.load_pictures);
        // The app strip accepts Explorer pins even on a dock without a shelf.
        if !self.accepts_files {
            self.accepts_files = true;
            // winit's own drop target stays off (`with_drag_and_drop(false)`): it panics once COM runs in another
            // mode on the UI thread.
            file_drag::accept(self.hwnd, true);
        }
        if frame.focus != self.focused {
            self.focused = frame.focus;
            self.shared.keyboard.store(frame.focus, Ordering::Relaxed);
            overlay::set_focusable(self.hwnd, frame.focus);
            self.focus_at = frame.focus.then(Instant::now);
        }
        // Start opened with the Windows key: Windows can give the front back to the previous window a moment later,
        // which then beeps at every key typed in the search.
        let settling = self.focus_at.is_some_and(|t| t.elapsed() < FOCUS_SETTLE);
        if settling && !overlay::has_keyboard(self.hwnd) {
            overlay::take_foreground(self.hwnd);
        }
        if r != self.window_rect {
            self.layout(self.base);
        }
        self.sync_hit(index, watch);
        if self.peek && !self.dock.holds() {
            // The menu opened over a fullscreen app closed: back behind it.
            self.peek = false;
            if self.full {
                self.hide();
                return true;
            }
        }
        self.sync_thumbs();
        self.wake_at = frame.wake.map(|w| now + Duration::from_secs_f32(w));
        if settling {
            let next = now + Duration::from_millis(60);
            self.wake_at = Some(self.wake_at.map_or(next, |w| w.min(next)));
        }
        if drifting {
            let next = self.cover_at + COVER_STEP;
            self.wake_at = Some(self.wake_at.map_or(next, |w| w.min(next)));
        }
        if changed && (genie || self.dirty) {
            // A busy device or an occluded swapchain can reject the only startup
            // frame. Retry even when no animation or new capture is pending.
            self.dirty = true;
            let retry = now + Duration::from_millis(120);
            self.wake_at = Some(self.wake_at.map_or(retry, |w| w.min(retry)));
        }
        if moving && !genie && !self.dirty {
            self.redraw();
        } else {
            // Settled: the next animation starts with a fresh dt instead of the idle gap.
            self.last_frame = None;
        }
        !moving
    }

    /// The preview card's live DWM thumbnails follow it (registered once it has faded in, dropped when it closes).
    fn sync_thumbs(&mut self) {
        let live = if self.shown { self.dock.live_thumbs() } else { Vec::new() };
        if live != self.thumbs {
            self.thumbs = live;
            let items = self.thumbs.iter().map(|(h, r)| (*h, r.map(f64::from))).collect();
            if let Err(e) = window_previews::set_live(self.hwnd.0 as isize, self.scale, items) {
                eprintln!("lucent-obsidian: live previews: {e}");
            }
        }
    }

    /// Screen rect of the icon of the app owning `hwnd` (the genie's target), `[left, top, right, bottom]`.
    fn icon_of(&self, hwnd: i64) -> Option<[i32; 4]> {
        let (_, r) = self.dock.window_icons().into_iter().find(|(h, _)| *h == hwnd)?;
        let r = Self::rect_of(self.to_screen(r));
        Some([r.left, r.top, r.right, r.bottom])
    }
}

struct App {
    options: Options,
    proxy: EventLoopProxy<UserEvent>,
    preview_actions: Sender<preview_actions::Request>,
    settings: Settings,
    lang: Lang,
    media: Option<Media>,
    body: Body,
    bars: Vec<Bar>,
    gpus: Vec<Gpu>,
    apps: Vec<AppEntry>,
    flashing_apps: HashSet<String>,
    attention: Option<dock::attention::Hook>,
    /// Decoded icons, uploaded to every dock (one decode per icon whatever the number of monitors).
    icon_cache: lru::LruCache<String, Vec<Vec<u8>>>,
    requested: HashSet<String>,
    icons: Sender<String>,
    /// Decoded widget pictures (the latest few), uploaded to every dock.
    picture_cache: lru::LruCache<String, (Vec<Vec<u8>>, [f32; 4])>,
    pictures: Sender<(String, String)>,
    wake: Sender<()>,
    watch: watch::Watch,
    taskbar: Option<shell::TaskbarGuard>,
    capture_started: bool,
    genie_installed: bool,
    /// Last window -> icon map sent to the genie.
    icon_rects: Vec<(isize, RECT)>,
    media_due: Option<Instant>,
    /// Animated widget pictures: frames, the one shown, when the next is due.
    anims: HashMap<String, (Vec<(Vec<Vec<u8>>, Duration)>, usize, Instant)>,
    error: Option<String>,
    /// The stored widget layout.
    layout: Vec<widgets::Item>,
    sink: Sink,
    host: HostRef,
    poller: Poller,
    runner: Runner,
    rt: tokio::runtime::Handle,
    /// Services started so far (each once, on the first widget that needs it).
    started: HashSet<Need>,
    /// What the visible widgets read now.
    demand: Vec<Need>,
    /// A game is in front (« Mode jeu »): nothing polled, the process in efficiency mode; the next
    /// working-set trim is due at this instant.
    gaming: Option<Instant>,
    /// The notch is shown over the game in front: what it shows is read.
    notch_over: bool,
    /// Screens with a fullscreen video in front: the dynamic notch hides there.
    video_screens: Vec<RECT>,
    /// The games (process ids) memory was already freed for, and when it last was.
    boosted: std::collections::HashSet<u32>,
    boosted_at: Option<Instant>,
    mods: ModifiersState,
    /// The LiveIsland, made on the first track; when it wants its next frame.
    island: Option<island::Island>,
    island_wake: Option<Instant>,
    /// The toast overlay; when its next timer runs out.
    toasts: toast::Toasts,
    reset_toasts: toast::Toasts,
    toast_due: Option<Instant>,
    /// The Alt+Tab switcher, built once the dock shows and kept hidden.
    switcher: Option<switcher::Switcher>,
    /// The widget picker while it is open.
    picker: Option<picker::Picker>,
    /// Settings while it is open; when its last change is written to lucent.db (a slider drag is one write).
    settings_panel: Option<settings::SettingsPanel>,
    settings_save: Option<Instant>,
    /// True while Settings › Widgets is live-previewing the real Hidden Icons flyout on the dock.
    tray_preview: bool,
    /// The Setup Wizard while it is open.
    wizard: Option<wizard::Wizard>,
    /// Alerts already fired, AI burn samples, last revenue; when the next prayer alert and calendar window are due.
    automations: automations::Automations,
    prayer_due: Option<Instant>,
    calendar_due: Option<Instant>,
    /// Settings › About « Install and restart »: the verified installer, started once the loop has ended.
    install: Option<std::path::PathBuf>,
    /// Lucent's own Start menu pins (`kv.start_pins`); None until the user pins or unpins one there.
    start_list: Option<Vec<serde_json::Value>>,
    /// « Annuler la dernière action »: the bar as it was before each change, newest last (30 at most).
    history: Vec<Snapshot>,
    /// Restoring a snapshot: the changes it makes are not recorded.
    undoing: bool,
    /// Pictures floating over every window, and the saved ones still to open once the main dock is up.
    floaters: Vec<floating::Floater>,
    /// Dock widgets dropped on the screen (`pinned.rs`), and the saved ones waiting for the main dock.
    /// A drag held over an app icon: (its window, since, brought forward).
    drag_hover: Option<(i64, Instant, bool)>,
    pinned: Vec<pinned::Pinned>,
    pinned_pending: Vec<pinned::Saved>,
    /// The media widget pulled off the bar: it floats as the LiveIsland. None = no island at all.
    island_item: Option<widgets::Item>,
    float_pending: Vec<floating::Saved>,
    /// The cover whose palette tints the glass (`ambient:<hash>`), empty while none does.
    ambient_key: String,
    ambiance: ambiance::Ambiance,
    /// Keep the outgoing colors briefly while the media session publishes the next cover.
    ambient_cover_due: Option<Instant>,
    /// Each screen's own bar look (`bars_per_screen`), by monitor name (`kv.screen_settings`).
    screen_settings: std::collections::BTreeMap<String, Settings>,
    /// The PC woke from sleep: the bars are made again then, once the screens are back.
    rebuild_at: Option<Instant>,
    /// Times in a row the bars could not be made (`retry_bars`), and the widgets' data waiting for them.
    bars_failed: u32,
    kept_data: Option<widgets::data::Data>,
    /// A copy that takes over was started (GPU device lost).
    restarting: bool,
    /// « Visible dans les captures » turns itself off then (`CAPTURE_VISIBLE_FOR` after it was turned on or Lucent started).
    capture_off_at: Option<Instant>,
    /// The bar Settings › Appearance edits: 0 = all bars, n = the bar on screen n.
    settings_target: usize,
    /// The bar whose widget layout edits land on (0 = the shared layout, n = the bar on screen n's own).
    edit_bar: usize,
    /// The bar the open widget picker edits.
    picker_bar: usize,
}

/// The settings that make a bar's look: what a screen's own bar may change (`bars_per_screen`). Position, size of the
/// window, auto-hide and everything app-wide stay shared.
fn copy_look(to: &mut Settings, from: &Settings) {
    to.theme = from.theme.clone();
    to.accent = from.accent.clone();
    to.glass_tint = from.glass_tint.clone();
    to.glass_frost_level = from.glass_frost_level;
    to.clear_mode = from.clear_mode;
    to.sound_wave = from.sound_wave;
    to.music_bulge = from.music_bulge;
    to.glass_bulge = from.glass_bulge;
    to.icon_magnify = from.icon_magnify;
    to.dim_minimized = from.dim_minimized;
    to.minimized_opacity = from.minimized_opacity;
    to.bar_outline = from.bar_outline;
    to.dock_radius = from.dock_radius;
    to.glass_refraction = from.glass_refraction;
    to.start_button_width = from.start_button_width;
    to.start_button_round = from.start_button_round;
    to.start_slot = from.start_slot;
    to.apps_max = from.apps_max;
    to.apps_scope = from.apps_scope.clone();
    to.position = from.position.clone();
    to.size = from.size.clone();
    to.dock_offset = from.dock_offset;
    to.window_gap = from.window_gap;
}

/// « All bars »: a screen's own look takes the settings that just changed and keeps its other ones.
fn follow_look(own: &mut Settings, old: &Settings, new: &Settings) {
    use serde_json::{Value, to_value};
    let (Ok(Value::Object(mut mine)), Ok(Value::Object(old)), Ok(Value::Object(new))) = (to_value(&*own), to_value(old), to_value(new)) else { return };
    mine.extend(new.into_iter().filter(|(k, v)| old.get(k) != Some(v)));
    if let Ok(s) = serde_json::from_value(Value::Object(mine)) {
        *own = s;
    }
}

/// « All bars »: a screen's own widgets take what was just added, removed or resized and keep their own order.
fn follow_layout(own: &mut Vec<widgets::Item>, old: &[widgets::Item], new: &[widgets::Item]) {
    let find = |l: &[widgets::Item], id: &str| l.iter().find(|it| it.instance == id).cloned();
    own.retain(|o| find(old, &o.instance).is_none() || find(new, &o.instance).is_some());
    for it in new.iter().filter(|it| find(old, &it.instance).as_ref() != Some(*it)) {
        match own.iter_mut().find(|o| o.instance == it.instance) {
            Some(o) => *o = it.clone(),
            None if find(old, &it.instance).is_none() => own.push(it.clone()),
            None => {}
        }
    }
}

/// A bar's body: the shared one, unless its own look asks for a flat one (live glass needs the shared capture).
/// Settings › Avancé › « GPU » -> the processor every dock asks for.
fn gpu_choice(s: &Settings) -> lucent_render::GpuChoice {
    match s.gpu_preference.as_str() {
        "integrated" => lucent_render::GpuChoice::Integrated,
        "discrete" => lucent_render::GpuChoice::Discrete,
        _ => lucent_render::GpuChoice::Auto,
    }
}

/// The look the capture is set up for: live glass as soon as one screen's own bar wants it (bars per screen), even when
/// the main look is flat; a flat main bar then takes no capture itself (`own_body`).
fn shared_body(s: &Settings, screens: &std::collections::BTreeMap<String, Settings>, live_ok: bool) -> Body {
    let main = dock::body_of(s, live_ok);
    let any_live = s.bars_per_screen
        && screens.values().any(|own| {
            let mut look = s.clone();
            copy_look(&mut look, own);
            dock::body_of(&look, live_ok) == Body::Live
        });
    if main != Body::Live && any_live { Body::Live } else { main }
}

fn own_body(shared: Body, own: &Settings) -> Body {
    match dock::body_of(own, shared == Body::Live) {
        Body::Live => shared,
        b => b,
    }
}

/// What « Annuler » puts back.
#[derive(Clone)]
struct Snapshot {
    settings: Settings,
    layout: Vec<widgets::Item>,
    start_list: Option<Vec<serde_json::Value>>,
    pins: Vec<apps_enum::Pin>,
}

/// Insert just the new pins into the displayed order. Keep saved positions of currently closed apps.
fn insert_pins(mut pins: Vec<apps_enum::Pin>, incoming: Vec<apps_enum::Pin>, saved: &[String], apps: &[AppEntry], slot: usize)
    -> Option<(Vec<apps_enum::Pin>, Vec<String>)>
{
    let start = pins.len();
    for pin in incoming {
        pins = apps_enum::with_pin(pins, pin.target, pin.name, pin.icon_key, pin.exe);
    }
    let added = &pins[start..];
    if added.is_empty() {
        return None;
    }
    let mut order = saved.to_vec();
    // Unranked apps follow the saved order. Only rank those preceding the new pins.
    for app in apps.iter().take(slot) {
        if !order.contains(&app.id) {
            order.push(app.id.clone());
        }
    }
    let at = apps.get(slot).and_then(|next| order.iter().position(|id| id == &next.id)).unwrap_or(order.len());
    // A previous unpin can leave the same id in app_order.
    let mut tail = order.split_off(at);
    let keep = |id: &String| !added.iter().any(|pin| pin.target.eq_ignore_ascii_case(id));
    order.retain(keep);
    tail.retain(keep);
    order.extend(added.iter().map(|pin| pin.target.clone()));
    order.append(&mut tail);
    Some((pins, order))
}

impl App {
    fn pin_dropped(&mut self, slot: usize, incoming: Vec<apps_enum::Pin>) -> Result<(), String> {
        let visible = ui::drag::order_by(self.apps.clone(), |a| &a.id, &self.settings.app_order, 0);
        let Some((pins, order)) = insert_pins(apps_enum::pins(), incoming, &self.settings.app_order, &visible, slot) else {
            return Ok(());
        };
        let mut settings = Settings::load(self.host.db());
        settings.app_order = order.clone();
        // One undo step and one transaction, even for a multi-selection.
        self.host.db().kv_set_many(&[
            ("pinned_apps", serde_json::to_string(&pins).map_err(|e| e.to_string())?),
            ("settings", serde_json::to_string(&settings).map_err(|e| e.to_string())?),
        ]).map_err(|e| e.to_string())?;
        self.remember();
        apps_enum::set_pins(pins);
        self.settings.app_order = order.clone();
        for bar in &mut self.bars {
            bar.dock.settings.app_order = order.clone();
        }
        let _ = self.wake.send(());
        Ok(())
    }

    /// Record the bar as it is now, before a change.
    fn remember(&mut self) {
        if self.undoing {
            return;
        }
        let snap = Snapshot { settings: self.settings.clone(), layout: self.layout.clone(), start_list: self.start_list.clone(), pins: apps_enum::pins() };
        let same = |a: &Snapshot| {
            serde_json::to_string(&a.settings).ok() == serde_json::to_string(&snap.settings).ok()
                && a.layout == snap.layout
                && a.start_list == snap.start_list
                && serde_json::to_string(&a.pins).ok() == serde_json::to_string(&snap.pins).ok()
        };
        if self.history.last().is_some_and(same) {
            return;
        }
        self.history.push(snap);
        if self.history.len() > 30 {
            self.history.remove(0);
        }
    }

    /// Put the bar back as it was before the last change.
    fn undo(&mut self, event_loop: &ActiveEventLoop) {
        let Some(snap) = self.history.pop() else { return };
        lucent_core::diagnostics::action("dock", "menu: undo");
        self.undoing = true;
        if let Err(e) = Db::open().map_err(|e| e.to_string()).and_then(|db| apps_enum::save_pins(&db, snap.pins)) {
            eprintln!("lucent-obsidian: undo pins: {e}");
        }
        if snap.start_list != self.start_list {
            self.set_start_list(snap.start_list);
        }
        if snap.layout != self.layout {
            self.edit_bar = 0;
            self.apply_layout(&snap.layout);
        }
        self.apply_for(event_loop, 0, snap.settings);
        self.undoing = false;
    }

    fn sync_tray_entries(&mut self) {
        if let Some(bar) = self.bars.first() {
            dock::tray_pins::sync(&mut self.apps, &self.settings.app_order, &bar.dock.widgets.data);
        }
    }

    /// Start what the visible widgets read and stop polling what they no longer read (a hidden dock reads nothing).
    fn sync_demand(&mut self) {
        // The desktop widgets menu shows which cards are on the desktop.
        let desk: Vec<&str> = self.pinned.iter().filter(|p| p.desk).map(|p| p.item.widget.as_str()).collect();
        let desk = serde_json::json!(desk);
        for bar in &mut self.bars {
            if *bar.dock.widgets.data.get("desk:list") != desk {
                bar.dock.widgets.data.apply("desk:list", desk.clone());
                bar.force();
            }
        }
        let mut needs: Vec<Need> = self.bars.iter().filter(|b| b.visible()).flat_map(|b| b.dock.widgets.needs()).collect();
        if dock::tray_pins::enabled(&self.settings.app_order) && self.bars.iter().any(Bar::visible) && !needs.contains(&Need::Tray) {
            needs.push(Need::TrayPinned);
        }
        if self.gaming.is_some() {
            // Bars kept on the other screens stay live.
            if !self.settings.keep_other_screens {
                needs.clear();
            }
            if self.notch_over {
                needs.extend(self.pinned.iter().filter(|p| p.notch).flat_map(|p| p.needs()));
            }
        } else {
            self.extra_needs(&mut needs);
        }
        needs.sort();
        needs.dedup();
        if needs == self.demand {
            return;
        }
        for &n in &needs {
            if self.started.insert(n) {
                self.start_service(n);
            }
        }
        telemetry::set_demand(MAIN, needs.contains(&Need::Telemetry));
        telemetry::set_dock_hidden(!self.bars.iter().any(Bar::visible));
        self.poller.demand(needs.clone());
        self.demand = needs;
    }

    /// What is read whatever the docks show (island, pinned widgets, picker, automations).
    fn extra_needs(&self, needs: &mut Vec<Need>) {
        // The LiveIsland follows the media session whatever the dock shows; pinned widgets read what they read on the bar.
        // The wheel over app icons sets their volume: the mixer is always read.
        needs.push(Need::Mixer);
        // The music bulge and the cover ambiance follow the player even with no music widget on the bar.
        if self.island_item.is_some() || self.settings.sound_wave || self.settings.music_ambiance || self.settings.automations.track_toast {
            needs.push(Need::Media);
        }
        needs.extend(self.pinned.iter().flat_map(|p| p.needs()));
        if let Some(p) = &self.picker {
            needs.extend(p.needs());
        }
        // The automations read the calendar, prayer, AI and revenue feeds even with no such widget (the poller only fetches
        // the providers the user configured, like the Tauri app's).
        let (a, p) = (&self.settings.automations, &self.settings.prayer);
        let prayer = !p.alerts.is_empty() && !(p.city.is_empty() && p.mosque_slug.is_empty() && p.jakim_zone.is_empty());
        if prayer || a.pre_meeting_pause.enabled || a.renewal_reminder.enabled || a.ai_limit_warning.enabled || a.ai_reset.enabled || a.revenue_milestone.enabled {
            needs.push(Need::Providers);
        }
    }

    /// « Mode jeu »: a game came to the front or left it.
    fn set_gaming(&mut self, on: bool) {
        if on == self.gaming.is_some() {
            return;
        }
        // The first trim comes once the docks are hidden and the polls stopped; then every 20 s (see Tick).
        self.gaming = on.then(|| Instant::now() + Duration::from_millis(1500));
        if on {
            self.toasts.dismiss_all();
            self.reset_toasts.dismiss_all();
        }
        lucent_core::win32::dock::set_gaming(on);
        lucent_core::win32::working_set::set_quiet(on);
        self.sync_demand();
        // The notch drops its live glass for the game, or gets it back.
        for p in self.pinned.iter().filter(|p| p.notch) {
            p.panel.redraw();
        }
        lucent_core::win32::exit_log(&format!("lucent-obsidian: game mode {}", if on { "on, quiet" } else { "off" }));
    }

    /// An icon a widget of dock `i` shows: from the decoded cache, else from the loader (it reaches every dock).
    fn want_icon(&mut self, i: usize, key: String) {
        match self.icon_cache.get(&key) {
            Some(mips) => {
                let bar = &mut self.bars[i];
                let layer = bar.dock.icons.assign(&key);
                bar.renderer.set_icon(layer, mips);
                bar.force();
            }
            None => {
                if self.requested.insert(key.clone()) {
                    let _ = self.icons.send(key);
                }
            }
        }
    }

    fn want_picture(&mut self, i: usize, key: String, src: String) {
        match self.picture_cache.get(&key) {
            Some((mips, uv)) => {
                let bar = &mut self.bars[i];
                let layer = bar.dock.pictures.assign(&key, *uv);
                bar.renderer.set_picture(layer, mips);
                bar.force();
            }
            None => {
                if self.requested.insert(key.clone()) {
                    let _ = self.pictures.send((key, src));
                }
            }
        }
    }

    fn start_service(&self, n: Need) {
        match n {
            Need::Telemetry => telemetry::start(self.sink.clone()),
            // The per-app mixer runs on the same worker: without it every app volume read failed (empty mixer).
            Need::Audio | Need::Mixer => audio::start(self.sink.clone()),
            Need::Media => media_smtc::start(self.sink.clone()),
            Need::ScreenTime => screen_time::start(self.host.clone()),
            Need::Clipboard => {
                if let Err(e) = clipboard::ensure_started(&self.host) {
                    eprintln!("lucent-obsidian: clipboard: {e}");
                }
            }
            Need::AppIndex => {
                let snapshot = self.host.db().kv_get("app_index").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
                let host = self.host.clone();
                app_search::start(snapshot, move |hits| {
                    if let Ok(json) = serde_json::to_string(hits) {
                        let _ = host.db().kv_set("app_index", &json);
                    }
                });
            }
            Need::Providers => {
                self.rt.spawn(api_poller::run(self.host.clone()));
            }
            _ => {}
        }
    }

    /// The monitors that get a dock.
    fn wanted(&self, event_loop: &ActiveEventLoop) -> Result<Vec<MonitorHandle>, String> {
        let all = ordered_monitors(event_loop);
        Ok(match self.options.monitor {
            Some(i) => {
                let count = all.len();
                vec![all.into_iter().nth(i).ok_or(format!("--monitor {i} : only {count} monitor(s)"))?]
            }
            None if self.settings.dock_all_monitors => all,
            None => all.into_iter().take(1).collect(),
        })
    }

    /// Where a dock sits on `monitor`: its work area, or the whole monitor while lucent-obsidian hides the taskbar
    /// (then its own reserved band must not push it up).
    fn base(&self, monitor: &MonitorHandle) -> Option<(RECT, RECT)> {
        let (work, full) = overlay::areas(hmonitor(monitor))?;
        Some((if self.taskbar.as_ref().is_some_and(|t| t.hides()) { full } else { work }, full))
    }

    fn bar_of(&self, id: WindowId) -> Option<usize> {
        self.bars.iter().position(|b| b.window.id() == id)
    }

    /// Settings changed for bar `n` (0 = all bars): that screen keeps its own look, everything else is the app's.
    fn apply_for(&mut self, event_loop: &ActiveEventLoop, n: usize, s: Settings) {
        let s = match n {
            0 => {
                self.all_looks_follow(&s);
                s
            }
            n => {
                if let Some(name) = self.bars.get(n - 1).and_then(|b| b.monitor.name()) {
                    self.screen_settings.insert(name, s.clone());
                    self.save_screen_settings();
                }
                let mut g = s;
                copy_look(&mut g, &self.settings);
                g
            }
        };
        self.apply_settings(event_loop, s, true);
    }

    fn save_screen_settings(&self) {
        if let Ok(j) = serde_json::to_string(&self.screen_settings) {
            let _ = self.host.db().kv_set("screen_settings", &j);
        }
    }

    /// Before `new` replaces the shared settings: the screens with their own look take what changes.
    fn all_looks_follow(&mut self, new: &Settings) {
        if !self.settings.bars_per_screen || self.screen_settings.is_empty() {
            return;
        }
        for own in self.screen_settings.values_mut() {
            follow_look(own, &self.settings, new);
        }
        self.save_screen_settings();
    }

    /// The settings of the bar on `monitor`: the app's, with that screen's own look when bars differ per screen.
    fn settings_for(&self, monitor: &MonitorHandle) -> Settings {
        let mut s = self.settings.clone();
        if s.bars_per_screen {
            if let Some(own) = monitor.name().and_then(|n| self.screen_settings.get(&n)) {
                copy_look(&mut s, own);
            }
        }
        s
    }

    /// Where the bar on `monitor` keeps its own widget layout (`bars_per_screen` only).
    fn layout_key(&self, monitor: &MonitorHandle) -> Option<String> {
        self.settings.bars_per_screen.then(|| monitor.name()).flatten().map(|n| format!("layout:{n}"))
    }

    /// The stored layout (modules turned off included) of the bar on `monitor`: its own, else the shared one.
    fn stored_layout_of(&self, monitor: &MonitorHandle) -> Vec<widgets::Item> {
        let db = self.host.db();
        let own = self.layout_key(monitor).and_then(|k| db.kv_get(&k));
        widgets::layout(own.or_else(|| db.kv_get("layout")).as_deref(), &[])
    }

    /// The shown layout of the bar on `monitor`.
    fn layout_of(&self, monitor: &MonitorHandle) -> Vec<widgets::Item> {
        match self.layout_key(monitor).and_then(|k| self.host.db().kv_get(&k)) {
            Some(j) => widgets::layout(Some(&j), &self.settings.disabled_modules),
            None => self.layout.clone(),
        }
    }

    /// The layout edits apply to right now (`edit_bar`).
    /// The stored layout (modules turned off included) of the bar being edited.
    fn edit_stored_layout(&self) -> Vec<widgets::Item> {
        match self.edit_bar.checked_sub(1).and_then(|n| self.bars.get(n)) {
            Some(b) => self.stored_layout_of(&b.monitor),
            None => widgets::layout(self.host.db().kv_get("layout").as_deref(), &[]),
        }
    }

    fn edit_layout(&self) -> Vec<widgets::Item> {
        match self.edit_bar.checked_sub(1).and_then(|n| self.bars.get(n)) {
            Some(b) => self.layout_of(&b.monitor),
            None => self.layout.clone(),
        }
    }

    fn create_bar(&mut self, event_loop: &ActiveEventLoop, monitor: MonitorHandle, index: usize) -> Result<Bar, String> {
        let (base, full) = self.base(&monitor).ok_or("GetMonitorInfo failed")?;
        let mut dock = Dock::new(self.settings_for(&monitor), self.lang);
        dock.media = self.media.clone();
        dock.set_start_list(self.start_list.clone());
        dock.set_primary(index == 0);
        let r = dock.placement(base, monitor.scale_factor());
        dock.set_placement(base, r, monitor.scale_factor());
        let label = if index == 0 { MAIN.to_string() } else { format!("{MAIN}-{index}") };
        let attrs = Window::default_attributes()
            .with_title("Lucent Obsidian")
            .with_transparent(true)
            .with_decorations(false)
            .with_resizable(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_visible(false)
            .with_active(false)
            .with_position(PhysicalPosition::new(r.left, r.top))
            .with_inner_size(PhysicalSize::new((r.right - r.left) as u32, (r.bottom - r.top) as u32))
            .with_no_redirection_bitmap(true)
            .with_skip_taskbar(true)
            .with_undecorated_shadow(false)
            .with_drag_and_drop(false)
            .with_class_name("LucentObsidianDock");
        let window = Arc::new(event_loop.create_window(attrs).map_err(|e| format!("create_window: {e}"))?);
        // Chinese / Japanese / Korean input methods hand their text over as IME commits (`Ime::Commit`).
        // shortcut: the candidate list opens at the window's corner; call set_ime_cursor_area if users ask for it at the caret.
        window.set_ime_allowed(true);
        let RawWindowHandle::Win32(handle) = window.window_handle().map_err(|e| e.to_string())?.as_raw() else {
            return Err("not a Win32 window".into());
        };
        let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);
        // Extra docks get live glass of their own only with « Verre liquide sur tous les écrans ».
        let shared = if index > 0 && self.body == Body::Live && !self.settings.glass_all_monitors { Body::Solid } else { self.body };
        let body = own_body(shared, &dock.settings);
        // The main dock is excluded right away (snapshot mode lets the core drop it once its still is taken); an
        // extra dock's capture thread sets its own exclusion before its first read.
        overlay::prepare(hwnd, index == 0 && body == Body::Live && !self.snapshot());
        overlay::ignore_alt_f4(hwnd);

        let instance = self.gpus.first().map(|g| g.instance.clone()).unwrap_or_else(lucent_render::instance);
        let surface = instance.create_surface(window.clone()).map_err(|e| format!("create_surface: {e}"))?;
        // The GPU scanning out this monitor, not the power-saving one: on an APU + discrete card the iGPU cost a
        // cross-adapter copy per present (measured 33 % of its 3D engine while hovering). One device per adapter.
        let scanout = dxgi_capture::adapter_ids_for(&full);
        let gpu = match self.gpus.iter().find(|g| g.serves(scanout, &surface)) {
            Some(g) => g.clone(),
            None => {
                let g = Gpu::new(&instance, &surface, scanout)?;
                let i = g.adapter.get_info();
                diag::note_gpu(&i.name, &format!("{:?}", i.backend), &format!("{:?}", i.device_type), &i.driver, &i.driver_info);
                lucent_core::perf::log(&format!("dock {label} on {} ({:?}) choice={:?} scanout={scanout:?}", i.name, i.device_type, g.choice));
                self.gpus.push(g.clone());
                g
            }
        };
        let body = if gpu.is_software && body == Body::Live {
            Body::Solid
        } else {
            body
        };
        if gpu.is_software {
            if self.body == Body::Live {
                self.body = Body::Solid;
            }
            lucent_core::win32::os::set_eco_setting(true);
        }
        if !self.genie_installed && !self.options.cpu_genie && !gpu.is_software {
            self.genie_installed = true;
            genie_gpu::install(&gpu);
        }
        let size = window.inner_size();
        let hdr = if self.settings.hdr_glass { lucent_core::win32::hdr::monitor_hdr(monitor.hmonitor()) } else { Default::default() };
        let hdr_white = hdr.enabled.then_some(hdr.sdr_white_scale);
        lucent_core::perf::log(&format!("dock {label} hdr={} sdr_white={:.3}", hdr.enabled, hdr.sdr_white_scale));
        let renderer = GlassRenderer::new_with_hdr(&gpu, surface, size.width, size.height, self.lang.code(), hdr_white)?;
        let shared = Arc::new(Shared::default());
        let mut bar = Bar {
            label,
            monitor,
            dock,
            renderer,
            window,
            hwnd,
            shared,
            window_rect: r,
            monitor_rect: full,
            scale: 1.0,
            cursor: (i32::MIN / 2, i32::MIN / 2),
            preview_pending: false,
            preview_checked: None,
            interactive: false,
            body,
            test_pill: self.options.test_pill,
            origin: None,
            frame_size: (0, 0),
            capture_rect: None,
            card_area: None,
            card_lum: 0.0,
            lum: -1.0,
            lum_target: 0.0,
            rel_lum_target: 0.0,
            ink: -1.0,
            last_frame: None,
            shown: false,
            // Rebuilt while a game is in front (it switched resolution): born hidden, never flashed over it.
            full: self.settings.hide_on_fullscreen && watch::fullscreen_in_front(full),
            auto_hidden: false,
            peek: false,
            thumbs: Vec::new(),
            wake_at: None,
            made: Instant::now(),
            cover: None,
            cover_at: Instant::now(),
            base,
            focused: false,
            focus_at: None,
            accepts_files: false,
            dirty: true,
            last_scene: None,
            stone: None,
            refused: None,
        };
        bar.dock.set_layout(self.layout_of(&bar.monitor));
        if let Some(m) = &bar.dock.media {
            bar.renderer.set_media(m.w, m.h, &m.frames[self.media_due.map_or(0, |_| bar.dock.media_frame)].0);
        }
        bar.dock.set_attention_apps(self.flashing_apps.clone());
        // Only upload icons used on this monitor. Widgets request their own pictures when painted.
        for key in bar.dock.set_apps(self.apps.clone()) {
            if let Some(mips) = self.icon_cache.get(&key) {
                let layer = bar.dock.icons.assign(&key);
                bar.renderer.set_icon(layer, mips);
            } else if self.requested.insert(key.clone()) {
                let _ = self.icons.send(key);
            }
        }
        start_cursor_thread(index, self.proxy.clone(), bar.shared.clone());
        bar.layout(base);
        // Keep every new window hidden until the watcher checks its own monitor.
        // This also avoids a topmost flash on a game running on a secondary display.
        Ok(bar)
    }

    /// One dock per wanted monitor; rebuilt when the monitors changed, re-placed otherwise.
    fn sync_bars(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        // Settings › Avancé › « GPU »: what every dock's device is asked for (a change rebuilds the docks).
        lucent_render::set_gpu_choice(gpu_choice(&self.settings));
        lucent_render::set_desktop_pc(!lucent_core::win32::power::has_battery());
        let wanted = self.wanted(event_loop)?;
        if wanted.is_empty() {
            // Every screen is off or still waking up: the bars wait for the first one that comes back.
            self.rebuild_at = Some(Instant::now() + Duration::from_secs(1));
            return Ok(());
        }
        let same = wanted.len() == self.bars.len()
            && wanted.iter().zip(&self.bars).all(|(m, b)| {
                let want_hdr = self.settings.hdr_glass && lucent_core::win32::hdr::monitor_hdr(m.hmonitor()).enabled;
                m.hmonitor() == b.monitor.hmonitor() && self.base(m).map(|x| x.1) == Some(b.monitor_rect) && want_hdr == b.renderer.is_hdr()
            });
        if same {
            for i in 0..self.bars.len() {
                if self.settings.hdr_glass {
                    let hdr = lucent_core::win32::hdr::monitor_hdr(self.bars[i].monitor.hmonitor());
                    if hdr.enabled {
                        self.bars[i].renderer.set_hdr_white(hdr.sdr_white_scale);
                    }
                }
                if let Some((base, _)) = self.base(&self.bars[i].monitor.clone()) {
                    self.bars[i].layout(base);
                }
            }
            // The watcher's auto-hide and fullscreen rules read the window rects: the new ones.
            self.sync_watch();
        } else {
            // Windows (and their capture slots) go before the new ones come.
            let data = self.bars.first_mut().map(|b| std::mem::take(&mut b.dock.widgets.data)).or_else(|| self.kept_data.take());
            self.bars.clear();
            for (i, m) in wanted.into_iter().enumerate() {
                match self.create_bar(event_loop, m, i) {
                    Ok(bar) => self.bars.push(bar),
                    Err(e) => {
                        self.bars.clear();
                        self.kept_data = data;
                        return Err(e);
                    }
                }
            }
            self.seed_bars(data);
            if self.body == Body::Live {
                if !self.capture_started {
                    self.capture_started = true;
                    graphics::start(self.sink.clone());                }
                let extras = self.bars.len() > 1 && self.settings.glass_all_monitors;
                // A main bar with its own flat look (bars per screen) takes no capture and stays capturable.
                graphics::configure(Some(self.bars[0].hwnd.0 as isize), self.bars[0].body == Body::Live, self.snapshot(), extras);
                // Extra rects sent before `configure` enabled them were dropped.
                for bar in &mut self.bars {
                    bar.capture_rect = None;
                    bar.sync_capture();
                }
            }
            self.sync_watch();
            // No desktop capture until the watcher allows the first show.
            graphics::set_paused(true);
            set_overlays_hidden(false);
        }
        self.sync_bands();
        self.icon_rects.clear();
        self.sync_icon_rects();
        self.sync_keys();
        self.sync_media_monitor();
        self.bars_failed = 0;
        Ok(())
    }

    /// Waking up, a KVM or a driver reset can refuse a window or a device for a moment: the bars are made again a second
    /// later instead of closing Lucent at the first error. It still closes, the Windows taskbar back, when that lasts.
    fn retry_bars(&mut self, event_loop: &ActiveEventLoop, e: String) {
        self.bars_failed += 1;
        lucent_core::win32::exit_log(&format!("lucent-obsidian: bars not made (try {}): {e}", self.bars_failed));
        if self.bars_failed >= BARS_TRIES {
            self.error = Some(e);
            return self.quit(event_loop, concat!("main.rs:", line!()));
        }
        self.rebuild_at = Some(Instant::now() + Duration::from_secs(1));
    }

    /// The keyboard helper for the keys Lucent takes over: the lone Win key (it gives the primary dock the keyboard) and
    /// Alt+Tab.
    fn sync_keys(&self) {
        // Win + digit opens the apps of the Windows taskbar, which is not there any more: the bar's instead.
        let numbers = self.taskbar.is_some() && TaskbarMode::parse(&self.settings.taskbar_mode) == TaskbarMode::CompletelyHidden;
        win_key::set_enabled(self.bars.first().map(|b| b.hwnd), self.settings.win_key_menu, numbers, self.settings.alt_tab, self.settings.admin_keys);
    }

    /// Set up or remove the administrator key helper. Windows' prompt: off this thread; `admin:keys` carries the answer.
    fn set_admin_keys(&self, on: bool, update: bool) {
        let host = self.host.clone();
        let _ = std::thread::Builder::new().name("lucent-admin-keys".into()).spawn(move || {
            let r = admin_keys::set(on);
            host.emit("admin:keys", serde_json::json!({ "on": on, "update": update, "error": r.err() }));
        });
    }

    /// An app update cannot replace the helper in Program Files. Until this is accepted the keys work over normal apps only.
    fn offer_admin_keys_update(&mut self, event_loop: &ActiveEventLoop) {
        if !self.settings.admin_keys || !(self.settings.win_key_menu || self.settings.alt_tab) || !admin_keys::outdated() {
            return;
        }
        let text = |key: &'static str| i18n::ui(self.lang, key).to_string();
        let t = toast::Toast {
            action_label: Some(text("settings.adminKeysUpdate")),
            action: Some(toast::ToastAction::Window { label: "admin-keys".into() }),
            secondary_label: Some(text("common.dismiss")),
            secondary_action: Some(toast::ToastAction::Dismiss),
            ..toast::Toast::new("admin-keys", "warning", text("settings.adminKeysOld"), Some(text("settings.adminKeys")))
        };
        self.toast(event_loop, t.lasting(30_000));
    }

    /// Hidden, ready for the next Alt+Tab (a window and its renderer take too long to build on the key press).
    fn prepare_switcher(&mut self, event_loop: &ActiveEventLoop) {
        let exclude = self.panels_excluded();
        if !self.settings.alt_tab || self.switcher.as_ref().is_some_and(|s| s.excluded == exclude) {
            return;
        }
        match switcher::Switcher::new(event_loop, &mut self.gpus, self.lang, exclude) {
            Ok(s) => self.switcher = Some(s),
            Err(e) => eprintln!("lucent-obsidian: switcher: {e}"),
        }
    }

    fn on_alt_tab(&mut self, event_loop: &ActiveEventLoop, key: win_key::AltKey, wins: Option<Vec<switcher::Win>>, at: Instant) {
        use win_key::AltKey;
        // Too late: the helper gives this press to Windows. It may ask again from here on.
        if at.elapsed() > Duration::from_millis(350) {
            if wins.is_some() {
                switcher::closed();
            }
            let _ = std::thread::Builder::new().name("lucent-alt-ack".into()).spawn(|| {
                std::thread::sleep(Duration::from_millis(500));
                win_key::alt_ack();
            });
            return;
        }
        win_key::alt_ack();
        if wins.is_some() {
            self.prepare_switcher(event_loop);
        }
        let Some(s) = &mut self.switcher else { return switcher::closed() };
        let mut pick = None;
        match (key, wins) {
            (AltKey::Tab { back }, Some(wins)) => s.open(wins, back),
            (AltKey::Tab { back }, None) => s.step(if back { -1 } else { 1 }),
            (AltKey::Move(x, y), _) => s.arrow(x, y),
            (AltKey::Cancel, _) => s.close(),
            (AltKey::Commit, _) => pick = s.commit(),
        }
        self.switch_to(pick);
    }

    /// A minimized window comes back out of its dock icon, like a click on it.
    fn switch_to(&self, hwnd: Option<i64>) {
        let Some(hwnd) = hwnd else { return };
        let icon = self.bars.first().filter(|_| self.settings.macos_window_animation && !motion::reduced()).and_then(|b| b.icon_of(hwnd));
        switcher::switch_to(hwnd, icon);
    }

    fn switcher_event(&mut self, event: WindowEvent) {
        let Some(s) = self.switcher.as_mut() else { return };
        if matches!(event, WindowEvent::RedrawRequested) {
            return self.draw_switcher();
        }
        let pick = s.window_event(event, self.settings.alt_tab_hover);
        self.switch_to(pick);
    }

    fn draw_switcher(&mut self) {
        let (Some(s), Some(bar)) = (self.switcher.as_mut(), self.bars.first()) else { return };
        let style = panel::Style { settings: &self.settings, theme: &bar.dock.theme, size: &bar.dock.size, lang: self.lang };
        for key in s.draw(&style, &bar.dock.widgets.data) {
            match self.icon_cache.get(&key) {
                Some(mips) => {
                    s.panel.set_icon(&key, mips);
                    s.panel.redraw();
                }
                None => {
                    if self.requested.insert(key.clone()) {
                        let _ = self.icons.send(key);
                    }
                }
            }
        }
    }

    /// New dock windows start from what the providers last said: most answer again only on their next poll
    /// (a theme switch left every tile on « Loading… »). Same app list, so the carried pins match.
    fn seed_bars(&mut self, data: Option<widgets::data::Data>) {
        let Some(d) = data else { return };
        for bar in &mut self.bars {
            bar.dock.widgets.data = d.clone();
            bar.redraw();
        }
        self.apply_ambient();
    }

    /// A lone Win press toggles Lucent's Start menu (press 1 opens, 2 closes, 3 opens); a lone press never opens
    /// Windows' own Start (Tauri parity: the second press used to close ours and open native Start).
    fn on_win_key(&mut self, press: u64) {
        win_key::answered(press);
        let open: Vec<usize> = (0..self.bars.len()).filter(|&i| self.bars[i].dock.win_target_open()).collect();
        if open.is_empty() {
            let Some(bar) = self.bars.first_mut() else { return };
            // Over a fullscreen game the bar stays behind it: the press opens Windows' Start, a real switch away.
            if bar.full && watch::fullscreen_in_front(bar.monitor_rect) {
                win_key::open_native_start();
                return;
            }
            bar.dock.toggle_win_key();
            // At once, not on the watcher's next poll: a slid-away bar comes back, a bar hidden behind a
            // fullscreen app shows over it until the menu closes (`peek`).
            bar.auto_hidden = false;
            bar.dock.set_hidden(false);
            bar.peek = bar.full;
            bar.show();
            bar.sync_hit(0, &self.watch);
            // Else it still believes the bar slid away, and never hides it again.
            self.watch.update(0, |d| d.revealed = true);
            bar.redraw();
            return;
        }
        for i in open {
            let bar = &mut self.bars[i];
            bar.dock.toggle_win_key();
            bar.sync_hit(i, &self.watch);
            bar.redraw();
        }
    }

    /// Index of the bar whose monitor contains the cursor (0 = primary when single-screen or outside).
    fn bar_under_cursor(&self) -> usize {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return 0;
        }
        let rects: Vec<RECT> = self.bars.iter().map(|b| b.monitor_rect).collect();
        bar_index_for_point(&rects, (pt.x, pt.y))
    }

    /// Opt-in Alt+Space hotkey (`searchHotkey`): toggles Lucent search on the screen under the cursor.
    fn on_search_hotkey(&mut self) {
        let open: Vec<usize> = (0..self.bars.len()).filter(|&i| self.bars[i].dock.search_open()).collect();
        if open.is_empty() {
            let idx = self.bar_under_cursor();
            let Some(bar) = self.bars.get_mut(idx) else { return };
            bar.dock.toggle_search();
            bar.auto_hidden = false;
            bar.dock.set_hidden(false);
            bar.peek = bar.full;
            bar.show();
            bar.sync_hit(idx, &self.watch);
            self.watch.update(idx, |d| d.revealed = true);
            bar.redraw();
            return;
        }
        for i in open {
            let bar = &mut self.bars[i];
            bar.dock.toggle_search();
            bar.sync_hit(i, &self.watch);
            bar.redraw();
        }
    }

    /// The bars are drawn by the processor: no graphics card here can.
    fn software(&self) -> bool {
        self.gpus.iter().any(|g| g.is_software)
    }

    /// Live glass <-> theme surface, or snapshot mode on / off, on the docks as they are (no new windows).
    fn swap_glass(&mut self, body: Body) {
        self.body = body;
        let snapshot = self.snapshot();
        let extras_live = self.settings.glass_all_monitors;
        for (i, bar) in self.bars.iter_mut().enumerate() {
            // Same rule as `create_bar`: extra docks keep live glass only with their own capture.
            let shared = if i > 0 && body == Body::Live && !extras_live { Body::Solid } else { body };
            bar.body = own_body(shared, &bar.dock.settings);
        }
        if body == Body::Live && !self.bars.is_empty() {
            if !self.capture_started {
                self.capture_started = true;
                graphics::start(self.sink.clone());
            }
            let extras = self.bars.len() > 1 && extras_live;
            graphics::configure(Some(self.bars[0].hwnd.0 as isize), self.bars[0].body == Body::Live, snapshot, extras);
            for bar in &mut self.bars {
                bar.capture_rect = None;
                bar.sync_capture();
            }
        } else if self.capture_started {
            graphics::configure(None, false, false, false);
        }
        for bar in &mut self.bars {
            if !bar.live() {
                bar.upload_flat();
            }
            bar.redraw();
        }
    }

    /// « Réserver l'espace » while the taskbar is hidden: a band per dock off its monitor's work area.
    fn sync_bands(&self) {
        let Some(t) = self.taskbar.as_ref().filter(|t| t.hides()) else { return };
        let s = &self.settings;
        let bands = if s.reserves_space() {
            self.bars
                .iter()
                .filter(|bar| !bar.dock.free_position())
                .map(|b| {
                    let m = b.monitor_rect;
                    let o = &b.dock.settings;
                    (MonitorRect { x: m.left, y: m.top, width: (m.right - m.left) as u32, height: (m.bottom - m.top) as u32 }, o.reserved_thickness(), b.scale, DockEdge::parse(&o.position))
                })
                .collect()
        } else {
            Vec::new()
        };
        t.set_bands(bands);
    }

    /// The genie's targets: every listed window -> its app icon on the dock of the window's monitor (else the primary
    /// dock). Sent only when it changed.
    fn sync_icon_rects(&mut self) {
        let mut map: HashMap<i64, (usize, RECT)> = HashMap::new();
        for (bi, bar) in self.bars.iter().enumerate() {
            for (hwnd, r) in bar.dock.window_icons() {
                let rect = Bar::rect_of(bar.to_screen(r));
                let here = bi == 0 || monitor_rect_of(HWND(hwnd as isize as *mut core::ffi::c_void)) == Some(bar.monitor_rect);
                if here {
                    map.insert(hwnd, (bi, rect));
                }
            }
        }
        let mut rects: Vec<(isize, RECT)> = map.into_iter().map(|(h, (_, r))| (h as isize, r)).collect();
        rects.sort_by_key(|(h, _)| *h);
        if rects != self.icon_rects {
            self.icon_rects = rects.clone();
            genie::set_icon_rects(rects);
        }
    }

    fn quit(&mut self, event_loop: &ActiveEventLoop, why: &str) {
        // Every way out leaves a line: a dock that « closes by itself » is read from here.
        let err = self.error.as_deref().map(|e| format!(": {e}")).unwrap_or_default();
        lucent_core::win32::exit_log(&format!("lucent-obsidian: quit from {why}{err}"));
        if self.settings_save.is_some() {
            self.save_settings();
        }
        win_key::set_enabled(None, false, false, false, false);
        self.switcher = None;
        self.island = None;
        self.pinned.clear();
        self.toasts = toast::Toasts::default();
        self.reset_toasts = toast::Toasts::default();
        self.picker = None;
        self.settings_panel = None;
        self.wizard = None;
        genie::set_title_bar_hook(false);
        self.bars.clear();
        set_overlays_hidden(false);
        lucent_core::win32::dock::set_gaming(false);
        // The taskbar and the work areas come back before anything else can go wrong.
        self.taskbar = None;
        lucent_core::win32::desktop_icons::set_double_click_enabled(false);
        sentinel::stop();
        event_loop.exit();
    }

    fn sync_preview_actions(&mut self, i: usize) {
        let bar = &mut self.bars[i];
        let Some(target) = bar.dock.preview_target().filter(|_| bar.shown) else {
            bar.preview_checked = None;
            return;
        };
        if bar.preview_pending || bar.preview_checked.as_ref().is_some_and(|(last, at)| last == target && at.elapsed() < Duration::from_secs(1)) {
            return;
        }
        let req = preview_actions::Request { bar: bar.window.id(), target: target.clone(), action: None };
        if self.preview_actions.send(req).is_ok() {
            bar.preview_pending = true;
            bar.preview_checked = Some((target.clone(), Instant::now()));
        }
    }

    fn command(&mut self, i: usize, cmd: Option<Command>, event_loop: &ActiveEventLoop) {
        // A bar's own widget edits stay on that bar when each screen has its own.
        self.edit_bar = if self.settings.bars_per_screen && self.bars.len() > 1 { i + 1 } else { 0 };
        let Some(cmd) = cmd else { return };
        if matches!(cmd, Command::Pin { .. } | Command::Unpin(_) | Command::SaveOrder(_) | Command::PinStart { .. } | Command::UnpinStart(_) | Command::ResetAppIcon(_)) {
            self.remember();
        }
        let mut icon = None;
        match &cmd {
            Command::Quit => {
                lucent_core::diagnostics::action("dock", "menu: restore and quit");
                return self.quit(event_loop, concat!("main.rs:", line!()));
            }
            Command::AddWidgets => return self.open_picker(event_loop),
            Command::Settings => {
                // With a look per screen, a bar's Settings open on its own look.
                if self.settings.bars_per_screen && self.bars.len() > 1 {
                    self.settings_target = i + 1;
                    return self.open_settings(event_loop, Some(settings::Tab::Appearance));
                }
                return self.open_settings(event_loop, None);
            }
            Command::Launch(t) if t == widgets::act::GAMES_APP => return self.open_settings(event_loop, Some(settings::Tab::Gaming)),
            Command::Undo => return self.undo(event_loop),
            Command::TrayOrder { order, compact } => {
                let mut next = self.settings.clone();
                next.app_order = order.clone();
                // Moving a compact tray pin into the app strip must not leave a second copy.
                next.tray_pinned.retain(|name| name != compact);
                self.apply_settings(event_loop, next, true);
                self.sync_demand();
                return;
            }
            Command::Apply(new) => {
                let new = (*new.0).clone();
                // A bar resized or moved by hand: with a bar per screen, only that one.
                return self.apply_for(event_loop, self.edit_bar, new);
            }
            Command::SetSpan(instance, span) => {
                let items: Vec<widgets::Item> = self.edit_layout().iter().map(|it| if &it.instance == instance { widgets::Item { span: *span, ..it.clone() } } else { it.clone() }).collect();
                return self.apply_layout(&items);
            }
            Command::MoveWidget(inst, anchor, after) => {
                let mut items = self.edit_layout();
                let Some(from) = items.iter().position(|it| &it.instance == inst) else { return };
                let moved = items.remove(from);
                let Some(a) = items.iter().position(|it| &it.instance == anchor) else { return };
                items.insert(if *after { a + 1 } else { a }, moved);
                return self.apply_layout(&items);
            }
            Command::FloatWidget(item, at) => {
                lucent_core::diagnostics::action("dock", "widget pulled out to float");
                return self.float_widget(event_loop, i, item.clone(), *at);
            }
            Command::RemoveWidget(instance) => {
                lucent_core::diagnostics::action("dock", "menu: remove widget");
                let items: Vec<widgets::Item> = self.edit_layout().into_iter().filter(|it| &it.instance != instance).collect();
                // The other docks lose it now; this one keeps its drop melting while the slot closes.
                return self.apply_layout(&items);
            }
            Command::PickAppIcon(id) => {
                let title = lucent_core::i18n::bi(self.lang, "Changer l'icône", "Change icon");
                return self.runner.send(Act::AppIcon(self.bars[i].hwnd.0 as isize, id.clone(), title.into()));
            }
            Command::ResetAppIcon(id) => return self.runner.send(Act::AppIconReset(id.clone())),
            Command::PickFramePicture(instance) => {
                let title = i18n::ui(self.lang, "menu.framePicture").trim_end_matches('…').to_string();
                self.runner.send(Act::FrameImage(self.bars[i].hwnd.0 as isize, instance.clone(), title));
                return;
            }
            Command::FloatPicture(name) => return self.runner.send(Act::FloatCopy(name.clone())),
            Command::FloatNew => {
                let title = i18n::ui(self.lang, "menu.floatNew").trim_end_matches('…').to_string();
                self.runner.send(Act::FloatPick(self.bars[i].hwnd.0 as isize, title));
                return;
            }
            Command::SaveNote(id, text) => return self.runner.send(Act::NoteSave(id.clone(), text.clone())),
            Command::PickStartPicture => {
                let title = i18n::ui(self.lang, "startbtn.change").trim_end_matches('…').to_string();
                self.runner.send(Act::StartImage(self.bars[i].hwnd.0 as isize, title));
                return;
            }
            Command::ResetStartPicture => {
                let mut new = self.settings.clone();
                new.use_builtin_start_icon(false);
                return self.apply_settings(event_loop, new, true);
            }
            Command::PinStart { target, name, icon_key } => {
                let mut list = self.start_list.clone().unwrap_or_else(|| self.bars.first().map_or(Vec::new(), |b| b.dock.start_pin_values()));
                if !list.iter().any(|p| p.get("path").and_then(|v| v.as_str()) == Some(target)) {
                    list.push(serde_json::json!({ "name": name, "path": target, "iconKey": icon_key }));
                }
                return self.set_start_list(Some(list));
            }
            Command::UnpinStart(target) => {
                let mut list = self.start_list.clone().unwrap_or_else(|| self.bars.first().map_or(Vec::new(), |b| b.dock.start_pin_values()));
                list.retain(|p| p.get("path").and_then(|v| v.as_str()) != Some(target));
                return self.set_start_list(Some(list));
            }
            Command::Activate(hwnd) => {
                note_foreground(unsafe { GetCurrentProcessId() });
                // « Animation de fenêtre » off: Windows' own minimize / restore (no icon, no genie).
                if self.settings.macos_window_animation {
                    icon = self.bars[i].icon_of(*hwnd);
                }
            }
            Command::PreviewAction(target, action) => {
                let bar = &self.bars[i];
                if bar.dock.preview_target() == Some(target) {
                    let _ = self.preview_actions.send(preview_actions::Request {
                        bar: bar.window.id(), target: target.clone(), action: Some(*action),
                    });
                }
                return;
            }
            Command::SaveOrder(order) => {
                // Every dock shows the new order at once.
                self.settings.app_order = order.clone();
                for (k, bar) in self.bars.iter_mut().enumerate() {
                    if k != i {
                        bar.dock.settings.app_order = order.clone();
                        bar.dock.set_apps(self.apps.clone());
                        bar.redraw();
                    }
                }
            }
            _ => {}
        }
        run(cmd, icon, self.wake.clone());
        // « Épingler au dock et au menu Démarrer »: the Start pin follows the dock pin.
        if let Some(next) = self.bars.get_mut(i).and_then(|b| b.dock.pending_cmd.take()) {
            self.command(i, Some(next), event_loop);
        }
    }

    /// A Start pin's tile colour ("" removes it). The first change turns the grid into Lucent's own list.
    fn set_start_pin_color(&mut self, target: &str, color: &str) {
        let mut list = self.start_list.clone().unwrap_or_else(|| self.bars.first().map_or(Vec::new(), |b| b.dock.start_pin_values()));
        let Some(pin) = list.iter_mut().find(|p| p.get("path").and_then(|v| v.as_str()).is_some_and(|p| p.eq_ignore_ascii_case(target))) else { return };
        let Some(obj) = pin.as_object_mut() else { return };
        if ui::theme::hex(color).is_some() {
            obj.insert("color".into(), color.into());
        } else {
            obj.remove("color");
        }
        self.set_start_list(Some(list));
    }

    /// Lucent's Start pins changed: saved, and every dock's Start menu shows them.
    fn set_start_list(&mut self, list: Option<Vec<serde_json::Value>>) {
        if let Some(l) = &list {
            if let Err(e) = self.host.db().kv_set("start_pins", &serde_json::Value::Array(l.clone()).to_string()) {
                eprintln!("lucent-obsidian: start pins: {e}");
            }
        }
        self.start_list = list;
        for bar in &mut self.bars {
            bar.dock.set_start_list(self.start_list.clone());
            bar.redraw();
        }
    }

    fn on_watch(&mut self, event: watch::Event, event_loop: &ActiveEventLoop) {
        match event {
            watch::Event::Fullscreen(i, hwnd, full) => {
                let Some(bar) = self.bars.get_mut(i).filter(|b| b.hwnd.0 as isize == hwnd) else { return };
                bar.full = full;
                if full {
                    bar.dock.dismiss();
                    bar.hide();
                } else if !bar.auto_hidden {
                    bar.show();
                }
                // The title-bar genie is refused behind a fullscreen app.
                set_overlays_hidden(self.bars.iter().any(|b| b.full));
                if let Some(is) = &mut self.island {
                    // Shown over every app, fullscreen apps and games included (user's choice, 2026-12-13).
                    is.sync_visible();
                }
                // Silent over a fullscreen app (the WebView's overlay was too).
                if i == 0 && full {
                    self.toasts.dismiss_all();
                    self.reset_toasts.dismiss_all();
                }
            }
            watch::Event::AutoHide(i, effect) => {
                let Some(bar) = self.bars.get_mut(i) else { return };
                match effect {
                    AutoHideEffect::StartHide => bar.dock.set_hidden(true),
                    AutoHideEffect::FinishHide => {
                        bar.auto_hidden = true;
                        bar.hide();
                    }
                    AutoHideEffect::Reveal => {
                        bar.auto_hidden = false;
                        bar.dock.set_hidden(false);
                        if !bar.full {
                            if bar.frame_size == (0, 0) {
                                bar.upload_flat();
                            }
                            bar.show();
                        }
                    }
                }
                bar.redraw();
            }
            watch::Event::ReleaseHolds(i) => {
                let Some(bar) = self.bars.get_mut(i) else { return };
                lucent_core::win32::exit_log(&format!("lucent-obsidian: dock {i} was held open, released"));
                bar.dock.dismiss();
                bar.sync_hit(i, &self.watch);
                bar.redraw();
            }
            watch::Event::Monitors(screens) => {
                if let Some(t) = &mut self.taskbar {
                    t.screens_changed(screens);
                }
                if let Err(e) = self.sync_bars(event_loop) {
                    return self.retry_bars(event_loop, e);
                }
                // Win+P, a dual-mode monitor switching resolution / refresh rate: windows moved mid-change kept stale
                // sizes (bar half off screen, Start at the bottom, #91). Once the screens settle the bars are made again
                // (screens only: a work area moves when the bars reserve their space, which would loop).
                if screens {
                    self.rebuild_at = Some(Instant::now() + Duration::from_millis(1500));
                }
            }
            watch::Event::Tick => {
                // A lost GPU device draws nothing again: a new copy of Lucent takes over (it closes this one, taskbar first).
                if lucent_render::device_lost() && !self.restarting {
                    self.restarting = true;
                    lucent_core::win32::exit_log("lucent-obsidian: restarting with a new GPU device");
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = std::process::Command::new(exe).arg(RESTART_FLAG).spawn();
                    }
                }
                // « Visible dans les captures » is for a screenshot or a recording: it goes back to live glass by itself.
                if self.settings.capture_visible && Instant::now() >= *self.capture_off_at.get_or_insert_with(|| Instant::now() + CAPTURE_VISIBLE_FOR) {
                    let mut s = self.settings.clone();
                    s.capture_visible = false;
                    self.apply_settings(event_loop, s, true);
                }
                // After sleep the windows and their surfaces may be gone while Lucent still runs: the bars are made again.
                if self.rebuild_at.is_some_and(|t| Instant::now() >= t) {
                    self.rebuild_at = None;
                    if let Some(b) = self.bars.first_mut() {
                        self.kept_data = Some(std::mem::take(&mut b.dock.widgets.data));
                    }
                    self.bars.clear();
                    if let Err(e) = self.sync_bars(event_loop) {
                        return self.retry_bars(event_loop, e);
                    }
                }
                if let Some(t) = &mut self.taskbar {
                    t.enforce();
                }
                let now = Instant::now();
                for bar in &mut self.bars {
                    if bar.shown && bar.visible() && bar.dock.compact_if_idle(now) {
                        bar.layout(bar.base);
                    }
                }
                // A resolution change (a 4:3 game and back), sleep or a scale change lets Windows move or size the dock
                // windows by itself, after Lucent placed them, and can leave a bar on an area that is no longer its
                // screen's: placed again on its monitor's current area. Only the corner was compared before, so a window
                // Windows had sized differently stayed off screen (bar below the screen, Start cut, #91).
                let mut moved = false;
                for i in 0..self.bars.len() {
                    // Behind a game: placed again once it steps back (a window moved there can break its cursor lock).
                    if self.gaming.is_some() && !self.bars[i].shown {
                        continue;
                    }
                    let monitor = self.bars[i].monitor.clone();
                    // Its screen is gone (sleep can hand back the monitor under another handle): the bars are made again.
                    let Some((base, _)) = self.base(&monitor) else {
                        self.rebuild_at.get_or_insert_with(|| Instant::now() + Duration::from_secs(1));
                        continue;
                    };
                    let bar = &self.bars[i];
                    let actual = overlay::actual_rect(bar.hwnd);
                    let stale = base != bar.base || monitor.scale_factor() != bar.scale;
                    let off = actual.is_some_and(|r| r != bar.window_rect && Some(r) != bar.refused);
                    let bar = &mut self.bars[i];
                    if !stale && !off && bar.shown && dock_client_rect(bar.window_rect, bar.window.inner_size()) != bar.shared.window() {
                        // A display mode switch can swallow the last WM_SIZE.
                        bar.sync_client_size();
                        bar.sync_capture();
                        bar.force();
                    }
                    if stale || off {
                        let why = if stale { "its screen changed" } else { "Windows moved or sized it" };
                        lucent_core::win32::exit_log(&format!("lucent-obsidian: dock {i} placed again ({why})"));
                        let bar = &mut self.bars[i];
                        bar.layout(base);
                        bar.refused = overlay::actual_rect(bar.hwnd).filter(|r| *r != bar.window_rect);
                        moved = true;
                    }
                }
                if moved {
                    self.sync_watch();
                self.sync_media_monitor();
                    self.sync_bands();
                    self.icon_rects.clear();
                    self.sync_icon_rects();
                }
                if self.notch_over != overlay::notch_over_game() {
                    self.notch_over = !self.notch_over;
                    for p in self.pinned.iter_mut().filter(|p| p.notch && self.notch_over) {
                        p.close_notch();
                    }
                    self.sync_demand();
                }
                if self.gaming.is_some_and(|due| Instant::now() >= due) {
                    self.gaming = Some(Instant::now() + Duration::from_secs(20));
                    // Preserve active docks on other monitors and the live image layers.
                    for bar in self.bars.iter_mut().filter(|bar| !bar.shown) {
                        bar.renderer.release_transient();
                        bar.dirty = true;
                    }
                    while self.icon_cache.len() > lucent_render::ICON_LAYERS as usize {
                        self.icon_cache.pop_lru();
                    }
                    lucent_core::win32::working_set::trim_own_working_set();
                }
            }
            watch::Event::Game(on) => {
                self.set_gaming(on);
                let mut pid = 0;
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
                // Once per game, and not again for one just started from the launcher.
                if on && self.boosted.insert(pid) && self.boosted_at.is_none_or(|t| t.elapsed() > Duration::from_secs(180)) {
                    self.runner.send(Act::GameBoost);
                }
            }
            watch::Event::Video(i, on) => {
                let Some(mon) = self.bars.get(i).map(|b| b.monitor_rect) else { return };
                self.video_screens.retain(|m| *m != mon);
                if on {
                    self.video_screens.push(mon);
                }
                // Always on screen, over maximized apps and games too, except over a fullscreen video.
                for p in self.pinned.iter_mut().filter(|p| p.notch) {
                    let s = p.panel.scale;
                    let centre = (p.panel.pos.0 + (p.panel.card.0 as f64 * s / 2.0) as i32, p.panel.pos.1 + (p.panel.card.1 as f64 * s / 2.0) as i32);
                    if self.video_screens.contains(&pinned::monitor_at(centre)) {
                        p.panel.hide();
                    } else {
                        p.panel.show();
                    }
                }
            }
            watch::Event::Maximized(i, on) => {
                let Some(bar) = self.bars.get_mut(i) else { return };
                bar.dock.wide = on;
                bar.sync_capture();
                bar.redraw();
            }
        }
    }

    /// A media event for the LiveIsland, made the first time a track shows up.
    fn island_data(&mut self, event_loop: &ActiveEventLoop, topic: &str, v: serde_json::Value) {
        let has_track = v.get("available").and_then(serde_json::Value::as_bool) == Some(true) && v.get("title").and_then(serde_json::Value::as_str).is_some_and(|t| !t.is_empty());
        if self.island.is_none() && has_track && self.island_item.is_some() {
            // The first media state can come before the docks exist: placed from the primary monitor, not a dock.
            let Some(monitor) = event_loop.primary_monitor().or_else(|| event_loop.available_monitors().next()) else { return };
            let Some((work, _)) = overlay::areas(hmonitor(&monitor)) else { return };
            let pos = island::saved_pos(self.host.db().kv_get(island::KV_POS).as_deref()).unwrap_or_else(|| island::default_pos(work, monitor.scale_factor()));
            let exclude = self.panels_excluded();
            match island::Island::new(event_loop, &mut self.gpus, self.lang, pos, exclude) {
                Ok(is) => {
                    // Shown over every app; behind a game or fullscreen app in front (overlay::start_float_keeper).
                    self.island = Some(is);
                    self.apply_ambient();
                }
                Err(e) => eprintln!("lucent-obsidian: live island: {e}"),
            }
        }
        if let Some(is) = &mut self.island {
            is.apply(topic, v);
        }
    }

    /// Panels hide from screen capture only while live glass captures the desktop (it must not refract them).
    fn panels_excluded(&self) -> bool {
        self.body == Body::Live && !self.snapshot()
    }

    /// « Visible dans les captures » (or `--snapshot`): the glass refracts one still frame and stays capturable.
    fn snapshot(&self) -> bool {
        self.options.snapshot || self.settings.capture_visible
    }

    /// The docks, auto-hide and fullscreen rules for the watcher.
    fn sync_watch(&self) {
        let docks = self.bars.iter().map(|b| watch::Dock { monitor: b.monitor_rect, window: b.window_rect, rects: Vec::new(), scale: b.scale, hold: false, revealed: false, hwnd: b.hwnd.0 as isize, edge: Some(DockEdge::parse(&b.dock.settings.position)), full: b.full, auto_hidden: b.auto_hidden || b.dock.slid_away() }).collect();
        let s = &self.settings;
        // Kept on the other screens, the covered one's bar is still a rest at the edge away.
        let keep_others = s.keep_other_screens && s.dock_all_monitors;
        let rules = watch::Rules { auto_hide: s.auto_hide_dock, hide_on_fullscreen: s.hide_on_fullscreen, hide_on_maximized: s.hide_on_maximized, game_mode: s.game_mode, edge: DockEdge::parse(&s.position), desktop_only: s.desktop_only, fullscreen_reveal: keep_others, keep_others, adaptive_keep_stretched: s.adaptive_keep_stretched, adaptive_split_stretch: s.adaptive_split_stretch };
        self.watch.set_docks(docks, rules);
    }

    fn island_event(&mut self, event: WindowEvent) {
        let Some(is) = self.island.as_mut() else { return };
        if !matches!(event, WindowEvent::RedrawRequested) {
            if is.window_event(&event) {
                // Right-click: the media widget goes back on the dock.
                self.island = None;
                let _ = self.host.db().kv_set(KV_ISLAND, "");
                if let Some(item) = self.island_item.take() {
                    self.dock_widget_back(item);
                }
            }
            if matches!(event, WindowEvent::Moved(_)) {
                self.update_lures();
            }
            return;
        }
        let Some(bar) = self.bars.first() else { return };
        // Like the floating widgets: live liquid glass only on a liquid-glass theme, else the blurred cover.
        // The player stays opaque (blurred cover, Liner band tucked under it): no live glass.
        let live = false;
        is.panel.set_live(live.then(|| island::LABEL.to_string()));
        is.panel.opacity = if is.panel.ambient.is_some() && !live { 0.0 } else { 1.0 };
        // The mixer the bar already read (the poller sends only changes).
        let mixer = bar.dock.widgets.data.get("mixer").clone();
        if !mixer.is_null() {
            is.data.apply("mixer", mixer);
        }
        let style = panel::Style { settings: &self.settings, theme: &bar.dock.theme, size: &bar.dock.size, lang: self.lang };
        let frame = is.draw(&style);
        for a in frame.acts {
            self.runner.send(a);
        }
        for (key, src) in frame.pictures {
            match self.picture_cache.get(&key) {
                Some((mips, uv)) => is.panel.set_picture(&key, mips, *uv),
                None => {
                    if self.requested.insert(key.clone()) {
                        let _ = self.pictures.send((key, src));
                    }
                }
            }
        }
        if frame.moving {
            is.panel.redraw();
        }
        self.island_wake = frame.wake.map(|w| Instant::now() + Duration::from_secs_f32(w));
    }

/// The widget picker, centred on the main dock's monitor; a second « Add Widgets… » brings it back to the front.
    fn open_picker(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(p) = &self.picker {
            overlay::set_focusable(p.panel.hwnd, true);
            return;
        }
        let Some(bar) = self.bars.first() else { return };
        let Some((work, _)) = overlay::areas(hmonitor(&bar.monitor)) else { return };
        // The stored layout, modules turned off included: the picker writes it back whole.
        self.picker_bar = self.edit_bar;
        let items = self.edit_stored_layout();
        let (scale, exclude) = (bar.scale, self.panels_excluded());
        match picker::Picker::new(event_loop, &mut self.gpus, work, scale, items, self.lang, exclude) {
            Ok(p) => self.picker = Some(p),
            Err(e) => eprintln!("lucent-obsidian: widget picker: {e}"),
        }
    }

    fn dock_ambiance_enabled(&self, media: &serde_json::Value) -> bool {
        self.settings.music_ambiance && matches!(widgets::data::text(media, "status"), "Playing" | "Changing")
    }

    /// Which dock (`0..bars.len()`) should animate `soundWave` and `musicAmbiance` for `source_app`:
    /// visible window's monitor first, else minimized window's monitor, else secondary monitor (for background players).
    fn media_target_bar(&self, source_app: &str) -> Option<usize> {
        if !self.settings.per_monitor_media || self.bars.len() <= 1 || source_app.is_empty() {
            return None;
        }
        let rects: Vec<RECT> = self.bars.iter().map(|b| b.monitor_rect).collect();
        pick_media_bar(source_app, &self.apps, &rects, |hwnd| monitor_rect_of(HWND(hwnd as *mut _)))
    }

    fn sync_media_monitor(&mut self) {
        let source = self.bars.first().map(|b| widgets::data::text(b.dock.widgets.data.get("media:state"), "sourceApp").to_string()).unwrap_or_default();
        let target = self.media_target_bar(&source);
        let mut changed = false;
        for (i, bar) in self.bars.iter_mut().enumerate() {
            let active = target.is_none_or(|t| t == i);
            if bar.dock.media_active != active {
                bar.dock.media_active = active;
                bar.redraw();
                changed = true;
            }
        }
        if changed {
            self.apply_ambient();
        }
    }

    /// Ask for the new cover and keep the old colors until the next decode.
    fn sync_ambient(&mut self) {
        let Some(bar) = self.bars.first() else { return };
        let m = bar.dock.widgets.data.get("media:state");
        let thumb = widgets::data::text(m, "thumbnail");
        let dock_wanted = self.dock_ambiance_enabled(m);
        // The floating player always wants it (its glass takes the cover's colours), playing or paused.
        if !(dock_wanted || self.island.is_some()) {
            self.ambient_key.clear();
            self.ambient_cover_due = None;
            self.ambiance = Default::default();
            self.apply_ambient();
            return;
        }
        if thumb.is_empty() {
            self.ambient_key.clear();
            if self.ambiance.current.is_some() {
                self.ambient_cover_due.get_or_insert(Instant::now() + Duration::from_secs(2));
            }
        } else {
            self.ambient_cover_due = None;
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            thumb.hash(&mut h);
            let key = format!("ambient:{:x}", h.finish());
            if key != self.ambient_key {
                self.ambient_key = key.clone();
                let _ = self.pictures.send((key, thumb.to_string()));
            }
        }
        if (dock_wanted && self.ambiance.current.is_some()) != bar.dock.ambient.is_some() {
            self.apply_ambient();
        }
    }

    fn apply_ambient(&mut self) {
        let cover = self.ambiance.current.as_ref();
        // The docks only while « Ambiance Musique » plays; the island whenever there is a cover.
        let enabled = self.bars.first().is_some_and(|b| self.dock_ambiance_enabled(b.dock.widgets.data.get("media:state")));
        let dock_cover = cover.filter(|_| enabled);
        let mut dock_changed = false;
        for bar in &mut self.bars {
            let bar_cover = dock_cover.filter(|_| bar.dock.media_active);
            let bar_pal = bar_cover.map(|cover| cover.palette);
            if bar_cover.is_none() && bar.dock.ambient.is_none() {
                continue;
            }
            bar.dock.ambient = bar_pal;
            bar.cover = bar_cover.map(|cover| cover.backdrop.clone());
            if !bar.live() && (bar.dock.has_music_backdrop() || bar_cover.is_none()) {
                bar.upload_flat();
            }
            bar.dock.widgets.data.apply("ambient:palette", serde_json::json!(bar_pal));
            bar.force();
            dock_changed = true;
        }
        if let Some(is) = &mut self.island {
            is.apply("ambient:palette", serde_json::json!(cover.map(|cover| cover.palette)));
        }
        if dock_changed {
            for p in &self.pinned {
                p.panel.redraw();
            }
        }
    }

    /// A widget dropped off the bar at `at` (CSS px in dock `i`): it leaves the layout and floats there.
    fn float_widget(&mut self, event_loop: &ActiveEventLoop, i: usize, item: widgets::Item, at: (f32, f32)) {
        let Some(bar) = self.bars.get(i) else { return };
        let r = bar.to_screen([at.0, at.1, 0.0, 0.0]);
        let pos = (r[0] as i32, r[1] as i32);
        // Let go in the top centre of a screen: it hangs as the dynamic notch (the media player too).
        let zone = pinned::in_notch_zone(pos, pinned::monitor_at(pos), bar.scale);
        let items: Vec<widgets::Item> = self.edit_layout().into_iter().filter(|it| it.instance != item.instance).collect();
        self.apply_layout(&items);
        if item.widget == "media" && !zone {
            let db = self.host.db();
            let _ = db.kv_set(KV_ISLAND, &widgets::layout_json(std::slice::from_ref(&item)));
            let _ = db.kv_set(island::KV_POS, &serde_json::json!({ "x": pos.0, "y": pos.1 }).to_string());
            self.island_item = Some(item);
            self.island = None;
            let state = self.bars.first().map(|b| b.dock.widgets.data.get("media:state").clone()).unwrap_or_default();
            self.island_data(event_loop, "media:state", state);
        } else {
            let n = self.pinned.len();
            self.open_pinned(event_loop, &pinned::Saved { item, pos, notch: false, desk: false, pages: Vec::new(), locked: false });
            if zone && self.pinned.len() > n {
                self.hang_notch(event_loop, n);
            }
            self.save_pinned();
        }
        self.sync_demand();
    }

    /// A floating widget closed: it goes back to the end of the bar (its drop falls in).
    fn dock_widget_back(&mut self, item: widgets::Item) {
        let mut items = self.edit_layout();
        if !items.iter().any(|it| it.instance == item.instance) {
            // Where it was let go: in front of the widget under the card, else at the end.
            let before = self.bars.iter().find_map(|b| b.dock.drop_before());
            match before.and_then(|i| items.iter().position(|it| it.instance == i)) {
                Some(at) => items.insert(at, item),
                None => items.push(item),
            }
        }
        self.apply_layout(&items);
        self.update_lures();
        self.sync_demand();
    }

    /// Each dock reaches for a floating card carried near it (the liquid neck before it drops back in).
    fn update_lures(&mut self) {
        for bar in &mut self.bars {
            let s = bar.scale as f32;
            let (l, t) = (bar.window_rect.left as f32, bar.window_rect.top as f32);
            let lure = self.pinned.iter().map(|p| &p.panel).chain(self.island.as_ref().map(|is| &is.panel)).map(|p| {
                let ps = p.scale as f32;
                [(p.pos.0 as f32 - l) / s, (p.pos.1 as f32 - t) / s, p.card.0 * ps / s, p.card.1 * ps / s]
            }).find(|r| {
                let pill = bar.dock.pill();
                let cx = r[0] + r[2] / 2.0;
                cx >= pill[0] - 40.0 && cx <= pill[0] + pill[2] + 40.0 && (r[1] + r[3] / 2.0 - (pill[1] + pill[3] / 2.0)).abs() < dock::DROP_REACH
            });
            if lure != bar.dock.lure {
                bar.dock.lure = lure;
                bar.force();
            }
        }
    }

    /// The centre of this floating card lies on a shown dock capsule (24 px of slack above and below).
    fn over_dock(&self, p: &panel::Panel) -> bool {
        let s = p.scale as f32;
        let c = (p.pos.0 as f32 + p.card.0 * s / 2.0, p.pos.1 as f32 + p.card.1 * s / 2.0);
        self.bars.iter().filter(|b| b.visible()).any(|b| {
            let r = b.to_screen(b.dock.pill());
            let pad = 24.0 * b.scale as f32;
            c.0 >= r[0] && c.0 <= r[0] + r[2] && c.1 >= r[1] - pad && c.1 <= r[1] + r[3] + pad
        })
    }

    /// A widget dragged off the bar: it floats now and its window rides the still-held button (Windows' move loop).
    fn tear_off(&mut self, event_loop: &ActiveEventLoop, i: usize, cmd: Command) {
        let count = self.pinned.len();
        self.command(i, Some(cmd), event_loop);
        if self.pinned.len() > count {
            if let Some(p) = self.pinned.last() {
                overlay::drag_keeping_clip(&p.panel.window);
            }
        }
        if let Some(bar) = self.bars.get_mut(i) {
            bar.sync_hit(i, &self.watch);
            bar.redraw();
        }
    }

    fn open_pinned(&mut self, event_loop: &ActiveEventLoop, saved: &pinned::Saved) {
        let Some(size) = self.bars.first().map(|b| b.dock.size) else { return };
        let exclude = self.panels_excluded();
        match pinned::Pinned::new(event_loop, &mut self.gpus, saved, &size, self.lang, exclude) {
            Ok(p) => self.pinned.push(p),
            Err(e) => eprintln!("lucent-obsidian: pinned widget {}: {e}", saved.item.widget),
        }
    }

    /// « Encoche dynamique » on: a notch exists (the media player when no widget was dropped there); off: it goes.
    fn sync_notch(&mut self, event_loop: &ActiveEventLoop) {
        let has = self.pinned.iter().any(|p| p.notch);
        if self.settings.dynamic_notch && !has {
            use windows::Win32::Foundation::POINT;
            use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
            let mon = overlay::areas(unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) }).map(|(_, m)| m);
            let pos = mon.map_or((0, 0), |m| ((m.left + m.right) / 2, m.top));
            let item = widgets::Item { instance: pinned::NOTCH_MEDIA.into(), widget: "media".into(), span: widgets::Span::Two };
            self.open_pinned(event_loop, &pinned::Saved { item, pos, notch: true, desk: false, pages: vec![pinned::hub()], locked: false });
        } else if !self.settings.dynamic_notch {
            while let Some(k) = self.pinned.iter().position(|p| p.notch) {
                let p = self.pinned.remove(k);
                self.dock_back_all(&p);
            }
        }
        self.save_pinned();
        self.sync_demand();
    }

    /// Every widget of a closed card (all its notch pages) back on the dock; the setting's own media card just goes.
    fn dock_back_all(&mut self, p: &pinned::Pinned) {
        for item in p.items().into_iter().filter(|it| !pinned::built_in(&it.instance)) {
            self.dock_widget_back(item);
        }
    }

    /// Card `k` let go in the top centre: it hangs as the notch, or, a notch already there, joins it as a page (the
    /// arrows switch them); the setting follows.
    fn hang_notch(&mut self, event_loop: &ActiveEventLoop, k: usize) {
        let Some(size) = self.bars.first().map(|b| b.dock.size) else { return };
        if let Some(j) = self.pinned.iter().position(|p| p.notch).filter(|&j| j != k) {
            let p = self.pinned.remove(k);
            let j = if j > k { j - 1 } else { j };
            for item in p.items() {
                self.pinned[j].add_page(item, true);
            }
        } else {
            self.pinned[k].set_notch(true, &size);
            self.pinned[k].add_page(pinned::hub(), false);
        }
        if !self.settings.dynamic_notch {
            let mut s = self.settings.clone();
            s.dynamic_notch = true;
            self.apply_settings(event_loop, s, true);
        }
        self.save_pinned();
        self.sync_demand();
    }

    fn save_pinned(&self) {
        let list: Vec<pinned::Saved> = self.pinned.iter().map(|p| p.saved()).collect();
        if let Err(e) = self.host.db().kv_set(pinned::KV, &pinned::to_json(&list)) {
            eprintln!("lucent-obsidian: pinned widgets not saved: {e}");
        }
    }

    fn pinned_event(&mut self, event_loop: &ActiveEventLoop, k: usize, event: WindowEvent) {
        let redraw = matches!(event, WindowEvent::RedrawRequested);
        match &event {
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event: key, .. } if key.state == ElementState::Pressed => return self.pinned[k].key(key_in(key, self.mods)),
            _ => {}
        }
        if let pinned::Out::Close = self.pinned[k].event(&event) {
            // A card with several pages: only the page on screen goes back.
            if let Some(item) = self.pinned[k].take_page() {
                self.save_pinned();
                if !pinned::built_in(&item.instance) {
                    self.dock_widget_back(item);
                }
                return self.sync_demand();
            }
            let p = self.pinned.remove(k);
            self.save_pinned();
            if p.desk {
                // Removed from the desktop: the menu switches it off.
                return self.sync_demand();
            }
            if pinned::built_in(&p.item.instance) {
                return;
            }
            return self.dock_widget_back(p.item);
        }
        if matches!(event, WindowEvent::Moved(_)) {
            self.update_lures();
        }
        if !redraw {
            return;
        }
        let Some(bar) = self.bars.first() else { return };
        // Floating widgets look like the bar: its music colours, and live liquid glass when the bar has it.
        // The notch too: the bar's colour (and its glass), not a fixed black.
        let notch = self.pinned[k].notch;
        let theme = bar.dock.music_theme().unwrap_or_else(|| bar.dock.theme.clone());
        let live = matches!(bar.dock.theme.id.as_str(), "liquid-glass" | "matte-glass");
        let pin = &mut self.pinned[k];
        pin.cover = if notch { None } else { bar.dock.backdrop_thumb() };
        pin.panel.ambient = bar.dock.ambient;
        // The music widget stays opaque off the bar, no glass behind it (the notch is the bar's glass).
        // Over a game, no capture of the screen behind it: that would cost the game frames.
        let live = live && (notch || pin.item.widget != "media") && self.gaming.is_none();
        pin.panel.set_live(live.then(|| format!("pinned-{}", pin.item.instance)));
        let style = panel::Style { settings: &self.settings, theme: &theme, size: &bar.dock.size, lang: self.lang };
        let frame = self.pinned[k].draw(&style, &bar.dock.widgets.data);
        let p = &mut self.pinned[k];
        // The notch's Settings button.
        let mut settings = false;
        for a in frame.acts {
            if matches!(a, Act::LucentSettings) {
                settings = true;
            } else {
                self.runner.send(a);
            }
        }
        for key in frame.icons {
            match self.icon_cache.get(&key) {
                Some(mips) => p.panel.set_icon(&key, mips),
                None => {
                    if self.requested.insert(key.clone()) {
                        let _ = self.icons.send(key);
                    }
                }
            }
        }
        for (key, src) in frame.pictures {
            match self.picture_cache.get(&key) {
                Some((mips, uv)) => p.panel.set_picture(&key, mips, *uv),
                None => {
                    if self.requested.insert(key.clone()) {
                        let _ = self.pictures.send((key, src));
                    }
                }
            }
        }
        if frame.moving {
            p.panel.redraw();
        }
        p.wake = frame.wake.map(|w| Instant::now() + Duration::from_secs_f32(w));
        if settings {
            self.open_settings(event_loop, None);
        }
    }

    fn open_floater(&mut self, event_loop: &ActiveEventLoop, saved: &floating::Saved) {
        match floating::Floater::new(event_loop, &mut self.gpus, saved, self.lang) {
            Ok(f) => self.floaters.push(f),
            Err(e) => eprintln!("lucent-obsidian: floating picture {}: {e}", saved.name),
        }
    }

    fn save_floaters(&self) {
        let list: Vec<floating::Saved> = self.floaters.iter().map(|f| f.saved()).collect();
        if let Err(e) = self.host.db().kv_set("floating_pictures", &floating::to_json(&list)) {
            eprintln!("lucent-obsidian: floating pictures not saved: {e}");
        }
    }

    fn floater_event(&mut self, k: usize, event: WindowEvent) {
        let redraw = matches!(event, WindowEvent::RedrawRequested);
        match self.floaters[k].event(&event) {
            floating::Out::Changed => self.save_floaters(),
            floating::Out::Close => {
                // Its copy in widget_media goes with it (an Image widget keeps its own file).
                let f = self.floaters.remove(k);
                media::delete(&f.name);
                return self.save_floaters();
            }
            floating::Out::None => {}
        }
        if redraw {
            let Some(bar) = self.bars.first() else { return };
            let style = panel::Style { settings: &self.settings, theme: &bar.dock.theme, size: &bar.dock.size, lang: self.lang };
            self.floaters[k].draw(&style, &bar.dock.widgets.data);
        }
    }

    fn picker_event(&mut self, event: WindowEvent) {
        let Some(p) = self.picker.as_mut() else { return };
        match &event {
            WindowEvent::CloseRequested => {
                self.picker = None;
                return;
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::RedrawRequested => {}
            WindowEvent::KeyboardInput { event: k, .. } => {
                let key = (k.state == ElementState::Pressed).then(|| key_in(k, self.mods)).flatten();
                p.window_event(&event, key);
                return;
            }
            _ => {
                p.window_event(&event, None);
                return;
            }
        }
        let Some(bar) = self.bars.first() else { return };
        let style = panel::Style { settings: &self.settings, theme: &bar.dock.theme, size: &bar.dock.size, lang: self.lang };
        let out = p.draw(&style, &bar.dock.widgets.data, &self.settings.disabled_modules);
        if out.frame.moving {
            p.panel.redraw();
        }
        for a in out.frame.acts {
            self.runner.send(a);
        }
        // The previews' app icons and covers: from the caches the docks fill, else decoded for both.
        for key in out.frame.icons {
            match self.icon_cache.get(&key) {
                Some(mips) => p.panel.set_icon(&key, mips),
                None => {
                    if self.requested.insert(key.clone()) {
                        let _ = self.icons.send(key);
                    }
                }
            }
        }
        for (key, src) in out.frame.pictures {
            match self.picture_cache.get(&key) {
                Some((mips, uv)) => p.panel.set_picture(&key, mips, *uv),
                None => {
                    if self.requested.insert(key.clone()) {
                        let _ = self.pictures.send((key, src));
                    }
                }
            }
        }
        if let Some(items) = out.layout {
            self.edit_bar = self.picker_bar;
            self.apply_layout(&items);
        }
        if out.close {
            self.picker = None;
        }
    }

    /// Settings, centred on the main dock's monitor; opened again, it comes to the front (on `tab` if given).
    fn open_settings(&mut self, event_loop: &ActiveEventLoop, tab: Option<settings::Tab>) {
        self.open_settings_row(event_loop, tab, None);
    }

    /// The same, landing on a known row of the table (`settings::setup_row`).
    fn open_settings_row(&mut self, event_loop: &ActiveEventLoop, tab: Option<settings::Tab>, row: Option<usize>) {
        if let Some(p) = &mut self.settings_panel {
            match row {
                Some(i) => p.show_row(i),
                None => p.show_tab(tab),
            }
            if !p.on_widgets_tab() {
                self.close_tray_preview();
            }
            return;
        }
        let Some(bar) = self.bars.first() else { return };
        let Some((work, _)) = overlay::areas(hmonitor(&bar.monitor)) else { return };
        let secrets = lucent_core::storage::secrets::names(self.host.db());
        // Settings is never excluded from capture nor backed by a live capture of the desktop: dwm.exe crashed (udwm.dll
        // access violation, the whole screen froze) as it opened with that big excluded window over a duplicated output.
        let scale = bar.scale;
        let tab = tab.or_else(|| row.and_then(settings::row_tab)).unwrap_or(settings::Tab::General);
        match settings::SettingsPanel::new(event_loop, &mut self.gpus, work, scale, self.lang, self.settings.settings_always_on_top, secrets, tab) {
            Ok(mut p) => {
                if let Some(i) = row {
                    p.show_row(i);
                }
                self.settings_panel = Some(p);
            }
            Err(e) => eprintln!("lucent-obsidian: settings: {e}"),
        }
    }

    /// Open (or keep open) the real Hidden Icons flyout on the dock so the user sees icon size changes live.
    fn open_tray_preview(&mut self) {
        let mut order: Vec<usize> = Vec::with_capacity(self.bars.len());
        if self.settings_target > 0 && self.settings_target <= self.bars.len() {
            order.push(self.settings_target - 1);
        }
        for i in 0..self.bars.len() {
            if !order.contains(&i) {
                order.push(i);
            }
        }
        for i in order {
            // Never over a fullscreen app or a game on that screen.
            if self.bars[i].full {
                continue;
            }
            let (found, opened_now, acts) = self.bars[i].dock.widgets.ensure_widget_open("hidden-tray");
            if !found {
                continue;
            }
            for a in acts {
                self.runner.send(a);
            }
            let was_preview = self.tray_preview;
            self.tray_preview = true;
            let bar = &mut self.bars[i];
            if bar.auto_hidden {
                bar.auto_hidden = false;
                bar.dock.set_hidden(false);
                bar.show();
            }
            if opened_now || !was_preview {
                overlay::show_no_activate(bar.hwnd);
                bar.sync_hit(i, &self.watch);
                bar.redraw();
                self.sync_demand();
            }
            return;
        }
    }

    /// Close the live Hidden Icons preview flyout when leaving Widgets or closing Settings.
    fn close_tray_preview(&mut self) {
        if !self.tray_preview {
            return;
        }
        self.tray_preview = false;
        let mut changed = false;
        for (i, bar) in self.bars.iter_mut().enumerate() {
            if bar.dock.widgets.open_widget_id() == Some("hidden-tray") && bar.dock.widgets.close() {
                bar.sync_hit(i, &self.watch);
                bar.redraw();
                changed = true;
            }
        }
        if changed {
            self.sync_demand();
        }
    }

    fn settings_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        let Some(p) = self.settings_panel.as_mut() else { return };
        match &event {
            WindowEvent::CloseRequested => {
                self.settings_panel = None;
                self.close_tray_preview();
                return;
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::RedrawRequested => {}
            WindowEvent::KeyboardInput { event: k, .. } => {
                let key = (k.state == ElementState::Pressed).then(|| key_in(k, self.mods)).flatten();
                p.window_event(&event, key);
                return;
            }
            _ => {
                p.window_event(&event, None);
                return;
            }
        }
        if !self.settings.bars_per_screen || self.settings_target > self.bars.len() {
            self.settings_target = 0;
        }
        p.set_screens(self.bars.len(), self.settings_target);
        let Some(bar) = self.bars.first() else { return };
        // Editing one screen's bar: its own settings are shown and changed.
        let edited = match self.settings_target {
            0 => self.settings.clone(),
            n => {
                let mut e = self.settings.clone();
                if let Some(own) = self.bars[n - 1].monitor.name().and_then(|m| self.screen_settings.get(&m)) {
                    copy_look(&mut e, own);
                }
                e
            }
        };
        let style = panel::Style { settings: &edited, theme: &bar.dock.theme, size: &bar.dock.size, lang: self.lang };
        let out = p.draw(&style, &bar.dock.widgets.data);
        let on_widgets = p.on_widgets_tab();
        // Its Lucide icons: rasterized once by the icon thread, shared through the cache.
        for key in &out.frame.icons {
            match self.icon_cache.get(key) {
                Some(mips) => p.panel.set_icon(key, mips),
                None => {
                    if self.requested.insert(key.clone()) {
                        let _ = self.icons.send(key.clone());
                    }
                }
            }
        }
        for a in out.frame.acts {
            self.runner.send(a);
        }
        let tray_size_changed = out.changed.as_ref().is_some_and(|s| s.tray_icon_size != edited.tray_icon_size);
        if let Some(s) = out.changed {
            self.apply_for(event_loop, self.settings_target, s);
        }
        if tray_size_changed {
            self.open_tray_preview();
        }
        for cmd in out.cmds {
            self.settings_do(event_loop, cmd);
        }
        if out.close {
            self.settings_panel = None;
            self.close_tray_preview();
        } else if !on_widgets {
            self.close_tray_preview();
        }
    }

    fn settings_do(&mut self, event_loop: &ActiveEventLoop, cmd: settings::Do) {
        match cmd {
            settings::Do::Target(n) => {
                self.settings_target = n;
                if let Some(p) = &mut self.settings_panel {
                    p.panel.redraw();
                }
            }
            settings::Do::Picker => {
                // From Settings, the picker edits the bar picked there.
                self.edit_bar = self.settings_target;
                self.open_picker(event_loop)
            }
            settings::Do::Wizard => {
                self.settings_panel = None;
                self.close_tray_preview();
                self.open_wizard(event_loop);
            }
            settings::Do::RestoreTaskbar => {
                // « Restaurer la barre des tâches maintenant »: back at once, and kept until changed in Settings.
                self.taskbar = None;
                let mut s = self.settings.clone();
                s.taskbar_mode = "native".into();
                self.apply_settings(event_loop, s, true);
                if let Err(e) = self.sync_bars(event_loop) {
                    self.error = Some(e);
                    self.quit(event_loop, concat!("main.rs:", line!()));
                }
            }
            settings::Do::Quit => self.quit(event_loop, concat!("main.rs:", line!())),
            settings::Do::Install(path) => {
                // The installer starts from `main` once the taskbar is back and the mutex is released.
                lucent_core::win32::exit_log(&format!("lucent-obsidian: update, installing {}", path.display()));
                self.install = Some(path);
                self.quit(event_loop, concat!("main.rs:", line!()));
            }
            settings::Do::ResetHistory => self.automations.reset_history(),
            settings::Do::Test(rule) => {
                let Some(bar) = self.bars.first() else { return };
                let playing = widgets::data::text(bar.dock.widgets.data.get("media:state"), "status") == "Playing";
                if let Some((t, line)) = automations::test(rule, &self.settings, self.lang, playing, chrono::Local::now()) {
                    self.toast(event_loop, t);
                    if let Some(p) = &mut self.settings_panel {
                        p.note_test(rule, line);
                    }
                }
            }
            settings::Do::Layout(items) => self.apply_layout(&items),
            settings::Do::PreviewTray => self.open_tray_preview(),
            settings::Do::ExportLayout(hwnd) => {
                // Run the Win32 IFileSaveDialog off the winit event loop so the UI stays responsive.
                let proxy = self.proxy.clone();
                let title = lucent_core::i18n::bi(self.lang, "Exporter la disposition Lucent", "Export Lucent layout").to_string();
                let _ = std::thread::Builder::new().name("lucent-export-dialog".into()).spawn(move || {
                    match overlay::pick_save(hwnd, &title, "lucent-layout.json") {
                        Ok(Some(path)) => {
                            let _ = proxy.send_event(UserEvent::PortableExport(path));
                        }
                        Ok(None) => {}
                        Err(err) => lucent_core::win32::exit_log(&format!("lucent-obsidian: export dialog failed: {err}")),
                    }
                });
            }
            settings::Do::ImportLayout(hwnd) => {
                // Run the Win32 IFileOpenDialog off the winit event loop so the UI stays responsive.
                let proxy = self.proxy.clone();
                let title = lucent_core::i18n::bi(self.lang, "Importer une disposition Lucent", "Import Lucent layout").to_string();
                let _ = std::thread::Builder::new().name("lucent-import-dialog".into()).spawn(move || {
                    match overlay::pick_json(hwnd, &title) {
                        Ok(Some(path)) => {
                            let _ = proxy.send_event(UserEvent::PortableImport(path));
                        }
                        Ok(None) => {}
                        Err(err) => lucent_core::win32::exit_log(&format!("lucent-obsidian: import dialog failed: {err}")),
                    }
                });
            }
        }
    }

    /// New settings from Settings (`save`: written shortly, a slider drag is one write) or from a widget (saved
    /// already): every dock, panel and service follows at once, nothing restarts.
    fn apply_settings(&mut self, event_loop: &ActiveEventLoop, new: Settings, save: bool) {
        if save {
            self.remember();
        }
        let old = std::mem::replace(&mut self.settings, new.clone());
        if new.app_order != old.app_order {
            self.sync_tray_entries();
        }
        if new.capture_visible != old.capture_visible {
            self.capture_off_at = new.capture_visible.then(|| Instant::now() + CAPTURE_VISIBLE_FOR);
        }
        if new.desktop_double_click_icons != old.desktop_double_click_icons {
            lucent_core::win32::desktop_icons::set_double_click_enabled(new.desktop_double_click_icons);
        }
        if new.app_attention_flash != old.app_attention_flash {
            if let Some(hook) = &self.attention {
                hook.set_enabled(new.app_attention_flash);
            }
        }
        if new.launch_at_login != old.launch_at_login {
            set_autostart(new.launch_at_login);
        }
        if new.music_ambiance != old.music_ambiance {
            self.sync_ambient();
        }
        if new.dynamic_notch != old.dynamic_notch {
            self.sync_notch(event_loop);
        }
        // The diagnostics trail: whitelisted values, other keys by name only.
        lucent_core::diagnostics::settings_saved(&old, &new);
        // A command-line override (--theme, --frost, --lang) lasts until Settings changes that setting.
        if new.theme != old.theme {
            self.options.theme = None;
        }
        if new.glass_frost_level != old.glass_frost_level {
            self.options.frost = None;
        }
        if new.language != old.language {
            self.options.lang = None;
        }
        if save {
            self.settings_save = Some(Instant::now() + Duration::from_millis(250));
        }
        self.host.set_settings(new.clone());

        let lang = Lang::parse(&new.language);
        if lang != self.lang || new.font != old.font {
            self.lang = lang;
            lucent_render::set_font(&new.font);
            for bar in &mut self.bars {
                bar.renderer.set_locale(lang.code());
            }
            if let Some(is) = &mut self.island {
                is.panel.set_locale(lang);
            }
            // The picker's names and search are in the old language: it opens again in the new one.
            self.picker = None;
            if let Some(p) = &mut self.settings_panel {
                p.set_locale(lang);
            }
            if let Some(w) = &mut self.wizard {
                w.panel.set_locale(lang);
            }
            for p in &mut self.pinned {
                p.panel.set_locale(lang);
            }
            if let Some(w) = &mut self.switcher {
                w.panel.set_locale(lang);
            }
        }
        if new.start_button_image_path != old.start_button_image_path {
            self.media = new.start_button_image_path.as_deref().and_then(start_media);
            self.media_due = self.media.as_ref().filter(|m| m.frames.len() > 1).map(|m| Instant::now() + m.frames[0].1);
            for bar in &mut self.bars {
                bar.dock.media = self.media.clone();
                bar.dock.media_frame = 0;
                if let Some(m) = &self.media {
                    bar.renderer.set_media(m.w, m.h, &m.frames[0].0);
                }
            }
        }
        if new.disabled_modules != old.disabled_modules {
            self.layout = widgets::layout(self.host.db().kv_get("layout").as_deref(), &new.disabled_modules);
        }

        let body = if self.options.test_pill { Body::Pure } else { shared_body(&new, &self.screen_settings, dxgi_capture::live_supported()) };
        let gpu_changed = new.gpu_preference != old.gpu_preference;
        // No live glass on Windows' software renderer (`create_bar` turns it off): any setting changed brought it back,
        // and the processor drew every frame of it (#160).
        let body = if body == Body::Live && !gpu_changed && self.software() { Body::Solid } else { body };
        let style_changed = new.theme != old.theme;
        let hdr_changed = new.hdr_glass != old.hdr_glass;
        let rebuild = body != self.body || gpu_changed || hdr_changed || new.capture_visible != old.capture_visible || new.dock_all_monitors != old.dock_all_monitors || new.glass_all_monitors != old.glass_all_monitors;
        // « Visible dans les captures » / « Mode clair » with the same docks: switch the glass in place. Rebuilding the
        // windows flashed the bar and dropped the open Start menu.
        let same_docks = new.dock_all_monitors == old.dock_all_monitors && new.glass_all_monitors == old.glass_all_monitors && !hdr_changed;
        let swappable = |b: Body| matches!(b, Body::Live | Body::Solid);
        let rebuild = rebuild && (gpu_changed || hdr_changed || !(same_docks && swappable(body) && swappable(self.body) && !self.bars.is_empty()));
        if !rebuild && (body != self.body || new.capture_visible != old.capture_visible) {
            self.swap_glass(body);
        }
        if rebuild {
            // Live glass on / off, snapshot mode, the monitors with a dock: new windows and a new capture.
            if body != Body::Live && self.capture_started {
                graphics::configure(None, false, false, false);
            }
            self.body = body;
            // A Start menu switch (« Visible dans les captures », « Mode clair ») rebuilds the docks: its menu opens
            // again on the new one instead of vanishing under the click.
            let menus: Vec<usize> = (0..self.bars.len()).filter(|&i| self.bars[i].dock.widgets.menu_open()).collect();
            let data = self.bars.first_mut().map(|b| std::mem::take(&mut b.dock.widgets.data));
            if gpu_changed {
                // The docks are rebuilt on the processor just picked: the old devices and the genie overlay on them go
                // first, so the new ones are built on the chosen adapter.
                self.gpus.clear();
                self.genie_installed = false;
            }
            self.bars.clear();
            if let Err(e) = self.sync_bars(event_loop) {
                self.error = Some(e);
                return self.quit(event_loop, concat!("main.rs:", line!()));
            }
            self.seed_bars(data);
            for i in menus {
                if let Some(bar) = self.bars.get_mut(i) {
                    bar.dock.toggle_start();
                    bar.sync_hit(i, &self.watch);
                    bar.redraw();
                }
            }
        } else {
            let apps = new.apps_max != old.apps_max || new.app_order != old.app_order || new.apps_scope != old.apps_scope;
            let n_bars = self.bars.len();
            for i in 0..self.bars.len() {
                let own = self.settings_for(&self.bars[i].monitor);
                let bar = &mut self.bars[i];
                // A screen with its own look may need another body (a matte theme over live glass).
                let shared = if i > 0 && self.body == Body::Live && !new.glass_all_monitors { Body::Solid } else { self.body };
                let was = bar.body;
                bar.body = own_body(shared, &own);
                // The main bar left (or came back to) live glass on its own: its capture follows.
                if i == 0 && was != bar.body && self.body == Body::Live && self.capture_started {
                    let extras = n_bars > 1 && new.glass_all_monitors;
                    graphics::configure(Some(bar.hwnd.0 as isize), bar.body == Body::Live, self.options.snapshot || new.capture_visible, extras);
                }
                bar.dock.apply_settings(own, lang);
                if new.disabled_modules != old.disabled_modules || new.bars_per_screen != old.bars_per_screen {
                    let l = self.layout_of(&self.bars[i].monitor);
                    self.bars[i].dock.reload_layout(l);
                }
                let bar = &mut self.bars[i];
                let load = if apps { bar.dock.set_apps(self.apps.clone()) } else { Vec::new() };
                let base = bar.base;
                bar.layout(base);
                // Just turned to live glass: its picture is still the old theme's flat one until the capture answers.
                if !bar.live() || was != bar.body {
                    bar.upload_flat();
                }
                for key in load {
                    self.want_icon(i, key);
                }
            }
            // With a bar per screen, a screen's own edge may have moved: the watcher always hears it.
            if style_changed || new.bars_per_screen || (new.auto_hide_dock, new.hide_on_fullscreen, new.hide_on_maximized, new.game_mode, new.keep_other_screens, new.desktop_only, &new.position, new.adaptive_keep_stretched, new.adaptive_split_stretch) != (old.auto_hide_dock, old.hide_on_fullscreen, old.hide_on_maximized, old.game_mode, old.keep_other_screens, old.desktop_only, &old.position, old.adaptive_keep_stretched, old.adaptive_split_stretch) {
                // A dock slid away while auto-hide goes off comes back now (desktop-only: the watcher decides).
                if !new.auto_hide_dock && !new.desktop_only {
                    for bar in self.bars.iter_mut().filter(|b| b.auto_hidden) {
                        bar.auto_hidden = false;
                        bar.dock.set_hidden(false);
                        if !bar.full {
                            if bar.frame_size == (0, 0) {
                                bar.upload_flat();
                            }
                            bar.show();
                        }
                    }
                }
                self.sync_watch();
                // The watcher never hides a dock whose place it does not know.
                for (i, bar) in self.bars.iter_mut().enumerate() {
                    bar.sync_hit(i, &self.watch);
                }
            }
            if new.per_monitor_media != old.per_monitor_media {
                self.sync_media_monitor();
            }
            self.sync_bands();
        }
        if new.admin_keys != old.admin_keys {
            if !new.admin_keys {
                self.sync_keys(); // the helper stops before its file goes
            }
            self.set_admin_keys(new.admin_keys, false);
        }
        if (new.win_key_menu, new.alt_tab) != (old.win_key_menu, old.alt_tab) {
            self.sync_keys();
            if !new.alt_tab {
                self.switcher = None;
            }
        }
        if new.eco_mode != old.eco_mode {
            lucent_core::win32::os::set_eco_setting(new.eco_mode || self.software());
        }
        if new.search_hotkey != old.search_hotkey {
            lucent_core::win32::sentinel::set_search_hotkey(new.search_hotkey);
        }
        if (&new.window_animation_style, &new.window_animation_speed, new.macos_window_animation) != (&old.window_animation_style, &old.window_animation_speed, old.macos_window_animation) {
            genie::set_style(&new.window_animation_style, &new.window_animation_speed);
            genie::set_title_bar_hook(new.macos_window_animation);
        }
        // Only while this run manages the taskbar (`--hide-taskbar`): given back, then taken in the new mode.
        if new.taskbar_mode != old.taskbar_mode && self.options.hide_taskbar {
            self.taskbar = None;
            self.taskbar = shell::TaskbarGuard::arm(&new.taskbar_mode);
            if let Some(t) = &mut self.taskbar {
                t.apply();
            }
            if let Err(e) = self.sync_bars(event_loop) {
                self.error = Some(e);
                return self.quit(event_loop, concat!("main.rs:", line!()));
            }
        }
        if !same(&new.providers, &old.providers) || !same(&new.prayer, &old.prayer) || new.simulation != old.simulation {
            self.runner.send(Act::RefreshAll);
        }
        if !same(&new.prayer, &old.prayer) {
            self.prayer_alerts(event_loop);
        }
        if !same(&new.automations, &old.automations) {
            self.calendar_alerts(event_loop, None);
        }
        if let Some(p) = &self.picker {
            p.panel.redraw();
        }
        if let Some(p) = &mut self.settings_panel {
            p.panel.set_topmost(new.settings_always_on_top);
            p.panel.redraw();
        }
        if let Some(w) = &self.wizard {
            w.panel.redraw();
        }
    }

    /// The Setup Wizard, centred on the main dock's monitor.
    fn open_wizard(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(w) = &self.wizard {
            return overlay::set_focusable(w.panel.hwnd, true);
        }
        let Some(bar) = self.bars.first() else { return };
        let Some((work, _)) = overlay::areas(hmonitor(&bar.monitor)) else { return };
        let (scale, exclude) = (bar.scale, self.panels_excluded());
        match wizard::Wizard::new(event_loop, &mut self.gpus, work, scale, self.lang, exclude) {
            Ok(w) => self.wizard = Some(w),
            Err(e) => eprintln!("lucent-obsidian: setup wizard: {e}"),
        }
    }

    fn wizard_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        let Some(w) = self.wizard.as_mut() else { return };
        match &event {
            WindowEvent::CloseRequested => {
                self.wizard = None;
                return;
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::RedrawRequested => {}
            WindowEvent::KeyboardInput { event: k, .. } => {
                let key = (k.state == ElementState::Pressed).then(|| key_in(k, self.mods)).flatten();
                w.window_event(&event, key);
                return;
            }
            _ => {
                w.window_event(&event, None);
                return;
            }
        }
        let Some(bar) = self.bars.first() else { return };
        let style = panel::Style { settings: &self.settings, theme: &bar.dock.theme, size: &bar.dock.size, lang: self.lang };
        let out = w.draw(&style, &bar.dock.widgets.data);
        if out.frame.moving {
            w.panel.redraw();
        }
        for a in out.frame.acts {
            self.runner.send(a);
        }
        if let Some(s) = out.changed {
            self.apply_for(event_loop, 0, s);
        }
        if let Some(items) = out.layout {
            self.apply_layout(&items);
        }
        if out.close {
            self.wizard = None;
        }
    }

    /// The settings as they are, to lucent.db; a setting still overridden from the command line keeps its stored value.
    fn save_settings(&mut self) {
        self.settings_save = None;
        let mut s = self.settings.clone();
        let stored = Settings::load(self.host.db());
        if self.options.theme.is_some() {
            s.theme = stored.theme.clone();
        }
        if self.options.frost.is_some() {
            s.glass_frost_level = stored.glass_frost_level;
        }
        if self.options.lang.is_some() {
            s.language = stored.language.clone();
        }
        if let Err(e) = s.save(self.host.db()) {
            eprintln!("lucent-obsidian: settings: {e}");
        }
    }

    /// Profiles: save the current setup, switch to another one (written back, then applied live: settings, widgets,
    /// dock and Start pins, Start folders), rename or delete. The docks get the new list as `profiles`.
    fn profile(&mut self, op: widgets::act::ProfileOp, event_loop: &ActiveEventLoop) {
        use lucent_core::storage::profiles::{self, Profiles};
        use widgets::act::ProfileOp;
        // Settings are saved 250 ms after a change: write them now so the snapshot has them.
        if let Err(e) = self.settings.save(self.host.db()) {
            eprintln!("lucent-obsidian: settings: {e}");
        }
        let mut ps = Profiles::load(self.host.db());
        let mut switched = false;
        match op {
            ProfileOp::New => {
                let base = lucent_core::i18n::bi(self.lang, "Profil", "Profile");
                let name = ps.free_name(base);
                ps.upsert(profiles::snapshot(self.host.db(), &name));
                ps.active = Some(name);
            }
            ProfileOp::Switch(name) => {
                let Some(target) = ps.list.iter().find(|p| p.name == name).cloned() else { return };
                // What changed since the last switch stays in the profile being left.
                if let Some(a) = ps.active.clone() {
                    ps.upsert(profiles::snapshot(self.host.db(), &a));
                }
                if let Err(e) = profiles::restore(self.host.db(), &target) {
                    eprintln!("lucent-obsidian: profile: {e}");
                    return;
                }
                ps.active = Some(name);
                switched = true;
            }
            ProfileOp::Delete(name) => ps.remove(&name),
            ProfileOp::Rename(old, new) => {
                ps.rename(&old, &new);
            }
        }
        if let Err(e) = ps.save(self.host.db()) {
            eprintln!("lucent-obsidian: profiles: {e}");
        }
        if switched {
            let db = self.host.db();
            let new = Settings::load(db);
            let items = widgets::layout(db.kv_get("layout").as_deref(), &[]);
            let start: Option<Vec<serde_json::Value>> = db.kv_get("start_pins").and_then(|j| serde_json::from_str(&j).ok());
            apps_enum::load_pins(db);
            self.apply_settings(event_loop, new, false);
            self.edit_bar = 0;
            self.apply_layout(&items);
            self.set_start_list(start);
            for k in profiles::NOTE_KEYS {
                self.runner.send(Act::LoadNote(k.into()));
            }
            for bar in &mut self.bars {
                bar.force();
            }
        }
        self.runner.send(Act::LoadProfiles);
    }

    /// Save a layout from the picker and show it on every dock at once (no restart).
    fn apply_layout(&mut self, items: &[widgets::Item]) {
        self.remember();
        // Widgets that join the bar drop into it (the melt in reverse).
        let before = self.edit_layout();
        let added: Vec<String> = items.iter().filter(|it| !before.iter().any(|o| o.instance == it.instance)).map(|it| it.instance.clone()).collect();
        // A module turned off in Settings that was just added (found by the gallery's search) is on again.
        let stored = widgets::layout(self.host.db().kv_get("layout").as_deref(), &[]);
        let on_again = |m: &String| items.iter().any(|it| it.widget == *m && !stored.iter().any(|o| o.instance == it.instance));
        if self.settings.disabled_modules.iter().any(on_again) {
            self.settings.disabled_modules.retain(|m| !on_again(m));
            self.save_settings();
        }
        let json = widgets::layout_json(items);
        // One screen's own layout, or the shared one.
        let key = self.edit_bar.checked_sub(1).and_then(|n| self.bars.get(n)).and_then(|b| self.layout_key(&b.monitor)).unwrap_or_else(|| "layout".into());
        if let Err(e) = self.host.db().kv_set(&key, &json) {
            eprintln!("lucent-obsidian: layout: {e}");
        }
        if key == "layout" {
            for k in self.bars.iter().filter_map(|b| self.layout_key(&b.monitor)) {
                let Some(j) = self.host.db().kv_get(&k) else { continue };
                let mut own = widgets::layout(Some(&j), &[]);
                follow_layout(&mut own, &stored, items);
                let _ = self.host.db().kv_set(&k, &widgets::layout_json(&own));
            }
            self.layout = widgets::layout(Some(&json), &self.settings.disabled_modules);
        }
        // An open picker follows changes made on the dock (a widget removed there), or its next add brought them back.
        if self.picker.is_some() && self.picker_bar == self.edit_bar {
            let stored = self.edit_stored_layout();
            if let Some(p) = &mut self.picker {
                p.set_items(stored);
            }
        }
        let layouts: Vec<Vec<widgets::Item>> = self.bars.iter().map(|b| self.layout_of(&b.monitor)).collect();
        for (bar, l) in self.bars.iter_mut().zip(layouts) {
            bar.dock.reload_layout(l);
            if let [one] = added.as_slice() {
                bar.dock.widget_added(one);
            }
            bar.sync_capture();
            bar.force();
        }
    }

    /// Where toasts stack: on the main dock's capsule, away from its screen edge.
    fn toast_anchor(&self) -> Option<toast::Anchor> {
        let bar = self.bars.first()?;
        let p = bar.to_screen(bar.dock.pill());
        let mid = (bar.monitor_rect.top + bar.monitor_rect.bottom) as f32 / 2.0;
        let up = p[1] + p[3] / 2.0 > mid;
        Some(toast::Anchor { center_x: (p[0] + p[2] / 2.0) as i32, edge_y: if up { p[1] } else { p[1] + p[3] } as i32, up, scale: bar.scale })
    }

    /// Show a toast. Under « Ne pas déranger » only system ones; none over a fullscreen app.
    fn toast(&mut self, event_loop: &ActiveEventLoop, t: toast::Toast) {
        let Some(bar) = self.bars.first() else { return };
        if self.gaming.is_some() || bar.full || (bar.dock.settings.do_not_disturb && !t.is_system()) {
            return;
        }
        let Some(anchor) = self.toast_anchor() else { return };
        let exclude = self.panels_excluded();
        if let Err(e) = self.toasts.push(event_loop, &mut self.gpus, t, anchor, self.lang, exclude) {
            eprintln!("lucent-obsidian: toast: {e}");
        }
    }

    fn reset_anchor(&self) -> Option<toast::Anchor> {
        let bar = self.bars.first()?;
        let (work, _) = self.base(&bar.monitor)?;
        let scale = bar.scale;
        let center_x = work.right - ((toast::W * 0.5 + 16.0) as f64 * scale).round() as i32;
        let mut edge_y = work.bottom;
        let pill = bar.to_screen(bar.dock.pill());
        if pill[0] + pill[2] > center_x as f32 - toast::W * scale as f32 / 2.0
            && pill[1] + pill[3] > work.bottom as f32 - 120.0 * scale as f32 {
            edge_y = edge_y.min(pill[1] as i32);
        }
        Some(toast::Anchor { center_x, edge_y, up: true, scale })
    }

    fn show_reset(&mut self, event_loop: &ActiveEventLoop) {
        let Some(t) = self.automations.take_reset(&self.settings, self.lang) else { return };
        if self.settings.do_not_disturb || self.gaming.is_some() || self.bars.first().is_none_or(|b| b.full) { return; }
        let Some(anchor) = self.reset_anchor() else { return };
        let exclude = self.panels_excluded();
        match self.reset_toasts.push(event_loop, &mut self.gpus, t, anchor, self.lang, exclude) {
            Ok(()) if self.settings.automations.ai_reset.sound => {
                lucent_core::win32::notify::chime();
            }
            Ok(()) => {}
            Err(e) => eprintln!("lucent-obsidian: quota notification: {e}"),
        }
    }

    fn toast_event(&mut self, id: WindowId, event: WindowEvent) {
        let stack = if self.reset_toasts.owns(id) { &mut self.reset_toasts } else { &mut self.toasts };
        if !matches!(event, WindowEvent::RedrawRequested) {
            stack.window_event(id, &event);
            return;
        }
        let Some(bar) = self.bars.first() else { return };
        let style = panel::Style { settings: &self.settings, theme: &bar.dock.theme, size: &bar.dock.size, lang: self.lang };
        let frame = stack.draw(id, &style);
        for a in frame.acts {
            self.runner.send(a);
        }
        if frame.moving {
            stack.redraw(id);
        }
    }

    /// `--demo-toasts`: one of each look, in the real strings; four, so the oldest leaves (three at most). The last
    /// one lasts 45 s: time to check that hovering it holds it.
    fn demo_toasts(&mut self, event_loop: &ActiveEventLoop) {
        use lucent_core::i18n::{ui, ui_fill};
        use toast::{Toast, ToastAction};
        let l = self.lang;
        let renewal = Toast {
            action_label: Some(ui(l, "toast.renewal.keep").into()),
            action: Some(ToastAction::Dismiss),
            secondary_label: Some(ui(l, "toast.renewal.cancel").into()),
            secondary_action: Some(ToastAction::Dismiss),
            ..Toast::new("demo-renewal", "renewal", ui_fill(l, "toast.renewal.title", &[("title", "Netflix"), ("day", ui(l, "fmt.tomorrow"))]), Some(ui(l, "toast.renewal.prompt").into()))
        };
        for t in [
            Toast::new("demo-usb", "success", ui(l, "usb.safe"), Some("KINGSTON (E:)".into())).lasting(6000),
            Toast::new("demo-prayer", "prayer", ui_fill(l, "prayer.toast.now", &[("name", ui(l, "prayer.maghrib")), ("time", "17:20")]), Some("Paris".into())).lasting(9000),
            renewal.lasting(12_000),
            Toast::new("demo-failed", "warning", ui_fill(l, "sysmenu.failed", &[("action", "volume")]), Some("no audio device".into())).lasting(45_000),
        ] {
            self.toast(event_loop, t);
        }
    }

    /// Events that end in a toast: failures, eject results, prayer times, AI quotas, calendar rules, revenue.
    fn automate(&mut self, event_loop: &ActiveEventLoop, topic: &str, v: &serde_json::Value) {
        let Some(bar) = self.bars.first() else { return };
        if let Some(t) = automations::from_event(topic, v, bar.dock.widgets.data.get("usb"), self.lang) {
            return self.toast(event_loop, t);
        }
        // Music starting inside a meeting's window pauses it too (the dock's media state is applied after this).
        if topic == "media:state" {
            if let Some(t) = self.automations.track(v, self.settings.automations.track_toast) {
                self.toast(event_loop, t);
            }
            let Some(bar) = self.bars.first() else { return };
            let was = widgets::data::text(bar.dock.widgets.data.get("media:state"), "status") == "Playing";
            if !was && widgets::data::text(v, "status") == "Playing" {
                self.calendar_alerts(event_loop, None);
            }
            return;
        }
        let Some(id) = automations::provider_of(topic, v) else { return };
        self.automations.observe_reset(id, v, &self.settings, self.lang, chrono::Utc::now().timestamp_millis());
        // The dock has the data now (it is applied after this): read it from the event.
        let data = v.get("data").cloned().unwrap_or_default();
        match id {
            "prayer" => {
                self.prayer_due = None;
                return self.prayer_alerts_from(event_loop, data);
            }
            "calendar" => return self.calendar_alerts(event_loop, Some(data)),
            _ if data.is_null() => return,
            _ => {}
        }
        let settings = bar.dock.settings.clone();
        let now = chrono::Local::now();
        let revenue = self.automations.revenue(id, &data, &settings, self.lang, now.timestamp_millis());
        for t in self.automations.ai(id, &data, &settings, self.lang, now).into_iter().chain(revenue) {
            self.toast(event_loop, t);
        }
    }

    /// The pre-meeting pause and renewal reminders on the calendar feed (`data`, else the dock's copy), and a wake-up
    /// for the next event entering a window.
    fn calendar_alerts(&mut self, event_loop: &ActiveEventLoop, data: Option<serde_json::Value>) {
        let Some(bar) = self.bars.first() else { return };
        let data = data.unwrap_or_else(|| bar.dock.widgets.data.provider("calendar").get("data").cloned().unwrap_or_default());
        let playing = widgets::data::text(bar.dock.widgets.data.get("media:state"), "status") == "Playing";
        let settings = bar.dock.settings.clone();
        let now = chrono::Local::now();
        let out = self.automations.calendar(&data, &settings, self.lang, playing, now);
        self.calendar_due = out.next.and_then(|n| (n - now).to_std().ok()).map(|d| Instant::now() + d);
        if out.pause {
            self.runner.send(Act::Media(lucent_core::win32::media_smtc::MediaCommand::Pause));
        }
        for t in out.toasts {
            self.toast(event_loop, t);
        }
    }

    fn prayer_alerts(&mut self, event_loop: &ActiveEventLoop) {
        let Some(bar) = self.bars.first() else { return };
        let data = bar.dock.widgets.data.provider("prayer").get("data").cloned().unwrap_or_default();
        self.prayer_alerts_from(event_loop, data);
    }

    /// Prayer alerts due now, and a wake-up for the next one (no timer while none is set).
    fn prayer_alerts_from(&mut self, event_loop: &ActiveEventLoop, data: serde_json::Value) {
        let Some(bar) = self.bars.first() else { return };
        let settings = bar.dock.settings.clone();
        let full = bar.full;
        let now = chrono::Local::now();
        let (toasts, next) = self.automations.prayer(&data, &settings, self.lang, now);
        self.prayer_due = next.and_then(|n| (n - now).to_std().ok()).map(|d| Instant::now() + d);
        for (t, adhan) in toasts {
            // PrayerScheduler: the Windows notification and the chime stay silent under « Ne pas déranger ».
            if !settings.do_not_disturb && self.gaming.is_none() && !full {
                if settings.prayer.native_toasts {
                    lucent_core::win32::notify::toast(&t.title, t.subtitle.as_deref().unwrap_or_default());
                }
                if settings.prayer.chime && adhan {
                    lucent_core::win32::notify::chime();
                }
            }
            self.toast(event_loop, t);
        }
    }

    /// Any usable monitor can finish startup. Never replace Explorer on a failed
    /// present, a hidden window, or while the bar is still outside its monitor.
    fn on_first_show(&mut self, index: usize, event_loop: &ActiveEventLoop) {
        let Some(t) = self.taskbar.as_mut().filter(|t| !t.applied()) else { return };
        let Some(bar) = self.bars.get(index) else { return };
        if !bar.shown || !bar.visible() || bar.dirty
            || !pill_on_monitor(bar.to_screen(bar.dock.screen_pill()), bar.monitor_rect) {
            return;
        }
        t.apply();
        if let Err(e) = self.sync_bars(event_loop) {
            self.error = Some(e);
            return self.quit(event_loop, concat!("main.rs:", line!()));
        }
        self.offer_admin_keys_update(event_loop);
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        // Re-points the Run value at this exe on every start (a moved build keeps launching).
        static AUTOSTART: std::sync::Once = std::sync::Once::new();
        AUTOSTART.call_once(|| set_autostart(self.settings.launch_at_login));
        static UPDATES: std::sync::Once = std::sync::Once::new();
        UPDATES.call_once(|| {
            self.rt.spawn(update::watch(self.host.clone()));
            // Live notification-area icons; its window exists only while the taskbar is replaced.
            lucent_core::win32::tray_host::start(self.host.clone());
        });
        if !self.bars.is_empty() {
            return;
        }
        if let Err(err) = self.sync_bars(event_loop) {
            self.error = Some(err);
            self.quit(event_loop, concat!("main.rs:", line!()));
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Frame(label) => {
                if let Some(p) = self.pinned.iter_mut().find(|p| p.panel.live.as_deref() == Some(label.as_str())) {
                    p.panel.on_frame();
                    return;
                }
                if label == SETTINGS_GLASS {
                    if let Some(p) = &mut self.settings_panel {
                        p.panel.on_frame();
                    }
                    return;
                }
                if label == island::LABEL {
                    if let Some(is) = &mut self.island {
                        is.panel.on_frame();
                    }
                    return;
                }
                let Some(i) = self.bars.iter().position(|b| b.label == label) else { return };
                self.bars[i].on_frame();
            }
            UserEvent::Cursor(i, x, y) => {
                let Some(bar) = self.bars.get_mut(i) else { return };
                bar.cursor = (x, y);
                let p = bar.cursor_local();
                bar.dock.pointer_move(p);
                if let Some(cmd) = bar.dock.tear_off() {
                    return self.tear_off(event_loop, i, cmd);
                }
                let bar = &mut self.bars[i];
                bar.window.set_cursor(if bar.dock.resize_cursor() { winit::window::CursorIcon::EwResize } else { winit::window::CursorIcon::Default });
                bar.sync_hit(i, &self.watch);
                bar.redraw();
            }
            UserEvent::PreviewActions { bar, target, actions, result } => {
                if let Some(i) = self.bar_of(bar) {
                    let bar = &mut self.bars[i];
                    if let Some(ok) = result {
                        bar.preview_checked = None;
                        self.sync_preview_actions(i);
                        if !ok {
                            let title = i18n::ui(self.lang, "preview.actionUnavailable");
                            self.toast(event_loop, toast::Toast::new("preview-action", "warning", title, None));
                        }
                    } else {
                        bar.preview_pending = false;
                        if bar.dock.set_preview_controls(&target, actions) {
                            bar.redraw();
                        }
                    }
                }
            }
            UserEvent::Dismiss(i) => {
                let on_widgets = self.settings_panel.as_ref().is_some_and(|p| p.on_widgets_tab());
                let in_settings = self.settings_panel.as_ref().zip(overlay::cursor()).is_some_and(|(p, (x, y))| {
                    let r = p.panel.card_screen();
                    x >= r.left && x < r.right && y >= r.top && y < r.bottom
                });
                let Some(bar) = self.bars.get_mut(i) else { return };
                if (self.tray_preview || on_widgets) && bar.dock.widgets.open_widget_id() == Some("hidden-tray") && in_settings && !key_down(VK_ESCAPE.0) {
                    overlay::show_no_activate(bar.hwnd);
                    return;
                }
                if self.tray_preview && bar.dock.widgets.open_widget_id() == Some("hidden-tray") {
                    self.tray_preview = false;
                }
                if bar.dock.dismiss() {
                    bar.sync_hit(i, &self.watch);
                    bar.redraw();
                }
            }
            UserEvent::Apps(list, attention) => {
                self.apps = list;
                self.sync_media_monitor();
                if dock::tray_pins::enabled(&self.settings.app_order) {
                    self.sync_tray_entries();
                }
                self.flashing_apps = attention;
                for bar in &mut self.bars {
                    bar.dock.set_attention_apps(self.flashing_apps.clone());
                    for key in bar.dock.set_apps(self.apps.clone()) {
                        match self.icon_cache.get(&key) {
                            Some(mips) => {
                                let layer = bar.dock.icons.assign(&key);
                                bar.renderer.set_icon(layer, mips);
                            }
                            None => {
                                if self.requested.insert(key.clone()) {
                                    let _ = self.icons.send(key);
                                }
                            }
                        }
                    }
                    // The first list sizes the pill: a live dock still waiting for its first frame needs that rect.
                    bar.sync_capture();
                    bar.redraw();
                }
            }
            UserEvent::Icon(key, mips) => {
                self.requested.remove(&key);
                if let Some(mips) = mips {
                    for bar in self.bars.iter_mut().filter(|b| b.dock.icons.wants(&key)) {
                        let layer = bar.dock.icons.assign(&key);
                        bar.renderer.set_icon(layer, &mips);
                        bar.force();
                    }
                    if let Some(s) = self.switcher.as_mut().filter(|p| p.panel.icons.wants(&key)) {
                        s.panel.set_icon(&key, &mips);
                        s.panel.redraw();
                    }
                    if let Some(p) = self.picker.as_mut().filter(|p| p.panel.icons.wants(&key)) {
                        p.panel.set_icon(&key, &mips);
                        p.panel.redraw();
                    }
                    for p in self.pinned.iter_mut().filter(|p| p.panel.icons.wants(&key)) {
                        p.panel.set_icon(&key, &mips);
                        p.panel.redraw();
                    }
                    if let Some(p) = self.settings_panel.as_mut().filter(|p| p.panel.icons.wants(&key)) {
                        p.panel.set_icon(&key, &mips);
                        p.panel.redraw();
                    }
                    self.icon_cache.put(key, mips);
                }
            }
            UserEvent::Picture(key, pic) => {
                self.requested.remove(&key);
                if let Some((mips, uv)) = pic {
                    if key.starts_with("island-") {
                        if let Some(is) = &mut self.island {
                            is.panel.set_picture(&key, &mips, uv);
                            is.panel.redraw();
                        }
                        // The media card's large player (the notch's) shows the same cover.
                        for p in self.pinned.iter_mut().filter(|p| p.item.widget == "media" || p.notch) {
                            p.panel.set_picture(&key, &mips, uv);
                            p.panel.redraw();
                        }
                        return;
                    }
                    for bar in self.bars.iter_mut().filter(|b| b.dock.pictures.layers.wants(&key)) {
                        let layer = bar.dock.pictures.assign(&key, uv);
                        bar.renderer.set_picture(layer, &mips);
                        bar.force();
                    }
                    if let Some(p) = self.picker.as_mut().filter(|p| p.panel.pictures.layers.wants(&key)) {
                        p.panel.set_picture(&key, &mips, uv);
                        p.panel.redraw();
                    }
                    for p in self.pinned.iter_mut().filter(|p| p.panel.pictures.layers.wants(&key)) {
                        p.panel.set_picture(&key, &mips, uv);
                        p.panel.redraw();
                    }
                    self.picture_cache.put(key, (mips, uv));
                }
            }
            UserEvent::PictureFrames(key, frames) => {
                let due = Instant::now() + frames[0].1;
                self.anims.insert(key, (frames, 0, due));
            }
            UserEvent::Shell(shell::Event::Quit) => self.quit(event_loop, concat!("main.rs:", line!())),
            UserEvent::Shell(shell::Event::Resumed) => {
                self.rebuild_at = Some(Instant::now() + Duration::from_secs(2));
                if let Some(t) = &mut self.taskbar {
                    t.screens_changed(true);
                }
            }
            UserEvent::Shell(shell::Event::TaskbarRecreated) => {
                if let Some(t) = &self.taskbar {
                    t.explorer_restarted();
                }
            }
            UserEvent::Shell(shell::Event::SessionReturned) => {
                // The screens as after waking up, and the taskbar and the reserved bands as after an Explorer restart.
                self.rebuild_at = Some(Instant::now() + Duration::from_secs(2));
                if let Some(t) = &mut self.taskbar {
                    t.explorer_restarted();
                    t.screens_changed(true);
                }
            }
            UserEvent::Shell(shell::Event::Foreground) => {
                switcher::note_foreground();
                self.watch.poke();
            }
            UserEvent::Shell(shell::Event::SearchHotkey) => self.on_search_hotkey(),
            UserEvent::Shell(shell::Event::DevicesChanged) => self.poller.refresh_if_wanted(widgets::Need::Usb),
            UserEvent::Shell(shell::Event::BrightnessChanged) => self.poller.refresh_if_wanted(widgets::Need::Brightness),
            UserEvent::Shell(shell::Event::WindowState) => {
                self.watch.poke();
            }
            UserEvent::Watch(e) => self.on_watch(e, event_loop),
            UserEvent::Data(topic, v) if topic == "settings" => {
                // A widget changed a setting (Focus, prayer bells, the Start picture), already saved. Only the keys
                // widgets write are taken: the rest may carry command-line overrides (--theme, --frost) or a Settings
                // change not written yet.
                if let Ok(w) = serde_json::from_value::<Settings>(v) {
                    let mut s = self.settings.clone();
                    s.do_not_disturb = w.do_not_disturb;
                    s.prayer.alerts = w.prayer.alerts;
                    s.prayer.reminder_minutes = w.prayer.reminder_minutes;
                    s.start_button_image_path = w.start_button_image_path;
                    if s.start_button_image_path.is_some() {
                        s.start_button_windows_logo = false;
                    }
                    // The Start menu's switches (`Act::Flag`).
                    s.clear_mode = w.clear_mode;
                    s.music_ambiance = w.music_ambiance;
                    s.glass_bulge = w.glass_bulge;
                    s.capture_visible = w.capture_visible;
                    // Search answers (`Act::Tweak`): dock settings said in words.
                    s.size = w.size;
                    s.dock_radius = w.dock_radius;
                    s.accent = w.accent;
                    s.theme = w.theme;
                    s.glass_frost_level = w.glass_frost_level;
                    s.glass_refraction = w.glass_refraction;
                    s.auto_hide_dock = w.auto_hide_dock;
                    s.sound_wave = w.sound_wave;
                    s.show_lyrics = w.show_lyrics;
                    s.app_icons = w.app_icons;
                    s.game_mode = w.game_mode;
                    s.tray_pinned = w.tray_pinned;
                    s.widget_options = w.widget_options;
                    self.all_looks_follow(&s);
                    self.apply_settings(event_loop, s, false);
                }
            }
            UserEvent::Data(topic, v) if topic == "toast" => match serde_json::from_value::<toast::Toast>(v) {
                Ok(t) => self.toast(event_loop, t),
                Err(e) => eprintln!("lucent-obsidian: toast: {e}"),
            },
            UserEvent::Data(topic, v) if topic == "update:install" => {
                if let Some(path) = v.as_str() {
                    lucent_core::win32::exit_log(&format!("lucent-obsidian: update, installing {path}"));
                    self.install = Some(std::path::PathBuf::from(path));
                    self.quit(event_loop, concat!("main.rs:", line!()));
                }
            }
            UserEvent::Data(topic, v) if topic == "admin:keys" => {
                let (on, failed) = (widgets::data::flag(&v, "on"), v.get("error").and_then(|e| e.as_str()));
                match failed {
                    None if on == self.settings.admin_keys => {
                        // The same keys, another helper: started again.
                        win_key::set_enabled(None, false, false, false, false);
                        self.sync_keys();
                    }
                    Some(e) if on => {
                        eprintln!("lucent-obsidian: administrator key helper: {e}");
                        // Refused: the switch goes back, with nothing to undo. A refused update keeps it, and is offered again.
                        if !widgets::data::flag(&v, "update") {
                            self.settings.admin_keys = false;
                            self.save_settings();
                            if let Some(p) = &self.settings_panel {
                                p.panel.redraw();
                            }
                        }
                        self.toast(event_loop, toast::Toast::new("admin-keys", "warning", i18n::ui(self.lang, "settings.adminKeysFailed"), None));
                    }
                    _ => {}
                }
            }
            UserEvent::Data(topic, _) if topic == "admin:update" => self.set_admin_keys(true, true),
            UserEvent::Data(topic, _) if topic == "open:games" => self.open_settings(event_loop, Some(settings::Tab::Gaming)),
            UserEvent::Data(topic, v) if topic == "open:setup" => {
                if let Some(id) = v.as_str() {
                    let row = settings::setup_row(id);
                    self.open_settings_row(event_loop, None, row);
                }
            }
            UserEvent::Data(topic, v) if topic == "game:boosted" => {
                self.boosted_at = Some(Instant::now());
                // Never over the game: a new topmost window throws an exclusive fullscreen game back to the desktop.
                if self.gaming.is_none() {
                    let size = widgets::format::gb(self.lang, v.as_f64().unwrap_or(0.0) / (1u64 << 30) as f64);
                    let (title, line) = (lucent_core::i18n::bi(self.lang, "Mode gaming optimisé", "Gaming mode optimized"), lucent_core::i18n::bi(self.lang, "Mémoire libérée : {size}", "Memory freed: {size}").replace("{size}", &size));
                    self.toast(event_loop, toast::Toast::new("game-boost", "success", title, Some(line)));
                }
            }
            UserEvent::Data(topic, _) if topic == "shelf:dragged" => {
                for bar in &mut self.bars {
                    bar.dock.widgets.input.pointer_up(Button::Left, (-1.0, -1.0));
                    bar.redraw();
                }
            }
            UserEvent::PortableExport(path) => {
                match lucent_core::storage::portable::export_to_file(self.host.db(), &path) {
                    Ok(_) => {
                        let title = lucent_core::i18n::bi(self.lang, "Disposition exportée", "Layout exported");
                        self.toast(event_loop, toast::Toast::new("portable-export", "success", title, Some(path.display().to_string())));
                    }
                    Err(err) => {
                        let title = lucent_core::i18n::bi(self.lang, "Échec de l'export", "Export failed");
                        self.toast(event_loop, toast::Toast::new("portable-export", "warning", title, Some(err)));
                    }
                }
            }
            UserEvent::PortableImport(path) => {
                let backup_dir = lucent_core::storage::db::data_dir();
                match lucent_core::storage::portable::import_from_file(self.host.db(), &path, Some(&backup_dir)) {
                    Ok(report) => {
                        // Reload every setting, per-screen layout, pin list, and Start note live without restart.
                        let db = self.host.db();
                        self.screen_settings = db.kv_get("screen_settings").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
                        let new_settings = Settings::load(db);
                        let shared_layout = widgets::layout(db.kv_get("layout").as_deref(), &new_settings.disabled_modules);
                        let start: Option<Vec<serde_json::Value>> = db.kv_get("start_pins").and_then(|j| serde_json::from_str(&j).ok());
                        apps_enum::load_pins(db);
                        self.edit_bar = 0;
                        self.layout = shared_layout;
                        self.apply_settings(event_loop, new_settings, false);
                        let layouts: Vec<Vec<widgets::Item>> = self.bars.iter().map(|b| self.layout_of(&b.monitor)).collect();
                        for (bar, l) in self.bars.iter_mut().zip(layouts) {
                            bar.dock.reload_layout(l);
                            bar.sync_capture();
                            bar.force();
                        }
                        self.set_start_list(start);
                        for k in lucent_core::storage::profiles::NOTE_KEYS {
                            self.runner.send(Act::LoadNote(k.into()));
                        }
                        let title = lucent_core::i18n::bi(self.lang, "Disposition importée", "Layout imported");
                        let sub = if report.skipped_missing_paths.is_empty() {
                            Some(path.display().to_string())
                        } else {
                            let n = report.skipped_missing_paths.len();
                            Some(lucent_core::i18n::bi(self.lang, "Éléments absents de ce PC ignorés : {n}", "Items missing on this PC left out: {n}").replace("{n}", &n.to_string()))
                        };
                        self.toast(event_loop, toast::Toast::new("portable-import", "success", title, sub));
                    }
                    Err(err) => {
                        let title = lucent_core::i18n::bi(self.lang, "Échec de l'import", "Import failed");
                        self.toast(event_loop, toast::Toast::new("portable-import", "warning", title, Some(err)));
                    }
                }
            }
            UserEvent::Data(topic, v) if topic == "widget:add" => {
                // From the search: the picker's « + », at the end of the dock in the widget's default size.
                let Some(d) = v.as_str().and_then(picker::def) else { return };
                let mut items = self.edit_layout();
                let instance = format!("{}-{:x}", d.id, chrono::Utc::now().timestamp_millis());
                let item = widgets::Item { instance, widget: d.id.into(), span: picker::span_of(picker::default_span(d)) };
                if d.id == "apps" { items.insert(0, item) } else { items.push(item) }
                self.apply_layout(&items);
            }
            UserEvent::Data(topic, v) if topic == "desk:toggle" => {
                // The desktop widgets menu: remove this widget's desktop card, or put one on the main screen's right side.
                let Some(id) = v.as_str().filter(|id| pinned::DESK.contains(id)) else { return };
                if let Some(k) = self.pinned.iter().position(|p| p.desk && p.item.widget == id) {
                    self.pinned.remove(k);
                } else {
                    let Some((work, _)) = self.bars.first().and_then(|b| overlay::areas(hmonitor(&b.monitor))) else { return };
                    let s = self.bars.first().map_or(1.0, |b| b.scale);
                    // Start on this monitor. The settled layout uses the measured card size.
                    let pos = ((work.right - (380.0 * s) as i32).max(work.left), work.top + (40.0 * s) as i32);
                    let item = widgets::Item { instance: format!("desk-{id}"), widget: id.into(), span: widgets::Span::Two };
                    self.open_pinned(event_loop, &pinned::Saved { item, pos, notch: false, desk: true, pages: Vec::new(), locked: false });
                }
                self.save_pinned();
                self.sync_demand();
            }
            UserEvent::Data(topic, v) if topic == "float:add" => {
                // A new floating picture, centred on the main dock's monitor.
                let Some(name) = v.as_str() else { return };
                let Some((work, _)) = self.bars.first().and_then(|b| overlay::areas(hmonitor(&b.monitor))) else { return };
                let pos = ((work.left + work.right) / 2 - 120, (work.top + work.bottom) / 2 - 120);
                self.open_floater(event_loop, &floating::Saved { name: name.into(), pos, h: 240.0 });
                self.save_floaters();
            }
            UserEvent::Ambient(key, cover) => {
                if key == self.ambient_key && self.ambiance.retarget(cover, Instant::now(), motion::reduced()) {
                    self.apply_ambient();
                }
            }
            UserEvent::Data(topic, v) => {
                if topic == "lyrics" {
                    if let Some(is) = &mut self.island {
                        is.apply(&topic, v.clone());
                    }
                    // The widest media tile on the bar shows them too.
                    for bar in &mut self.bars {
                        if bar.dock.widgets.data.apply(&topic, v.clone()) {
                            bar.redraw();
                        }
                    }
                    // The notch shows the sung line too.
                    for p in self.pinned.iter().filter(|p| p.notch) {
                        p.panel.redraw();
                    }
                    return;
                }
                // The mixer too: the wheel over the floating player sets the playing app's volume.
                if topic == "media:state" || topic == "mixer" {
                    self.island_data(event_loop, &topic, v.clone());
                }
                self.automate(event_loop, &topic, &v);
                let mut changed = false;
                for bar in &mut self.bars {
                    if bar.dock.widgets.data.apply(&topic, v.clone()) {
                        changed = true;
                        if bar.visible() {
                            bar.redraw();
                        }
                    }
                }
                if changed && self.bars.first().is_some_and(|bar| dock::tray_pins::affects_strip(&topic, &self.settings.app_order, &bar.dock.widgets.data)) {
                    self.sync_tray_entries();
                    for i in 0..self.bars.len() {
                        let load = self.bars[i].dock.set_apps(self.apps.clone());
                        for key in load {
                            self.want_icon(i, key);
                        }
                        self.bars[i].sync_capture();
                    }
                }
                // The picker's previews and Settings read the main dock's data (an identical frame is never presented).
                if changed {
                    for p in &self.pinned {
                        p.panel.redraw();
                    }
                }
                if let Some(p) = self.picker.as_ref().filter(|_| changed) {
                    p.panel.redraw();
                }
                if let Some(p) = self.settings_panel.as_ref().filter(|_| changed) {
                    p.panel.redraw();
                }
                if topic == "media:state" {
                    self.sync_media_monitor();
                    self.sync_ambient();
                }
            }
            UserEvent::WinKey(press) => self.on_win_key(press),
            UserEvent::WinNumber(n) => {
                let cmd = self.bars.first_mut().and_then(|b| b.dock.click_nth(n));
                self.command(0, cmd, event_loop);
            }
            UserEvent::AltTab(key, wins, at) => self.on_alt_tab(event_loop, key, wins, at),
            UserEvent::DragHover(hwnd, at, pinnable) => {
                let Some(bar) = self.bars.iter_mut().find(|b| b.hwnd.0 as isize == hwnd) else { return };
                let p = at.map(|(x, y)| (x as f32 / bar.scale as f32, y as f32 / bar.scale as f32));
                let slot = p.filter(|_| pinnable).and_then(|p| bar.dock.pin_destination(p));
                if bar.dock.preview_pin(slot) {
                    bar.redraw();
                }
                let window = p.filter(|_| slot.is_none()).and_then(|p| bar.dock.drag_hover_window(p));
                match (window, &mut self.drag_hover) {
                    (None, _) => self.drag_hover = None,
                    (Some(w), Some((h, since, done))) if *h == w => {
                        // Held over the same icon: the app comes forward once, the drag stays in the hand.
                        if !*done && since.elapsed() >= Duration::from_millis(600) {
                            *done = true;
                            let hwnd = windows::Win32::Foundation::HWND(w as isize as *mut core::ffi::c_void);
                            if unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(hwnd).as_bool() } {
                                lucent_core::win32::apps_enum::restore_window(hwnd);
                            }
                            lucent_core::win32::apps_enum::focus(hwnd);
                        }
                    }
                    (Some(w), _) => self.drag_hover = Some((w, Instant::now(), false)),
                }
            }
            UserEvent::PinsDropped(slot, pins) => {
                if let Err(e) = self.pin_dropped(slot, pins) {
                    eprintln!("lucent-obsidian: pin drop: {e}");
                }
            }
            UserEvent::JumpList(hwnd, id, groups) => {
                let Some(bar) = self.bars.iter_mut().find(|b| b.hwnd.0 as isize == hwnd) else { return };
                let s = bar.scale as f32;
                bar.dock.show_jump_list(&id, &groups, bar.renderer.text(), s);
                bar.redraw();
            }
            UserEvent::Drop(hwnd, x, y, what) => {
                let Some(bar) = self.bars.iter().find(|b| b.hwnd.0 as isize == hwnd) else { return };
                let p = (x as f32 / bar.scale as f32, y as f32 / bar.scale as f32);
                let shelf = bar.dock.widgets.items.iter().any(|it| it.widget == "shelf");
                if shelf && (matches!(what, Dropped::Text(_)) || bar.dock.on_shelf(p)) {
                    self.runner.send(Act::ShelfAdd(what));
                    return;
                }
                let Dropped::Files(paths) = what else { return };
                if shelf {
                    let pics: Vec<_> = paths.iter().filter(|p| p.rsplit('.').next().is_some_and(|e| media::content_type(&e.to_ascii_lowercase()).is_some())).cloned().collect();
                    if !pics.is_empty() {
                        self.runner.send(Act::FloatFiles(pics));
                    }
                }
                if let Some(slot) = bar.dock.pin_destination(p) {
                    let proxy = self.proxy.clone();
                    let _ = std::thread::Builder::new().name("lucent-pin-drop".into()).spawn(move || {
                        let pins: Vec<_> = paths.into_iter().filter_map(apps_enum::dropped_pin).collect();
                        if !pins.is_empty() {
                            let _ = proxy.send_event(UserEvent::PinsDropped(slot, pins));
                        }
                    });
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.island.as_ref().is_some_and(|is| is.panel.window.id() == id) {
            return self.island_event(event);
        }
        if self.toasts.owns(id) || self.reset_toasts.owns(id) {
            return self.toast_event(id, event);
        }
        if self.switcher.as_ref().is_some_and(|s| s.panel.window.id() == id) {
            return self.switcher_event(event);
        }
        if self.picker.as_ref().is_some_and(|p| p.panel.window.id() == id) {
            return self.picker_event(event);
        }
        if let Some(k) = self.floaters.iter().position(|f| f.panel.window.id() == id) {
            return self.floater_event(k, event);
        }
        if let Some(k) = self.pinned.iter().position(|p| p.panel.window.id() == id) {
            return self.pinned_event(event_loop, k, event);
        }
        if self.settings_panel.as_ref().is_some_and(|p| p.panel.window.id() == id) {
            return self.settings_event(event_loop, event);
        }
        if self.wizard.as_ref().is_some_and(|w| w.panel.window.id() == id) {
            return self.wizard_event(event_loop, event);
        }
        let Some(i) = self.bar_of(id) else { return };
        match event {
            // Graceful `taskkill` (WM_CLOSE) or Alt+F4: restore and quit.
            WindowEvent::CloseRequested => self.quit(event_loop, concat!("main.rs:", line!())),
            WindowEvent::RedrawRequested => {
                // Settled = drawn and at rest.
                let mut acts = Vec::new();
                let mut load = Vec::new();
                let mut pics = Vec::new();
                let settled = self.bars[i].draw(i, &self.watch, &mut acts, &mut load, &mut pics);
                self.sync_preview_actions(i);
                for a in acts {
                    // These change the dock's own app list: they run like its context-menu commands.
                    let cmd = match a {
                        // « Jeux » lives in the Start menu: the dock has its widget.
                        Act::Pin(target, name) if target == widgets::act::GAMES_APP => Command::PinStart { icon_key: target.clone(), target, name },
                        Act::Pin(target, name) => Command::Pin { icon_key: target.clone(), target, name },
                        Act::PinStart(target, name) => Command::PinStart { icon_key: target.clone(), target, name },
                        Act::UnpinStart(target) => Command::UnpinStart(target),
                        Act::LucentSettings => Command::Settings,
                        Act::Profile(op) => {
                            self.profile(op, event_loop);
                            continue;
                        }
                        Act::StartPinColor(target, color) => {
                            self.set_start_pin_color(&target, &color);
                            continue;
                        }
                        Act::Toast(t) => {
                            self.toast(event_loop, t);
                            continue;
                        }
                        a => {
                            self.runner.send(a);
                            continue;
                        }
                    };
                    self.command(i, Some(cmd), event_loop);
                }
                for key in load {
                    self.want_icon(i, key);
                }
                for (key, src) in pics {
                    self.want_picture(i, key, src);
                }
                // Saved floating pictures come back with the main dock's first frame (a playing track keeps the
                // dock from ever settling).
                if i == 0 && !self.pinned_pending.is_empty() {
                    for saved in std::mem::take(&mut self.pinned_pending) {
                        self.open_pinned(event_loop, &saved);
                    }
                    // A notch from before the hub gets it once (removed later, it stays removed).
                    if self.host.db().kv_get(KV_NOTCH_HUB).is_none() {
                        if let Some(p) = self.pinned.iter_mut().find(|p| p.notch) {
                            p.add_page(pinned::hub(), false);
                        }
                        let _ = self.host.db().kv_set(KV_NOTCH_HUB, "1");
                        self.save_pinned();
                    }
                    self.sync_demand();
                }
                if i == 0 && !self.float_pending.is_empty() {
                    for saved in std::mem::take(&mut self.float_pending) {
                        self.open_floater(event_loop, &saved);
                    }
                }
                if settled {
                    if i == 0 && std::mem::take(&mut self.options.demo_toasts) {
                        self.demo_toasts(event_loop);
                    }
                    if i == 0 && std::mem::take(&mut self.options.open_picker) {
                        self.open_picker(event_loop);
                    }
                    if i == 0 && std::mem::take(&mut self.options.setup_wizard) {
                        self.open_wizard(event_loop);
                    }
                    if let Some(tab) = self.options.open_settings.filter(|_| i == 0) {
                        self.options.open_settings = None;
                        self.open_settings(event_loop, Some(tab));
                    }
                    self.sync_icon_rects();
                    if i == 0 {
                        self.prepare_switcher(event_loop);
                    }
                }
                // Ongoing media animations need never settle. A successful frame is enough.
                self.on_first_show(i, event_loop);
            }
            WindowEvent::Resized(_) => {
                let bar = &mut self.bars[i];
                if bar.shown && overlay::restore_if_minimized(bar.hwnd, bar.window_rect) {
                    return;
                }
                bar.sync_client_size();
                bar.sync_capture();
                bar.force();
                bar.sync_hit(i, &self.watch);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (mut dx, mut dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y),
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32 / 40.0, p.y as f32 / 40.0),
                };
                if self.mods.shift_key() && dx == 0.0 && dy != 0.0 {
                    dx = dy;
                    dy = 0.0;
                }
                let bar = &mut self.bars[i];
                bar.dock.wheel(dx, dy);
                bar.redraw();
            }
            WindowEvent::ModifiersChanged(m) => {
                self.mods = m.state();
                self.bars[i].dock.set_shift(m.state().shift_key());
            }
            WindowEvent::Ime(winit::event::Ime::Commit(text)) => {
                let bar = &mut self.bars[i];
                bar.dock.key_input(KeyIn::Text(text));
                bar.redraw();
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let key = key_in(&event, self.mods);
                if let Some(k) = key {
                    let bar = &mut self.bars[i];
                    bar.dock.key_input(k);
                    bar.redraw();
                }
            }
            WindowEvent::Focused(false) => {
                let bar = &mut self.bars[i];
                if bar.dock.focus_lost() {
                    bar.redraw();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let bar = &mut self.bars[i];
                bar.cursor = (bar.window_rect.left + position.x as i32, bar.window_rect.top + position.y as i32);
                let p = bar.cursor_local();
                bar.dock.pointer_move(p);
                if let Some(cmd) = bar.dock.tear_off() {
                    return self.tear_off(event_loop, i, cmd);
                }
                let bar = &mut self.bars[i];
                bar.sync_hit(i, &self.watch);
                bar.redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    MouseButton::Left => Button::Left,
                    MouseButton::Right => Button::Right,
                    MouseButton::Middle => Button::Middle,
                    _ => return,
                };
                let bar = &mut self.bars[i];
                let p = bar.cursor_local();
                match state {
                    ElementState::Pressed => {
                        // A click back into an open search after a click elsewhere: the keys must come here again, or the
                        // window that kept them (the desktop's icon list) beeps at every letter (#53).
                        if bar.focused {
                            overlay::take_foreground(bar.hwnd);
                        }
                        let modifier = (button == Button::Left).then(|| modified_app_click(bar.scale as f32)).flatten();
                        bar.dock.pointer_down(button, p, modifier);
                        // A click that will minimize starts the genie snapshot on the press (< 8 ms to the first frame).
                        if self.settings.macos_window_animation {
                            if let Some(hwnd) = bar.dock.pressed_window() {
                                note_foreground(unsafe { GetCurrentProcessId() });
                                genie::genie_prepare(hwnd);
                            }
                        }
                    }
                    ElementState::Released => {
                        let s = bar.scale as f32;
                        if bar.dock.tray_dragging() && key_down(VK_ESCAPE.0) {
                            bar.dock.dismiss();
                        }
                        let cmd = bar.dock.pointer_up(button, p, bar.renderer.text(), s);
                        if let Some((id, target, exe, window)) = bar.dock.jump_request().filter(|_| button == Button::Right) {
                            let (proxy, hwnd) = (self.proxy.clone(), bar.hwnd.0 as isize);
                            let _ = std::thread::Builder::new().name("lucent-jumplist".into()).spawn(move || {
                                let groups = jump_list::read(&target, exe.as_deref(), window.map(|h| h as isize));
                                let _ = proxy.send_event(UserEvent::JumpList(hwnd, id, groups));
                            });
                        }
                        self.command(i, cmd, event_loop);
                    }
                }
                if let Some(bar) = self.bars.get_mut(i) {
                    bar.sync_hit(i, &self.watch);
                    bar.redraw();
                }
            }
            // Its monitor's scale changed (or the window was created on another): our own size for that scale.
            WindowEvent::ScaleFactorChanged { mut inner_size_writer, .. } => {
                let monitor = self.bars[i].monitor.clone();
                if let Some((base, _)) = self.base(&monitor) {
                    let r = self.bars[i].dock.placement(base, monitor.scale_factor());
                    let _ = inner_size_writer.request_inner_size(PhysicalSize::new((r.right - r.left) as u32, (r.bottom - r.top) as u32));
                    self.bars[i].layout(base);
                    self.sync_bands();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if self.ambient_cover_due.is_some_and(|due| now >= due) {
            self.ambient_cover_due = None;
            self.ambiance = Default::default();
            self.apply_ambient();
        } else if self.ambiance.tick(now) {
            self.apply_ambient();
        }
        for f in &mut self.floaters {
            f.tick(now);
        }
        for p in &mut self.pinned {
            if p.wake.is_some_and(|w| now >= w) {
                p.wake = None;
                p.panel.redraw();
            }
        }
        // Still dragging (Windows move loop): look again shortly, dock it the moment the button is let go.
        if key_down(VK_LBUTTON.0) && self.pinned.iter().any(|p| p.save_at.is_some_and(|t| now >= t)) {
            for p in self.pinned.iter_mut().filter(|p| p.save_at.is_some()) {
                p.save_at = Some(now + Duration::from_millis(40));
            }
        } else if self.pinned.iter().any(|p| p.save_at.is_some_and(|t| now >= t)) {
            pinned::settle_desktop(&mut self.pinned);
            for p in &mut self.pinned {
                p.save_at = None;
            }
            // A card dragged back onto a capsule goes back on the dock (not the notch: a bar at the top lies under it).
            if let Some(k) = self.pinned.iter().position(|p| !p.notch && !p.desk && self.over_dock(&p.panel)) {
                let p = self.pinned.remove(k);
                self.dock_back_all(&p);
            }
            if let Some(k) = self.pinned.iter().position(|p| !p.notch && !p.desk && in_notch_zone(&p.panel)) {
                self.hang_notch(event_loop, k);
            }
            self.save_pinned();
        }
        // The notch was carried away or closed: the setting goes off with it.
        if self.settings.dynamic_notch && self.pinned_pending.is_empty() && !self.bars.is_empty() && !key_down(VK_LBUTTON.0) && !self.pinned.iter().any(|p| p.notch) {
            let mut s = self.settings.clone();
            s.dynamic_notch = false;
            self.apply_settings(event_loop, s, true);
        }
        // Animated Start picture: the next frame at its own delay, nothing in between.
        if let Some(due) = self.media_due.filter(|d| now >= *d) {
            if let Some(m) = &self.media {
                let next = (self.bars.first().map_or(0, |b| b.dock.media_frame) + 1) % m.frames.len();
                for bar in &mut self.bars {
                    bar.dock.media_frame = next;
                    bar.renderer.set_media(m.w, m.h, &m.frames[next].0);
                    bar.force();
                }
                // Catch up without bursts after a long stall (the window was occluded, the PC slept).
                self.media_due = Some((due + m.frames[next].1).max(now));
            }
        }
        // Animated widget pictures: the next frame into its layer on every dock that still shows it.
        let bars = &mut self.bars;
        self.anims.retain(|key, _| bars.iter().any(|b| b.dock.pictures.peek(key).is_some()));
        for (key, (frames, i, due)) in &mut self.anims {
            if now < *due {
                continue;
            }
            *i = (*i + 1) % frames.len();
            for bar in bars.iter_mut() {
                if let Some((layer, _)) = bar.dock.pictures.peek(key) {
                    bar.renderer.set_picture(layer, &frames[*i].0);
                    bar.force();
                }
            }
            *due = (*due + frames[*i].1).max(now);
        }
        // Hover delays that ended.
        for bar in &mut self.bars {
            if bar.wake_at.is_some_and(|w| now >= w) {
                bar.wake_at = None;
                bar.redraw();
            }
        }
        self.sync_demand();
        // LUCENT_PERF=1: what each bar thinks of itself every 2 s (shown, hidden, auto-hidden, glass size).
        if lucent_core::perf::enabled() {
            use std::sync::atomic::{AtomicU64, Ordering};
            static LAST: AtomicU64 = AtomicU64::new(0);
            let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            if at.saturating_sub(LAST.load(Ordering::Relaxed)) > 2000 {
                LAST.store(at, Ordering::Relaxed);
                let shown: Vec<String> = self.layout.iter().map(|i| i.widget.clone()).collect();
                lucent_core::perf::log(&format!("bar widgets={}", shown.join(",")));
                for b in &self.bars {
                    lucent_core::perf::log(&format!(
                        "bar {} shown={} visible={} auto_hidden={} full={} peek={} frame={}x{} capture_rect={:?} hidden_anim={:.2}",
                        b.label, b.shown, b.visible(), b.auto_hidden, b.full, b.peek, b.frame_size.0, b.frame_size.1, b.capture_rect, b.dock.slide_amount()
                    ));
                }
            }
        }
        if self.island_wake.is_some_and(|w| now >= w) {
            self.island_wake = None;
            if let Some(is) = &self.island {
                is.panel.redraw();
            }
        }
        // Still carried (Windows move loop): dock it the moment the button is let go.
        if key_down(VK_LBUTTON.0) {
            if let Some(is) = self.island.as_mut().filter(|is| is.save_at.is_some_and(|t| now >= t)) {
                is.save_at = Some(now + Duration::from_millis(40));
            }
        }
        if self.island.as_ref().is_some_and(|is| is.save_at.is_some_and(|t| now >= t) && self.over_dock(&is.panel)) {
            self.island = None;
            let _ = self.host.db().kv_set(KV_ISLAND, "");
            if let Some(item) = self.island_item.take() {
                self.dock_widget_back(item);
            }
        }
        if let Some(pos) = self.island.as_ref().filter(|is| is.save_at.is_some_and(|t| now >= t) && in_notch_zone(&is.panel)).map(|is| is.panel.pos) {
            self.island = None;
            let _ = self.host.db().kv_set(KV_ISLAND, "");
            if let Some(item) = self.island_item.take() {
                let n = self.pinned.len();
                self.open_pinned(event_loop, &pinned::Saved { item, pos, notch: false, desk: false, pages: Vec::new(), locked: false });
                if self.pinned.len() > n {
                    self.hang_notch(event_loop, n);
                }
            }
        }
        if let Some(is) = self.island.as_mut().filter(|is| is.save_at.is_some_and(|t| now >= t)) {
            is.save_at = None;
            if let Err(e) = self.host.db().kv_set(island::KV_POS, &is.pos_json()) {
                eprintln!("lucent-obsidian: island position: {e}");
            }
        }
        if self.prayer_due.is_some_and(|d| now >= d) {
            self.prayer_due = None;
            self.prayer_alerts(event_loop);
        }
        if let Some(p) = self.picker.as_mut().filter(|p| p.wake.is_some_and(|w| now >= w)) {
            p.wake = None;
            p.panel.redraw();
        }
        if let Some(p) = self.settings_panel.as_mut().filter(|p| p.wake.is_some_and(|w| now >= w)) {
            p.wake = None;
            p.panel.redraw();
        }
        if self.settings_save.is_some_and(|d| now >= d) {
            self.save_settings();
        }
        if self.calendar_due.is_some_and(|d| now >= d) {
            self.calendar_due = None;
            self.calendar_alerts(event_loop, None);
        }
        for (key, json) in self.automations.take_saves() {
            if let Err(e) = self.host.db().kv_set(key, &json) {
                eprintln!("lucent-obsidian: {key}: {e}");
            }
        }
        if !self.toasts.is_empty() {
            if let Some(a) = self.toast_anchor() {
                self.toasts.set_anchor(a);
            }
        }
        if self.automations.reset_due.is_some_and(|due| now >= due) {
            self.show_reset(event_loop);
        }
        if !self.reset_toasts.is_empty() {
            if let Some(a) = self.reset_anchor() {
                self.reset_toasts.set_anchor(a);
            }
        }
        self.toast_due = self.toasts.tick(now).into_iter().chain(self.reset_toasts.tick(now)).chain(self.automations.reset_due).min();
        if self.switcher.as_mut().is_some_and(|s| s.tick(now)) {
            self.draw_switcher();
            if let Some(s) = &mut self.switcher {
                s.reveal();
            }
        }
        let save = self.island.as_ref().and_then(|is| is.save_at);
        let next = self.bars.iter().filter_map(|b| b.wake_at).chain(self.media_due).chain(self.anims.values().map(|a| a.2)).chain(self.floaters.iter().filter_map(|f| f.due)).chain(self.pinned.iter().flat_map(|p| [p.wake, p.save_at]).flatten()).chain(self.island_wake).chain(save).chain(self.toast_due).chain(self.prayer_due).chain(self.calendar_due).chain(self.picker.as_ref().and_then(|p| p.wake)).chain(self.settings_panel.as_ref().and_then(|p| p.wake)).chain(self.settings_save).chain(self.switcher.as_ref().and_then(|s| s.due)).min();
        let next = next.into_iter().chain(self.ambiance.due()).chain(self.ambient_cover_due).min();
        event_loop.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

/// The custom Start button picture (`storage::media`), decoded once; a file gone or unreadable shows the default mark.
fn start_media(name: &str) -> Option<Media> {
    let m = media::read(name).and_then(|(bytes, _)| ui::icons::load_media(&bytes, MEDIA_MAX_H)).filter(|m| !m.frames.is_empty());
    if m.is_none() {
        eprintln!("lucent-obsidian: Start picture {name} unreadable, default mark shown");
    }
    m
}

/// Two values serialize alike (the settings' nested blocks have no `PartialEq`).
fn same<T: serde::Serialize>(a: &T, b: &T) -> bool {
    serde_json::to_value(a).ok() == serde_json::to_value(b).ok()
}

/// AltGr reports itself as Ctrl+Alt: a character it types (AltGr+V on Polish, Czech or German) must reach the
/// field, not be taken for a Ctrl shortcut.
fn ctrl_combo(mods: ModifiersState) -> bool {
    mods.control_key() && !mods.alt_key()
}

/// A pressed key as the widgets' text fields read it (Ctrl+V pastes the clipboard's text on one line).
/// shortcut: no double-click word selection or undo; add them to `Caret` if fields grow.
fn key_in(event: &winit::event::KeyEvent, mods: ModifiersState) -> Option<KeyIn> {
    use winit::keyboard::{KeyCode, PhysicalKey};
    let (ctrl, shift) = (ctrl_combo(mods), mods.shift_key());
    // Ctrl shortcuts by key position, as Windows does: on a Russian or Arabic layout the A key types no "a".
    if ctrl {
        if let PhysicalKey::Code(code) = event.physical_key {
            let k = match code {
                KeyCode::KeyV => return overlay::clipboard_text().map(|t| KeyIn::Text(t.replace(['\r', '\n'], " "))),
                KeyCode::KeyA => Some(KeyIn::SelectAll),
                KeyCode::KeyC => Some(KeyIn::Copy),
                KeyCode::KeyX => Some(KeyIn::Cut),
                KeyCode::ArrowLeft => Some(if shift { KeyIn::SelWordLeft } else { KeyIn::WordLeft }),
                KeyCode::ArrowRight => Some(if shift { KeyIn::SelWordRight } else { KeyIn::WordRight }),
                KeyCode::Backspace => Some(KeyIn::DeleteWordBack),
                KeyCode::Delete => Some(KeyIn::DeleteWordForward),
                _ => None,
            };
            if k.is_some() {
                return k;
            }
        }
    }
    match &event.logical_key {
        WKey::Named(NamedKey::Backspace) => Some(KeyIn::Backspace),
        WKey::Named(NamedKey::Delete) => Some(KeyIn::Delete),
        WKey::Named(NamedKey::ArrowLeft) if mods.shift_key() => Some(KeyIn::SelLeft),
        WKey::Named(NamedKey::ArrowRight) if mods.shift_key() => Some(KeyIn::SelRight),
        WKey::Named(NamedKey::Home) if mods.shift_key() => Some(KeyIn::SelHome),
        WKey::Named(NamedKey::End) if mods.shift_key() => Some(KeyIn::SelEnd),
        WKey::Named(NamedKey::End) => Some(KeyIn::End),
        WKey::Named(NamedKey::Enter) if ctrl && shift && !mods.alt_key() && !mods.super_key() => (!event.repeat).then_some(KeyIn::AdminEnter),
        WKey::Named(NamedKey::Enter) => Some(KeyIn::Enter),
        WKey::Named(NamedKey::Escape) => Some(KeyIn::Escape),
        WKey::Named(NamedKey::ArrowUp) => Some(KeyIn::Up),
        WKey::Named(NamedKey::ArrowDown) => Some(KeyIn::Down),
        WKey::Named(NamedKey::ArrowLeft) => Some(KeyIn::Left),
        WKey::Named(NamedKey::ArrowRight) => Some(KeyIn::Right),
        WKey::Named(NamedKey::PageUp) => Some(KeyIn::PageUp),
        WKey::Named(NamedKey::PageDown) => Some(KeyIn::PageDown),
        WKey::Named(NamedKey::Home) => Some(KeyIn::Home),
        WKey::Named(NamedKey::Tab) if mods.shift_key() => Some(KeyIn::BackTab),
        WKey::Named(NamedKey::Tab) => Some(KeyIn::Tab),
        WKey::Character(c) if mods.control_key() => match c.to_ascii_lowercase().as_str() {
            "v" => overlay::clipboard_text().map(|t| KeyIn::Text(t.replace(['\r', '\n'], " "))),
            "a" => Some(KeyIn::SelectAll),
            "c" => Some(KeyIn::Copy),
            "x" => Some(KeyIn::Cut),
            _ => None,
        },
        _ => event.text.as_ref().filter(|t| !t.chars().any(char::is_control)).map(|t| KeyIn::Text(t.to_string())),
    }
}

/// Compare the small, fixed-size glass inputs directly. Only the variable-length
/// UI needs hashing. The layer split also affects the order of the draw calls.
#[derive(PartialEq)]
struct SceneKey {
    glass: GlassDraw,
    over: (usize, usize),
    content: u64,
    cards: Vec<GlassDraw>,
}

fn content_hash(quads: &[lucent_render::Quad], texts: &[lucent_render::TextDraw]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut f = |v: &[f32]| v.iter().for_each(|x| x.to_bits().hash(&mut h));
    let mut h2 = std::collections::hash_map::DefaultHasher::new();
    for q in quads {
        f(&q.rect);
        f(&q.shape);
        f(&q.stops);
        q.fill.iter().chain(&q.edge).for_each(|c| f(c));
        f(&q.tex);
        f(&q.uv);
        f(&q.clip);
    }
    for t in texts {
        f(&[t.style.size, t.x, t.y]);
        f(&t.color);
        f(&t.clip);
        t.text.hash(&mut h2);
        (t.style.weight, t.style.icons).hash(&mut h2);
    }
    h.finish() ^ h2.finish().rotate_left(1)
}

/// Ends the processes owning these windows (never Lucent itself or Explorer, which is the shell).
fn kill_windows(hwnds: &[i64]) -> Result<(), String> {
    use windows::Win32::Foundation::{CloseHandle, HWND};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pids: Vec<u32> = Vec::new();
    for &h in hwnds {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(HWND(h as *mut _), Some(&mut pid)) };
        if pid != 0 && pid != std::process::id() && !pids.contains(&pid) {
            pids.push(pid);
        }
    }
    for pid in pids {
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(|e| e.to_string())?;
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let name = if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok() { String::from_utf16_lossy(&buf[..len as usize]).to_lowercase() } else { String::new() };
            let r = if name.rsplit(['\\', '/']).next() == Some("explorer.exe") { Ok(()) } else { TerminateProcess(h, 1).map_err(|e| e.to_string()) };
            let _ = CloseHandle(h);
            r?;
        }
    }
    Ok(())
}

/// « Lancer au démarrage de la session »: HKCU Run value, set to this exe or removed.
fn set_autostart(on: bool) {
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, REG_SZ, RegCloseKey, RegCreateKeyW, RegDeleteValueW, RegSetValueExW};
    use windows::core::w;
    let mut key = HKEY::default();
    unsafe {
        // Opens it, or makes it: an account where no program ever asked to start has no Run key.
        if RegCreateKeyW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Run"), &mut key).is_err() {
            return;
        }
        if on {
            if let Ok(exe) = std::env::current_exe() {
                let v: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain([0]).collect();
                let bytes = std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2);
                let _ = RegSetValueExW(key, w!("LucentObsidian"), None, REG_SZ, Some(bytes));
            }
        } else {
            let _ = RegDeleteValueW(key, w!("LucentObsidian"));
        }
        // The app's former name: never two entries starting two copies.
        let _ = RegDeleteValueW(key, w!("LucentOptimized"));
        let _ = RegCloseKey(key);
    }
}

fn main() {
    // The key helper copy (`--lucent-winkey …`) only hooks the keyboard for the dock. First of all: it may run as
    // administrator, where nothing below may touch the user's files.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == win_key::WINKEY_FLAG) {
        return win_key::run_helper(&args[1..]);
    }
    // Own settings / layout / db, apart from the Tauri Lucent's.
    lucent_core::storage::db::set_data_folder("lucent-obsidian");
    overlay::start_float_keeper();
    // Every panic reaches exit.log, also when Lucent (Tauri) owns the taskbar and the crash guards are not armed.
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        lucent_core::win32::exit_log(&format!("lucent-obsidian: panic: {info}"));
        previous(info);
    }));
    // The guardian copy of this exe (`--lucent-guardian <pid>`) only waits and repairs.
    if shell::run_guardian() {
        return;
    }
    lucent_core::diagnostics::mark_start();
    // « Over administrator apps »: the elevated copy that installs or removes the key helper.
    if args.first().is_some_and(|a| a == admin_keys::SETUP_FLAG) {
        std::process::exit(admin_keys::run_setup(&args[1..]));
    }
    // `--restart` (a copy whose GPU device was lost): close it gracefully, then start as usual.
    if std::env::args().any(|a| a == RESTART_FLAG) {
        shell::quit_running(std::time::Duration::from_secs(10));
    }
    // `--quit` (the installer, before it replaces the exe): close the running copy gracefully, taskbar first.
    if std::env::args().any(|a| a == shell::QUIT_FLAG) {
        std::process::exit(if shell::quit_running(std::time::Duration::from_secs(10)) { 0 } else { 1 });
    }
    let options = match parse_args() {
        Ok(o) => o,
        Err(err) => {
            eprintln!("lucent-obsidian: {err}");
            std::process::exit(2);
        }
    };
    // A second launch leaves before touching anything.
    let _ = lucent_render::ERROR_LOG.set(|line| lucent_core::win32::exit_log(line));
    let Some(instance) = shell::single_instance() else {
        eprintln!("lucent-obsidian: already running");
        return;
    };
    // WinGloss / WinGlass -> Lucent: copies the old data folder when %APPDATA%\lucent does not exist yet (Tauri parity,
    // invariant 4b), before anything opens it.
    lucent_core::storage::db::migrate_legacy_data();
    // Lucent's settings, pins and widget layout come from its database.
    let db = match Db::open() {
        Ok(db) => db,
        Err(e) => {
            eprintln!("lucent-obsidian: {e} (lucent.db)");
            std::process::exit(1);
        }
    };
    apps_enum::load_pins(&db);
    let mut settings = Settings::load(&db);
    lucent_core::win32::desktop_icons::set_double_click_enabled(settings.desktop_double_click_icons);
    if let Some(theme) = &options.theme {
        settings.theme = theme.clone();
    }
    if let Some(frost) = options.frost {
        settings.glass_frost_level = frost;
    }
    let lang = Lang::parse(options.lang.as_deref().unwrap_or(&settings.language));
    let options = Options { setup_wizard: options.setup_wizard || !settings.has_completed_setup, ..options };
    settings.language = lang.code().into();
    lucent_render::set_font(&settings.font);
    let probe = Dock::new(settings.clone(), lang);
    let media = settings.start_button_image_path.as_deref().and_then(start_media);
    // Live glass needs Windows 10 2004+ (WDA_EXCLUDEFROMCAPTURE); older builds keep the frosted fallback.
    let body = if options.test_pill { Body::Pure } else { probe.body(dxgi_capture::live_supported()) };
    genie::set_style(&settings.window_animation_style, &settings.window_animation_speed);
    genie::set_title_bar_hook(settings.macos_window_animation);

    // Taskbar: unless `--keep-taskbar`, armed now (crash leftovers repaired, guardian up), applied once the dock shows.
    let taskbar = if options.hide_taskbar { shell::TaskbarGuard::arm(&settings.taskbar_mode) } else { None };

    let event_loop = EventLoop::<UserEvent>::with_user_event().build().expect("event loop");
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    lucent_core::win32::os::set_eco_setting(settings.eco_mode);
    lucent_core::win32::sentinel::set_search_hotkey(settings.search_hotkey);
    shell::start_sentinel(proxy.clone());
    let watch = watch::start(proxy.clone());
    let preview_actions = preview_actions::start(proxy.clone());
    let (wake, wake_rx) = mpsc::channel();
    let attention_wake = wake.clone();
    let attention = dock::attention::Hook::new(move || { let _ = attention_wake.send(()); }).map_err(|err| lucent_core::win32::exit_log(&err)).ok();
    if let Some(hook) = &attention {
        hook.set_enabled(settings.app_attention_flash);
    }
    start_apps_thread(proxy.clone(), wake_rx);
    let icons = start_icon_thread(proxy.clone());
    let pictures = start_picture_thread(proxy.clone());
    let layout = widgets::layout(db.kv_get("layout").as_deref(), &settings.disabled_modules);
    let drops = Mutex::new(proxy.clone());
    file_drag::on_drop(Box::new(move |hwnd, x, y, what| {
        let _ = drops.lock().send_event(UserEvent::Drop(hwnd, x, y, what));
    }));
    let hovers = Mutex::new(proxy.clone());
    file_drag::on_hover(Box::new(move |hwnd, at, pinnable| {
        let _ = hovers.lock().send_event(UserEvent::DragHover(hwnd, at, pinnable));
    }));
    let keys = Mutex::new(proxy.clone());
    win_key::set_handler(move |press| {
        let _ = keys.lock().send_event(UserEvent::WinKey(press));
    });
    let keys = Mutex::new(proxy.clone());
    win_key::set_number_handler(move |n| {
        let _ = keys.lock().send_event(UserEvent::WinNumber(n));
    });
    switcher::start();
    let keys = Mutex::new(proxy.clone());
    win_key::set_alt_handler(move |key| {
        let at = Instant::now();
        let _ = keys.lock().send_event(UserEvent::AltTab(key, switcher::opening(key), at));
    });
    let sink: Sink = Arc::new(ProxySink(Mutex::new(proxy.clone())));
    let host: HostRef = Arc::new(SimpleHost { db, settings: parking_lot::RwLock::new(settings.clone()), sink: sink.clone() });
    // The HTTPS providers and their refreshes run on one current-thread runtime, driven by its own thread.
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    let rt_handle = rt.handle().clone();
    let _ = std::thread::Builder::new().name("lucent-providers".into()).spawn(move || rt.block_on(std::future::pending::<()>()));
    let poller = Poller::start(host.clone());
    let runner = Runner::start(host.clone(), rt_handle.clone(), poller.clone());
    let media_due = media.as_ref().filter(|m| m.frames.len() > 1).map(|m| Instant::now() + m.frames[0].1);
    let automations = automations::Automations::load(host.db(), chrono::Utc::now().timestamp_millis());
    let db_pinned = host.db().kv_get(pinned::KV).map(|j| pinned::parse(&j)).unwrap_or_default();
    // Empty = closed (an unreadable layout would read as the default one, which has a media widget).
    let db_island = host.db().kv_get(KV_ISLAND).filter(|j| !j.trim().is_empty()).and_then(|j| widgets::layout(Some(&j), &[]).into_iter().find(|it| it.widget == "media"));
    let db_floats = host.db().kv_get("floating_pictures").map(|j| floating::parse(&j)).unwrap_or_default();
    let db_start_pins: Option<Vec<serde_json::Value>> = host.db().kv_get("start_pins").and_then(|j| serde_json::from_str(&j).ok());
    let screen_settings: std::collections::BTreeMap<String, Settings> = host.db().kv_get("screen_settings").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
    let body = if options.test_pill { body } else { shared_body(&settings, &screen_settings, dxgi_capture::live_supported()) };
    let mut app = App {
        options,
        proxy,
        settings,
        screen_settings,
        preview_actions,
        rebuild_at: None,
        bars_failed: 0,
        kept_data: None,
        restarting: false,
        capture_off_at: None,
        settings_target: 0,
        edit_bar: 0,
        picker_bar: 0,
        lang,
        media,
        body,
        bars: Vec::new(),
        gpus: Vec::new(),
        apps: Vec::new(),
        flashing_apps: HashSet::new(),
        attention,
        icon_cache: lru::LruCache::new(std::num::NonZeroUsize::new(256).unwrap()),
        picture_cache: lru::LruCache::new(std::num::NonZeroUsize::new(lucent_render::PICTURE_LAYERS as usize).unwrap()),
        anims: HashMap::new(),
        pictures,
        requested: HashSet::new(),
        icons,
        wake,
        watch,
        taskbar,
        capture_started: false,
        genie_installed: false,
        icon_rects: Vec::new(),
        media_due,
        error: None,
        layout,
        sink,
        host,
        poller,
        runner,
        rt: rt_handle,
        started: HashSet::new(),
        demand: Vec::new(),
        gaming: None,
        notch_over: false,
        video_screens: Vec::new(),
        boosted: Default::default(),
        boosted_at: None,
        mods: ModifiersState::default(),
        island: None,
        island_wake: None,
        island_item: db_island,
        toasts: toast::Toasts::default(),
        reset_toasts: toast::Toasts::default(),
        toast_due: None,
        switcher: None,
        picker: None,
        settings_panel: None,
        settings_save: None,
        tray_preview: false,
        wizard: None,
        automations,
        prayer_due: None,
        calendar_due: None,
        install: None,
        start_list: db_start_pins.clone(),
        history: Vec::new(),
        undoing: false,
        floaters: Vec::new(),
        drag_hover: None,
        pinned: Vec::new(),
        pinned_pending: db_pinned,
        float_pending: db_floats,
        ambient_key: String::new(),
        ambiance: Default::default(),
        ambient_cover_due: None,
    };
    let _ = event_loop.run_app(&mut app);
    // Every way out of the loop gives the taskbar back (TaskbarGuard's Drop; idempotent after `quit`).
    genie::set_title_bar_hook(false);
    drop(app.bars.drain(..));
    let error = app.error.take();
    let install = app.install.take();
    drop(app);
    if let Some(path) = install {
        // Taskbar restored by `quit`, windows gone: free the mutex so the new version can start, then hand over.
        drop(instance);
        if let Err(e) = lucent_core::updater::launch_installer(&path) {
            lucent_core::win32::exit_log(&format!("lucent-obsidian: update installer failed to start: {e}"));
            // Smart App Control or an antivirus refused it: start this version again rather than leave no bar at all.
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).spawn();
            }
        }
        return;
    }
    drop(instance);
    if let Some(err) = error {
        eprintln!("lucent-obsidian: {err}");
        lucent_core::win32::exit_log(&format!("lucent-obsidian: stopped: {err}"));
        std::process::exit(1);
    }
}

/// Which bar owns the per-monitor media wave/ambiance for `source_app`: prefers the active visible window, then
/// any visible window, then a minimized window, and falls back to the secondary monitor (`1`) for windowless
/// background players.
fn pick_media_bar(
    source_app: &str,
    apps: &[lucent_core::win32::apps_enum::AppEntry],
    bars: &[RECT],
    monitor_of: impl Fn(i64) -> Option<RECT>,
) -> Option<usize> {
    if bars.len() <= 1 || source_app.is_empty() {
        return None;
    }
    let key = lucent_core::win32::meter::exe_key(source_app);
    if !key.is_empty() {
        let mut visible_bar = None;
        let mut minimized_bar = None;
        let matches = |app: &&lucent_core::win32::apps_enum::AppEntry| {
            app.exe_path.as_deref().is_some_and(|p| lucent_core::win32::meter::same_app(&key, &lucent_core::win32::meter::exe_key(p)))
                || lucent_core::win32::meter::same_app(&key, &lucent_core::win32::meter::exe_key(&app.id))
        };
        for app in apps.iter().filter(matches) {
            for w in &app.windows {
                let Some(mon) = monitor_of(w.hwnd) else { continue };
                let Some(idx) = bars.iter().position(|&b| b == mon) else { continue };
                if w.is_active && !w.is_minimized {
                    return Some(idx);
                }
                if !w.is_minimized {
                    visible_bar.get_or_insert(idx);
                } else {
                    minimized_bar.get_or_insert(idx);
                }
            }
        }
        if visible_bar.is_some() {
            return visible_bar;
        }
        if minimized_bar.is_some() {
            return minimized_bar;
        }
    }
    Some(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_pins_keep_drop_order_and_skip_duplicates() {
        let pin = |id: &str| apps_enum::Pin { target: id.into(), name: id.into(), icon_key: id.into(), exe: None };
        let apps = ["c", "a", "b"].map(|id| AppEntry {
            id: id.into(), name: id.into(), exe_path: None, icon_key: id.into(),
            pinned_path: Some(id.into()), launch_path: Some(id.into()), windows: vec![], is_active: false,
        });
        let saved = ["closed", "c", "x"].map(String::from);
        let incoming = ["x", "X", "A", "y"].map(pin).to_vec();
        let (pins, order) = insert_pins(vec![pin("a"), pin("b"), pin("c")], incoming, &saved, &apps, 2).unwrap();
        assert_eq!(pins.len(), 5);
        assert_eq!(order, ["closed", "c", "a", "x", "y"]);
        assert!(insert_pins(pins, vec![pin("x")], &order, &apps, 0).is_none());
        let (_, order) = insert_pins(vec![], vec![pin("z")], &[], &apps, 1).unwrap();
        assert_eq!(order, ["c", "z"]);
    }

    #[test]
    fn all_bars_changes_reach_a_screen_with_its_own_look() {
        let old = Settings::default();
        let mut own = Settings { theme: "black".into(), dock_offset: 7.0, ..old.clone() };
        let new = Settings { size: "large".into(), dock_offset: 20.0, window_gap: 8.0, ..old.clone() };
        assert_ne!(old.size, new.size);
        follow_look(&mut own, &old, &new);
        assert_eq!((own.size.as_str(), own.dock_offset), ("large", 20.0), "what changed for all bars");
        assert_eq!(own.theme, "black", "its own theme stays");
        let mut bar = old.clone();
        copy_look(&mut bar, &own);
        assert_eq!(bar.window_gap, 8.0);
    }

    #[test]
    fn all_bars_widgets_reach_a_screen_with_its_own_layout() {
        let full = widgets::layout(None, &[]);
        let (a, b, c) = (full[0].clone(), full[1].clone(), full[2].clone());
        let mut own = vec![b.clone(), a.clone()];
        follow_layout(&mut own, &[a.clone(), b.clone()], &[a.clone(), c.clone()]);
        assert_eq!(own, vec![a, c], "b removed, c added");
    }

    #[test]
    fn luminance_reads_the_pill_area_only() {
        // 8x8 BGRA frame: black margin, a white 4x4 pill at (2, 2).
        let mut px = vec![0u8; 8 * 8 * 4];
        for y in 2..6 {
            for x in 2..6 {
                px[(y * 8 + x) * 4..(y * 8 + x) * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let (lum, rel) = pill_luminance(&px, 8, [2, 2, 4, 4]);
        assert!((lum - 1.0).abs() < 1e-5 && (rel - 1.0).abs() < 1e-5);
        assert_eq!(pill_luminance(&px, 8, [0, 0, 2, 2]), (0.0, 0.0));
        // Pure blue (B first in BGRA) weighs 0.0722.
        let (bl, brel) = pill_luminance(&[255, 0, 0, 255], 1, [0, 0, 1, 1]);
        assert!((bl - 0.0722).abs() < 1e-5 && (brel - 0.0722).abs() < 1e-5);
        // Mid-grey sRGB 128 (~0.502 gamma) linearises to ~0.216 relative luminance.
        let (gl, grel) = pill_luminance(&[128, 128, 128, 255], 1, [0, 0, 1, 1]);
        assert!((gl - 128.0 / 255.0).abs() < 1e-4 && (grel - 0.21586).abs() < 1e-3);
        // WCAG ink crossover (~0.19) with +/-0.02 hysteresis (matches LiquidGlassCanvas.tsx).
        assert_eq!(ink_target(1.0, 0.0), 1.0);
        assert_eq!(ink_target(0.05, 1.0), 0.0);
        assert_eq!(ink_target(0.2, 0.0), 0.0);
        assert_eq!(ink_target(0.2, 1.0), 1.0);
        assert!((contrast_ratio(1.0, 0.0) - 21.0).abs() < 1e-5);
    }

    #[test]
    fn fullscreen_startup_uses_current_client_size_after_a_temporary_resize() {
        let placed = RECT { left: -1920, top: 820, right: 0, bottom: 1104 };
        let left = RECT { left: -1920, top: 8, right: 0, bottom: 1088 };
        let mut dock = Dock::new(Settings::default(), Lang::En);
        for (size, visible) in [(PhysicalSize::new(1440, 790), false), (PhysicalSize::new(1920, 284), true), (PhysicalSize::new(0, 0), true)] {
            let client = dock_client_rect(placed, size);
            dock.set_window((client.right - client.left) as f32, (client.bottom - client.top) as f32);
            let [_, y, _, h] = dock.screen_target_pill();
            assert_eq!(pill_on_monitor([-1600.0, placed.top as f32 + y, 1280.0, h], left), visible);
        }
    }

    #[test]
    fn startup_accepts_the_left_monitor_but_not_a_slid_away_bar() {
        let left = RECT { left: -1920, top: 8, right: 0, bottom: 1088 };
        assert!(pill_on_monitor([-1600.0, 1020.0, 1280.0, 62.0], left));
        assert!(!pill_on_monitor([-1600.0, 1086.0, 1280.0, 62.0], left));
        assert!(!pill_on_monitor([320.0, 1020.0, 1280.0, 60.0], left));
        assert!(!pill_on_monitor([-960.0, 1020.0, 0.0, 0.0], left));
    }

    #[test]
    fn altgr_types_a_character_instead_of_running_a_shortcut() {
        use winit::keyboard::ModifiersState;
        assert!(ctrl_combo(ModifiersState::CONTROL));
        assert!(ctrl_combo(ModifiersState::CONTROL | ModifiersState::SHIFT));
        assert!(!ctrl_combo(ModifiersState::ALT), "Alt alone is no Ctrl");
        // The right Alt (AltGr) arrives as Ctrl+Alt and must not turn into Ctrl+A / C / X / V.
        assert!(!ctrl_combo(ModifiersState::CONTROL | ModifiersState::ALT));
    }

    #[test]
    fn theme_switch_restores_bottom_dock_after_transient_resize() {
        for theme in ["old-beige", "matte-glass", "liquid-glass"] {
            let mut dock = Dock::new(Settings { theme: theme.into(), ..Settings::default() }, Lang::En);
            dock.set_window(1920.0, 1080.0);
            assert!(1160.0 + dock.screen_target_pill()[1] > 1440.0);
            for scale in [1.0, 1.25, 1.5] {
                dock.set_window(2560.0 / scale, 303.0 / scale);
                let [_, y, _, h] = dock.screen_target_pill();
                let bottom = 1160.0 + (y + h) * scale;
                assert!(bottom <= 1440.0 && bottom > 1320.0, "{theme} {scale} {bottom}");
            }
        }
    }

    #[test]
    fn the_hit_shape_covers_the_capsule_and_the_menu() {
        let s = Shape { pill: [100.0, 500.0, 300.0, 48.0], radius: 24.0, popups: vec![[120.0, 300.0, 230.0, 77.0]] };
        assert!(s.near((60, 520), 48) && s.near((130, 260), 48), "just beside the capsule, just above the menu");
        assert!(!s.near((800, 520), 48) && !s.near((300, 200), 48), "elsewhere in the bar's window");
        assert!(s.contains((250, 524)) && s.contains((130, 310)));
        assert!(!s.contains((101, 501)), "rounded corner");
        assert!(!s.contains((50, 524)) && !s.contains((250, 450)));
    }

    #[test]
    fn bar_index_for_point_picks_cursor_monitor_or_falls_back_to_primary() {
        let screens = [
            RECT { left: 0, top: 0, right: 2560, bottom: 1440 },
            RECT { left: -1920, top: 351, right: 0, bottom: 1431 },
        ];
        assert_eq!(bar_index_for_point(&screens, (100, 100)), 0);
        assert_eq!(bar_index_for_point(&screens, (-500, 800)), 1);
        assert_eq!(bar_index_for_point(&screens, (-500, 100)), 0);
        assert_eq!(bar_index_for_point(&[], (100, 100)), 0);
    }

    #[test]
    fn per_monitor_media_prefers_active_visible_window() {
        use lucent_core::win32::apps_enum::{AppEntry, AppWindow};
        let mon0 = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let mon1 = RECT { left: -1920, top: 0, right: 0, bottom: 1080 };
        let bars = [mon0, mon1];
        let win = |hwnd, is_active, is_minimized| AppWindow { hwnd, title: String::new(), is_minimized, is_active };
        let apps = vec![AppEntry {
            id: r"C:\Program Files\Google\Chrome\Application\chrome.exe".into(),
            name: "Chrome".into(),
            exe_path: Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into()),
            icon_key: String::new(),
            pinned_path: None,
            launch_path: None,
            windows: vec![win(2, false, false), win(1, true, false)],
            is_active: true,
        }];
        let mon_of = |hwnd: i64| match hwnd {
            1 => Some(mon0),
            2 => Some(mon1),
            _ => None,
        };
        assert_eq!(pick_media_bar("chrome.exe", &apps, &bars, mon_of), Some(0));
        assert_eq!(pick_media_bar("com.google.chrome", &apps, &bars, mon_of), Some(0));
        assert_eq!(pick_media_bar("Spotify.exe", &apps, &bars, mon_of), Some(1));
        assert_eq!(pick_media_bar("", &apps, &bars, mon_of), None);
    }
}

/// Bar index whose monitor rect contains `pt` (`[left, right) × [top, bottom)`), or 0 (primary).
fn bar_index_for_point(rects: &[RECT], pt: (i32, i32)) -> usize {
    rects.iter().position(|r| pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom).unwrap_or(0)
}

#[cfg(test)]
mod body_tests {
    use super::*;

    #[test]
    fn a_glass_screen_starts_the_capture_under_a_flat_main_bar() {
        let mut s = Settings::default();
        s.theme = "black".into();
        s.bars_per_screen = true;
        let mut glass = s.clone();
        glass.theme = "liquid-glass".into();
        let mut screens = std::collections::BTreeMap::new();
        screens.insert("\\\\.\\DISPLAY1".to_string(), glass);
        assert_eq!(shared_body(&s, &screens, true), Body::Live);
        // The main bar itself stays flat.
        assert_ne!(own_body(Body::Live, &s), Body::Live);
        // Without live glass support, or bars per screen off: the main look decides.
        assert_ne!(shared_body(&s, &screens, false), Body::Live);
        s.bars_per_screen = false;
        assert_ne!(shared_body(&s, &screens, true), Body::Live);
    }
}
