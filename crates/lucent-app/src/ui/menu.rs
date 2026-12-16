//! The dock's glass context menu (ContextMenu.tsx): localized entries and their geometry, CSS px in the window.
//! Rows 28 px inset 6 px in a 20 px-radius panel, separators 1 px with 4 px around, at least 230 px wide; it opens
//! above the cursor (bottom dock) toward the reading end and stays inside the window.

use lucent_core::i18n::{self, Dock, Lang};
use lucent_core::win32::jump_list::{Group, Item, Kind};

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
    /// « Paramètres du widget »: its flyout opens on its own options.
    WidgetOptions,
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
    /// Shift + right click, the rows the shell owns: the app's folder, its path on the clipboard, its properties page.
    Reveal,
    CopyPath,
    Properties,
    /// Start button: the Win+X tools, opened in place of its menu, and one of them (`TOOLS`).
    Tools,
    Tool(usize),
    /// A row of the app's own jump list, by its place in `Dock::jump`, and the name above a list (not a button).
    Jump(usize),
    JumpHead,
}

/// The app's jump list over its other rows: its lists (with their names), then its tasks, in at most `room` rows. The
/// tasks come first when there is not room for all.
pub fn jump_entries(lang: Lang, groups: &[Group], room: usize) -> (Vec<Entry>, Vec<Item>) {
    const TASKS: usize = 6;
    const LIST: usize = 5;
    let tasks: Vec<&Item> = groups.iter().filter(|g| g.kind == Kind::Tasks).flat_map(|g| &g.items).take(TASKS.min(room)).collect();
    let mut left = room - tasks.len();
    let (mut entries, mut items) = (Vec::new(), Vec::new());
    let row = |e: &mut Vec<Entry>, items: &mut Vec<Item>, item: &Item, sep: bool| {
        // Page titles can be very long. shortcut: labels are never freed (a few KB a day of browsing), give Entry an
        // owned label if that ever shows.
        let short: String = item.title.chars().filter(|c| !c.is_control()).take(44).collect();
        let label = if short.chars().count() == 44 { format!("{}…", short.trim_end()) } else { short };
        e.push(entry(Action::Jump(items.len()), intern(label), ' ', true, sep));
        items.push(item.clone());
    };
    for g in groups {
        let name = match &g.kind {
            Kind::Tasks => continue,
            Kind::Recent => i18n::ui(lang, "apps.recentFiles"),
            Kind::Named(n) => intern(n.clone()),
        };
        let n = g.items.len().min(LIST).min(left.saturating_sub(1));
        if n == 0 {
            continue;
        }
        left -= n + 1;
        entries.push(entry(Action::JumpHead, name, ' ', false, !entries.is_empty()));
        g.items[..n].iter().for_each(|i| row(&mut entries, &mut items, i, false));
    }
    let listed = !entries.is_empty();
    tasks.iter().enumerate().for_each(|(k, i)| row(&mut entries, &mut items, i, k == 0 && listed));
    (entries, items)
}

/// What Windows' own Win+X menu opens: label, icon, shell verb, target, arguments.
pub const TOOLS: [(&str, char, &str, &str, Option<&str>); 13] = [
    ("winx.apps", '\u{E71D}', "open", "ms-settings:appsfeatures", None),
    ("winx.power-options", '\u{E7E8}', "open", "powercfg.cpl", None),
    ("winx.eventvwr", '\u{E9D9}', "open", "eventvwr.msc", None),
    ("winx.system", '\u{E770}', "open", "ms-settings:about", None),
    ("winx.devmgmt", '\u{E772}', "open", "devmgmt.msc", None),
    ("winx.network", '\u{E839}', "open", "ncpa.cpl", None),
    ("winx.diskmgmt", '\u{EDA2}', "open", "diskmgmt.msc", None),
    ("winx.compmgmt", '\u{E977}', "open", "compmgmt.msc", None),
    ("winx.terminal", '\u{E756}', "open", "wt.exe", None),
    ("winx.terminal-admin", '\u{E7EF}', "runas", "wt.exe", None),
    ("winx.control", '\u{E713}', "open", "control.exe", None),
    ("winx.explorer", '\u{E838}', "open", "explorer.exe", None),
    ("winx.run", '\u{E768}', "open", "rundll32.exe", Some("shell32.dll,#61")),
];

pub fn tool_entries(lang: Lang) -> Vec<Entry> {
    TOOLS.iter().enumerate().map(|(i, t)| entry(Action::Tool(i), i18n::ui(lang, t.0), t.1, true, matches!(i, 8 | 11))).collect()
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
            Action::WidgetOptions => "sliders-horizontal",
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
            Action::Reveal => "external-link",
            Action::CopyPath => return None,
            Action::Properties => "settings-2",
            Action::Tools | Action::Tool(_) | Action::Jump(_) | Action::JumpHead => return None,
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
    app_entries_with(lang, windows, can_launch, false, pinned, None)
}

/// `app_entries` plus the app's folder (`on_disk`: its target is a file) and the Start menu pins (`in_start`: None = no
/// Start menu choice offered).
pub fn app_entries_with(lang: Lang, windows: usize, can_launch: bool, on_disk: bool, pinned: bool, in_start: Option<bool>) -> Vec<Entry> {
    let mut e = vec![if windows > 0 {
        entry(Action::NewWindow, i18n::dock(lang, Dock::NewWindow), '\u{E78B}', can_launch, false)
    } else {
        entry(Action::Open, i18n::dock(lang, Dock::Open), '\u{E8A7}', can_launch, false)
    }];
    if can_launch {
        e.push(entry(Action::RunAsAdmin, i18n::ui(lang, "menu.runAsAdmin"), '\u{E7EF}', true, false));
    }
    if on_disk {
        e.push(entry(Action::Reveal, i18n::ui(lang, "apps.openLocation"), '\u{E838}', true, false));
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
        e.push(entry(Action::Uninstall, i18n::ui(lang, "apps.uninstall"), '\u{E7B8}', true, true));
    }
    e
}

/// Shift + right click on an icon: the entries Windows' shell menu has (Open, file location, run as administrator,
/// copy as path, properties), drawn in Lucent's own style instead of the system's.
pub fn shell_entries(lang: Lang, windows: usize, has_target: bool, on_disk: bool, pinned: bool) -> Vec<Entry> {
    let mut e = vec![
        entry(Action::Open, i18n::dock(lang, Dock::Open), '\u{E8A7}', has_target, false),
        // « File location », « Copy as path » and « Properties » work on a file: a packaged app's target is a shell
        // item (`shell:AppsFolder\<AUMID>`), which has no folder to open, no path to copy and no property sheet.
        entry(Action::Reveal, i18n::ui(lang, "apps.openLocation"), '\u{E838}', on_disk, false),
        entry(Action::RunAsAdmin, i18n::ui(lang, "menu.runAsAdmin"), '\u{E7EF}', has_target, false),
        entry(Action::CopyPath, i18n::ui(lang, "menu.copyPath"), '\u{E8C8}', on_disk, false),
        entry(Action::Properties, i18n::ui(lang, "menu.properties"), '\u{E713}', on_disk, false),
    ];
    if windows > 0 {
        let label = i18n::dock(lang, if windows == 1 { Dock::CloseWindow } else { Dock::CloseWindows });
        e.push(entry(Action::Close, label, '\u{E711}', true, true));
    }
    e.push(if pinned {
        entry(Action::Unpin, i18n::dock(lang, Dock::Unpin), '\u{E77A}', true, true)
    } else {
        entry(Action::Pin, i18n::dock(lang, Dock::Pin), '\u{E718}', has_target, true)
    });
    e
}

/// On a widget (Lucent's « Retirer Cadre image » menu): remove it, then the bar's own entries.
/// `frame`: an Image widget (Some), with a picture file it can float (true).
pub fn widget_entries(lang: Lang, name: &'static str, frame: Option<bool>, locked: bool, options: bool) -> Vec<Entry> {
    let mut e = Vec::new();
    if options {
        e.push(entry(Action::WidgetOptions, i18n::ui(lang, "menu.widgetOptions"), '\u{E713}', true, false));
    }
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
    let tools = rest.iter().position(|x| x.action == Action::TaskManager).map_or(rest.len(), |i| i + 1);
    rest.insert(tools, entry(Action::Tools, i18n::ui(lang, "sysmenu.winx"), '\u{E90F}', true, false));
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
    anchor: (f32, f32),
    label_w: f32,
    pub target: Target,
    /// The app's name and icon at the top, as the Windows taskbar's app menu has; None on the bar's own menus.
    pub title: Option<Title>,
    pub entries: Vec<Entry>,
    /// Panel `[x, y, w, h]`.
    pub rect: [f32; 4],
    /// One row rect per entry.
    pub rows: Vec<[f32; 4]>,
    /// Separator lines.
    pub seps: Vec<[f32; 4]>,
    pub hover: Option<usize>,
    /// Where the title sits (empty when there is none).
    pub title_rect: [f32; 4],
}

/// The header row: an app icon, its name, and a rule under it. Nothing to click.
#[derive(Clone, Debug, PartialEq)]
pub struct Title {
    pub label: &'static str,
    pub icon_key: String,
}

/// Header height and the rule under it.
pub const TITLE_H: f32 = 34.0;

impl Menu {
    /// `label_w`: the widest label (CSS px); `anchor`: the cursor; `bounds`: the window size; all CSS px.
    #[cfg(test)]
    pub fn new(target: Target, entries: Vec<Entry>, label_w: f32, anchor: (f32, f32), bounds: (f32, f32), rtl: bool) -> Menu {
        Menu::placed(target, entries, label_w, anchor, bounds, rtl, false, None)
    }

    /// `below`: a top dock opens its menu under the cursor. `title`: the app header, None on the bar's own menus.
    pub fn placed(target: Target, entries: Vec<Entry>, label_w: f32, anchor: (f32, f32), bounds: (f32, f32), rtl: bool, below: bool, title: Option<Title>) -> Menu {
        let w = (2.0 * ROW_INSET + LABEL_X + label_w + 8.0).max(MIN_W).min(bounds.0 - 16.0);
        // The edge choices share one row of four cells (icons only).
        let joined = |i: usize| i > 0 && entries[i].action.is_edge() && entries[i - 1].action.is_edge();
        // The header sits under the top padding, with its own rule below it.
        let head = if title.is_some() { TITLE_H + SEP_H } else { 0.0 };
        let h = 2.0 * PAD_Y + head + entries.iter().enumerate().filter(|&(i, _)| !joined(i)).map(|(_, e)| ROW_H + if e.separator_before { SEP_H } else { 0.0 }).sum::<f32>();
        let x = if rtl { anchor.0 - w } else { anchor.0 };
        let left = x.min(bounds.0 - w - 8.0).max(8.0);
        let top = if below { (anchor.1 + 4.0).min(bounds.1 - h - 8.0).max(8.0) } else { (anchor.1 - h - 4.0).max(8.0) };
        let (mut rows, mut seps) = (Vec::new(), Vec::new());
        let mut y = top + PAD_Y + head;
        let title_rect = if title.is_some() {
            seps.insert(0, [left + 8.0, top + PAD_Y + TITLE_H + 4.0, w - 16.0, 1.0]);
            [left, top + PAD_Y, w, TITLE_H]
        } else {
            [0.0; 4]
        };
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
        Menu { target, title, entries, anchor, label_w, rect: [left, top, w, h], rows, seps, hover: None, title_rect }
    }

    pub(crate) fn resized(mut self, dy: f32, bounds: (f32, f32), rtl: bool, below: bool) -> Self {
        self.anchor.1 += dy;
        Self::placed(self.target, self.entries, self.label_w, self.anchor, bounds, rtl, below, self.title)
    }

    pub fn contains(&self, p: (f32, f32)) -> bool {
        inside(self.rect, p)
    }

    pub fn anchor(&self) -> (f32, f32) {
        self.anchor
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
        // An app that is a file on disk also shows its folder.
        assert_eq!(actions(app_entries_with(Lang::En, 1, true, true, true, None))[..3], [Action::NewWindow, Action::RunAsAdmin, Action::Reveal]);
        // Nothing can start it again (web app with no Start entry): Open and Pin are greyed out.
        assert!(app_entries(Lang::En, 0, false, false).iter().all(|e| !e.enabled));
        assert_eq!(dock_entries(Lang::Ar)[4].label, "استعادة شريط المهام والخروج");
    }

    #[test]
    fn the_extended_menu_lists_the_shells_own_rows() {
        let e = shell_entries(Lang::En, 1, true, true, true);
        assert_eq!(
            e.iter().map(|x| x.action).collect::<Vec<_>>(),
            [Action::Open, Action::Reveal, Action::RunAsAdmin, Action::CopyPath, Action::Properties, Action::Close, Action::Unpin]
        );
        assert_eq!(shell_entries(Lang::De, 0, true, true, false)[4].label, "Eigenschaften");
        // A web app with no Start entry and no exe: every shell row is greyed out, the pin too.
        assert!(shell_entries(Lang::En, 0, false, false, false).iter().take(5).all(|x| !x.enabled));
    }

    #[test]
    fn a_packaged_app_keeps_only_the_rows_that_need_no_file() {
        // Its target is `shell:AppsFolder\<AUMID>`: Open and Run as administrator can run it, the three rows that
        // work on a file cannot, and they are greyed instead of clicking through to nothing.
        let e = shell_entries(Lang::En, 0, true, false, false);
        let rows: Vec<(Action, bool)> = e.iter().map(|x| (x.action, x.enabled)).collect();
        assert!(rows.contains(&(Action::Open, true)) && rows.contains(&(Action::RunAsAdmin, true)), "{rows:?}");
        for a in [Action::Reveal, Action::CopyPath, Action::Properties] {
            assert!(rows.contains(&(a, false)), "{a:?} works on a file: {rows:?}");
        }
    }

    #[test]
    fn an_app_menu_carries_its_header() {
        let plain = Menu::new(Target::Dock, dock_entries(Lang::En), 150.0, (100.0, 400.0), (1920.0, 600.0), false);
        let title = Title { label: "Hermes Agent", icon_key: "hermes".into() };
        let titled = Menu::placed(Target::Dock, dock_entries(Lang::En), 150.0, (100.0, 400.0), (1920.0, 600.0), false, false, Some(title));
        assert_eq!(titled.rect[3], plain.rect[3] + TITLE_H + SEP_H, "the header and its rule");
        assert_eq!(titled.rect[1], plain.rect[1] - TITLE_H - SEP_H, "it grows upward from the cursor");
        assert_eq!(titled.title_rect[1] + TITLE_H + 4.0, titled.seps[0][1], "the rule sits under the name");
        assert_eq!(titled.rows[0][1], titled.title_rect[1] + TITLE_H + SEP_H, "the rows start under the rule");
        assert!(titled.row_at((150.0, titled.title_rect[1] + 4.0)).is_none(), "the header is not a row");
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
