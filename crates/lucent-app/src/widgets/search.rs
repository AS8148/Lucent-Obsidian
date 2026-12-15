//! Integrated launcher (SearchWidget.tsx): installed apps (lucent-core `app_search`), typed local paths, a URL,
//! power commands (Lock / Sleep / Restart / Shut down / New desktop; Restart and Shut down need a second Enter) and
//! a web search row. ↑ / ↓ select · Enter opens · Esc closes. The open flyout takes the keyboard (`wants_focus`:
//! the dock window drops WS_EX_NOACTIVATE while it is open).
//
// shortcut: the palette's calculator, window titles, clipboard texts and « kill » (hung apps) are not ported yet
// (Step 3b); the rows below are the launcher itself.

use lucent_core::i18n::{self, Dock};
use lucent_core::win32::app_search::fold;
use lucent_core::win32::power::PowerAction;
use serde_json::Value;

use super::answer::{self, Answer};
use super::data::{flag, list, text};
use super::caret::{self, Caret};
use super::say::{self, Say};
use super::ui::{KeyIn, RED, Ui, glyph};
use super::{Act, Cx, DockWidget, Need, Span, span_width};
use crate::dock::{Button, Measure};
use crate::ui::paint::Align;
use crate::ui::theme::{Size, with_alpha};

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    (id == "search").then(|| Box::new(Search::default()) as Box<dyn DockWidget>)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cmd {
    Power(PowerAction),
    NewDesktop,
}

impl Cmd {
    fn act(self) -> Act {
        match self {
            Cmd::Power(p) => Act::Power(p),
            Cmd::NewDesktop => Act::NewDesktop,
        }
    }
}

const ACTIONS: &[(Cmd, &str, char, &[&str])] = &[
    (Cmd::Power(PowerAction::Lock), "sysmenu.lock", '\u{E72E}', &["lock", "verrouiller", "bloquear", "sperren", "kilitle", "blocca", "vergrendelen"]),
    (Cmd::Power(PowerAction::Sleep), "sysmenu.sleep", glyph::MOON, &["sleep", "veille", "suspend", "suspendre", "energiesparen", "uyku", "slaapstand"]),
    (Cmd::Power(PowerAction::Restart), "sysmenu.restart", glyph::REFRESH, &["restart", "reboot", "redémarrer", "reiniciar", "neu starten", "riavvia", "opnieuw opstarten", "herstarten"]),
    (Cmd::Power(PowerAction::Shutdown), "sysmenu.shutdown", glyph::POWER, &["shutdown", "shut down", "power off", "éteindre", "arrêter", "apagar", "herunterfahren", "spegni", "afsluiten", "uitschakelen"]),
    (Cmd::NewDesktop, "palette.newDesktop", glyph::DESKTOPS, &["new desktop", "nouveau bureau", "virtual desktop", "bureau virtuel", "nuevo escritorio", "nieuw bureaublad"]),
];

/// A command word matches from 3 letters on, either way round (« redém » and « redémarrer maintenant »).
fn matches_word(q: &str, words: &[&str]) -> bool {
    let q = fold(q);
    q.chars().count() >= 3 && words.iter().any(|w| {
        let f = fold(w);
        f.starts_with(&q) || q.starts_with(&f)
    })
}

/// `C:\…`, `C:`, `d:/…`, `~\…`, `%VAR%…` (network shares are not listed).
fn looks_like_path(q: &str) -> bool {
    let b = q.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'\\' || b[2] == b'/')) || q.starts_with('~') || q.starts_with('%')
}

/// `example.com`, `https://a.b/c` (no spaces, a dot-separated host).
fn looks_like_url(q: &str) -> bool {
    if q.is_empty() || q.contains(' ') {
        return false;
    }
    let rest = q.strip_prefix("https://").or_else(|| q.strip_prefix("http://")).unwrap_or(q);
    let host = rest.split('/').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() >= 2 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_'))
}

/// `encodeURIComponent`.
pub(super) fn encode(q: &str) -> String {
    q.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Item {
    /// A computed answer, a dock setting said in words, a Windows settings page (`answer.rs`).
    Answer(Answer),
    /// A command said in words (`say.rs`).
    Say(Say),
    /// A widget of the catalog, added to the dock on Enter (its id).
    Widget(&'static str),
    /// A file or folder of the user's folders (`file_search`).
    File { name: String, path: String, is_dir: bool },
    Path { path: String, name: String, is_dir: bool, exact: bool },
    App { name: String, path: String, folder: Option<String> },
    Action(usize),
    Url(String),
    Web(String),
}

/// Only a selected desktop app supplies the launch target. Never interpret the query,
/// file suggestions, a URL, or a typed command as an elevation request.
pub(super) fn can_elevate(target: &str) -> bool {
    if let Some(id) = target.strip_prefix(lucent_core::win32::apps_enum::APPS_FOLDER_PREFIX) {
        return !id.is_empty() && !id.contains("_crx_");
    }
    let path = std::path::Path::new(target);
    path.is_absolute() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("lnk"))
}

fn admin_target(item: &Item) -> Option<&str> {
    match item {
        Item::App { path, .. } if can_elevate(path) => Some(path),
        _ => None,
    }
}

pub(super) fn admin_button(ui: &mut Ui, r: [f32; 4], cy: f32) -> bool {
    let end = if ui.cx.rtl { r[0] } else { r[0] + r[2] };
    let label = lucent_core::i18n::ui(ui.cx.lang, "menu.runAsAdmin");
    ui.pill_button(end, cy, label, 12.0, !ui.cx.rtl).1
}

/// The query really says this command (a computed value, a setting in words, a path, a whole command word), not a guess
/// from its first letters: the Start menu runs it on Enter before a loosely matching app.
pub(super) fn said(item: &Item, q: &str) -> bool {
    match item {
        Item::Answer(Answer::Value { .. } | Answer::Tweak { .. }) | Item::Path { .. } | Item::Say(_) => true,
        Item::Action(i) => ACTIONS[*i].3.iter().any(|w| fold(q.trim()).starts_with(&fold(w))),
        _ => false,
    }
}

/// The app a right-click picked among the results: its action bar shows above the list.
#[derive(Clone, Default)]
pub(super) struct Picked {
    name: String,
    target: String,
    /// « Uninstall » was clicked once: the next click runs it.
    armed: bool,
}

use std::collections::HashMap;
use serde::{Deserialize, Serialize};

const HISTORY_NOTE: &str = "search:history";
const MAX_HISTORY: usize = 200;

#[derive(Default, Clone, Serialize, Deserialize)]
struct History {
    #[serde(default)]
    by_query: HashMap<String, String>,
    #[serde(default)]
    counts: HashMap<String, u32>,
}

impl History {
    fn parse(raw: &str) -> Self {
        serde_json::from_str(raw).unwrap_or_default()
    }

    fn record(&mut self, query: &str, key: &str) {
        let q = fold(query.trim());
        if !q.is_empty() {
            if self.by_query.len() >= MAX_HISTORY && !self.by_query.contains_key(&q) {
                if let Some(old) = self.by_query.keys().next().cloned() {
                    self.by_query.remove(&old);
                }
            }
            self.by_query.insert(q, key.to_string());
        }
        if self.counts.len() >= MAX_HISTORY && !self.counts.contains_key(key) {
            if let Some(min_k) = self.counts.iter().min_by_key(|(_, c)| **c).map(|(k, _)| k.clone()) {
                self.counts.remove(&min_k);
            }
        }
        *self.counts.entry(key.to_string()).or_insert(0) += 1;
    }

    fn boost(&self, q_folded: &str, key: &str) -> i32 {
        let mut score = 0i32;
        if !q_folded.is_empty() {
            if self.by_query.get(q_folded).map(String::as_str) == Some(key) {
                score += 10_000;
            } else if q_folded.len() >= 2
                && self.by_query.iter().any(|(saved_q, saved_k)| {
                    saved_k == key && saved_q.len() >= 2 && (saved_q.starts_with(q_folded) || q_folded.starts_with(saved_q.as_str()))
                })
            {
                score += 2_000;
            }
        }
        if let Some(&c) = self.counts.get(key) {
            // Never enough to pass an exact name.
            score += (c.min(20) as i32) * 50;
        }
        score
    }
}

#[derive(Default)]
pub(super) struct Search {
    pub(super) query: String,
    caret: Caret,
    selected: usize,
    /// Key of the row waiting for its confirming second Enter.
    armed: Option<String>,
    /// The tile is the magnifying glass only: the flyout carries the input.
    compact: bool,
    rates_asked: bool,
    picked: Option<Picked>,
    history_asked: bool,
    history_raw: Option<String>,
    history: History,
}

/// Pinned in the Start menu's grid (`dock:pins` is that list; `path` is the target).
fn is_pinned(cx: &Cx, target: &str) -> bool {
    cx.data.get("dock:pins").as_array().is_some_and(|l| l.iter().any(|p| text(p, "path").eq_ignore_ascii_case(target)))
}

/// True for a target Explorer can show (`X:\…` or `\\?\…` paths), false for `shell:AppsFolder\…` ids and links.
fn has_location(target: &str) -> bool {
    let b = target.as_bytes();
    b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

impl Search {
    pub(super) fn items(&self, cx: &Cx) -> Vec<Item> {
        let q = self.query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let r = cx.data.get("search");
        // Results for another query (still typing) are not shown.
        let fresh = text(r, "query") == self.query;
        let hits: &[Value] = if fresh { list(r, "hits") } else { &[] };
        if looks_like_path(q) {
            return hits
                .iter()
                .map(|h| Item::Path { path: text(h, "path").into(), name: text(h, "name").into(), is_dir: flag(h, "isDir"), exact: flag(h, "exact") })
                .collect();
        }
        let rates: Option<std::collections::HashMap<String, f64>> = serde_json::from_value(cx.data.get("rates").clone()).ok();
        let fr = cx.lang == lucent_core::i18n::Lang::Fr;
        let answers = answer::answers(q, fr, chrono::Utc::now(), rates.as_ref());
        // A setting both understood is listed once.
        let says: Vec<Say> = say::rows(q, fr).into_iter().filter(|s| !answers.iter().any(|a| matches!(a, Answer::Tweak { tweak, .. } if s.act == Act::Tweak(tweak.clone())))).collect();
        let said = |c: Cmd| says.iter().any(|s| s.act == c.act());
        let actions: Vec<Item> = ACTIONS.iter().enumerate().filter(|(_, a)| matches_word(q, a.3) && !said(a.0)).map(|(i, _)| Item::Action(i)).collect();
        let mut out: Vec<Item> = says.into_iter().map(Item::Say).collect();
        let mut pages: Vec<Item> = Vec::new();
        for a in answers {
            if matches!(a, Answer::Page { .. }) {
                pages.push(Item::Answer(a));
            } else {
                out.push(Item::Answer(a));
            }
        }
        // Installed apps rank ahead of generic Windows settings pages, an exact name ahead of both (« Bluetooth » is
        // the page, not Bluetooth File Transfer), and user-trained picks float to the top.
        let history = cx
            .data
            .get(&format!("note:{HISTORY_NOTE}"))
            .as_str()
            .filter(|raw| self.history_raw.as_deref() != Some(*raw))
            .map(History::parse);
        let hist = history.as_ref().unwrap_or(&self.history);
        let q_folded = fold(q);
        let exact = |name: &str| if fold(name) == q_folded { 3_500 } else { 0 };
        let mut ranked: Vec<(i32, Item)> = hits
            .iter()
            .map(|h| {
                let item = Item::App { name: text(h, "name").into(), path: text(h, "path").into(), folder: h.get("folder").and_then(Value::as_str).map(str::to_string) };
                let score = 500 + exact(text(h, "name")) + hist.boost(&q_folded, &Self::key_of(&item));
                (score, item)
            })
            .chain(pages.into_iter().map(|item| {
                let name = if let Item::Answer(Answer::Page { title, .. }) = &item { title.as_str() } else { "" };
                let score = exact(name) + hist.boost(&q_folded, &Self::key_of(&item));
                (score, item)
            }))
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0));
        out.extend(ranked.into_iter().map(|(_, item)| item));
        let files: &[Value] = if fresh { list(r, "files") } else { &[] };
        out.extend(files.iter().map(|h| Item::File { name: text(h, "name").into(), path: text(h, "path").into(), is_dir: flag(h, "isDir") }));
        // Widgets work right inside search: « weather » offers to put the weather on the dock.
        if q.chars().count() >= 3 {
            out.extend(crate::picker::search(q, None, cx.lang, &cx.settings.disabled_modules).into_iter().take(2).map(|d| Item::Widget(d.id)));
        }
        out.extend(actions);
        if looks_like_url(q) {
            out.push(Item::Url(q.to_string()));
        }
        out.push(Item::Web(q.to_string()));
        out
    }

    fn key_of(item: &Item) -> String {
        match item {
            Item::Path { path, .. } | Item::App { path, .. } => path.clone(),
            Item::Action(i) => format!("a{i}"),
            Item::Say(s) => format!("say:{:?}", s.act),
            Item::Answer(a) => format!("ans:{a:?}"),
            Item::Widget(id) => format!("w:{id}"),
            Item::File { path, .. } => format!("f:{path}"),
            Item::Url(_) => "url".into(),
            Item::Web(_) => "web".into(),
        }
    }

    /// Run a row. False: it waits for a second Enter (Restart, Shut down).
    pub(super) fn run(&mut self, ui: &mut Ui, item: &Item) -> bool {
        if let Some(raw) = ui.cx.data.get(&format!("note:{HISTORY_NOTE}")).as_str() {
            if self.history_raw.as_deref() != Some(raw) {
                self.history_raw = Some(raw.to_string());
                self.history = History::parse(raw);
            }
        }
        match item {
            Item::Path { path, .. } => ui.act(Act::OpenPath(path.clone())),
            Item::App { path, .. } => ui.act(Act::Launch(path.clone())),
            Item::Action(i) => {
                let cmd = ACTIONS[*i].0;
                let confirm = matches!(cmd, Cmd::Power(PowerAction::Restart | PowerAction::Shutdown));
                let key = Self::key_of(item);
                if confirm && self.armed.as_deref() != Some(&key) {
                    self.armed = Some(key);
                    return false;
                }
                ui.act(cmd.act());
            }
            Item::Say(s) => {
                let key = Self::key_of(item);
                if s.confirm && self.armed.as_deref() != Some(&key) {
                    self.armed = Some(key);
                    return false;
                }
                ui.act(s.act.clone());
            }
            Item::Answer(Answer::Value { copy, .. }) => ui.act(Act::CopyText(copy.clone())),
            Item::Answer(Answer::Tweak { tweak, .. }) => ui.act(Act::Tweak(tweak.clone())),
            Item::Answer(Answer::Page { uri, .. }) => ui.act(Act::Open((*uri).into())),
            Item::Widget(id) => ui.act(Act::AddWidget(id)),
            // A folder opens in Explorer, a file in its own app.
            Item::File { path, is_dir: true, .. } => ui.act(Act::OpenPath(path.clone())),
            Item::File { path, .. } => ui.act(Act::Open(path.clone())),
            Item::Url(u) => ui.act(Act::Open(if u.starts_with("http://") || u.starts_with("https://") { u.clone() } else { format!("https://{u}") })),
            Item::Web(q) => ui.act(Act::Open(format!("https://www.bing.com/search?q={}", encode(q)))),
        }
        // Only what the ranking reads is kept: no file or folder name goes into the note.
        if matches!(item, Item::App { .. } | Item::Answer(Answer::Page { .. })) {
            let key = Self::key_of(item);
            self.history.record(&self.query, &key);
            if let Ok(json) = serde_json::to_string(&self.history) {
                self.history_raw = Some(json.clone());
                ui.act(Act::NoteSave(HISTORY_NOTE.into(), json));
            }
        }
        true
    }

    /// One result row in `b` (the bar's search and the Start menu). True: clicked.
    pub(super) fn draw_item(&self, ui: &mut Ui, item: &Item, b: [f32; 4], selected: bool) -> bool {
        let cx = ui.cx;
        let (text_c, muted_c, track, hover) = (cx.theme.text, cx.theme.muted, cx.theme.track, cx.theme.card_hover);
        let (font, small) = (cx.size.font, cx.size.small);
        let is_armed = self.armed.as_deref() == Some(&Self::key_of(item));
        if selected {
            ui.quad(lucent_render::Quad::new(b[0], b[1], b[2], b[3], if is_armed { with_alpha(RED, 0.25) } else { hover }).radius(8.0));
        }
        let clicked = ui.row(b);
        let cy = b[1] + b[3] / 2.0;
        let icon = [ui.at(b, 8.0, 24.0), cy - crate::widgets::ls(12.0), 24.0, 24.0];
        let tx = 8.0 + 24.0 + 10.0;
        let tw = b[2] - tx - 8.0;
        let (title, sub, g): (String, String, Option<char>) = match item {
            Item::App { name, path, folder } => {
                ui.app_icon(path, icon);
                (name.clone(), folder.clone().unwrap_or_else(|| cx.t("search.app").into()), None)
            }
            Item::Path { name, path, is_dir, exact } => {
                let title = if *exact && *is_dir { cx.tf("search.openFolder", &[("name", name)]) } else { name.clone() };
                (title, path.clone(), Some(if *is_dir { glyph::FOLDER } else { glyph::DOC }))
            }
            Item::Action(k) => {
                let (_, label, g, _) = ACTIONS[*k];
                let title = if is_armed { cx.tf("palette.confirm", &[("action", cx.t(label))]) } else { cx.t(label).to_string() };
                (title, cx.t("palette.command").into(), Some(g))
            }
            Item::Say(s) => {
                let title = if is_armed { cx.tf("palette.confirm", &[("action", &s.title)]) } else { s.title.clone() };
                (title, cx.t("palette.command").into(), Some('\u{E945}'))
            }
            Item::Answer(Answer::Value { title, sub, .. }) => (title.clone(), sub.clone(), Some('\u{E8EF}')),
            Item::Answer(Answer::Tweak { title, sub, .. }) => (title.clone(), sub.clone(), Some('\u{E790}')),
            Item::Answer(Answer::Page { title, .. }) => (title.clone(), lucent_core::i18n::bi(cx.lang, "Paramètres Windows", "Windows settings").into(), Some('\u{E713}')),
            Item::File { name, path, is_dir } => {
                let folder = std::path::Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                if *is_dir {
                    (name.clone(), folder, Some(glyph::FOLDER))
                } else {
                    // The shell's own thumbnail: a picture or a video shows its first frame.
                    ui.app_icon(path, icon);
                    (name.clone(), folder, None)
                }
            }
            Item::Widget(id) => {
                let name = crate::picker::widget_name(cx.lang, id);
                (lucent_core::i18n::bi(cx.lang, "Ajouter « {name} » au dock", "Add {name} to the dock").replace("{name}", &name), "Widget".into(), Some(glyph::ADD))
            }
            Item::Url(u) => (cx.tf("search.openUrl", &[("url", u)]), String::new(), Some(glyph::GLOBE)),
            Item::Web(q) => (cx.tf("search.web", &[("q", q)]), String::new(), Some(glyph::SEARCH)),
        };
        if let Some(g) = g {
            ui.quad(lucent_render::Quad::new(icon[0], icon[1], 24.0, 24.0, track).radius(6.0));
            ui.glyph(g, 13.0, icon[0] + 12.0, cy, if is_armed { RED } else { text_c });
        }
        if sub.is_empty() {
            ui.label(&title, font, 500, ui.at(b, tx, tw), tw, cy, Align::Start, text_c);
        } else {
            ui.label(&title, font, 500, ui.at(b, tx, tw), tw, cy - crate::widgets::ls(7.0), Align::Start, text_c);
            ui.label(&sub, small, 400, ui.at(b, tx, tw), tw, cy + crate::widgets::ls(8.0), Align::Start, muted_c);
        }
        clicked
    }

    /// The action bar of the right-clicked result: pin to Start / dock, run as administrator, file location,
    /// uninstall. Returns its height (28 when it just closed or settled).
    fn picked_bar(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let Some(p) = self.picked.clone() else { return 0.0 };
        let cx = ui.cx;
        let (text_c, muted) = (cx.theme.text, cx.theme.muted);
        let cy = r[1] + 14.0;
        let nw = r[2] - 32.0;
        ui.label(&p.name, 13.0, 600, ui.at(r, 0.0, nw), nw, cy, Align::Start, text_c);
        if ui.icon_button([ui.at(r, r[2] - 24.0, 24.0), cy - crate::widgets::ls(12.0), 24.0, 24.0], glyph::CLOSE, 10.0, muted, None) {
            self.picked = None;
            return 28.0;
        }
        #[derive(PartialEq)]
        enum A {
            Start,
            Dock,
            Admin,
            Location,
            Uninstall,
        }
        let pinned = is_pinned(cx, &p.target);
        let mut acts: Vec<(A, String)> = vec![(A::Start, cx.t(if pinned { "menu.unpinStart" } else { "menu.pinStart" }).to_string())];
        acts.push((A::Dock, i18n::dock(cx.lang, Dock::Pin).to_string()));
        acts.push((A::Admin, cx.t("menu.runAsAdmin").to_string()));
        if has_location(&p.target) {
            acts.push((A::Location, cx.t("apps.openLocation").to_string()));
        }
        let label = if p.armed {
            cx.tf("apps.uninstallConfirm", &[("name", &p.name)])
        } else {
            cx.t("apps.uninstall").to_string()
        };
        acts.push((A::Uninstall, label));
        let (gap, row_h) = (6.0, 26.0);
        let (mut x, mut ly) = (0.0_f32, cy + row_h);
        let mut bottom = cy;
        let mut hit = None;
        for (a, label) in &acts {
            let w = ui.measure(label, 12.0, 600) + 16.0;
            if x > 0.0 && x + w > r[2] {
                (x, ly) = (0.0, ly + row_h);
            }
            let (pb, go) = ui.pill_button(ui.at(r, x, w.min(r[2])), ly, label, 12.0, false);
            bottom = bottom.max(pb[1] + pb[3]);
            if *a == A::Uninstall {
                ui.quad(lucent_render::Quad::new(pb[0], pb[1], pb[2], pb[3], [0.0; 4]).radius(6.0).border(1.0, with_alpha(RED, if p.armed { 0.9 } else { 0.5 })));
            }
            if go {
                hit = Some(a);
            }
            x += w + gap;
        }
        match hit {
            Some(A::Start) => {
                ui.act(if pinned { Act::UnpinStart(p.target.clone()) } else { Act::PinStart(p.target.clone(), p.name.clone()) });
                self.picked = None;
            }
            Some(A::Dock) => {
                ui.act(Act::Pin(p.target.clone(), p.name.clone()));
                self.picked = None;
            }
            Some(A::Admin) => {
                ui.act(Act::RunAsAdmin(p.target.clone()));
                self.picked = None;
                ui.close_flyout = true;
            }
            Some(A::Location) => {
                ui.act(Act::OpenPath(p.target.clone()));
                self.picked = None;
                ui.close_flyout = true;
            }
            Some(A::Uninstall) if p.armed => {
                ui.act(Act::Uninstall(p.target.clone(), p.name.clone()));
                self.picked = None;
                ui.close_flyout = true;
            }
            Some(A::Uninstall) => {
                if let Some(q) = self.picked.as_mut() {
                    q.armed = true;
                }
            }
            _ => {}
        }
        if self.picked.is_none() {
            return 28.0;
        }
        bottom - r[1]
    }

    pub(super) fn set_query(&mut self, ui: &mut Ui, q: String) {
        self.query = q;
        self.selected = 0;
        self.armed = None;
        self.picked = None;
        if !self.query.trim().is_empty() {
            ui.act(Act::Search(self.query.clone()));
            // Money: the day's rates, once per run (they change once a day).
            if answer::wants_rates(&self.query) && !self.rates_asked {
                self.rates_asked = true;
                ui.act(Act::Rates);
            }
        }
        ui.moving = true;
    }
}

impl DockWidget for Search {
    fn width(&mut self, _cx: &Cx, _m: &mut dyn Measure, span: Span, size: &Size) -> f32 {
        // 1x1: only the magnifying glass (`fit="icon"`).
        if span == Span::One { 8.0 + 24.0 + 8.0 } else { span_width(size, span) }
    }

    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        let (muted, faint, text_c, accent) = (cx.theme.muted, cx.theme.faint, cx.theme.text, cx.theme.accent);
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let cy = r[1] + r[3] / 2.0;
        self.compact = span == Span::One;
        if span == Span::One {
            ui.glyph(glyph::SEARCH, 15.0, r[0] + r[2] / 2.0, cy, muted);
            return;
        }
        ui.glyph(glyph::SEARCH, 15.0, ui.at(r, 8.0, 24.0) + 12.0, cy, muted);
        let x = 8.0 + 24.0 + 8.0;
        let w = r[2] - x - 10.0;
        let font = cx.size.font;
        if self.query.is_empty() {
            ui.label(cx.t("search.placeholder"), font, 400, ui.at(r, x, w), w, cy, Align::Start, faint);
            if ui.open {
                let cx0 = ui.at(r, x, 1.5);
                ui.quad(lucent_render::Quad::new(cx0, cy - font * 0.6, 1.5, font * 1.2, accent));
            }
            return;
        }
        // The tile is the field: the caret sits where the keys put it and the selection shows, as in every other
        // field. Drawing it pinned to the end of the text made arrows and Ctrl+A look broken.
        self.caret.sync(&self.query);
        let full = ui.measure(&self.query, font, 400);
        let left = if ui.rtl() { r[0] + x + w - full } else { r[0] + x };
        let text_at = self.query.clone();
        let off = |ui: &mut Ui, i: usize| -> f32 {
            if i == 0 {
                0.0
            } else {
                ui.measure(&text_at[..caret::byte(&text_at, i)], font, 400)
            }
        };
        let x_of = |ui: &mut Ui, i: usize| -> f32 {
            if caret::is_rtl(&text_at) {
                left + full - off(ui, i)
            } else {
                left + off(ui, i)
            }
        };
        let h = (font * 1.3).min(r[3]);
        let (at, sel) = (self.caret.at, self.caret.selection());
        ui.clipped([r[0] + x, r[1], w, r[3]], |ui| {
            if let Some((a, b)) = sel {
                let (xa, xb) = (x_of(ui, a), x_of(ui, b));
                ui.quad(lucent_render::Quad::new(xa.min(xb), cy - h / 2.0, (xa - xb).abs(), h, with_alpha(accent, 0.35)).radius(2.0));
            }
            ui.text(&text_at, font, 400, left, cy, text_c);
            if ui.open {
                let cx0 = super::ui::caret_x(x_of(ui, at), r[0] + x, w);
                ui.quad(lucent_render::Quad::new(cx0, cy - font * 0.6, 1.5, font * 1.2, accent));
            }
        });
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(380.0)
    }

    fn opened(&mut self, acts: &mut Vec<Act>) {
        self.selected = 0;
        self.armed = None;
        self.picked = None;
        if !self.history_asked {
            self.history_asked = true;
            acts.push(Act::LoadNote(HISTORY_NOTE.into()));
        }
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        // Keys first: the rows below show their result this frame.
        for k in ui.keys() {
            let items = self.items(cx);
            let mut q = self.query.clone();
            if self.caret.key(&mut q, &k) {
                if q != self.query {
                    self.set_query(ui, q);
                }
                // The tile drew this frame with the caret it had before the key: ask for the next frame now, or
                // the bar shows the previous position until another key arrives (the caret looks one step behind).
                ui.wake_in(0.0);
                continue;
            }
            match k {
                KeyIn::Down if !items.is_empty() => {
                    self.selected = (self.selected + 1) % items.len();
                    self.armed = None;
                }
                KeyIn::Up if !items.is_empty() => {
                    self.selected = (self.selected + items.len() - 1) % items.len();
                    self.armed = None;
                }
                KeyIn::AdminEnter => {
                    if let Some(target) = items.get(self.selected).and_then(admin_target) {
                        ui.act(Act::RunAsAdmin(target.into()));
                        self.query.clear();
                        ui.close_flyout = true;
                        break;
                    }
                }
                KeyIn::Enter => {
                    if let Some(item) = items.get(self.selected.min(items.len().saturating_sub(1))).cloned() {
                        if self.run(ui, &item) {
                            self.query.clear();
                            ui.close_flyout = true;
                        }
                    }
                }
                KeyIn::Escape => {
                    if self.picked.is_some() {
                        self.picked = None;
                    } else {
                        ui.close_flyout = true;
                    }
                }
                _ => {}
            }
        }
        let (muted_c, faint) = (cx.theme.muted, cx.theme.faint);
        let (font, small) = (cx.size.font, cx.size.small);
        let mut y = r[1];
        // The input row: the 1x1 tile has none of its own (wider tiles type in the tile).
        if self.compact {
            ui.text_field([r[0], y, r[2], 34.0], &self.query, cx.t("search.placeholder"), Some(&mut self.caret), font);
            y += 40.0;
        }
        let bar_h = self.picked_bar(ui, [r[0], y, r[2], 0.0]);
        if bar_h > 0.0 {
            y += bar_h + 6.0;
        }
        let items = self.items(cx);
        let q = self.query.trim().to_string();
        if q.is_empty() {
            ui.label(cx.t("search.hint"), small, 400, r[0], r[2], y + 8.0, Align::Start, faint);
            return y + 16.0 - r[1];
        }
        let looks_path = looks_like_path(&q);
        let none = if looks_path { items.is_empty() } else { items.iter().all(|i| matches!(i, Item::Web(_) | Item::Url(_) | Item::Action(_) | Item::Answer(_) | Item::Say(_) | Item::Widget(_))) };
        if none && text(cx.data.get("search"), "query") == self.query {
            ui.label(cx.t(if looks_path { "search.noPath" } else { "search.noResults" }), small, 400, r[0], r[2], y + 10.0, Align::Start, muted_c);
            y += 24.0;
        }
        self.selected = self.selected.min(items.len().saturating_sub(1));
        let row_h = 40.0;
        let list_h = (items.len() as f32 * row_h).min(row_h * 8.0);
        let mut clicked = None;
        let mut right_clicked = None;
        let sel = self.selected;
        ui.scroll(1, [r[0], y, r[2], list_h], items.len() as f32 * row_h, |ui, off| {
            for (i, item) in items.iter().enumerate() {
                let ry = y + i as f32 * row_h - off;
                let b = [r[0], ry, r[2], row_h - 2.0];
                if ry + row_h < y || ry > y + list_h {
                    continue;
                }
                if self.draw_item(ui, item, b, i == sel) {
                    clicked = Some(i);
                }
                if ui.clicked_with(b, Button::Right) {
                    right_clicked = Some(i);
                }
            }
        });
        if let Some(i) = right_clicked {
            self.picked = match items.get(i) {
                Some(Item::App { name, path, .. }) => Some(Picked { name: name.clone(), target: path.clone(), armed: false }),
                _ => None,
            };
        }
        if let Some(i) = clicked {
            self.selected = i;
            if self.run(ui, &items[i]) {
                self.query.clear();
                ui.close_flyout = true;
            }
        }
        y += list_h + 6.0;
        if let Some(target) = items.get(self.selected).and_then(admin_target) {
            let label = lucent_core::i18n::bi(cx.lang, "Ctrl + Maj + Entrée", "Ctrl + Shift + Enter");
            ui.label(label, small, 400, ui.at(r, 0.0, 126.0), 126.0, y + 13.0, Align::Start, muted_c);
            if admin_button(ui, r, y + 13.0) {
                ui.act(Act::RunAsAdmin(target.into()));
                self.query.clear();
                ui.close_flyout = true;
            }
            return y + 27.0 - r[1];
        }
        ui.label(cx.t("search.hint"), small, 400, r[0], r[2], y + 8.0, Align::Start, faint);
        y + 16.0 - r[1]
    }

    fn needs(&self, open: bool) -> Vec<Need> {
        if open { vec![Need::AppIndex] } else { Vec::new() }
    }

    fn wants_focus(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_learned_pick_wins_and_launch_counts_stay_bounded() {
        let mut h = History::default();
        h.record("dis", "app:discord");
        assert!(h.boost("dis", "app:discord") > 10_000);
        assert!(h.boost("disc", "app:discord") > 2_000);
        assert_eq!(h.boost("dis", "app:other"), 0);
        for _ in 0..500 {
            h.record("", "app:chrome");
        }
        assert!(h.boost("code", "app:chrome") <= 1_000, "under an exact name (3500)");
        for i in 0..2 * MAX_HISTORY {
            h.record(&format!("q{i}"), &format!("app:{i}"));
        }
        assert!(h.by_query.len() <= MAX_HISTORY && h.counts.len() <= MAX_HISTORY);
    }

    #[test]
    fn admin_is_only_available_on_a_selected_desktop_app() {
        let app = |s: &str| Item::App { path: s.into(), name: "test".into(), folder: None };
        for path in [r"C:\Windows\System32\cmd.exe", r"C:\Apps\A shortcut.LNK", r"shell:AppsFolder\desktop.app", r"shell:AppsFolder\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"] {
            assert_eq!(admin_target(&app(path)), Some(path));
        }
        for path in ["cmd", "game:", "https://example.com/app.exe", r"C:\Docs\note.txt", r"C:\Apps\Site.url", r"shell:AppsFolder\Chrome._crx_abc"] {
            assert_eq!(admin_target(&app(path)), None);
        }
        assert_eq!(admin_target(&Item::Web("cmd".into())), None);
        assert_eq!(admin_target(&Item::File { name:"cmd".into(), path:r"C:\Downloads\cmd.exe".into(), is_dir:false }), None);
    }

    #[test]
    fn paths_urls_and_commands_are_told_apart() {
        for p in [r"C:\Projects", "C:", "d:/x", "~", "%APPDATA%"] {
            assert!(looks_like_path(p), "{p}");
        }
        assert!(!looks_like_path(r"\\server\share") && !looks_like_path("chrome"));
        assert!(looks_like_url("example.com") && looks_like_url("https://a.b/c?d=1") && looks_like_url("localhost.test:8080/x"));
        assert!(!looks_like_url("hello world") && !looks_like_url("notepad") && !looks_like_url("a..b"));
        assert!(matches_word("redém", ACTIONS[2].3) && matches_word("shutdown now", ACTIONS[3].3));
        assert!(!matches_word("re", ACTIONS[2].3));
        assert_eq!(encode("a b&é"), "a%20b%26%C3%A9");
    }

    #[test]
    fn locations_are_drive_paths_only() {
        assert!(has_location(r"C:\Program Files\App\app.exe") && has_location("d:/x.lnk"));
        assert!(!has_location(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App") && !has_location("c:") && !has_location(""));
    }
}
