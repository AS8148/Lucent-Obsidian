//! Application settings, stored as one JSON document under kv key `settings`.
//! Every field has a default so older/partial documents always deserialize.

use serde::{Deserialize, Serialize};

use super::db::Db;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PreMeetingRule {
    pub enabled: bool,
    pub minutes: u32,
}
impl Default for PreMeetingRule {
    fn default() -> Self {
        Self { enabled: true, minutes: 2 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AiResetRule {
    pub enabled: bool,
    pub sound: bool,
    pub claude: bool,
    pub chatgpt: bool,
    pub gemini: bool,
    pub glm: bool,
    pub antigravity: bool,
}

impl Default for AiResetRule {
    fn default() -> Self {
        Self { enabled: true, sound: false, claude: true, chatgpt: true, gemini: true, antigravity: true, glm: true }
    }
}

impl AiResetRule {
    pub fn allows(&self, id: &str) -> bool {
        self.enabled && match id {
            "claude" => self.claude,
            "chatgpt" => self.chatgpt,
            "gemini" => self.gemini,
            "glm" => self.glm,
            "antigravity" => self.antigravity,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AiLimitRule {
    pub enabled: bool,
    pub threshold_percent: f64,
    /// Second, louder warning (once per reset window as well).
    pub critical_percent: f64,
    pub horizon_hours: f64,
}
impl Default for AiLimitRule {
    fn default() -> Self {
        Self { enabled: true, threshold_percent: 85.0, critical_percent: 95.0, horizon_hours: 24.0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RevenueRule {
    pub enabled: bool,
    pub milestones: Vec<f64>,
}
impl Default for RevenueRule {
    fn default() -> Self {
        Self { enabled: true, milestones: vec![1000.0, 3000.0, 5000.0, 10000.0] }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RenewalRule {
    pub enabled: bool,
    pub hours: f64,
    pub keywords: Vec<String>,
}
impl Default for RenewalRule {
    fn default() -> Self {
        Self {
            enabled: true,
            hours: 24.0,
            keywords: ["renewal", "subscription", "billing", "renews"].iter().map(|s| s.to_string()).collect(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Automations {
    pub pre_meeting_pause: PreMeetingRule,
    pub ai_limit_warning: AiLimitRule,
    pub ai_reset: AiResetRule,
    pub revenue_milestone: RevenueRule,
    pub renewal_reminder: RenewalRule,
    /// A notification when the song changes.
    pub track_toast: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WorldClock {
    pub label: String,
    pub time_zone: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProviderConfig {
    pub leetcode_username: String,
    pub github_username: String,
    pub x_username: String,
    pub youtube_channel_id: String,
    pub instagram_user_id: String,
    pub tiktok_username: String,
    pub gmail_address: String,
    pub api_counter_url: String,
    pub api_counter_json_path: String,
    pub api_counter_label: String,
    pub weather_latitude: f64,
    pub weather_longitude: f64,
    pub weather_city: String,
    pub weather_fahrenheit: bool,
    pub revenue_goal: f64,
    pub deepseek_budget: f64,
    pub grok_budget: f64,
    /// Read Gemini CLI / Codex CLI credentials from the user's profile when no token is set.
    pub use_local_cli_credentials: bool,
    pub poll_minutes: u32,
}
impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            leetcode_username: String::new(),
            github_username: String::new(),
            x_username: String::new(),
            youtube_channel_id: String::new(),
            instagram_user_id: String::new(),
            tiktok_username: String::new(),
            gmail_address: String::new(),
            api_counter_url: String::new(),
            api_counter_json_path: String::new(),
            api_counter_label: "API calls".into(),
            weather_latitude: 40.7128,
            weather_longitude: -74.0060,
            weather_city: "New York".into(),
            weather_fahrenheit: true,
            revenue_goal: 15000.0,
            deepseek_budget: 50.0,
            grok_budget: 50.0,
            use_local_cli_credentials: false,
            poll_minutes: 5,
        }
    }
}

/// « Heures de prière »: where the timetable comes from and which prayers ring.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct PrayerConfig {
    /// "mawaqit" (a mosque's own timetable) | "city" (Aladhan astronomical calculation).
    pub source: String,
    pub mosque_slug: String,
    pub mosque_name: String,
    pub city: String,
    pub latitude: f64,
    pub longitude: f64,
    /// Aladhan method id: 3 MWL (default), 12 UOIF France, 2 ISNA, 4 Umm al-Qura, 17 JAKIM Malaysia.
    pub method: u32,
    /// Reminder before the adhan: 0 (off), 5, 10 or 15 minutes.
    pub reminder_minutes: u32,
    /// Prayers that notify: fajr, sunrise, dhuhr, asr, maghrib, isha.
    pub alerts: Vec<String>,
    pub chime: bool,
    pub native_toasts: bool,
    /// Official JAKIM zone (« SGR01 »): with method 17, the timetable comes from JAKIM's e-Solat instead of Aladhan.
    pub jakim_zone: String,
}
impl Default for PrayerConfig {
    fn default() -> Self {
        Self {
            source: "city".into(),
            mosque_slug: String::new(),
            mosque_name: String::new(),
            city: String::new(),
            latitude: 0.0,
            longitude: 0.0,
            method: 3,
            reminder_minutes: 10,
            alerts: ["fajr", "dhuhr", "asr", "maghrib", "isha"].map(String::from).to_vec(),
            chime: true,
            native_toasts: true,
            jakim_zone: String::new(),
        }
    }
}

/// Default « Clair ↔ Givré » level: clear enough for the desktop to read through the glass.
pub const DEFAULT_FROST_LEVEL: f64 = 0.2;
/// Opacity of the dock icon of an app whose windows are all minimized, on the Settings slider's 4 % grid.
pub const DEFAULT_MINIMIZED_OPACITY: f64 = 0.72;
/// The dock's distance from its screen edge until the user moves it (`window_manager::EDGE_MARGIN`).
pub const DEFAULT_DOCK_OFFSET: f64 = 10.0;
pub const MAX_DOCK_OFFSET: f64 = 48.0;
/// Where a dock dragged by its bar may rest: up to this far from its edge (logical px; the dock clamps it to its screen).
pub const MAX_DRAG_OFFSET: f64 = 4000.0;

/// Largest « CSS personnalisé » kept (bytes).
pub const MAX_CUSTOM_CSS: usize = 32 * 1024;

/// Current settings document revision.
pub const SCHEMA: u32 = 11;
/// Start button width in tiles: 4 in Lucent, five times that here (edge drag or the slider).
pub const MAX_START_WIDTH: f64 = 20.0;
/// The bar height a drag of its end may reach (CSS px).
pub const MIN_BAR_HEIGHT: f64 = 30.0;
pub const MAX_BAR_HEIGHT: f64 = 96.0;
/// Room the top rim may add to the bar without growing its content (CSS px).
pub const MAX_BAR_EXTRA: f64 = 48.0;
/// Hidden Icons panel icon size range (logical px) for the continuous slider.
pub const MIN_TRAY_ICON_SIZE: f64 = 14.0;
pub const MAX_TRAY_ICON_SIZE: f64 = 36.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DockAnchor {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub theme: String,
    pub size: String,
    pub position: String,
    pub desktop_double_click_icons: bool,
    pub dock_snap: bool,
    pub floating_dock_anchor: Option<DockAnchor>,
    pub app_attention_flash: bool,
    pub monitor: Option<String>,
    /// The screen was picked in Settings › Dock: the dock stays there instead of following the cursor to another
    /// screen's edge (auto-hide then reacts on that screen only). Off: it follows, as before.
    pub monitor_pinned: bool,
    pub taskbar_mode: String,
    /// Playback buttons in app hover previews.
    pub app_preview_controls: bool,
    pub hide_on_fullscreen: bool,
    /// A maximized app window in front hides the bar on its screen too, like a fullscreen one. Off by default.
    pub hide_on_maximized: bool,
    /// « Seulement sur le bureau » (Lucent 2.1.5 key): the dock shows only while the desktop (or Lucent itself) is in
    /// front, hidden over every app window; the docked edge still reveals it. Off by default.
    pub desktop_only: bool,
    /// Which GPU the docks render on: "auto" (the one scanning out each monitor) | "integrated" (force the iGPU) |
    /// "discrete" (force the discrete card). Anything else loads as "auto".
    pub gpu_preference: String,
    /// A fullscreen app or a game hides only the bar of its own screen, for as long as it covers it.
    pub keep_other_screens: bool,
    /// Widgets on the bar cannot be dragged, resized, pulled off or removed.
    pub lock_widgets: bool,
    /// The bar's ends, inner rim and Start button cannot be dragged to resize it (Settings still can).
    pub lock_bar_size: bool,
    /// Family name of the interface font (`lucent_render::FONTS`).
    pub font: String,
    /// While a fullscreen app has the dock hidden, a cursor resting still at the docked edge (no
    /// button held) for 650 ms peeks the dock. Off by default: aim flicks must never reveal it.
    pub fullscreen_dwell_reveal: bool,
    /// « Masquer automatiquement le dock »: slide away when the cursor leaves, reveal at the screen edge. On for new installs.
    pub auto_hide_dock: bool,
    /// « Dock sur tous les écrans »: an extra dock on every other monitor. On by default.
    pub dock_all_monitors: bool,
    /// « Verre liquide sur tous les écrans »: extra docks get their own live capture (one more desktop
    /// duplication and thread per extra screen, so more CPU / RAM). Off by default: they paint the theme surface.
    pub glass_all_monitors: bool,
    /// Opt-in HDR (`Rgba16Float` scRGB) swapchain on HDR-enabled displays so glass speculars can gleam
    /// above SDR white. Off by default because `Rgba16Float` doubles swapchain memory per bar.
    pub hdr_glass: bool,
    /// macOS genie on dock minimize / restore; off = Windows' own window animation.
    pub macos_window_animation: bool,
    /// Motion used while `macos_window_animation` is on: "genie" | "pop" | "glide" | "windows" | "none" (old "warp" = genie).
    pub window_animation_style: String,
    /// Genie length preset: "fast" (190 ms) | "normal" (260 ms) | "smooth" (340 ms).
    pub window_animation_speed: String,
    /// Dock glass tint swatch: "clear" | "azure" | "violet" | "mint" | "smoke" | "rose" | "amber" | "ocean".
    pub glass_tint: String,
    /// The first-launch Setup Wizard was finished (false only for a fresh install).
    pub has_completed_setup: bool,
    pub simulation: bool,
    pub do_not_disturb: bool,
    pub launch_at_login: bool,
    /// Keep the Settings window above other apps after it loses focus.
    pub settings_always_on_top: bool,
    /// « Mode économie (PC peu puissant) »: live glass at 15 fps, slower hardware sampling. A missing
    /// value (fresh install or an older settings document) starts on when the PC is low-end.
    pub eco_mode: bool,
    pub accent: String,
    /// Colour of the text and icons on the bar (`#RRGGBB`); empty: the theme's own, dark over a bright desktop.
    pub bar_text: String,
    /// UI language: "fr" (default) | "en" | "es" | "de" | "pt" | "it" | "ru" | "tr" | "ar" | "ja" | "ko" | "zh" | "nl" | "fa" | "pl" | "he".
    pub language: String,
    /// « Clair ↔ Givré »: 0.0 ultra-clear optical glass .. 1.0 deep matte frost (0.2 default).
    pub glass_frost_level: f64,
    /// « Mode Clear »: no bar background, every widget floats in its own capsule.
    pub clear_mode: bool,
    /// The media transport icons in the accent colour instead of white.
    pub accent_controls: bool,
    /// « Onde sonore »: the playing app's level swells the glass bulge in the middle of the capsule (on by default).
    pub sound_wave: bool,
    /// « Encoche dynamique »: a black notch at the top centre of the main screen (a widget dropped there joins it).
    pub dynamic_notch: bool,
    /// « Mode Legacy »: the original Lucent look (Segoe UI, clear liquid glass at its first settings, bulge, medium bar).
    pub legacy_mode: bool,
    /// The look Legacy mode replaced, JSON (font, theme, size, glass), put back when it is turned off.
    pub legacy_backup: String,
    /// Quick Toggles: the switches the tile shows, in order (`wifi`, `bluetooth`, `hotspot`, `focus`, `mic`, `saver`,
    /// `dark`).
    pub quick_toggles: Vec<String>,
    /// « Paramètres du widget »: per widget instance, its own choices (instance -> key -> value). A missing key
    /// means the widget follows the global setting.
    pub widget_options: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    /// « Mode jeu »: a game in front (Steam, Epic, Riot, Xbox… folders), even in a window, hides the dock on its
    /// screen like a fullscreen app. On by default.
    pub game_mode: bool,
    /// « Changer l'icône… »: dock apps drawn with the user's own picture (app id -> `widget_media` file name).
    pub app_icons: std::collections::BTreeMap<String, String>,
    /// Volume change per wheel notch (%), on the media widget, the player and the app icons (fast spins: twice).
    pub volume_step: f64,
    /// Height of the music bulge (1 = default, 0 = flat, 2 = twice as tall).
    pub music_bulge: f64,
    /// « Ambiance Musique »: soft glow tinted by the playing track's cover art.
    pub music_ambiance: bool,
    /// « Ambiance Musique » on a solid theme paints the cover itself behind the bar; off: the theme, tinted with the
    /// cover's colours.
    pub ambiance_cover: bool,
    /// « Afficher les paroles »: the floating player shows the current line of the synced lyrics (LRCLIB). Off by
    /// default: it sends the playing track to lrclib.net.
    pub show_lyrics: bool,
    /// « Effet de bulle »: the capsule swells under the cursor (shader droplet + icon room).
    pub glass_bulge: bool,
    /// App icons grow and make room under the cursor (macOS magnification). Off: they stay put, the bubble remains.
    pub icon_magnify: bool,
    /// An app whose windows are all minimized has its dock icon faded to `minimized_opacity`.
    pub dim_minimized: bool,
    /// 0.2..=1.0, clamped on load.
    pub minimized_opacity: f64,
    /// « Visible dans les captures »: liquid glass refracts a still snapshot of the desktop so the dock
    /// can drop WDA_EXCLUDEFROMCAPTURE and show up in screenshots / streams.
    pub capture_visible: bool,
    /// Module Manager: widget modules switched off (their tiles leave the dock and the picker, layout kept).
    pub disabled_modules: Vec<String>,
    /// "all" = every app window on the dock; "monitor" = only windows on the dock's monitor.
    pub apps_scope: String,
    /// Dock app icons in this order (app ids); apps not listed follow in their usual order.
    pub app_order: Vec<String>,
    /// How many app icons the dock shows (0 = all).
    pub apps_max: u32,
    /// Percent per wheel notch over a dock app icon (that app's mixer volume): 1, 2 or 5.
    pub app_volume_step: u32,
    /// A lone Windows key press opens Lucent search instead of Start (off by default).
    pub win_key_search: bool,
    /// A lone Windows key press opens Lucent's Start menu instead of Windows' (on by default, Windows Start stays one more press away; wins over search).
    pub win_key_menu: bool,
    /// Alt+Tab opens Lucent's window switcher instead of Windows' (on by default).
    pub alt_tab: bool,
    /// Moving the mouse over the switcher selects the window under it (a click always works).
    pub alt_tab_hover: bool,
    /// Alt+Tab and the Windows key also work over administrator apps (`win32::admin_keys`, asks for rights once).
    pub admin_keys: bool,
    /// Hidden icons kept on the bar: exe names without `.exe`, lower case.
    pub tray_pinned: Vec<String>,
    /// Hidden icons panel size: "small" (16 px) | "medium" (default) | "large" (28 px) | "<14..=36>".
    pub tray_icon_size: String,
    /// Alt+Space opens Lucent search (off by default: it is Windows' window menu and PowerToys Run's shortcut).
    pub search_hotkey: bool,
    /// "float": windows go under the dock (full-height work area); "reserve": the dock's band is taken off the
    /// work area so maximized windows stop above it (only while the dock does not auto-hide).
    pub window_overlap: String,
    /// Distance between the dock and its screen edge, logical px (0 .. 48).
    pub dock_offset: f64,
    /// Extra space between the dock and maximized windows, in logical pixels.
    pub window_gap: f64,
    /// « Style de la barre : Pleine largeur »: a top / bottom dock spans its whole screen edge, flush with it (no offset),
    /// square corners, like the Windows taskbar. Side docks ignore it.
    pub full_width: bool,
    /// « Adaptative »: a floating capsule over the desktop that stretches to the whole edge while a maximized or
    /// fullscreen window shares its screen (wins over `full_width`).
    pub adaptive_bar: bool,
    /// Keep the adaptive bar stretched while any visible, uncloaked maximized window exists on the monitor.
    pub adaptive_keep_stretched: bool,
    /// Hide the in-bar media widget (width 0) while nothing is playing.
    pub hide_idle_media: bool,
    /// Windows key and Start button open the Search widget instead of the Start menu when Search is on the bar.
    pub win_key_opens_search: bool,
    /// Dynamically resize the Search widget left of the divider (40..260 px) so both sides stay balanced.
    pub auto_balance_search: bool,
    /// Keep the adaptive bar stretched when snapped split-screen windows fill the monitor.
    pub adaptive_split_stretch: bool,
    /// Only show sound wave and music ambiance on the monitor hosting the media app window.
    pub per_monitor_media: bool,
    /// Auto-hide motion: "slide" | "fade" | "scale" (« Moderne »: sinks while it shrinks and fades).
    pub auto_hide_style: String,
    /// « Contour » (every theme): the bar border, its inner lip, the tile rings and the glass rim. Off = no line at all.
    pub bar_outline: bool,
    /// Clock format: "auto" (the language decides) | "12h" | "24h" (any language).
    pub time_format: String,
    /// The clock's date order: "auto" (the language's) | "dmy" (31/12/2026) | "mdy" (12/31/2026) | "ymd" (2026-12-31).
    pub date_format: String,
    /// The dock's Start button picture: a `storage::media` file name (GIF / PNG / JPG / WebP in `widget_media`),
    /// `None` = the default mark.
    pub start_button_image_path: Option<String>,
    /// Use the Windows logo as the Start button's default mark.
    pub start_button_windows_logo: bool,
    /// Start button width in square tiles (1 .. 4), set by dragging its edge.
    pub start_button_width: f64,
    /// Fully round ends: a circle one tile wide, an oval when wider. Off = the app-icon square.
    pub start_button_round: bool,
    /// Where the Start button sits: the number of bar entries (apps group, widgets) before it; 0 = first.
    pub start_slot: u32,
    /// Each screen's bar has its own look (Settings › Appearance, « Bar on screen N »); off = one look everywhere.
    pub bars_per_screen: bool,
    /// Settings › Avancé « CSS personnalisé »: the user's own stylesheet, applied to the docks only (#15).
    /// Capped at `MAX_CUSTOM_CSS` bytes.
    pub custom_css: String,
    /// How the picture fills the Start button: "cover" | "contain".
    pub start_button_fit: String,
    /// Dock corner radius in px (cards follow concentrically).
    pub dock_radius: f64,
    /// Liquid-glass refraction strength multiplier (0.5 .. 2, 1 = calibrated default).
    pub glass_refraction: f64,
    /// Settings document revision, see `Settings::parse`.
    pub schema: u32,
    pub pomodoro_focus_minutes: u32,
    pub pomodoro_break_minutes: u32,
    pub world_clocks: Vec<WorldClock>,
    pub automations: Automations,
    pub providers: ProviderConfig,
    pub prayer: PrayerConfig,
}

impl Default for WorldClock {
    fn default() -> Self {
        Self { label: "NYC".into(), time_zone: "America/New_York".into() }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "beige".into(), // the Lucent icon colour; a new install starts in Lucent, not the WinGlass glass
            size: "medium".into(),
            position: "bottom".into(),
            desktop_double_click_icons: false,
            dock_snap: true,
            floating_dock_anchor: None,
            app_attention_flash: false,
            monitor: None,
            monitor_pinned: false,
            app_preview_controls: true,
            taskbar_mode: "completely_hidden".into(),
            hide_on_fullscreen: true,
            hide_on_maximized: false,
            desktop_only: false,
            gpu_preference: "auto".into(),
            keep_other_screens: false,
            lock_widgets: false,
            lock_bar_size: false,
            font: "Inter".into(),
            fullscreen_dwell_reveal: false,
            auto_hide_dock: true,
            dock_all_monitors: true,
            glass_all_monitors: false,
            hdr_glass: false,
            macos_window_animation: true,
            window_animation_style: "genie".into(),
            window_animation_speed: "normal".into(),
            glass_tint: "clear".into(),
            has_completed_setup: false,
            simulation: false,
            do_not_disturb: false,
            // « Lancer au démarrage de Windows » is on for a fresh install.
            launch_at_login: true,
            settings_always_on_top: false,
            eco_mode: crate::win32::os::low_end_pc(),
            accent: "#0A84FF".into(),
            bar_text: String::new(),
            language: "fr".into(),
            glass_frost_level: DEFAULT_FROST_LEVEL,
            clear_mode: false,
            accent_controls: false,
            sound_wave: true,
            dynamic_notch: false,
            legacy_mode: false,
            legacy_backup: String::new(),
            app_icons: std::collections::BTreeMap::new(),
            game_mode: true,
            quick_toggles: ["wifi", "bluetooth", "hotspot", "focus"].map(String::from).to_vec(),
            widget_options: std::collections::BTreeMap::new(),
            volume_step: 2.0,
            music_bulge: 1.0,
            music_ambiance: false,
            ambiance_cover: true,
            show_lyrics: false,
            glass_bulge: true,
            icon_magnify: true,
            dim_minimized: true,
            minimized_opacity: DEFAULT_MINIMIZED_OPACITY,
            capture_visible: false,
            // « Réseau » (live network speed) is off on a fresh install: the bar is not a speedometer.
            disabled_modules: vec!["network".into()],
            apps_scope: "all".into(),
            app_order: Vec::new(),
            apps_max: 0,
            app_volume_step: 5,
            win_key_search: false,
            alt_tab: true,
            alt_tab_hover: true,
            admin_keys: false,
            tray_pinned: Vec::new(),
            tray_icon_size: "medium".into(),
            win_key_menu: true, // on by default (also for WinGlass users, whose settings never had the key)
            search_hotkey: false,
            window_overlap: "float".into(),
            dock_offset: DEFAULT_DOCK_OFFSET,
            window_gap: 0.0,
            full_width: false,
            adaptive_bar: false,
            adaptive_keep_stretched: false,
            hide_idle_media: false,
            win_key_opens_search: false,
            auto_balance_search: false,
            adaptive_split_stretch: false,
            per_monitor_media: false,
            auto_hide_style: "slide".into(),
            bar_outline: true,
            time_format: "auto".into(),
            date_format: "auto".into(),
            start_button_image_path: None,
            start_button_windows_logo: false,
            start_button_width: 1.0,
            start_button_round: false,
            start_slot: 0,
            bars_per_screen: false,
            custom_css: String::new(),
            start_button_fit: "cover".into(),
            dock_radius: 22.0,
            glass_refraction: 1.0,
            schema: SCHEMA,
            pomodoro_focus_minutes: 25,
            pomodoro_break_minutes: 5,
            world_clocks: vec![
                WorldClock { label: "NYC".into(), time_zone: "America/New_York".into() },
                WorldClock { label: "LDN".into(), time_zone: "Europe/London".into() },
                WorldClock { label: "TYO".into(), time_zone: "Asia/Tokyo".into() },
            ],
            automations: Automations::default(),
            providers: ProviderConfig::default(),
            prayer: PrayerConfig::default(),
        }
    }
}

impl Settings {
    pub fn load(db: &Db) -> Settings {
        let Some(json) = db.kv_get("settings") else { return Settings::default() };
        let (settings, migrated) = Settings::parse(&json);
        if migrated {
            let _ = settings.save(db);
        }
        settings
    }

    /// Parse a stored document, upgrading older revisions. Returns `(settings, changed)`.
    /// Cut an oversized custom stylesheet at a character boundary.
    pub fn cap_custom_css(&mut self) {
        if self.custom_css.len() > MAX_CUSTOM_CSS {
            let mut end = MAX_CUSTOM_CSS;
            while !self.custom_css.is_char_boundary(end) {
                end -= 1;
            }
            self.custom_css.truncate(end);
        }
    }

    pub fn parse(json: &str) -> (Settings, bool) {
        let Ok(mut settings) = serde_json::from_str::<Settings>(json) else { return (Settings::default(), false) };
        // `#[serde(default)]` fills a missing `schema` with the current one, so read it raw.
        let raw = serde_json::from_str::<serde_json::Value>(json).ok();
        let stored = raw.as_ref().and_then(|v| v.get("schema").and_then(|s| s.as_u64())).unwrap_or(1) as u32;
        let migrated = stored < SCHEMA;
        // The old « Bannière large » flag became a free width; it showed at about 2.5 tiles.
        if raw.as_ref().is_some_and(|v| v.get("startButtonWide") == Some(&serde_json::Value::Bool(true)) && v.get("startButtonWidth").is_none()) {
            settings.start_button_width = 2.5;
        }
        settings.start_button_width = if settings.start_button_width.is_finite() { settings.start_button_width.clamp(1.0, MAX_START_WIDTH) } else { 1.0 };
        if stored < 2 && settings.taskbar_mode == "auto_hide" {
            // Revision 2: an auto-hidden Windows 11 taskbar still pops up over the dock when the
            // cursor touches the screen edge, so the old default becomes "completely hidden".
            // "native" (explicit choice, or set by the emergency hotkey) is left alone.
            settings.taskbar_mode = "completely_hidden".into();
        }
        if stored < 3 && settings.automations.pre_meeting_pause.minutes == 5 {
            // Revision 3: media pauses 2 minutes before a meeting (the old default was 5). A value
            // the user picked themselves is kept.
            settings.automations.pre_meeting_pause.minutes = 2;
        }
        if stored < 4 {
            // Revision 4: the 3-stop frost picker became the continuous « Clair ↔ Givré » slider, and
            // the CSS-only "ios-glass" theme gave way to the shader's Matte Liquid Glass.
            let frost = raw.as_ref().and_then(|v| v.get("glassFrost").and_then(|f| f.as_str()));
            settings.glass_frost_level = match frost {
                Some("subtle") => 0.25,
                Some("deep") => 0.9,
                _ => 0.5,
            };
            if settings.theme == "ios-glass" {
                settings.theme = "matte-glass".into();
            }
        }
        if stored < 5 && settings.glass_frost_level == 0.5 {
            // Revision 5: the default glass got clearer (0.5 -> 0.32). A level the user picked is kept.
            settings.glass_frost_level = 0.32;
        }
        if stored < 6 && settings.glass_frost_level == 0.32 {
            // Revision 6: crystal-clear default (0.32 -> 0.2). A level the user picked is kept.
            settings.glass_frost_level = DEFAULT_FROST_LEVEL;
        }
        if stored < 7 {
            // Revision 7: the first-launch Setup Wizard. An existing install has been set up already.
            settings.has_completed_setup = true;
        }
        if stored < 8 {
            // Revision 8: the Windows taskbar is hidden for everyone once (Lucent 2.0.2), whatever was picked before.
            // A choice made after that, the emergency hotkey included, is kept.
            settings.taskbar_mode = "completely_hidden".into();
        }
        if stored < 9 {
            // Revision 9 (3.0.6): simulation mode is turned off for everyone once; widgets show real data or their setup state.
            settings.simulation = false;
        }
        if stored < 10 {
            // Revision 10 (3.0.7): the Windows taskbar is hidden on the first start of this version, settings copied
            // from Lucent 2.x included. A choice made after that is kept.
            settings.taskbar_mode = "completely_hidden".into();
        }
        if stored < 11 {
            // Revision 11: a desktop PC (no battery at all) never shows the « plugged in » power tile. It stays one click
            // away in Settings › Modules. « Réseau » is off only on a fresh install: a bar that already shows it keeps it.
            if !crate::win32::power::has_battery() && !settings.disabled_modules.iter().any(|m| m == "battery") {
                settings.disabled_modules.push("battery".into());
            }
        }
        settings.glass_frost_level = if settings.glass_frost_level.is_finite() { settings.glass_frost_level.clamp(0.0, 1.0) } else { DEFAULT_FROST_LEVEL };
        settings.dock_radius = if settings.dock_radius.is_finite() { settings.dock_radius.clamp(8.0, 34.0) } else { 22.0 };
        settings.glass_refraction = if settings.glass_refraction.is_finite() { settings.glass_refraction.clamp(0.5, 2.0) } else { 1.0 };
        settings.minimized_opacity = if settings.minimized_opacity.is_finite() { settings.minimized_opacity.clamp(0.2, 1.0) } else { DEFAULT_MINIMIZED_OPACITY };
        settings.cap_custom_css();
        settings.floating_dock_anchor = settings.floating_dock_anchor.filter(|p| p.x.is_finite() && p.y.is_finite()).map(|p| DockAnchor { x: p.x.clamp(0.0, 1.0), y: p.y.clamp(0.0, 1.0) });
        settings.window_gap = if settings.window_gap.is_finite() { settings.window_gap.clamp(0.0, MAX_DOCK_OFFSET) } else { 0.0 };
        settings.dock_offset = if settings.dock_offset.is_finite() { settings.dock_offset.clamp(0.0, MAX_DRAG_OFFSET) } else { DEFAULT_DOCK_OFFSET };
        if !matches!(settings.app_volume_step, 1 | 2 | 5) {
            settings.app_volume_step = 5;
        }
        if !matches!(settings.time_format.as_str(), "12h" | "24h") {
            settings.time_format = "auto".into();
        }
        if !matches!(settings.date_format.as_str(), "dmy" | "mdy" | "ymd") {
            settings.date_format = "auto".into();
        }
        if !matches!(settings.gpu_preference.as_str(), "integrated" | "discrete") {
            settings.gpu_preference = "auto".into();
        }
        let valid_tray = matches!(settings.tray_icon_size.as_str(), "small" | "medium" | "large")
            || settings
                .tray_icon_size
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .is_some_and(|v| {
                    let n = v.round().clamp(MIN_TRAY_ICON_SIZE, MAX_TRAY_ICON_SIZE) as u32;
                    settings.tray_icon_size = n.to_string();
                    true
                });
        if !valid_tray {
            settings.tray_icon_size = "medium".into();
        }
        if !matches!(settings.auto_hide_style.as_str(), "fade" | "scale") {
            settings.auto_hide_style = "slide".into();
        }
        if !matches!(settings.position.as_str(), "top" | "left" | "right") {
            settings.position = "bottom".into();
        }
        if settings.window_overlap != "reserve" {
            settings.window_overlap = "float".into();
        }
        // Only a file this app stored itself (never a path) is shown as the Start button.
        settings.start_button_image_path.take_if(|name| !crate::storage::media::valid_name(name));
        if settings.start_button_fit != "contain" {
            settings.start_button_fit = "cover".into();
        }
        // Midnight Obsidian was removed (Lucent 2.0.5): its users get the matte Obsidian Black.
        if settings.theme == "midnight" {
            settings.theme = "obsidian".into();
        }
        // Frost White (« Blanc givré ») was removed: its users get the light matte Frost.
        if settings.theme == "white" {
            settings.theme = "frost".into();
        }
        settings.schema = SCHEMA;
        (settings, migrated)
    }

    pub fn save(&self, db: &Db) -> Result<(), String> {
        let json = serde_json::to_string(self).map_err(|e| e.to_string())?;
        db.kv_set("settings", &json).map_err(|e| e.to_string())
    }

    /// Select a built-in Start icon in place of any custom picture. Returns true if the selection changed.
    pub fn use_builtin_start_icon(&mut self, windows: bool) -> bool {
        let had_picture = self.start_button_image_path.take().is_some();
        let previous_windows = std::mem::replace(&mut self.start_button_windows_logo, windows);
        had_picture || previous_windows != windows
    }

    /// The liquid-glass backdrop is captured only while the bar itself is drawn: Mode Clear removes it.
    pub fn uses_glass_capture(&self) -> bool {
        matches!(self.theme.as_str(), "liquid-glass" | "matte-glass") && !self.clear_mode
    }

    /// The dock's band comes off the work area: « Réserver l'espace » with a dock that stays on screen.
    pub fn reserves_space(&self) -> bool {
        self.window_overlap == "reserve" && !self.auto_hide_dock
    }

    /// Thickness of the reserved band in logical pixels. Only the outer offset moves the dock.
    pub fn reserved_thickness(&self) -> f64 {
        self.dock_height() + self.edge_offset() + self.window_gap
    }

    /// A full-width bar: the setting on a top / bottom dock (side docks stay columns).
    pub fn full_bar(&self) -> bool {
        self.full_width && !self.adaptive_bar && !self.side()
    }

    /// A left / right dock.
    pub fn side(&self) -> bool {
        matches!(self.position.as_str(), "left" | "right")
    }

    /// The dock's distance from its screen edge, logical px: a full-width bar sits flush with it.
    pub fn edge_offset(&self) -> f64 {
        if self.full_bar() {
            0.0
        } else if self.adaptive_bar && !self.side() {
            // The adaptive bar lifts its own capsule by up to `adaptive_lift` inside the window, which sits flush.
            (self.dock_offset - self.adaptive_lift()).max(0.0)
        } else {
            self.dock_offset
        }
    }

    /// The part of the offset an adaptive bar animates itself (0 once stretched).
    pub fn adaptive_lift(&self) -> f64 {
        if self.adaptive_bar && !self.side() { self.dock_offset.min(MAX_DOCK_OFFSET) } else { 0.0 }
    }

    /// A top dock (menus and flyouts open downward).
    pub fn top(&self) -> bool {
        self.position == "top"
    }

    /// Dock bar height in logical pixels for the size preset.
    pub fn dock_height(&self) -> f64 {
        self.dock_content_height() + self.dock_extra_height()
    }

    pub fn dock_content_height(&self) -> f64 {
        // « 62/14 »: a scale dragged by its ends (62) plus room added by its top rim (14), CSS px.
        let (scale, _) = self.size.split_once('/').unwrap_or((self.size.as_str(), "0"));
        match scale {
            "xs" => 34.0,
            "compact" => 40.0,
            "large" => 58.0,
            n => n.parse::<f64>().ok().filter(|v| !v.is_nan()).unwrap_or(48.0).clamp(MIN_BAR_HEIGHT, MAX_BAR_HEIGHT),
        }
    }

    pub fn dock_extra_height(&self) -> f64 {
        self.size
            .split_once('/')
            .and_then(|(_, extra)| extra.parse::<f64>().ok())
            .filter(|v| !v.is_nan())
            .unwrap_or(0.0)
            .clamp(0.0, MAX_BAR_EXTRA)
    }

    pub fn set_dock_content_height(&mut self, height: f64) {
        let height = height.clamp(MIN_BAR_HEIGHT, MAX_BAR_HEIGHT);
        if height.is_nan() || height == self.dock_content_height() {
            return;
        }
        let scale = height.to_string();
        let extra = self.dock_extra_height();
        self.size = if extra > 0.0 { format!("{scale}/{extra}") } else { scale };
    }

    pub fn set_dock_extra_height(&mut self, extra: f64) {
        let extra = extra.clamp(0.0, MAX_BAR_EXTRA);
        if extra.is_nan() || extra == self.dock_extra_height() {
            return;
        }
        let (scale, _) = self.size.split_once('/').unwrap_or((self.size.as_str(), "0"));
        self.size = if extra > 0.0 { format!("{scale}/{extra}") } else { scale.to_owned() };
    }
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_FROST_LEVEL, DEFAULT_MINIMIZED_OPACITY, MAX_CUSTOM_CSS, MAX_DOCK_OFFSET, Settings};

    #[test]
    fn built_in_start_buttons_replace_the_picture_and_reset_the_logo() {
        let mut settings = Settings {
            start_button_image_path: Some("frame-17.gif".into()),
            ..Settings::default()
        };
        assert!(settings.use_builtin_start_icon(true));
        assert!(settings.start_button_windows_logo);
        assert!(settings.start_button_image_path.is_none());
        assert!(!settings.use_builtin_start_icon(true));

        assert!(settings.use_builtin_start_icon(false));
        assert!(!settings.start_button_windows_logo);
        assert!(!settings.use_builtin_start_icon(false));
    }

    #[test]
    fn the_start_button_picture_is_only_ever_one_of_our_media_files() {
        let (s, _) = Settings::parse(r#"{"schema":7,"startButtonImagePath":"frame-17.gif","startButtonWide":true,"startButtonFit":"contain"}"#);
        assert_eq!(s.start_button_image_path.as_deref(), Some("frame-17.gif"));
        assert_eq!(s.start_button_width, 2.5);
        assert_eq!(s.start_button_fit, "contain");
        let (s, _) = Settings::parse(r#"{"schema":7,"startButtonWidth":99}"#);
        assert_eq!(s.start_button_width, 20.0);
        let (s, _) = Settings::parse(r#"{"schema":7,"startButtonImagePath":"..\lucent.db","startButtonFit":"stretch"}"#);
        assert_eq!(s.start_button_image_path, None);
        assert_eq!(s.start_button_fit, "cover");
        let d = Settings::default();
        assert_eq!((d.start_button_image_path, d.start_button_width, d.start_button_fit.as_str()), (None, 1.0, "cover"));
    }

    #[test]
    fn custom_css_is_capped_on_a_character_boundary() {
        let mut s = Settings { custom_css: "é".repeat(MAX_CUSTOM_CSS), ..Settings::default() };
        s.cap_custom_css();
        assert!(s.custom_css.len() <= MAX_CUSTOM_CSS && s.custom_css.chars().all(|c| c == 'é'));
        let (loaded, _) = Settings::parse(&format!(r#"{{"customCss":"{}"}}"#, "a".repeat(MAX_CUSTOM_CSS + 10)));
        assert_eq!(loaded.custom_css.len(), MAX_CUSTOM_CSS);
        assert!(!Settings::default().monitor_pinned, "the dock keeps following the cursor until a screen is picked");
    }

    #[test]
    fn window_gap_extends_only_the_reserved_band() {
        let (mut s, _) = Settings::parse(r#"{"schema":9,"dockOffset":7,"size":"64"}"#);
        assert_eq!(s.window_gap, 0.0);
        for edge in ["bottom", "top", "left", "right"] {
            s.position = edge.into();
            s.window_gap = 11.0;
            assert_eq!(s.edge_offset(), 7.0);
            assert_eq!(s.reserved_thickness(), 82.0);
        }
        s.position = "bottom".into();
        s.full_width = true;
        assert_eq!(s.reserved_thickness(), 75.0);
        s.adaptive_bar = true;
        assert_eq!(s.reserved_thickness(), 75.0);
        assert_eq!(Settings::parse(r#"{"windowGap":-2}"#).0.window_gap, 0.0);
        assert_eq!(Settings::parse(r#"{"windowGap":90}"#).0.window_gap, MAX_DOCK_OFFSET);
    }

    #[test]
    fn dock_offset_and_overlap_are_clamped_and_reserve_needs_a_dock_that_stays() {
        let d = Settings::default();
        assert_eq!((d.dock_offset, d.window_overlap.as_str(), d.search_hotkey), (10.0, "float", false));
        let (s, _) = Settings::parse(r#"{"schema":8,"dockOffset":9999,"windowOverlap":"half","autoHideDock":false}"#);
        assert_eq!((s.dock_offset, s.window_overlap.as_str()), (4000.0, "float"));
        assert!(!s.reserves_space());
        let (s, _) = Settings::parse(r#"{"schema":8,"dockOffset":-3,"windowOverlap":"reserve","autoHideDock":false}"#);
        assert_eq!(s.dock_offset, 0.0);
        assert!(s.reserves_space());
        let (s, _) = Settings::parse(r#"{"schema":8,"windowOverlap":"reserve","autoHideDock":true}"#);
        assert!(!s.reserves_space(), "an auto-hiding dock never keeps a band of the screen");
        let (s, _) = Settings::parse(r#"{"schema":8,"simulation":true}"#);
        assert!(!s.simulation, "revision 9 turns simulation off");
        let (s, _) = Settings::parse(r#"{"schema":9,"simulation":true}"#);
        assert!(s.simulation, "a choice made after revision 9 is kept");
        let (s, _) = Settings::parse(r#"{"schema":8,"timeFormat":"24h"}"#);
        assert_eq!(s.time_format, "24h");
        let (s, _) = Settings::parse(r#"{"schema":8,"timeFormat":"25h"}"#);
        assert_eq!((s.time_format.as_str(), d.time_format.as_str()), ("auto", "auto"));
        assert_eq!(Settings::parse(r#"{"appVolumeStep":1}"#).0.app_volume_step, 1);
        assert_eq!(Settings::parse(r#"{"appVolumeStep":2}"#).0.app_volume_step, 2);
        assert_eq!(Settings::parse(r#"{"appVolumeStep":0}"#).0.app_volume_step, 5);
        assert_eq!(Settings::parse(r#"{"appVolumeStep":99}"#).0.app_volume_step, 5);
    }

    #[test]
    fn minimized_apps_fade_by_default_and_the_opacity_is_clamped() {
        let d = Settings::default();
        assert_eq!((d.dim_minimized, d.minimized_opacity), (true, DEFAULT_MINIMIZED_OPACITY));
        let (s, _) = Settings::parse(r#"{"schema":8}"#);
        assert_eq!((s.dim_minimized, s.minimized_opacity), (true, DEFAULT_MINIMIZED_OPACITY), "a file without the keys keeps the fade");
        let (s, _) = Settings::parse(r#"{"schema":8,"dimMinimized":false,"minimizedOpacity":0.4}"#);
        assert_eq!((s.dim_minimized, s.minimized_opacity), (false, 0.4));
        assert_eq!(Settings::parse(r#"{"schema":8,"minimizedOpacity":0}"#).0.minimized_opacity, 0.2);
        assert_eq!(Settings::parse(r#"{"schema":8,"minimizedOpacity":5}"#).0.minimized_opacity, 1.0);
        // The Settings slider snaps to multiples of 0.04: the default is one of them, so it can be picked again.
        assert_eq!((DEFAULT_MINIMIZED_OPACITY / 0.04).round() * 0.04, DEFAULT_MINIMIZED_OPACITY);
    }

    #[test]
    fn first_launch_is_french_lucent_beige_with_hidden_taskbar() {
        let s = Settings::default();
        assert_eq!(s.language, "fr");
        assert_eq!(s.theme, "beige");
        assert!(s.win_key_menu);
        assert!(Settings::parse(r#"{"theme":"black"}"#).0.win_key_menu, "a WinGlass settings file without the key gets it on");
        assert_eq!(s.glass_frost_level, DEFAULT_FROST_LEVEL);
        assert!(s.launch_at_login);
        assert_eq!(s.taskbar_mode, "completely_hidden");
        assert_eq!(s.position, "bottom");
    }

    #[test]
    fn documents_from_v1_gain_the_new_defaults() {
        let v1 = r#"{"theme":"midnight","size":"large","position":"top","taskbarMode":"native"}"#;
        let s: Settings = serde_json::from_str(v1).expect("v1 settings parse");
        assert_eq!(s.theme, "midnight");
        assert_eq!(s.dock_height(), 58.0);
        assert_eq!(s.language, "fr");
        assert_eq!(s.glass_frost_level, DEFAULT_FROST_LEVEL);
    }

    #[test]
    fn old_auto_hide_default_migrates_to_completely_hidden_once() {
        let (s, changed) = Settings::parse(r#"{"theme":"liquid-glass","taskbarMode":"auto_hide"}"#);
        assert!(changed);
        assert_eq!(s.taskbar_mode, "completely_hidden");
        // Revision 8 hides it for everyone once, an older "native" included.
        let (s, _) = Settings::parse(r#"{"schema":7,"taskbarMode":"native"}"#);
        assert_eq!(s.taskbar_mode, "completely_hidden");
        // Revision 10 does it again on the first start of 3.0.7 (a Lucent 2.x profile included).
        let (s, changed) = Settings::parse(r#"{"schema":9,"taskbarMode":"native"}"#);
        assert!(changed);
        assert_eq!(s.taskbar_mode, "completely_hidden");
        // A current document keeps whatever the user picked, auto-hide and native (emergency hotkey) included.
        for mode in ["auto_hide", "native"] {
            let current = serde_json::to_string(&Settings { taskbar_mode: mode.into(), ..Settings::default() }).unwrap();
            let (s, changed) = Settings::parse(&current);
            assert!(!changed);
            assert_eq!(s.taskbar_mode, mode);
        }
    }

    #[test]
    fn meeting_pause_moves_to_two_minutes_and_ai_warnings_gain_a_critical_level() {
        let (s, changed) = Settings::parse(r#"{"schema":2,"automations":{"preMeetingPause":{"enabled":true,"minutes":5}}}"#);
        assert!(changed);
        assert_eq!(s.automations.pre_meeting_pause.minutes, 2);
        assert_eq!(s.automations.ai_limit_warning.threshold_percent, 85.0);
        assert_eq!(s.automations.ai_limit_warning.critical_percent, 95.0);
        // A custom lead time survives.
        let (s, _) = Settings::parse(r#"{"schema":2,"automations":{"preMeetingPause":{"enabled":true,"minutes":10}}}"#);
        assert_eq!(s.automations.pre_meeting_pause.minutes, 10);
        assert_eq!(Settings::default().automations.pre_meeting_pause.minutes, 2);
    }

    #[test]
    fn size_presets_map_to_dock_heights() {
        let mut s = Settings::default();
        for (size, height) in [("xs", 34.0), ("compact", 40.0), ("medium", 48.0), ("large", 58.0)] {
            s.size = size.into();
            assert_eq!(s.dock_height(), height);
        }
    }

    #[test]
    fn settings_window_pinning_is_opt_in_and_persists() {
        let (mut settings, _) = Settings::parse("{}");
        assert!(!settings.settings_always_on_top);
        settings.settings_always_on_top = true;
        let (saved, _) = Settings::parse(&serde_json::to_string(&settings).unwrap());
        assert!(saved.settings_always_on_top);
    }

    #[test]
    fn language_round_trips_in_camel_case() {
        let mut s = Settings::default();
        s.language = "en".into();
        s.glass_frost_level = 0.75;
        let json = serde_json::to_string(&s).expect("serialize");
        assert!(json.contains(r#""language":"en""#) && json.contains(r#""glassFrostLevel":0.75"#));
        let back: Settings = serde_json::from_str(&json).expect("parse");
        assert_eq!((back.language.as_str(), back.glass_frost_level), ("en", 0.75));
    }

    #[test]
    fn frost_presets_become_slider_levels_and_ios_glass_becomes_matte() {
        for (frost, level) in [("subtle", 0.25), ("balanced", DEFAULT_FROST_LEVEL), ("deep", 0.9)] {
            let (s, changed) = Settings::parse(&format!(r#"{{"schema":3,"theme":"ios-glass","glassFrost":"{frost}"}}"#));
            assert!(changed);
            assert_eq!((s.theme.as_str(), s.glass_frost_level), ("matte-glass", level));
            assert!(s.uses_glass_capture());
        }
        // v0.4.0's untouched 0.5 default becomes the current clear default; a picked level stays.
        let (s, changed) = Settings::parse(r#"{"schema":4,"glassFrostLevel":0.5,"launchAtLogin":false}"#);
        assert!(changed);
        assert_eq!(s.glass_frost_level, DEFAULT_FROST_LEVEL);
        assert!(!s.launch_at_login, "an existing install keeps its autostart choice");
        let (s, _) = Settings::parse(r#"{"schema":4,"glassFrostLevel":0.7}"#);
        assert_eq!(s.glass_frost_level, 0.7);
        // Schema 5's untouched 0.32 default becomes 0.2; a picked level stays.
        let (s, changed) = Settings::parse(r#"{"schema":5,"glassFrostLevel":0.32}"#);
        assert!(changed);
        assert_eq!(s.glass_frost_level, DEFAULT_FROST_LEVEL);
        let (s, _) = Settings::parse(r#"{"schema":5,"glassFrostLevel":0.45}"#);
        assert_eq!(s.glass_frost_level, 0.45);
        // A current document keeps its level (clamped) and theme.
        let (s, changed) = Settings::parse(r#"{"schema":11,"theme":"rose","glassFrostLevel":3.0}"#);
        assert!(!changed);
        assert_eq!((s.theme.as_str(), s.glass_frost_level), ("rose", 1.0));
        // The removed Frost White theme loads as Frost.
        assert_eq!(Settings::parse(r#"{"schema":8,"theme":"white"}"#).0.theme, "frost");
        // The removed Midnight Obsidian theme loads as Obsidian Black.
        assert_eq!(Settings::parse(r#"{"schema":8,"theme":"midnight"}"#).0.theme, "obsidian");
        assert!(!s.uses_glass_capture());
    }

    #[test]
    fn only_a_fresh_install_runs_the_setup_wizard() {
        assert!(!Settings::default().has_completed_setup);
        let (s, changed) = Settings::parse(r#"{"schema":6,"theme":"midnight"}"#);
        assert!(changed && s.has_completed_setup, "an existing install skips the wizard");
        assert_eq!((s.window_animation_style.as_str(), s.glass_tint.as_str()), ("genie", "clear"));
        let (s, _) = Settings::parse(r#"{"schema":7,"hasCompletedSetup":false}"#);
        assert!(!s.has_completed_setup, "a wizard left unfinished comes back");
    }

    #[test]
    fn revision_eleven_hides_a_desktops_power_tile() {
        // A schema-10 document (what every install before this build has) gains both modules off, once.
        let (s, changed) = Settings::parse(r#"{"schema":10,"disabledModules":[]}"#);
        assert!(changed);
        assert!(!s.disabled_modules.iter().any(|m| m == "network"), "{:?}", s.disabled_modules);
        assert_eq!(s.disabled_modules.iter().any(|m| m == "battery"), !crate::win32::power::has_battery());
        // A document already at revision 11 keeps exactly what the user turned on or off.
        let (s, _) = Settings::parse(r#"{"schema":11,"disabledModules":["bluetooth"]}"#);
        assert_eq!(s.disabled_modules, vec!["bluetooth".to_string()]);
        assert_eq!(Settings::default().disabled_modules, vec!["network".to_string()]);
    }

    #[test]
    fn the_gpu_preference_is_one_of_three_values() {
        assert_eq!(Settings::default().gpu_preference, "auto");
        assert_eq!(Settings::parse(r#"{"schema":11,"gpuPreference":"integrated"}"#).0.gpu_preference, "integrated");
        assert_eq!(Settings::parse(r#"{"schema":11,"gpuPreference":"discrete"}"#).0.gpu_preference, "discrete");
        assert_eq!(Settings::parse(r#"{"schema":11,"gpuPreference":"bogus"}"#).0.gpu_preference, "auto");
    }

    #[test]
    fn tray_icon_size_validates_against_small_medium_large() {
        assert_eq!(Settings::default().tray_icon_size, "medium");
        assert_eq!(Settings::parse(r#"{"schema":11,"trayIconSize":"small"}"#).0.tray_icon_size, "small");
        assert_eq!(Settings::parse(r#"{"schema":11,"trayIconSize":"medium"}"#).0.tray_icon_size, "medium");
        assert_eq!(Settings::parse(r#"{"schema":11,"trayIconSize":"large"}"#).0.tray_icon_size, "large");
        assert_eq!(Settings::parse(r#"{"schema":11,"trayIconSize":"20"}"#).0.tray_icon_size, "20");
        assert_eq!(Settings::parse(r#"{"schema":11,"trayIconSize":"24.6"}"#).0.tray_icon_size, "25");
        assert_eq!(Settings::parse(r#"{"schema":11,"trayIconSize":"99"}"#).0.tray_icon_size, "36");
        assert_eq!(Settings::parse(r#"{"schema":11,"trayIconSize":"4"}"#).0.tray_icon_size, "14");
        assert_eq!(Settings::parse(r#"{"schema":11,"trayIconSize":"NaN"}"#).0.tray_icon_size, "medium");
        assert_eq!(Settings::parse(r#"{"schema":11,"trayIconSize":"huge"}"#).0.tray_icon_size, "medium");
    }
}
