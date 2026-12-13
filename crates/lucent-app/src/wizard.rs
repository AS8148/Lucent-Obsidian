//! SetupWizard: the first-run guide (a fresh profile, `--setup-wizard`, Settings › Avancé › « Relancer le guide »).
//! One card, five slides: language, Lucent colour, dock and taskbar, starter widgets, window motion. Every pick is
//! saved at once, so the real dock behind the card previews it. The copy is English until a language is picked, then
//! that language. « Get Started » saves `has_completed_setup`; closing early (Escape, ✕) brings it back next launch.

use chrono::Local;
use lucent_core::i18n::{Lang, ui as tr};
use lucent_core::storage::settings::Settings;
use lucent_render::{Gpu, Quad};
use windows::Win32::Foundation::RECT;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;

use crate::panel::{Frame, Panel, Style};
use crate::picker;
use crate::settings::{RECIPES, wrap_lines};
use crate::ui::paint::Align;
use crate::ui::theme::{self, Theme, with_alpha};
use crate::widgets::format;
use crate::widgets::ui::{KeyIn, Ui, glyph, inside};
use crate::widgets::{Data, Item};

const W: f32 = 760.0;
const H: f32 = 640.0;
const RADIUS: f32 = 32.0;
const PAD: f32 = 32.0;
/// Choice tiles: concentric with the card (32 − 16 of padding).
const TILE_R: f32 = 16.0;
const STEPS: usize = 5;
/// `LANGUAGE_ORDER` in SetupWizard.tsx.
const LANGS: [Lang; 17] = [Lang::En, Lang::Fr, Lang::Es, Lang::Pt, Lang::De, Lang::Nl, Lang::Pl, Lang::It, Lang::Ru, Lang::Uk, Lang::Tr, Lang::Ar, Lang::Fa, Lang::He, Lang::Ja, Lang::Ko, Lang::Zh];
/// The Lucent colour themes (`APP_ICON_THEMES` but black).
const THEMES: [&str; 9] = ["beige", "obsidian", "cobalt", "purple", "teal", "frost", "rose", "orange", "cerulean"];
/// The glass looks offered after the colours: (Settings style id, name, theme drawn on the swatch).
const GLASS: [(&str, &str, &str); 3] = [("optical", "Transparent", "liquid-glass"), ("smoked", "Mat", "matte-glass"), ("calibrated", "iOS", "liquid-glass")];
const TASKBAR: [(&str, &str, &str); 3] = [
    ("completely_hidden", "settings.taskbar.hidden", "settings.taskbar.hintHidden"),
    ("auto_hide", "settings.taskbar.autoHide", "settings.taskbar.hintAutoHide"),
    ("native", "settings.taskbar.keep", "settings.taskbar.hintKeep"),
];
const SIZES: [&str; 4] = ["xs", "compact", "medium", "large"];
const MOTIONS: [&str; 4] = ["genie", "pop", "glide", "windows"];
const HEADS: [(&str, &str); STEPS] = [
    ("setup.lang.title", "setup.lang.subtitle"),
    ("setup.style.title", "setup.style.subtitle"),
    ("setup.dock.title", "setup.dock.subtitle"),
    ("recipes.title", "recipes.desc"),
    ("setup.motion.title", "setup.motion.subtitle"),
];

pub struct Out {
    pub frame: Frame,
    /// The settings after this frame's pick, to save and apply.
    pub changed: Option<Settings>,
    /// A starter recipe's widgets, to save and load.
    pub layout: Option<Vec<Item>>,
    pub close: bool,
}

pub struct Wizard {
    pub panel: Panel,
    st: State,
}

struct State {
    step: usize,
    /// The language picked on the first slide (English until then).
    picked: Option<Lang>,
    /// The starter recipe applied from this run of the guide.
    recipe: Option<usize>,
    grip: [f32; 4],
}

impl Wizard {
    /// Centred on `work` (the main dock's monitor work area, physical px).
    pub fn new(event_loop: &ActiveEventLoop, gpus: &mut Vec<Gpu>, work: RECT, scale: f64, lang: Lang, exclude: bool) -> Result<Wizard, String> {
        let (w, h) = ((W as f64 * scale) as i32, (H as f64 * scale) as i32);
        let pos = ((work.left + work.right - w) / 2, (work.top + work.bottom - h) / 2);
        let mut panel = Panel::new(event_loop, gpus, pos, (W, H), RADIUS, lang, "LucentObsidianSetup", exclude)?;
        panel.show();
        crate::overlay::set_focusable(panel.hwnd, true);
        Ok(Wizard { panel, st: State { step: 0, picked: None, recipe: None, grip: [0.0; 4] } })
    }

    pub fn window_event(&mut self, event: &WindowEvent, key: Option<KeyIn>) {
        if let WindowEvent::Moved(p) = event {
            self.panel.moved((p.x, p.y));
            return;
        }
        if let WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } = event {
            if inside(self.st.grip, self.panel.input.cursor) {
                let _ = self.panel.window.drag_window();
                return;
            }
        }
        if self.panel.window_event(event, key) {
            self.panel.redraw();
        }
    }

    /// `style.settings` = the app's settings.
    pub fn draw(&mut self, style: &Style, data: &Data) -> Out {
        let mut s = style.settings.clone();
        let lang = self.st.picked.unwrap_or(Lang::En);
        let mut out = Out { frame: Frame::default(), changed: None, layout: None, close: false };
        for k in std::mem::take(&mut self.panel.input.keys) {
            match k {
                KeyIn::Escape => out.close = true,
                KeyIn::Enter => self.st.next(&mut s, &mut out),
                _ => {}
            }
        }
        // The card is the picked Lucent colour with its ink; the glass themes keep the dark slab.
        let picked = theme::theme(&s.theme, &s.accent);
        let card = if picked.icon_theme { picked } else { theme::theme("obsidian", &s.accent) };
        let look = Style { settings: style.settings, theme: &card, size: style.size, lang };
        let before = serde_json::to_value(&s).ok();
        let was = (self.st.step, self.st.picked, self.st.recipe);
        let st = &mut self.st;
        let mut frame = self.panel.draw(&look, data, |ui, r| st.paint(ui, r, &mut s, &mut out, lang));
        if serde_json::to_value(&s).ok() != before {
            out.changed = Some(s);
            self.panel.redraw();
        } else if (self.st.step, self.st.picked, self.st.recipe) != was {
            // Next / Back change no setting, and this frame painted the old slide (its buttons come last): without
            // a new frame the card showed the old slide until the mouse moved, and the next click hit the new one.
            self.panel.redraw();
        }
        frame.acts.append(&mut out.frame.acts);
        out.frame = frame;
        out
    }
}

impl State {
    fn next(&mut self, s: &mut Settings, out: &mut Out) {
        if self.step + 1 < STEPS {
            self.step += 1;
        } else {
            s.has_completed_setup = true;
            out.close = true;
        }
    }

    fn paint(&mut self, ui: &mut Ui, r: [f32; 4], s: &mut Settings, out: &mut Out, lang: Lang) {
        let t = ui.t().clone();
        let inner = [r[0] + PAD, r[1], r[2] - 2.0 * PAD, r[3]];
        let iw = inner[2];

        // Header: the Lucent tile in the picked colour, the name (drags the card), progress, close.
        let hy = r[1] + 30.0;
        let tile = theme::theme(&s.theme, &s.accent);
        let tx = ui.at(inner, 0.0, 24.0);
        tile_swatch(ui, [tx, hy - 12.0, 24.0, 24.0], &tile, 7.0);
        let nw = ui.measure("Lucent Obsidian", 14.0, 700);
        let nx = ui.at(inner, 32.0, nw);
        ui.label("Lucent Obsidian", 14.0, 700, nx, nw, hy, Align::Start, t.text);
        self.grip = [nx - 40.0, hy - 16.0, nw + 48.0, 32.0];
        let close = [ui.at(inner, iw - 28.0, 28.0), hy - 14.0, 28.0, 28.0];
        if ui.icon_button(close, glyph::CLOSE, 11.0, t.muted, None) {
            out.close = true;
        }
        // Dots toward the reading end, then « n / 5 ».
        let mut x = iw - 40.0;
        for i in (0..STEPS).rev() {
            let w = if i == self.step { 18.0 } else { 6.0 };
            x -= w;
            let c = with_alpha(t.text, if i <= self.step { 1.0 } else { 0.25 });
            ui.quad(Quad::new(ui.at(inner, x, w), hy - 3.0, w, 6.0, c).radius(3.0));
            x -= 4.0;
        }
        let count = format!("{} / {STEPS}", self.step + 1);
        let cw = 40.0;
        ui.label_ltr(&count, 11.5, 600, ui.at(inner, x - cw - 6.0, cw), cw, hy, Align::End, t.muted);

        // Heading.
        let (title, sub) = HEADS[self.step];
        ui.label(tr(lang, title), 26.0, 700, ui.at(inner, 0.0, iw), iw, r[1] + 84.0, Align::Start, t.text);
        ui.label(tr(lang, sub), 13.5, 400, ui.at(inner, 0.0, iw), iw, r[1] + 112.0, Align::Start, t.muted);

        let body = [inner[0], r[1] + 140.0, iw, r[3] - 140.0 - 76.0];
        match self.step {
            0 => self.languages(ui, body, s, lang),
            1 => themes(ui, body, s, lang),
            2 => dock(ui, body, s, lang),
            3 => self.recipes(ui, body, out, lang),
            _ => motion(ui, body, s, lang),
        }

        // Footer: Back at the reading start, the primary action at the reading end.
        let fy = r[1] + r[3] - 40.0;
        if self.step > 0 {
            let back = tr(lang, "setup.back");
            let bw = ui.measure(back, 13.0, 500) + 24.0;
            let b = [ui.at(inner, 0.0, bw), fy - 17.0, bw, 34.0];
            if ui.hovered(b) {
                ui.quad(Quad::new(b[0], b[1], b[2], b[3], with_alpha(t.text, 0.08)).radius(17.0));
            }
            ui.label(back, 13.0, 500, b[0], bw, fy, Align::Center, t.muted);
            if ui.clicked(b) {
                self.step -= 1;
            }
        }
        let label = tr(lang, if self.step + 1 < STEPS { "setup.next" } else { "setup.finish" });
        let pw = ui.measure(label, 13.0, 600) + 40.0;
        let b = [ui.at(inner, iw - pw, pw), fy - 17.0, pw, 34.0];
        // The theme's ink on its tile (always readable); the glass themes keep the accent.
        let (fill, ink) = if t.icon_theme { (t.text, [t.surface[0], t.surface[1], t.surface[2], 1.0]) } else { (t.accent, crate::ui::theme::ink_on(t.accent)) };
        let fill = if ui.hovered(b) { theme::lighten(fill, if t.icon_theme { -0.04 } else { 0.04 }) } else { fill };
        ui.quad(Quad::new(b[0], b[1], b[2], b[3], fill).radius(17.0));
        ui.label(label, 13.0, 600, b[0], pw, fy, Align::Center, ink);
        if ui.clicked(b) {
            self.next(s, out);
        }
    }

    fn languages(&mut self, ui: &mut Ui, r: [f32; 4], s: &mut Settings, lang: Lang) {
        let t = ui.t().clone();
        let (cols, gap, h) = (4usize, 10.0, 62.0);
        let w = (r[2] - gap * (cols - 1) as f32) / cols as f32;
        let today = Local::now().date_naive();
        let current = Lang::parse(&s.language);
        for (n, l) in LANGS.iter().enumerate() {
            let y = r[1] + (n / cols) as f32 * (h + gap);
            let b = [ui.at(r, (n % cols) as f32 * (w + gap), w), y, w, h];
            if choice(ui, b, *l == current && self.picked.is_some()) {
                self.picked = Some(*l);
                s.language = l.code().into();
            }
            let x = ui.at(b, 14.0, w - 28.0);
            // Each tile in its own language and date format, on purpose.
            ui.label(native_name(*l), 16.0, 600, x, w - 28.0, y + 22.0, Align::Start, t.text);
            ui.label(&format::full_date(*l, today), 11.0, 400, x, w - 28.0, y + 44.0, Align::Start, t.muted);
        }
        let rows = LANGS.len().div_ceil(cols) as f32;
        ui.label(tr(lang, "setup.lang.note"), 12.0, 400, ui.at(r, 0.0, r[2]), r[2], r[1] + rows * (h + gap) + 12.0, Align::Start, t.muted);
    }

    fn recipes(&mut self, ui: &mut Ui, r: [f32; 4], out: &mut Out, lang: Lang) {
        let t = ui.t().clone();
        let w = r[2] - 32.0;
        let mut y = r[1];
        for (n, rc) in RECIPES.iter().enumerate() {
            // The developer strip lists 10 widgets: two lines in German / Russian instead of « … Ausg… ».
            let names: Vec<&str> = rc.layout.iter().filter_map(|(id, _)| picker::CATALOG.iter().find(|d| d.id == *id)).map(|d| picker::name(lang, d)).collect();
            let lines = wrapped(ui, &names.join(" · "), 11.5, w, 2);
            let h = 81.0 + 15.0 * lines.len() as f32;
            let b = [r[0], y, r[2], h];
            if choice(ui, b, self.recipe == Some(n)) {
                self.recipe = Some(n);
                out.layout = Some(rc.items());
            }
            let x = ui.at(b, 16.0, w);
            ui.label(&rc.name(lang), 14.0, 600, x, w, y + 22.0, Align::Start, t.text);
            ui.label(&rc.desc(lang), 12.0, 400, x, w, y + 44.0, Align::Start, t.muted);
            for (k, line) in lines.iter().enumerate() {
                ui.label(line, 11.5, 400, x, w, y + 70.0 + 15.0 * k as f32, Align::Start, t.faint);
            }
            y += h + 10.0;
        }
    }
}

/// A choice tile; whether it was clicked.
fn choice(ui: &mut Ui, r: [f32; 4], on: bool) -> bool {
    let t = ui.t().clone();
    let fill = with_alpha(t.text, if on { 0.16 } else if ui.hovered(r) { 0.1 } else { 0.06 });
    ui.quad(Quad::new(r[0], r[1], r[2], r[3], fill).radius(TILE_R).border(if on { 1.5 } else { 1.0 }, with_alpha(t.text, if on { 0.7 } else { 0.12 })));
    ui.clicked(r)
}

/// A theme's app icon: its tile colour with the icon's diagonal light (ICON_TILE_BACKGROUND) and the capsule mark
/// in its ink (a bare beige tile on the beige card read as an empty square).
fn tile_swatch(ui: &mut Ui, r: [f32; 4], t: &Theme, radius: f32) {
    let c = [t.surface[0], t.surface[1], t.surface[2], 1.0];
    ui.quad(Quad::new(r[0], r[1], r[2], r[3], c).ramp(2.0, [0.0, 0.5, 1.0], [theme::lighten(c, 0.039), c, theme::lighten(c, -0.039)]).radius(radius).border(1.0, [1.0, 1.0, 1.0, 0.18]));
    for q in crate::dock::brand_glyph(r, t.text, 1.0) {
        ui.quad(q);
    }
}

/// Each language in its own name (`LANGUAGES` in translations.ts).
fn native_name(l: Lang) -> &'static str {
    match l {
        Lang::Fr => "Français",
        Lang::En => "English",
        Lang::Es => "Español",
        Lang::De => "Deutsch",
        Lang::Tr => "Türkçe",
        Lang::Ar => "العربية",
        Lang::Ja => "日本語",
        Lang::Pt => "Português",
        Lang::It => "Italiano",
        Lang::Ru => "Русский",
        Lang::Uk => "Українська",
        Lang::Ko => "한국어",
        Lang::Zh => "简体中文",
        Lang::Nl => "Nederlands",
        Lang::Fa => "فارسی",
        Lang::Pl => "Polski",
        Lang::He => "עברית",
    }
}

fn themes(ui: &mut Ui, r: [f32; 4], s: &mut Settings, lang: Lang) {
    let tc = ui.t().clone();
    let (cols, gap, h) = (3usize, 10.0, 60.0);
    let w = (r[2] - gap * (cols - 1) as f32) / cols as f32;
    for (n, id) in THEMES.iter().enumerate() {
        let y = r[1] + (n / cols) as f32 * (h + gap);
        let b = [ui.at(r, (n % cols) as f32 * (w + gap), w), y, w, h];
        if choice(ui, b, s.theme == *id) {
            s.theme = (*id).into();
        }
        tile_swatch(ui, [ui.at(b, 10.0, 40.0), y + 10.0, 40.0, 40.0], &theme::theme(id, &s.accent), 10.0);
        let lw = w - 72.0;
        let name = lucent_core::i18n::ui_dyn(lang, &format!("theme.{id}.name")).unwrap_or(id);
        ui.label(name, 13.0, 600, ui.at(b, 60.0, lw), lw, y + h / 2.0, Align::Start, tc.text);
    }
    // The glass styles, one more row under the colours.
    let picked = crate::settings::style_of(s);
    for (n, (id, name, look)) in GLASS.iter().enumerate() {
        let y = r[1] + (THEMES.len() / cols) as f32 * (h + gap);
        let b = [ui.at(r, n as f32 * (w + gap), w), y, w, h];
        if choice(ui, b, picked == Some(*id)) {
            crate::settings::apply_style(s, id);
        }
        tile_swatch(ui, [ui.at(b, 10.0, 40.0), y + 10.0, 40.0, 40.0], &theme::theme(look, &s.accent), 10.0);
        let lw = w - 72.0;
        ui.label(name, 13.0, 600, ui.at(b, 60.0, lw), lw, y + h / 2.0, Align::Start, tc.text);
    }
}

/// `text` wrapped to `w`, at most `max` lines: the last one keeps the rest, which its label ends with « … ».
fn wrapped(ui: &mut Ui, text: &str, size: f32, w: f32, max: usize) -> Vec<String> {
    let mut lines = wrap_lines(ui, text, size, w);
    if lines.len() > max {
        let rest = lines.split_off(max - 1).join(if text.contains(' ') { " " } else { "" });
        lines.push(rest);
    }
    lines
}

/// A row at `y`, `w` wide, with a label, its hint wrapped like SetupWizard's (up to 3 lines: a one-line cut lost
/// « Un coup de souris vers le bas… ») and a switch at the reading end: its height and the new value when flipped.
#[allow(clippy::too_many_arguments)]
fn switch_row(ui: &mut Ui, x: f32, y: f32, w: f32, label: &str, hint: &str, on: bool) -> (f32, Option<bool>) {
    let t = ui.t().clone();
    let lw = w - 32.0 - 50.0;
    let lines = wrapped(ui, hint, 11.5, lw, 3);
    let h = 44.0 + 15.0 * lines.len().max(1) as f32;
    let r = [x, y, w, h];
    choice(ui, r, false);
    let tx = ui.at(r, 16.0, lw);
    ui.label(label, 13.5, 600, tx, lw, y + 20.0, Align::Start, t.text);
    for (k, line) in lines.iter().enumerate() {
        ui.label(line, 11.5, 400, tx, lw, y + 40.0 + 15.0 * k as f32, Align::Start, t.muted);
    }
    (h, ui.toggle(ui.at(r, w - 16.0 - 34.0, 34.0), y + h / 2.0, on).then_some(!on))
}

fn dock(ui: &mut Ui, r: [f32; 4], s: &mut Settings, lang: Lang) {
    let t = ui.t().clone();
    ui.label(tr(lang, "settings.taskbar"), 12.0, 600, ui.at(r, 0.0, r[2]), r[2], r[1] + 6.0, Align::Start, t.muted);
    let gap = 10.0;
    let w = (r[2] - 2.0 * gap) / 3.0;
    let y = r[1] + 18.0;
    // Two hint lines: one cut « Se replie hors de l'écran jusqu'au survo… ».
    let th = 72.0;
    for (n, (mode, name, hint)) in TASKBAR.iter().enumerate() {
        let b = [ui.at(r, n as f32 * (w + gap), w), y, w, th];
        if choice(ui, b, s.taskbar_mode == *mode) {
            s.taskbar_mode = (*mode).into();
        }
        let x = ui.at(b, 14.0, w - 28.0);
        ui.label(tr(lang, name), 13.0, 600, x, w - 28.0, y + 20.0, Align::Start, t.text);
        for (k, line) in wrapped(ui, tr(lang, hint), 11.0, w - 28.0, 2).iter().enumerate() {
            ui.label(line, 11.0, 400, x, w - 28.0, y + 40.0 + 14.0 * k as f32, Align::Start, t.muted);
        }
    }
    let y = y + th + 18.0;
    ui.label(tr(lang, "settings.dockHeight"), 12.0, 600, ui.at(r, 0.0, r[2]), r[2], y + 6.0, Align::Start, t.muted);
    let y = y + 18.0;
    let w = (r[2] - 3.0 * gap) / 4.0;
    for (n, id) in SIZES.iter().enumerate() {
        let b = [ui.at(r, n as f32 * (w + gap), w), y, w, 84.0];
        if choice(ui, b, s.size == *id) {
            s.size = (*id).into();
        }
        // The capsule at half its real height, so the four sizes compare at a glance.
        let ch = theme::size(id).height / 2.0;
        let cw = w * 0.8;
        ui.quad(Quad::new(b[0] + (w - cw) / 2.0, y + 12.0 + (29.0 - ch) / 2.0, cw, ch, with_alpha(t.text, 0.16)).radius(ch / 2.0).border(1.0, with_alpha(t.text, 0.22)));
        ui.label(lucent_core::i18n::ui_dyn(lang, &format!("size.{id}")).unwrap_or(id), 13.0, 600, b[0] + 6.0, w - 12.0, y + 56.0, Align::Center, t.text);
        ui.label_ltr(&format!("{} px", theme::size(id).height), 11.0, 400, b[0], w, y + 72.0, Align::Center, t.muted);
    }
    let y = y + 84.0 + 14.0;
    let (h, flip) = switch_row(ui, r[0], y, r[2], tr(lang, "setup.fullscreen.label"), tr(lang, "setup.fullscreen.hint"), s.hide_on_fullscreen);
    if let Some(v) = flip {
        s.hide_on_fullscreen = v;
    }
    if let (_, Some(v)) = switch_row(ui, r[0], y + h + 10.0, r[2], tr(lang, "settings.winKeyMenu"), tr(lang, "settings.winKeyMenuHint"), s.win_key_menu) {
        s.win_key_menu = v;
        s.win_key_search &= !v;
    }
}

fn motion(ui: &mut Ui, r: [f32; 4], s: &mut Settings, lang: Lang) {
    let t = ui.t().clone();
    let on = s.macos_window_animation && s.window_animation_style != "none";
    let (h, flip) = switch_row(ui, r[0], r[1], r[2], tr(lang, "setup.motion.toggle"), tr(lang, "setup.motion.hint"), on);
    if let Some(v) = flip {
        s.macos_window_animation = v;
        if v && s.window_animation_style == "none" {
            s.window_animation_style = "genie".into();
        }
    }
    // shortcut: named cards without the WebView's mini replay of each motion; a click still sets it on the real dock.
    let gap = 10.0;
    let w = (r[2] - 3.0 * gap) / 4.0;
    let y = r[1] + h + 14.0;
    let alpha = if s.macos_window_animation { 1.0 } else { 0.55 };
    for (n, id) in MOTIONS.iter().enumerate() {
        let b = [ui.at(r, n as f32 * (w + gap), w), y, w, 132.0];
        if choice(ui, b, s.macos_window_animation && s.window_animation_style == *id) {
            s.macos_window_animation = true;
            s.window_animation_style = (*id).into();
        }
        let x = ui.at(b, 12.0, w - 24.0);
        let name = lucent_core::i18n::ui_dyn(lang, &format!("anim.{id}")).unwrap_or(id);
        ui.label(name, 13.0, 600, x, w - 24.0, y + 22.0, Align::Start, with_alpha(t.text, alpha));
        let desc = lucent_core::i18n::ui_dyn(lang, &format!("anim.{id}.desc")).unwrap_or_default();
        for (k, line) in wrapped(ui, desc, 11.0, w - 24.0, 5).iter().enumerate() {
            ui.label(line, 11.0, 400, x, w - 24.0, y + 44.0 + k as f32 * 15.0, Align::Start, with_alpha(t.muted, alpha));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucent_core::i18n::ui_dyn;

    #[test]
    fn every_wizard_string_exists() {
        let mut keys: Vec<String> = HEADS.iter().flat_map(|(a, b)| [a.to_string(), b.to_string()]).collect();
        keys.extend(TASKBAR.iter().flat_map(|(_, a, b)| [a.to_string(), b.to_string()]));
        keys.extend(THEMES.iter().map(|id| format!("theme.{id}.name")));
        keys.extend(SIZES.iter().map(|id| format!("size.{id}")));
        keys.extend(MOTIONS.iter().flat_map(|id| [format!("anim.{id}"), format!("anim.{id}.desc")]));
        keys.extend(["setup.back", "setup.next", "setup.finish", "setup.lang.note", "setup.fullscreen.label", "setup.fullscreen.hint", "settings.winKeyMenu", "settings.winKeyMenuHint", "settings.taskbar", "settings.dockHeight", "setup.motion.toggle", "setup.motion.hint"].map(String::from));
        for k in &keys {
            for l in LANGS {
                assert!(ui_dyn(l, k).is_some_and(|v| !v.is_empty()), "{k} in {}", l.code());
            }
        }
        // Every language once, every Lucent colour a real icon theme.
        let mut codes: Vec<&str> = LANGS.iter().map(|l| l.code()).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), 17);
        assert!(THEMES.iter().all(|id| theme::theme(id, "#0A84FF").icon_theme));
    }
}
