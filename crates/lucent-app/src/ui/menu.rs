//! The dock's glass context menu (ContextMenu.tsx): localized entries and their geometry, CSS px in the window.
//! Rows 28 px inset 6 px in a 20 px-radius panel, separators 1 px with 4 px around, at least 230 px wide; it opens
//! above the cursor (bottom dock) toward the reading end and stays inside the window.

use lucent_core::i18n::{self, Dock, Lang};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    NewWindow,
    /// « Exécuter en tant qu'administrateur » (Windows asks through its UAC prompt).
    RunAsAdmin,
    Close,
    /// « Fin de tâche »: ends the app's processes, like Task Manager (the middle click does the same).
    EndTask,
    Pin,
    Unpin,
    /// The widget picker.
    AddWidgets,
    Settings,
    Quit,
    /// « Retirer <widget> » (Lucent's widget menu): the widget melts out of the bar.
    RemoveWidget,
    /// « Verrouiller les widgets » / « Déverrouiller »: no dragging, resizing or removing.
    LockWidgets,
    /// Start button: pick a picture or GIF for it, or go back to the Lucent mark.
    StartPicture,
    StartPictureReset,
    /// Start button: its shape.
    StartSquare,
    StartCircle,
    StartOval,
    /// Pin choices: the dock, Lucent's Start menu, or both.
    PinStart,
    UnpinStart,
    PinBoth,
    /// Image widget: pick its picture; float a copy of it over every window.
    FramePicture,
    FloatPicture,
    /// Start button: pick a picture and float it.
    FloatNew,
    /// « Désinstaller »: asks once more in place (the row becomes « Oui, désinstaller X »).
    Uninstall,
    UninstallConfirm,
    /// « Changer l'icône… » / « Icône d'origine » on a dock app.
    AppIcon,
    AppIconReset,
    /// « Gestionnaire des tâches » (right click on the bar, like the Windows taskbar).
    TaskManager,
    /// Undo the last change made to the bar (layout, settings, pins).
    Undo,
    /// « Position » rows on the bar's own menu: move the bar to that screen edge.
    PosBottom,
    PosTop,
    PosLeft,
    PosRight,
    /// A background app's own right-click menu (hidden icons).
    AppMenu,
    /// Start menu power choices; Restart / Shut down ask once more in place (the row becomes the question).
    Lock,
    Sleep,
    Restart,
    Shutdown,
    RestartConfirm,
    ShutdownConfirm,
}

/// The four edges for the bar's own menu, the current one checked; `position` is `Settings::position`.
pub fn position_entries(lang: Lang, position: &str) -> Vec<Entry> {
    let rows = [(Action::PosBottom, "bottom", "menu.bottom"), (Action::PosTop, "top", "menu.top"), (Action::PosLeft, "left", "menu.left"), (Action::PosRight, "right", "menu.right")];
    rows.iter().enumerate().map(|(i, &(a, edge, key))| entry(a, i18n::ui(lang, key), if edge == position { '\u{E73E}' } else { ' ' }, true, i == 0)).collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Entry {
    pub action: Action,
    pub label: &'static str,
    /// Segoe Fluent Icons / MDL2 Assets code point.
    pub icon: char,
    pub enabled: bool,
    pub separator_before: bool,
}

/// What the menu was opened on.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// An app, by dock id.
    App(String),
    /// A widget tile, by its index on this dock.
    Widget(usize),
    /// The Start button.
    Start,
    Dock,
    /// A hidden icon (notification area app): its tray id and its pin name.
    Tray { id: String, pin: String },
    /// The Start menu's power button.
    Power,
}

pub const ROW_H: f32 = 28.0;
pub const PAD_Y: f32 = 6.0;
pub const ROW_INSET: f32 = 6.0;
pub const SEP_H: f32 = 9.0;
pub const MIN_W: f32 = 230.0;
pub const RADIUS: f32 = 20.0;
/// Label start inside a row: 8 px padding, 16 px icon box, 8 px gap.
pub const LABEL_X: f32 = 32.0;

impl Action {
    /// One of the four bar-edge choices (drawn as one row of icons).
    pub fn is_edge(self) -> bool {
        matches!(self, Action::PosBottom | Action::PosTop | Action::PosLeft | Action::PosRight)
    }

    /// The Lucide icon of the original app's menus (`lucide-react`); the Segoe glyph stays as the fallback.
    /// None: the row's own glyph (the position rows: a check on the current edge, blank on the others).
    pub fn lucide(self) -> Option<&'static str> {
        Some(match self {
            Action::Open => "external-link",
            Action::NewWindow => "app-window",
            Action::RunAsAdmin => "shield",
            Action::Close => "x",
            Action::EndTask => "circle-x",
            Action::Pin | Action::PinStart | Action::PinBoth => "pin",
            Action::Unpin | Action::UnpinStart => "pin-off",
            Action::AddWidgets => "layout-grid",
            Action::Settings => "settings",
            Action::Quit => "power",
            Action::RemoveWidget => "trash-2",
            Action::LockWidgets => "lock",
            Action::StartPicture => "image-plus",
            Action::StartPictureReset => "image",
            Action::FramePicture => "image-plus",
            Action::FloatPicture | Action::FloatNew => "picture-in-picture-2",
            Action::Uninstall | Action::UninstallConfirm => "trash-2",
            Action::AppIcon => "image-plus",
            Action::AppIconReset => "image",
            Action::TaskManager => "activity",
            Action::Undo => "undo-2",
            Action::AppMenu => "list",
            Action::Lock => "lock",
            Action::Sleep => "moon",
            Action::Restart | Action::RestartConfirm => "rotate-cw",
            Action::Shutdown | Action::ShutdownConfirm => "power",
            Action::PosBottom | Action::PosTop | Action::PosLeft | Action::PosRight | Action::StartSquare | Action::StartCircle | Action::StartOval => return None,
        })
    }
}

fn entry(action: Action, label: &'static str, icon: char, enabled: bool, separator_before: bool) -> Entry {
    Entry { action, label, icon, enabled, separator_before }
}

/// On an app icon: Open (New window once it runs), Close window(s), then the pin choices (dock, Start menu, both).
#[cfg(test)]
pub fn app_entries(lang: Lang, windows: usize, can_launch: bool, pinned: bool) -> Vec<Entry> {
    app_entries_with(lang, windows, can_launch, pinned, None)
}

/// `app_entries` plus the Start menu pins (`in_start`: None = no Start menu choice offered).
pub fn app_entries_with(lang: Lang, windows: usize, can_launch: bool, pinned: bool, in_start: Option<bool>) -> Vec<Entry> {
    let mut e = vec![if windows > 0 {
        entry(Action::NewWindow, i18n::dock(lang, Dock::NewWindow), '\u{E78B}', can_launch, false)
    } else {
        entry(Action::Open, i18n::dock(lang, Dock::Open), '\u{E8A7}', can_launch, false)
    }];
    if can_launch {
        e.push(entry(Action::RunAsAdmin, i18n::ui(lang, "menu.runAsAdmin"), '\u{E7EF}', true, false));
    }
    if windows > 0 {
        let label = i18n::dock(lang, if windows == 1 { Dock::CloseWindow } else { Dock::CloseWindows });
        e.push(entry(Action::Close, label, '\u{E711}', true, false));
        e.push(entry(Action::EndTask, i18n::ui(lang, "menu.endTask"), '\u{E74D}', true, false));
    }
    e.push(if pinned {
        entry(Action::Unpin, i18n::dock(lang, Dock::Unpin), '\u{E77A}', true, true)
    } else {
        entry(Action::Pin, i18n::dock(lang, Dock::Pin), '\u{E718}', can_launch, true)
    });
    match in_start {
        Some(true) => e.push(entry(Action::UnpinStart, i18n::ui(lang, "menu.unpinStart"), '\u{E77A}', true, false)),
        Some(false) => {
            e.push(entry(Action::PinStart, i18n::ui(lang, "menu.pinStart"), '\u{E840}', can_launch, false));
            if !pinned {
                e.push(entry(Action::PinBoth, i18n::ui(lang, "menu.pinBoth"), '\u{E718}', can_launch, false));
            }
        }
        None => {}
    }
    if can_launch {
        e.push(entry(Action::Uninstall, i18n::ui(lang, "apps.uninstall"), '', true, true));
    }
    e
}

/// On a widget (Lucent's « Retirer Cadre image » menu): remove it, then the bar's own entries.
/// `frame`: an Image widget (Some), with a picture file it can float (true).
pub fn widget_entries(lang: Lang, name: &'static str, frame: Option<bool>, locked: bool) -> Vec<Entry> {
    let mut e = Vec::new();
    if let Some(has_file) = frame {
        e.push(entry(Action::FramePicture, i18n::ui(lang, "menu.framePicture"), '\u{EB9F}', true, false));
        if has_file {
            e.push(entry(Action::FloatPicture, i18n::ui(lang, "menu.floatPicture"), '\u{E8A7}', true, false));
        }
    }
    if !locked {
        e.push(entry(Action::RemoveWidget, name, '\u{E74D}', true, frame.is_some()));
    }
    e.push(entry(Action::LockWidgets, i18n::ui(lang, if locked { "settings.unlockWidgets" } else { "settings.lockWidgets" }), '\u{E72E}', true, false));
    let mut rest = dock_entries(lang);
    rest[0].separator_before = true;
    e.extend(rest);
    e
}

/// The Start button's shapes, the current one checked. A side bar has no room for the oval.
pub fn shape_entries(lang: Lang, round: bool, width: f64, side: bool) -> Vec<Entry> {
    let now = if !round { Action::StartSquare } else if width > 1.0 && !side { Action::StartOval } else { Action::StartCircle };
    let rows = [(Action::StartSquare, "Bouton carré", "Square button"), (Action::StartCircle, "Bouton rond", "Circle button"), (Action::StartOval, "Bouton ovale", "Oval button")];
    let shown = if side { 2 } else { 3 };
    rows[..shown].iter().enumerate().map(|(i, &(a, fr, en))| entry(a, match (lang, a) {
        (Lang::Zh, Action::StartSquare) => "方形按钮",
        (Lang::Zh, Action::StartCircle) => "圆形按钮",
        (Lang::Zh, Action::StartOval) => "椭圆形按钮",
        _ => i18n::bi(lang, fr, en),
    }, if a == now { '\u{E73E}' } else { ' ' }, true, i == 0)).collect()
}

/// On the Start button: its picture, then the bar's own entries.
pub fn start_entries(lang: Lang, has_picture: bool) -> Vec<Entry> {
    let mut e = vec![entry(Action::StartPicture, i18n::ui(lang, "menu.startPicture"), '\u{EB9F}', true, false)];
    if has_picture {
        e.push(entry(Action::StartPictureReset, i18n::ui(lang, "menu.startPictureReset"), '\u{E7A7}', true, false));
    }
    e.push(entry(Action::FloatNew, i18n::ui(lang, "menu.floatNew"), '\u{E8A7}', true, false));
    let mut rest = dock_entries(lang);
    rest[0].separator_before = true;
    e.extend(rest);
    e
}

/// On the Start button or the bar itself.
pub fn dock_entries(lang: Lang) -> Vec<Entry> {
    vec![
        entry(Action::Undo, i18n::bi(lang, "Annuler la dernière action", "Undo last change"), '\u{E7A7}', true, false),
        entry(Action::AddWidgets, i18n::ui(lang, "menu.addWidgets"), '\u{E710}', true, false),
        entry(Action::TaskManager, i18n::ui(lang, "winx.taskmgr"), '\u{E9D9}', true, false),
        entry(Action::Settings, i18n::dock(lang, Dock::Settings), '\u{E713}', true, false), entry(Action::Quit, i18n::dock(lang, Dock::RestoreQuit), '\u{E7E8}', true, true)]
}

#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub target: Target,
    pub anchor_y: f32,
    pub entries: Vec<Entry>,
    /// Panel `[x, y, w, h]`.
    pub rect: [f32; 4],
    /// One row rect per entry.
    pub rows: Vec<[f32; 4]>,
    /// Separator lines.
    pub seps: Vec<[f32; 4]>,
    pub hover: Option<usize>,
}

impl Menu {
    /// Keep the panel and all input rectangles together when its host window grows.
    pub fn fit_vertical(&mut self, lo: f32, hi: f32, below: bool) {
        let height = self.rect[3];
        let gap = ((hi - lo - height) * 0.5).clamp(0.0, 8.0);
        let first = lo + gap;
        let last = (hi - gap - height).max(first);
        let above_y = self.anchor_y - 4.0 - height;
        let below_y = self.anchor_y + 4.0;
        let preferred = match (above_y >= first, below_y <= last) {
            (true, false) => above_y,
            (false, true) => below_y,
            _ if below => below_y,
            _ => above_y,
        };
        let y = preferred.clamp(first, last);
        let dy = y - self.rect[1];
        self.rect[1] = y;
        for r in self.rows.iter_mut().chain(&mut self.seps) {
            r[1] += dy;
        }
    }


    /// `label_w`: the widest label (CSS px); `anchor`: the cursor; `bounds`: the window size; all CSS px.
    #[cfg(test)]
    pub fn new(target: Target, entries: Vec<Entry>, label_w: f32, anchor: (f32, f32), bounds: (f32, f32), rtl: bool) -> Menu {
        Menu::placed(target, entries, label_w, anchor, bounds, rtl, false)
    }

    /// `below`: a top dock opens its menu under the cursor.
    pub fn placed(target: Target, entries: Vec<Entry>, label_w: f32, anchor: (f32, f32), bounds: (f32, f32), rtl: bool, below: bool) -> Menu {
        let w = (2.0 * ROW_INSET + LABEL_X + label_w + 8.0).max(MIN_W).min(bounds.0 - 16.0);
        // The edge choices share one row of four cells (icons only).
        let joined = |i: usize| i > 0 && entries[i].action.is_edge() && entries[i - 1].action.is_edge();
        let h = 2.0 * PAD_Y + entries.iter().enumerate().filter(|&(i, _)| !joined(i)).map(|(_, e)| ROW_H + if e.separator_before { SEP_H } else { 0.0 }).sum::<f32>();
        let x = if rtl { anchor.0 - w } else { anchor.0 };
        let left = x.min(bounds.0 - w - 8.0).max(8.0);
        let top = if below { (anchor.1 + 4.0).min(bounds.1 - h - 8.0).max(8.0) } else { (anchor.1 - h - 4.0).max(8.0) };
        let (mut rows, mut seps) = (Vec::new(), Vec::new());
        let mut y = top + PAD_Y;
        let cell = (w - 2.0 * ROW_INSET) / 4.0;
        for (i, e) in entries.iter().enumerate() {
            if joined(i) {
                let prev: [f32; 4] = rows[i - 1];
                rows.push([prev[0] + cell, prev[1], cell, ROW_H]);
                continue;
            }
            if e.separator_before {
                seps.push([left + 8.0, y + 4.0, w - 16.0, 1.0]);
                y += SEP_H;
            }
            rows.push([left + ROW_INSET, y, if e.action.is_edge() { cell } else { w - 2.0 * ROW_INSET }, ROW_H]);
            y += ROW_H;
        }
        Menu { target, entries, anchor_y: anchor.1, rect: [left, top, w, h], rows, seps, hover: None }
    }

    pub fn contains(&self, p: (f32, f32)) -> bool {
        inside(self.rect, p)
    }

    /// The enabled entry under `p`.
    pub fn row_at(&self, p: (f32, f32)) -> Option<usize> {
        self.rows.iter().position(|r| inside(*r, p)).filter(|&i| self.entries[i].enabled)
    }
}

/// A label built at run time (« Retirer Météo »), kept for the life of the process: one copy per distinct text.
pub fn intern(text: String) -> &'static str {
    static SEEN: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = seen.iter().find(|s| **s == text) {
        return s;
    }
    let s: &'static str = Box::leak(text.into_boxed_str());
    seen.push(s);
    s
}

pub fn inside(r: [f32; 4], p: (f32, f32)) -> bool {
    p.0 >= r[0] && p.0 < r[0] + r[2] && p.1 >= r[1] && p.1 < r[1] + r[3]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_menus_follow_the_app_state() {
        let actions = |e: Vec<Entry>| e.iter().map(|e| e.action).collect::<Vec<_>>();
        assert_eq!(actions(app_entries(Lang::En, 0, true, false)), [Action::Open, Action::RunAsAdmin, Action::Pin, Action::Uninstall]);
        assert_eq!(actions(app_entries(Lang::En, 2, true, true)), [Action::NewWindow, Action::RunAsAdmin, Action::Close, Action::EndTask, Action::Unpin, Action::Uninstall]);
        assert_eq!(app_entries(Lang::En, 2, true, true)[2].label, "Close all windows");
        assert_eq!(app_entries(Lang::Fr, 0, true, false)[0].label, "Ouvrir");
        // Nothing can start it again (web app with no Start entry): Open and Pin are greyed out.
        assert!(app_entries(Lang::En, 0, false, false).iter().all(|e| !e.enabled));
        assert_eq!(dock_entries(Lang::Ar)[4].label, "استعادة شريط المهام والخروج");
    }

    #[test]
    fn the_panel_opens_above_the_cursor_and_stays_inside() {
        // 150 px of label still fits the 230 px minimum (12 + 32 + 150 + 8 = 202).
        let m = Menu::new(Target::Dock, dock_entries(Lang::En), 150.0, (100.0, 260.0), (1920.0, 311.0), false);
        assert_eq!(m.rect[2], 230.0);
        assert_eq!(m.rect[3], 12.0 + 28.0 + 28.0 + 28.0 + 28.0 + 9.0 + 28.0);
        assert_eq!(m.rect[1] + m.rect[3], 256.0);
        assert_eq!(m.rect[0], 100.0);
        assert_eq!(m.rows[4][1], m.rect[1] + 6.0 + 28.0 + 28.0 + 28.0 + 28.0 + 9.0);
        assert_eq!(m.row_at((150.0, m.rows[4][1] + 3.0)), Some(4));
        assert!(m.row_at((150.0, m.seps[0][1])).is_none(), "separators are not rows");
        // Right to left: opens toward the left; near the edge it is pushed back inside.
        let rtl = Menu::new(Target::Dock, dock_entries(Lang::Ar), 150.0, (1000.0, 260.0), (1920.0, 311.0), true);
        assert_eq!(rtl.rect[0] + rtl.rect[2], 1000.0);
        let edge = Menu::new(Target::Dock, dock_entries(Lang::En), 150.0, (1900.0, 20.0), (1920.0, 311.0), false);
        assert_eq!((edge.rect[0] + edge.rect[2], edge.rect[1]), (1912.0, 8.0));
    }
}

#[cfg(test)]
mod position_tests {
    use super::*;
    #[test]
    fn the_current_edge_is_checked() {
        let e = position_entries(Lang::En, "left");
        assert_eq!(e.iter().map(|x| x.action).collect::<Vec<_>>(), [Action::PosBottom, Action::PosTop, Action::PosLeft, Action::PosRight]);
        assert_eq!(e.iter().filter(|x| x.icon == '\u{E73E}').count(), 1);
        assert_eq!(e[2].icon, '\u{E73E}');
        assert!(e[0].separator_before && !e[1].separator_before);
        assert_eq!(e[1].label, "Top");
        assert!(e.iter().all(|x| x.enabled));
    }

    #[test]
    fn the_edges_share_one_row_of_four_cells() {
        let mut e = dock_entries(Lang::En);
        let plain = Menu::new(Target::Dock, e.clone(), 150.0, (100.0, 400.0), (1920.0, 600.0), false);
        e.splice(3..3, position_entries(Lang::En, "top"));
        let m = Menu::new(Target::Dock, e, 150.0, (100.0, 400.0), (1920.0, 600.0), false);
        assert_eq!(m.rect[3], plain.rect[3] + ROW_H + SEP_H, "one row and its separator");
        let cells = &m.rows[3..7];
        assert!(cells.iter().all(|c| c[1] == cells[0][1] && (c[2] * 4.0 - (m.rect[2] - 2.0 * ROW_INSET)).abs() < 0.01));
        assert_eq!(m.row_at((cells[1][0] + 2.0, cells[1][1] + 2.0)), Some(4));
        assert_eq!(m.row_at((cells[2][0] + 2.0, cells[2][1] + 2.0)), Some(5));
        assert_eq!(m.rows[7][1], cells[0][1] + ROW_H);
    }
}
