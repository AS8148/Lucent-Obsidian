//! Dock rules shared by the Tauri dock and lucent-obsidian: the docked edge, the foreground-only
//! fullscreen rule (`should_hide_for`) and the pure auto-hide / edge-dwell / stale-hold state machines.
//! Moved from src-tauri's `window_manager`, which re-exports them; their tests stay there.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsZoomed, WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    WS_THICKFRAME,
};

use super::from_wide;

/// The docks are hidden behind a fullscreen app (not just slid away by auto-hide): no genie or toast over it.
static OVERLAYS_HIDDEN: AtomicBool = AtomicBool::new(false);
static GAMING: AtomicBool = AtomicBool::new(false);

pub fn overlays_hidden() -> bool {
    OVERLAYS_HIDDEN.load(Ordering::SeqCst)
}

pub fn set_overlays_hidden(hidden: bool) {
    OVERLAYS_HIDDEN.store(hidden, Ordering::SeqCst);
}

/// True while « Mode jeu » sees a game in front: background window Z-order raises, appbar re-syncs
/// and floating/toast raises stay quiet so an exclusive or borderless fullscreen game never loses focus.
pub fn gaming() -> bool {
    GAMING.load(Ordering::SeqCst)
}

pub fn set_gaming(on: bool) {
    GAMING.store(on, Ordering::SeqCst);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DockEdge {
    Bottom,
    Top,
    Left,
    Right,
}

impl DockEdge {
    pub fn parse(s: &str) -> DockEdge {
        match s {
            "top" => DockEdge::Top,
            "left" => DockEdge::Left,
            "right" => DockEdge::Right,
            _ => DockEdge::Bottom,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            DockEdge::Bottom => "bottom",
            DockEdge::Top => "top",
            DockEdge::Left => "left",
            DockEdge::Right => "right",
        }
    }
    /// Left / right: the dock is a vertical column, like a taskbar docked to a side.
    pub fn vertical(self) -> bool {
        matches!(self, DockEdge::Left | DockEdge::Right)
    }
}

/// Physical-pixel rectangle (monitor bounds or a window placement).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

pub fn monitor_rect_of(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() { Some(info.rcMonitor) } else { None }
    }
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    from_wide(&buf[..len.max(0) as usize])
}

/// Shell surfaces that can be foreground (and may even span the monitor) but are never a
/// "fullscreen app": the desktop, the taskbar, Alt+Tab / Task View, Start / Search hosts.
pub const SHELL_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "XamlExplorerHostIslandWindow",
    "MultitaskingViewFrame",
    "TaskSwitcherWnd",
    "TaskSwitcherOverlayWnd",
    "ForegroundStaging",
    "Windows.UI.Core.CoreWindow",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
];

/// Everything the hide decision needs to know about the foreground window.
#[derive(Debug, Clone, PartialEq)]
pub struct ForegroundInfo {
    pub class: String,
    pub own_process: bool,
    pub zoomed: bool,
    pub has_caption: bool,
    /// WS_THICKFRAME: a resizable frame (normal maximized apps keep it, borderless games drop it).
    pub has_thick_frame: bool,
    pub rect: RECT,
    pub monitor: RECT,
    /// The window belongs to a game (`is_game_path`), windowed or not.
    pub game: bool,
    /// A live wallpaper (Wallpaper Engine, Lively): it covers the screen but is the desktop, never a fullscreen app.
    pub wallpaper: bool,
}

/// Pure decision: hide the dock **only** while the *current* foreground window is a fullscreen
/// (exclusive or borderless) app on the dock's monitor. A game running in the background never
/// keeps the dock hidden: the moment Alt+Tab / Win / a click moves the foreground elsewhere this
/// returns false. `d3d_fullscreen` (SHQueryUserNotificationState) only vouches for a foreground
/// window that already covers the dock's monitor.
pub fn should_hide_for(fg: Option<&ForegroundInfo>, dock_monitor: RECT, d3d_fullscreen: bool) -> bool {
    let Some(fg) = fg else { return false };
    if fg.own_process || fg.wallpaper || SHELL_CLASSES.contains(&fg.class.as_str()) || fg.monitor != dock_monitor {
        return false;
    }
    let covers = fg.rect.left <= fg.monitor.left
        && fg.rect.top <= fg.monitor.top
        && fg.rect.right >= fg.monitor.right
        && fg.rect.bottom >= fg.monitor.bottom;
    if !covers {
        return false;
    }
    // A game covering its screen is fullscreen whatever its frame styles (windowed fullscreen that keeps a caption).
    if fg.game {
        return true;
    }
    // With a hidden taskbar a *maximized* app window also covers the whole monitor, even while a
    // game elsewhere keeps SHQueryUserNotificationState at D3D-fullscreen: it keeps its caption or
    // resize frame. A maximized window with neither is a borderless game (Unreal's windowed
    // fullscreen, as in Valorant, maximizes its WS_POPUP window): that one hides the dock.
    if fg.zoomed {
        return !fg.has_caption && !fg.has_thick_frame;
    }
    // Exclusive fullscreen may keep a caption style; then D3D state must vouch for it. A window that is not maximized
    // yet sits exactly on the monitor is fullscreen too, caption style or not (Store apps, players, browsers in F11).
    !fg.has_caption || d3d_fullscreen || fg.rect == fg.monitor
}

/// Inspect a window for `should_hide_for`. `None` when it is gone or has no monitor.
pub fn foreground_info(hwnd: HWND) -> Option<ForegroundInfo> {
    if hwnd.is_invalid() {
        return None;
    }
    unsafe {
        // A click-through overlay (NVIDIA, Discord) covers the screen without being an app in front.
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TRANSPARENT.0 != 0)
            && (ex_style & WS_EX_LAYERED.0 != 0)
            && (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0)
        {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        Some(ForegroundInfo {
            class: class_name(hwnd),
            own_process: pid == GetCurrentProcessId(),
            zoomed: IsZoomed(hwnd).as_bool(),
            has_caption: style & WS_CAPTION.0 == WS_CAPTION.0,
            has_thick_frame: style & WS_THICKFRAME.0 != 0,
            rect,
            monitor: monitor_rect_of(hwnd)?,
            game: kind_pid(pid).0,
            wallpaper: kind_pid(pid).1,
        })
    }
}

/// Game libraries' install folders: a process started from one is a game (launchers and their helpers live
/// elsewhere). Folded to lower case with `\` separators.
const GAME_DIRS: &[&str] = &[
    "\\steamapps\\common\\",
    "\\epic games\\",
    "\\riot games\\",
    "\\xboxgames\\",
    "\\gog galaxy\\games\\",
    "\\gog games\\",
    "\\ubisoft game launcher\\games\\",
    "\\ea games\\",
    "\\electronic arts\\",
    "\\rockstar games\\",
    "\\battle.net\\games\\",
    "\\blizzard entertainment\\",
    "\\amazon games\\library\\",
    "\\itch\\apps\\",
];

/// Launchers installed under those folders are not games.
const NOT_GAMES: &[&str] = &["riotclientservices.exe", "riotclientux.exe", "riot client.exe", "leagueclient.exe", "leagueclientux.exe", "leagueclientuxrender.exe","epicgameslauncher.exe", "battle.net.exe", "eadesktop.exe", "rockstarlauncher.exe", "steam.exe", "steamwebhelper.exe", "galaxyclient.exe", "upc.exe"];

pub fn is_game_path(path: &str) -> bool {
    let p = path.to_lowercase().replace('/', "\\");
    let exe = p.rsplit('\\').next().unwrap_or("");
    // Packaged Unreal games also ship outside a launcher's library.
    let packaged = exe.ends_with("-win64-shipping.exe") && p.strip_suffix(exe).is_some_and(|dir| dir.ends_with("\\binaries\\win64\\"));
    exe == "fortniteclient-win64-shipping.exe" || packaged
        // Wallpaper Engine lives in a Steam library but draws the desktop.
        || (GAME_DIRS.iter().any(|d| p.contains(d)) && !NOT_GAMES.contains(&exe) && !p.contains("\\wallpaper_engine\\"))
}

/// Live wallpaper engines: their window fills the screen behind (or, once clicked, in front of) the desktop icons.
pub fn is_wallpaper_path(path: &str) -> bool {
    let p = path.to_lowercase().replace('/', "\\");
    let exe = p.rsplit('\\').next().unwrap_or("");
    matches!(exe, "wallpaper32.exe" | "wallpaper64.exe" | "webwallpaper32.exe" | "lively.exe" | "livelywpf.exe" | "livelycefsharp.exe" | "livelywebview2.exe")
        || p.contains("\\wallpaper_engine\\")
        || p.contains("\\lively wallpaper\\")
}

/// (`is_game_path`, `is_wallpaper_path`) for a process, remembered per pid (the foreground poll runs every 150 ms).
fn kind_pid(pid: u32) -> (bool, bool) {
    use std::sync::Mutex;
    static LAST: Mutex<(u32, (bool, bool))> = Mutex::new((0, (false, false)));
    if let Ok(l) = LAST.lock() {
        if l.0 == pid && pid != 0 {
            return l.1;
        }
    }
    let kind = super::apps_enum::process_image_path(pid).map_or((false, false), |p| (is_game_path(&p), is_wallpaper_path(&p)));
    if let Ok(mut l) = LAST.lock() {
        *l = (pid, kind);
    }
    kind
}

pub fn d3d_fullscreen() -> bool {
    match unsafe { SHQueryUserNotificationState() } {
        Ok(state) => state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE || state == QUNS_BUSY,
        Err(_) => false,
    }
}

/// A game holds the screen for itself (exclusive fullscreen): a window put over it makes it minimize. Borderless
/// games answer QUNS_BUSY instead.
pub fn exclusive_fullscreen() -> bool {
    unsafe { SHQueryUserNotificationState() }.is_ok_and(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN)
}

/// Slide-out animation length before the dock is truly hidden.
pub const SLIDE_OUT: Duration = Duration::from_millis(300);

// ---------------------------------------------------------------------------------------------
// Auto-hide (« Masquer automatiquement le dock »)
// ---------------------------------------------------------------------------------------------

/// Cursor poll cadence while auto-hide is on (reveal must feel instant at the edge).
pub const AUTO_HIDE_POLL: Duration = Duration::from_millis(35);
/// Auto-hide poll while the cursor is far from the dock and its edge (`POLL_NEAR_PX`).
pub const AUTO_HIDE_IDLE_POLL: Duration = Duration::from_millis(100);
/// How long the cursor must stay away before the dock slides out.
pub const AUTO_HIDE_GRACE: Duration = Duration::from_millis(400);
/// Hysteresis around the dock's interactive rects, logical px.
pub const AUTO_HIDE_MARGIN: f64 = 24.0;
/// Reveal band: distance in px from the docked edge's last pixel row.
pub const EDGE_REVEAL_PX: i32 = 3;

/// Is the cursor within `margin` px of the docked edge of `monitor` (any monitor: the dock may move there)?
pub fn near_edge(cursor: POINT, monitor: RECT, edge: DockEdge, margin: i32) -> bool {
    match edge {
        DockEdge::Bottom => cursor.y >= monitor.bottom - margin,
        DockEdge::Top => cursor.y < monitor.top + margin,
        DockEdge::Left => cursor.x < monitor.left + margin,
        DockEdge::Right => cursor.x >= monitor.right - margin,
    }
}

/// Is the cursor within `margin` px of any of the rects?
pub fn near_any(cursor: POINT, rects: &[RECT], margin: i32) -> bool {
    rects.iter().any(|r| {
        cursor.x >= r.left - margin && cursor.x < r.right + margin && cursor.y >= r.top - margin && cursor.y < r.bottom + margin
    })
}

/// Is the cursor between the dock's rects and its screen edge, within their span? With a large dock offset (up to
/// 48 px) that strip is wider than `AUTO_HIDE_MARGIN`: a cursor crossing it from the reveal edge is not away.
pub fn in_edge_gap(cursor: POINT, rects: &[RECT], monitor: RECT, edge: DockEdge) -> bool {
    let along = |r: &RECT| if edge.vertical() { (r.top, r.bottom) } else { (r.left, r.right) };
    let Some((lo, hi)) = rects.iter().map(along).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))) else { return false };
    let at = if edge.vertical() { cursor.y } else { cursor.x };
    if at < lo || at >= hi {
        return false;
    }
    match edge {
        DockEdge::Bottom => rects.iter().all(|r| cursor.y >= r.bottom) && cursor.y < monitor.bottom,
        DockEdge::Top => rects.iter().all(|r| cursor.y < r.top) && cursor.y >= monitor.top,
        DockEdge::Left => rects.iter().all(|r| cursor.x < r.left) && cursor.x >= monitor.left,
        DockEdge::Right => rects.iter().all(|r| cursor.x >= r.right) && cursor.x < monitor.right,
    }
}

/// Is the cursor touching the docked edge of `monitor` (<= `EDGE_REVEAL_PX`) within `span` (the
/// dock's x range, or its y range on a left / right dock)?
pub fn at_reveal_edge(cursor: POINT, monitor: RECT, span: (i32, i32), edge: DockEdge) -> bool {
    let inside = cursor.x >= monitor.left && cursor.x < monitor.right && cursor.y >= monitor.top && cursor.y < monitor.bottom;
    let along = if edge.vertical() { cursor.y } else { cursor.x };
    if !inside || along < span.0 || along >= span.1 {
        return false;
    }
    match edge {
        DockEdge::Bottom => monitor.bottom - 1 - cursor.y <= EDGE_REVEAL_PX,
        DockEdge::Top => cursor.y - monitor.top <= EDGE_REVEAL_PX,
        DockEdge::Left => cursor.x - monitor.left <= EDGE_REVEAL_PX,
        DockEdge::Right => monitor.right - 1 - cursor.x <= EDGE_REVEAL_PX,
    }
}

/// One cursor sample for the auto-hide state machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct AutoHideSample {
    /// Cursor is more than the margin away from every interactive rect (false when none is known).
    pub away: bool,
    /// Cursor touches the docked screen edge within the dock's span.
    pub at_edge: bool,
    /// A flyout / menu / preview / focused field / Settings or picker window keeps the dock open.
    pub hold: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoHideEffect {
    /// Start the slide-out (webview animation, hit regions dropped, capture paused).
    StartHide,
    /// Slide finished: truly hide the window.
    FinishHide,
    /// Show again (raw Win32) and slide in.
    Reveal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum AutoHidePhase {
    #[default]
    Shown,
    Leaving(Instant),
    Hidden,
}

/// Pure auto-hide state machine: hide after `AUTO_HIDE_GRACE` away (never while held), reveal
/// only at the screen edge.
#[derive(Debug, Default)]
pub struct AutoHide {
    phase: AutoHidePhase,
    away_since: Option<Instant>,
}

impl AutoHide {
    /// Already slid away (the watcher starting again while the dock is hidden).
    pub fn hidden() -> AutoHide {
        AutoHide { phase: AutoHidePhase::Hidden, away_since: None }
    }

    pub fn is_hidden(&self) -> bool {
        self.phase != AutoHidePhase::Shown
    }

    /// Mid slide-out: the watcher keeps polling fast until it is finished.
    pub fn is_leaving(&self) -> bool {
        matches!(self.phase, AutoHidePhase::Leaving(_))
    }

    /// A fullscreen hide took over mid-slide: the window is hidden now, so a slide is finished.
    pub fn settle(&mut self) {
        if let AutoHidePhase::Leaving(_) = self.phase {
            self.phase = AutoHidePhase::Hidden;
        }
    }

    pub fn step(&mut self, enabled: bool, s: AutoHideSample, now: Instant) -> Option<AutoHideEffect> {
        if !enabled || s.hold {
            self.away_since = None;
            if self.phase == AutoHidePhase::Shown {
                return None;
            }
            self.phase = AutoHidePhase::Shown;
            return Some(AutoHideEffect::Reveal);
        }
        match self.phase {
            AutoHidePhase::Shown => {
                // Resting on the edge counts as "near": no hide/reveal ping-pong there.
                if !s.away || s.at_edge {
                    self.away_since = None;
                    return None;
                }
                let since = *self.away_since.get_or_insert(now);
                if now.duration_since(since) < AUTO_HIDE_GRACE {
                    return None;
                }
                self.away_since = None;
                self.phase = AutoHidePhase::Leaving(now);
                Some(AutoHideEffect::StartHide)
            }
            AutoHidePhase::Leaving(_) | AutoHidePhase::Hidden if s.at_edge => {
                self.phase = AutoHidePhase::Shown;
                Some(AutoHideEffect::Reveal)
            }
            AutoHidePhase::Leaving(since) if now.duration_since(since) >= SLIDE_OUT => {
                self.phase = AutoHidePhase::Hidden;
                Some(AutoHideEffect::FinishHide)
            }
            _ => None,
        }
    }
}

/// Optional long-dwell peek while a fullscreen app has the dock hidden (`fullscreen_dwell_reveal`).
// 2026-12-08: 650 ms read as « trop long »; a still cursor with no button down still rules out aim flicks.
pub const FULLSCREEN_DWELL: Duration = Duration::from_millis(120);
/// The longer rest at the docked edge that shows a dock a maximized window hid (a quick dip to a scrollbar does not).
pub const MAXIMIZED_DWELL: Duration = Duration::from_millis(600);
/// Cursor wobble (physical px) that still counts as resting.
pub const DWELL_JITTER_PX: i32 = 2;

/// Pure: the cursor must rest at the docked edge, still and with no mouse button down, for
/// `FULLSCREEN_DWELL`. A downward aim flick never qualifies: it moves, usually holds a button, and
/// games pin the cursor to their own window centre anyway.
#[derive(Debug, Default)]
pub struct EdgeDwell {
    since: Option<(POINT, Instant)>,
}

impl EdgeDwell {
    pub fn step(&mut self, at_edge: bool, button_down: bool, cursor: POINT, now: Instant) -> bool {
        self.step_for(at_edge, button_down, cursor, now, FULLSCREEN_DWELL)
    }

    /// `step` with its own rest time.
    pub fn step_for(&mut self, at_edge: bool, button_down: bool, cursor: POINT, now: Instant, wait: Duration) -> bool {
        if !at_edge || button_down {
            self.since = None;
            return false;
        }
        match self.since {
            Some((p, t)) if (p.x - cursor.x).abs() <= DWELL_JITTER_PX && (p.y - cursor.y).abs() <= DWELL_JITTER_PX => {
                now.duration_since(t) >= wait
            }
            _ => {
                self.since = Some((cursor, now));
                false
            }
        }
    }

    pub fn reset(&mut self) {
        self.since = None;
    }
}

/// How long another window must stay in front before a dock hidden behind a fullscreen app comes back.
pub const FULLSCREEN_SETTLE: Duration = Duration::from_millis(250);

/// Pure: once a fullscreen app hid the dock, only a real switch brings it back. No foreground window or a Lucent
/// window in front (a flicker while a game loads, changes mode or a popup steals focus) keeps it hidden while the game
/// still covers the screen; another app in front must stay there `FULLSCREEN_SETTLE` (Alt+Tab, Win, a click away).
#[derive(Debug, Default)]
pub struct FullscreenHold {
    hidden: bool,
    left_at: Option<Instant>,
}

impl FullscreenHold {
    /// Starts from what the dock shows now (a dock rebuilt over a game starts hidden).
    pub fn new(hidden: bool) -> Self {
        Self { hidden, left_at: None }
    }

    /// `fullscreen`: the rule says hide now. `switched`: another real window is in front, or the fullscreen one is gone.
    pub fn step(&mut self, fullscreen: bool, switched: bool, now: Instant) -> bool {
        if fullscreen || !self.hidden {
            (self.hidden, self.left_at) = (fullscreen, None);
        } else if !switched {
            self.left_at = None;
        } else if now.duration_since(*self.left_at.get_or_insert(now)) >= FULLSCREEN_SETTLE {
            (self.hidden, self.left_at) = (false, None);
        }
        self.hidden
    }
}

#[cfg(test)]
mod hold_tests {
    use super::*;

    #[test]
    fn only_a_real_switch_brings_the_dock_back_over_a_game() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut h = FullscreenHold::default();
        assert!(!h.step(false, true, t), "no game: shown");
        assert!(h.step(true, false, ms(10)));
        // No foreground / a Lucent window while the game still covers its screen: stays hidden, however long.
        assert!(h.step(false, false, ms(20)) && h.step(false, false, ms(5000)));
        // A popup flashes in front for less than the settle time: still hidden.
        assert!(h.step(false, true, ms(5010)) && h.step(false, true, ms(5200)));
        assert!(h.step(true, false, ms(5210)));
        // Alt+Tab to another app: back once it stays in front.
        assert!(h.step(false, true, ms(6000)));
        assert!(!h.step(false, true, ms(6250)));
        // A dock rebuilt behind a game starts hidden.
        assert!(FullscreenHold::new(true).step(false, false, t));
    }

    #[test]
    fn a_long_rest_at_the_edge_shows_a_dock_a_maximized_window_hid() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let p = POINT { x: 500, y: 1439 };
        let mut d = EdgeDwell::default();
        assert!(!d.step_for(true, false, p, t, MAXIMIZED_DWELL));
        // A quick dip (a scrollbar, the window's bottom row) is not enough.
        assert!(!d.step_for(true, false, p, ms(300), MAXIMIZED_DWELL));
        assert!(d.step_for(true, false, p, ms(600), MAXIMIZED_DWELL));
        // A button down or the cursor leaving the edge starts over.
        assert!(!d.step_for(true, true, p, ms(700), MAXIMIZED_DWELL));
        assert!(!d.step_for(true, false, p, ms(800), MAXIMIZED_DWELL));
    }
}

/// How long a dock's hold may outlive the pointer, the mouse buttons and focus before the watchdog releases it.
pub const STALE_HOLD: Duration = Duration::from_secs(10);

/// Pure: true once `idle` has held continuously for `STALE_HOLD`, then the count starts over, so a hold that
/// survives its release is retried every period rather than on every tick.
#[derive(Debug, Default)]
pub struct StaleHold {
    since: Option<Instant>,
}

impl StaleHold {
    pub fn step(&mut self, idle: bool, now: Instant) -> bool {
        if !idle {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if now.duration_since(since) < STALE_HOLD {
            return false;
        }
        self.since = Some(now);
        true
    }
}

#[cfg(test)]
mod stale_tests {
    use super::*;

    #[test]
    fn a_hold_left_behind_is_released_after_ten_seconds_and_not_before() {
        let (mut s, t) = (StaleHold::default(), Instant::now());
        assert!(!s.step(true, t));
        assert!(!s.step(true, t + Duration::from_secs(9)));
        assert!(!s.step(false, t + Duration::from_millis(9500)), "the pointer came back: the count starts over");
        assert!(!s.step(true, t + Duration::from_secs(11)));
        assert!(s.step(true, t + Duration::from_secs(21)));
    }
}

#[cfg(test)]
mod game_tests {
    #[test]
    fn games_are_told_from_their_launchers() {
        assert!(super::is_game_path(r"D:\SteamLibrary\steamapps\common\Hades\x64\Hades.exe"));
        assert!(super::is_game_path(r"C:\Riot Games\VALORANT\live\ShooterGame\Binaries\Win64\VALORANT-Win64-Shipping.exe"));
        assert!(super::is_game_path(r"C:\XboxGames\Forza Horizon 5\Content\ForzaHorizon5.exe"));
        assert!(!super::is_game_path(r"C:\Riot Games\Riot Client\RiotClientServices.exe"));
        // League's launcher is a window, not the game (« League of Legends.exe » is).
        assert!(!super::is_game_path(r"C:\Riot Games\League of Legends\LeagueClientUx.exe"));
        assert!(!super::is_game_path(r"C:\Riot Games\Riot Client\RiotClientElectron\Riot Client.exe"));
        assert!(super::is_game_path(r"C:\Riot Games\League of Legends\Game\League of Legends.exe"));
        assert!(!super::is_game_path(r"C:\Program Files (x86)\Steam\steam.exe"));
        assert!(!super::is_game_path(r"C:\Program Files (x86)\Steam\steamapps\common\wallpaper_engine\wallpaper64.exe"));
        assert!(super::is_game_path(r"D:\Custom\Game\Binaries\Win64\Example-Win64-Shipping.exe"));
        assert!(!super::is_game_path(r"D:\Custom\Game\Binaries\Win64\CrashReportClient.exe"));
        assert!(!super::is_game_path(r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
    }
}

#[cfg(test)]
mod fullscreen_tests {
    use super::*;

    #[test]
    fn a_live_wallpaper_is_never_a_fullscreen_app() {
        assert!(is_wallpaper_path(r"D:\SteamLibrary\steamapps\common\wallpaper_engine\bin\webwallpaper32.exe"));
        assert!(is_wallpaper_path(r"C:\Program Files\Lively Wallpaper\Lively.exe"));
        assert!(!is_wallpaper_path(r"C:\Games\Valorant.exe"));
        let m = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let mut w = win(m, false, false, false);
        assert!(should_hide_for(Some(&w), m, false));
        w.wallpaper = true;
        assert!(!should_hide_for(Some(&w), m, true));
    }

    fn win(rect: RECT, zoomed: bool, caption: bool, frame: bool) -> ForegroundInfo {
        let monitor = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        ForegroundInfo { class: "App".into(), own_process: false, zoomed, has_caption: caption, has_thick_frame: frame, rect, monitor, game: false, wallpaper: false }
    }

    #[test]
    fn a_window_exactly_on_the_monitor_hides_the_dock_even_with_a_caption() {
        let m = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        // Store app / player in fullscreen: captioned style, not maximized, exactly the monitor.
        assert!(should_hide_for(Some(&win(m, false, true, true)), m, false));
        // A normal maximized app keeps the dock.
        assert!(!should_hide_for(Some(&win(RECT { left: -8, top: -8, right: 1928, bottom: 1088 }, true, true, true)), m, false));
        // A captioned window spilling past the edges without D3D fullscreen keeps it too.
        assert!(!should_hide_for(Some(&win(RECT { left: -8, top: -8, right: 1928, bottom: 1088 }, false, true, true)), m, false));
        // Borderless fullscreen.
        assert!(should_hide_for(Some(&win(m, false, false, false)), m, false));
        // A game's windowed fullscreen that keeps its caption and frame, maximized or spilling past the edges.
        let spill = RECT { left: -8, top: -8, right: 1928, bottom: 1088 };
        for zoomed in [false, true] {
            let mut g = win(spill, zoomed, true, true);
            g.game = true;
            assert!(should_hide_for(Some(&g), m, false));
            // A game in a smaller window does not.
            g.rect = RECT { left: 100, top: 100, right: 1280, bottom: 820 };
            assert!(!should_hide_for(Some(&g), m, true));
        }
        // Per-monitor isolation: fullscreen on monitor 1 never hides monitor 2.
        let m2 = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };
        assert!(!should_hide_for(Some(&win(m, false, false, false)), m2, true));
    }
}
