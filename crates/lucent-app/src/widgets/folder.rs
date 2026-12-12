//! « Dossier »: a tile holding apps. Its face is a picked picture (PNG / JPG / WebP / animated GIF) or a 2x2 preview
//! of its first apps; a click opens a grid that launches them, « Add apps » lists the installed apps to pick from.
//! Stored in the note `folder:<instance>`: `{ "picture": "<widget_media file>" | null, "apps": [{ name, path }] }`.

use lucent_render::Quad;
use serde_json::{Value, json};

use super::caret::Caret;
use super::data::text;
use super::ui::{KeyIn, Ui, glyph};
use super::{Act, Cx, DockWidget, Need, Span, tile_height, FRAME_MAX_RATIO};
use crate::dock::Measure;
use crate::ui::theme::Size;
use crate::dock::Button;
use crate::ui::paint::Align;
use crate::ui::theme::with_alpha;

const WIDTH: f32 = 340.0;
const COLS: usize = 4;
const CELL_H: f32 = 78.0;
const ICON: f32 = 38.0;
const LIST_H: f32 = 300.0;
const ROW: f32 = 34.0;
/// Narrowest a folder gets, in tile heights (its edge drags it from here to `FRAME_MAX_RATIO`).
const MIN_RATIO: f32 = 0.5;
/// A folder never holds more than this (the grid stays one screen).
const MAX_APPS: usize = 24;

#[derive(Clone, Debug, PartialEq)]
struct App {
    name: String,
    path: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Config {
    picture: Option<String>,
    apps: Vec<App>,
    /// Width in tile heights.
    ratio: f32,
}

impl Default for Config {
    fn default() -> Config {
        Config { picture: None, apps: Vec::new(), ratio: 1.0 }
    }
}

pub fn ratio(raw: &str) -> f32 {
    parse(raw).ratio
}

/// The note with its width replaced; the rest kept.
pub fn with_ratio(raw: &str, ratio: f32) -> String {
    let mut c = parse(raw);
    c.ratio = ratio.clamp(MIN_RATIO, FRAME_MAX_RATIO);
    to_json(&c)
}

fn parse(raw: &str) -> Config {
    let Ok(v) = serde_json::from_str::<Value>(raw) else { return Config::default() };
    let picture = v.get("picture").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
    let apps = v.get("apps").and_then(Value::as_array).map_or(&[][..], Vec::as_slice).iter()
        .map(|a| App { name: text(a, "name").into(), path: text(a, "path").into() })
        .filter(|a| !a.path.is_empty())
        .take(MAX_APPS)
        .collect();
    let ratio = v.get("ratio").and_then(Value::as_f64).map_or(1.0, |r| r as f32).clamp(MIN_RATIO, FRAME_MAX_RATIO);
    Config { picture, apps, ratio }
}

fn to_json(c: &Config) -> String {
    let apps: Vec<Value> = c.apps.iter().map(|a| json!({ "name": a.name, "path": a.path })).collect();
    json!({ "picture": c.picture, "apps": apps, "ratio": c.ratio }).to_string()
}

pub(super) use lucent_core::i18n::bi as s;

#[derive(Default)]
pub struct Folder {
    raw: Option<String>,
    config: Config,
    asked: bool,
    /// The « Add apps » list is showing (with its search field focused).
    adding: bool,
    query: String,
    caret: Caret,
}

impl Folder {
    fn note(cx: &Cx) -> String {
        format!("folder:{}", cx.instance)
    }

    fn sync(&mut self, cx: &Cx) {
        if let Some(raw) = cx.data.get(&format!("note:{}", Self::note(cx))).as_str() {
            if self.raw.as_deref() != Some(raw) {
                self.raw = Some(raw.to_string());
                self.config = parse(raw);
            }
        }
    }

    fn save(&mut self, ui: &mut Ui, c: Config) {
        let text = to_json(&c);
        ui.act(Act::NoteSave(Self::note(ui.cx), text.clone()));
        self.raw = Some(text);
        self.config = c;
    }

    fn toggle_app(&mut self, ui: &mut Ui, app: App) {
        let mut c = self.config.clone();
        match c.apps.iter().position(|a| a.path.eq_ignore_ascii_case(&app.path)) {
            Some(i) => {
                c.apps.remove(i);
            }
            None if c.apps.len() < MAX_APPS => c.apps.push(app),
            None => return,
        }
        self.save(ui, c);
    }

    /// Installed apps for the add list: the search results for the query, else every indexed app (A–Z).
    fn candidates(&self, cx: &Cx) -> Vec<App> {
        let hit = |h: &Value| App { name: text(h, "name").into(), path: text(h, "path").into() };
        if self.query.trim().is_empty() {
            return cx.data.get("apps:all").as_array().map_or(&[][..], Vec::as_slice).iter().map(hit).filter(|a| !a.path.is_empty()).collect();
        }
        let r = cx.data.get("search");
        if text(r, "query") != self.query {
            return Vec::new();
        }
        r.get("hits").and_then(Value::as_array).map_or(&[][..], Vec::as_slice).iter().map(hit).filter(|a| !a.path.is_empty()).collect()
    }

    fn keys(&mut self, ui: &mut Ui) {
        for k in ui.keys() {
            let mut q = self.query.clone();
            if self.caret.key(&mut q, &k) {
                if q != self.query {
                    self.query = q;
                    if !self.query.trim().is_empty() {
                        ui.act(Act::Search(self.query.clone()));
                    }
                    ui.moving = true;
                }
                continue;
            }
            if k == KeyIn::Escape {
                if self.query.is_empty() {
                    self.adding = false;
                } else {
                    self.query.clear();
                }
                ui.moving = true;
            }
        }
    }

    fn grid(&mut self, ui: &mut Ui, r: [f32; 4], y: f32) -> f32 {
        let cx = ui.cx;
        let apps = self.config.apps.clone();
        if apps.is_empty() {
            ui.label(s(cx.lang, "Ce dossier est vide.", "This folder is empty."), 12.0, 400, r[0], r[2], y + 30.0, Align::Center, cx.theme.muted);
            return 60.0;
        }
        let cw = r[2] / COLS as f32;
        let mut remove = None;
        for (i, app) in apps.iter().enumerate() {
            let (col, row) = (i % COLS, i / COLS);
            let b = [ui.at(r, col as f32 * cw, cw), y + row as f32 * CELL_H, cw, CELL_H];
            if ui.hovered(b) {
                ui.quad(Quad::new(b[0] + 2.0, b[1] + 2.0, b[2] - 4.0, b[3] - 4.0, cx.theme.card_hover).radius(12.0));
            }
            let sz = if ui.held(b) { ICON - 3.0 } else { ICON };
            ui.app_icon(&app.path, [b[0] + (b[2] - sz) / 2.0, b[1] + 10.0 + (ICON - sz) / 2.0, sz, sz]);
            ui.label(&app.name, 11.0, 500, b[0] + 4.0, b[2] - 8.0, b[1] + 62.0, Align::Center, cx.theme.text);
            if ui.clicked(b) {
                ui.act(Act::Launch(app.path.clone()));
                ui.close_flyout = true;
            }
            // Right click takes it out of the folder.
            if ui.clicked_with(b, Button::Right) {
                remove = Some(app.clone());
            }
        }
        if let Some(app) = remove {
            self.toggle_app(ui, app);
        }
        apps.len().div_ceil(COLS) as f32 * CELL_H
    }

    fn add_list(&mut self, ui: &mut Ui, r: [f32; 4], y: f32) -> f32 {
        let cx = ui.cx;
        self.keys(ui);
        ui.text_field([r[0], y, r[2], 32.0], &self.query, s(cx.lang, "Rechercher une app", "Search apps"), Some(&mut self.caret), 12.5);
        let y = y + 40.0;
        let apps = self.candidates(cx);
        if apps.is_empty() {
            ui.label(cx.t("common.loading"), 12.0, 400, r[0], r[2], y + 30.0, Align::Center, cx.theme.muted);
            return 40.0 + 60.0;
        }
        let content = apps.len() as f32 * ROW;
        let h = content.min(LIST_H);
        let picked = ui.scroll(7, [r[0], y, r[2], h], content, |ui, off| {
            let mut picked = None;
            for (i, app) in apps.iter().enumerate() {
                let ry = y + i as f32 * ROW - off;
                if ry + ROW < y || ry > y + h {
                    continue;
                }
                let b = [r[0], ry, r[2] - 6.0, ROW];
                if ui.hovered(b) {
                    ui.quad(Quad::new(b[0], b[1], b[2], b[3], cx.theme.card_hover).radius(8.0));
                }
                let inside = self.config.apps.iter().any(|a| a.path.eq_ignore_ascii_case(&app.path));
                ui.app_icon(&app.path, [ui.at(b, 8.0, 22.0), ry + 6.0, 22.0, 22.0]);
                let tx = if ui.rtl() { b[0] + 30.0 } else { b[0] + 38.0 };
                ui.label(&app.name, 12.0, 500, tx, b[2] - 70.0, ry + ROW / 2.0, Align::Start, cx.theme.text);
                let mark = if inside { glyph::CHECK } else { glyph::ADD };
                let mx = ui.at(b, b[2] - 26.0, 20.0);
                ui.glyph(mark, 12.0, mx + 10.0, ry + ROW / 2.0, if inside { cx.theme.accent } else { cx.theme.muted });
                if ui.clicked(b) {
                    picked = Some(app.clone());
                }
            }
            picked
        });
        if let Some(app) = picked {
            self.toggle_app(ui, app);
        }
        40.0 + h
    }
}

impl DockWidget for Folder {
    fn width(&mut self, cx: &Cx, _m: &mut dyn Measure, _span: Span, size: &Size) -> f32 {
        self.sync(cx);
        tile_height(size) * self.config.ratio
    }

    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], _span: Span) {
        let cx = ui.cx;
        if !self.asked {
            self.asked = true;
            ui.act(Act::LoadNote(Self::note(cx)));
        }
        self.sync(cx);
        let radius = cx.card_radius;
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let shown = match &self.config.picture {
            Some(name) => ui.picture(&format!("frame:{name}"), name, r, true, radius),
            None => false,
        };
        if !shown {
            // A 2x2 preview of its first apps, iOS folder style; a folder glyph while it is empty.
            let apps = &self.config.apps;
            if apps.is_empty() {
                ui.glyph(glyph::FOLDER, 18.0, r[0] + r[2] / 2.0, r[1] + r[3] / 2.0, cx.theme.muted);
            } else {
                let side = (r[3] - 12.0).min(r[2] - 8.0).max(8.0);
                let cell = side / 2.0;
                let icon = cell - 4.0;
                let (x0, y0) = (r[0] + (r[2] - side) / 2.0, r[1] + (r[3] - side) / 2.0);
                for (i, app) in apps.iter().take(4).enumerate() {
                    let (c, rw) = ((i % 2) as f32, (i / 2) as f32);
                    ui.app_icon(&app.path, [x0 + c * cell + 2.0, y0 + rw * cell + 2.0, icon, icon]);
                }
            }
        }
        if shown {
            ui.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).radius(radius).border(1.0, cx.theme.border));
        }
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(WIDTH)
    }

    fn opened(&mut self, _acts: &mut Vec<Act>) {
        self.adding = false;
        self.query.clear();
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        self.sync(cx);
        let lang = cx.lang;
        let mut y = r[1];
        // Header: « Add apps » / « Done » and « Picture… » pills, « Reset » once a picture is set.
        let add_label = if self.adding { s(lang, "Terminé", "Done") } else { s(lang, "Ajouter des apps", "Add apps") };
        let (_, add) = ui.pill_button(r[0], y + 14.0, add_label, 12.0, false);
        if add {
            self.adding = !self.adding;
            self.query.clear();
            ui.moving = true;
        }
        let end = r[0] + r[2];
        let (pic_r, pic) = ui.pill_button(end, y + 14.0, s(lang, "Image ou GIF…", "Picture or GIF…"), 12.0, true);
        if pic {
            ui.act(Act::FolderImage(0, cx.instance.to_string(), s(lang, "Image du dossier", "Folder picture").to_string()));
        }
        if self.config.picture.is_some() {
            let (_, reset) = ui.pill_button(pic_r[0] - 6.0, y + 14.0, s(lang, "Retirer", "Remove"), 12.0, true);
            if reset {
                let mut c = self.config.clone();
                c.picture = None;
                self.save(ui, c);
            }
        }
        y += 36.0;
        y += if self.adding { self.add_list(ui, r, y) } else { self.grid(ui, r, y) };
        if !self.adding && !self.config.apps.is_empty() {
            ui.label(s(lang, "Clic droit : retirer du dossier", "Right-click: remove from folder"), 10.5, 400, r[0], r[2], y + 12.0, Align::Center, with_alpha(cx.theme.muted, 0.8));
            y += 22.0;
        }
        y - r[1]
    }

    fn needs(&self, open: bool) -> Vec<Need> {
        if open { vec![Need::AppIndex] } else { Vec::new() }
    }

    fn wants_focus(&self) -> bool {
        self.adding
    }
}

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    (id == "folder").then(|| Box::new(Folder::default()) as Box<dyn DockWidget>)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_notes_round_trip() {
        let c = Config { picture: Some("frame-1.gif".into()), apps: vec![App { name: "Notepad".into(), path: r"C:\Windows\notepad.exe".into() }], ratio: 2.5 };
        assert_eq!(parse(&to_json(&c)), c);
        assert_eq!(parse("{bad"), Config::default());
        assert_eq!(ratio(&with_ratio("", 0.1)), MIN_RATIO);
        assert_eq!(parse(&with_ratio(&to_json(&c), 3.0)).apps, c.apps, "a resize keeps the apps");
        assert_eq!(parse(r#"{"picture":"","apps":[{"name":"x","path":""}]}"#), Config::default());
    }
}
