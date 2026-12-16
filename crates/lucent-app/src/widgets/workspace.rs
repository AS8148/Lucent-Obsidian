//! « Bureaux virtuels » (Task View desktops: dots, click to switch, wheel to step, new desktop) and « Étagère » (a file
//! shelf: files dropped from Explorer on the tile, dragged back out as copies), WorkspaceWidgets.tsx. The shelf keeps
//! paths in Lucent's database (lucent-core `storage::shelf`): its entries are the real files, changed only by the
//! right-click menu (rename, Recycle Bin).
//! Files and texts dropped on it come from lucent-core's `file_drag`, hit-tested on the shelf tile by main.rs.

use std::time::{Duration, Instant};

use lucent_render::Quad;
use serde_json::Value;

use super::data::{flag, list, num, text};
use super::caret::Caret;
use super::folder::s;
use super::ui::{AMBER, KeyIn, RED, Ui, glyph};
use super::{Act, Cx, DockWidget, Need, Span};
use crate::dock::Button;
use crate::ui::paint::Align;

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    Some(match id {
        "desktops" => Box::new(Desktops::default()),
        "shelf" => Box::new(Shelf::default()),
        _ => return None,
    })
}

const MAX_DOTS: usize = 9;
/// The wheel steps one desktop per notch at most this often (a free-spinning wheel would fly through them).
const WHEEL_GAP: Duration = Duration::from_millis(350);

#[derive(Default)]
struct Desktops {
    last_step: Option<Instant>,
}

fn desktop_name(cx: &Cx, names: &[Value], i: usize) -> String {
    match names.get(i).and_then(Value::as_str) {
        Some(n) if !n.is_empty() => n.to_string(),
        _ => cx.tf("desktops.name", &[("n", &(i + 1).to_string())]),
    }
}

impl DockWidget for Desktops {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        let d = cx.data.get("desktops");
        let names = list(d, "names");
        let count = names.len().max(1);
        let current = num(d, "current").unwrap_or(0.0) as usize;
        let wheel = ui.wheel(r);
        if wheel != 0.0 && self.last_step.is_none_or(|t| t.elapsed() >= WHEEL_GAP) {
            self.last_step = Some(Instant::now());
            // Wheel toward the user = next desktop (deltaY > 0 in the WebView).
            ui.act(Act::DesktopStep(if wheel < 0.0 { 1 } else { -1 }));
        }
        let card_clicked = ui.card(r, true);
        let cy = r[1] + r[3] / 2.0;
        let (accent, track, text_c, muted) = (cx.theme.accent, cx.theme.track, cx.theme.text, cx.theme.muted);
        if span == Span::One {
            let n = (current + 1).to_string();
            let nw = ui.measure(&n, cx.size.font, 600);
            let total = 16.0 + 6.0 + nw;
            let x0 = r[0] + (r[2] - total) / 2.0;
            ui.glyph(glyph::DESKTOPS, 16.0, x0 + 8.0, cy, accent);
            ui.label_ltr(&n, cx.size.font, 600, x0 + 22.0, nw + 2.0, cy, Align::Start, text_c);
            if card_clicked {
                ui.toggle_flyout = true;
            }
            return;
        }
        ui.glyph(glyph::DESKTOPS, 16.0, ui.at(r, 10.0, 16.0) + 8.0, cy, accent);
        let mut off = 10.0 + 16.0 + 8.0;
        let mut on_dot = false;
        for i in 0..count.min(MAX_DOTS) {
            let w = if i == current { 18.0 } else { 10.0 };
            let dot = [ui.at(r, off, w), cy - crate::widgets::ls(5.0), w, 10.0];
            ui.quad(Quad::new(dot[0], dot[1], w, 10.0, if i == current { accent } else { track }).radius(5.0));
            let hit = [dot[0] - 3.0, r[1], w + 6.0, r[3]];
            if ui.clicked(hit) {
                on_dot = true;
                if i != current {
                    ui.act(Act::Desktop(i));
                }
            }
            off += w + 6.0;
        }
        let w = (r[2] - off - 10.0).max(0.0);
        ui.label(&desktop_name(cx, names, current), cx.size.small, 400, ui.at(r, off, w), w, cy, Align::End, muted);
        if card_clicked && !on_dot {
            ui.toggle_flyout = true;
        }
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(300.0)
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let d = cx.data.get("desktops");
        let names = list(d, "names");
        let count = names.len().max(1);
        let current = num(d, "current").unwrap_or(0.0) as usize;
        let (text_c, muted, faint, accent) = (cx.theme.text, cx.theme.muted, cx.theme.faint, cx.theme.accent);
        let mut y = r[1];
        ui.label(cx.t("desktops.title"), cx.size.font, 600, r[0], r[2], y + 9.0, Align::Start, text_c);
        y += 22.0;
        let row_h = 32.0;
        let view = [r[0], y, r[2], (count as f32 * row_h).min(300.0)];
        ui.scroll(1, view, count as f32 * row_h, |ui, off| {
            for i in 0..count {
                let ry = view[1] - off + i as f32 * row_h;
                if ry + row_h < view[1] || ry > view[1] + view[3] {
                    continue;
                }
                let row = [r[0], ry, r[2], row_h - 2.0];
                let rcy = ry + (row_h - 2.0) / 2.0;
                if ui.row(row) {
                    ui.close_flyout = true;
                    if i != current {
                        ui.act(Act::Desktop(i));
                    }
                }
                ui.label_ltr(&(i + 1).to_string(), 11.0, 400, ui.at(row, 8.0, 16.0), 16.0, rcy, Align::Center, muted);
                let nw = row[2] - 34.0 - 26.0;
                ui.label(&desktop_name(cx, names, i), 12.5, 500, ui.at(row, 34.0, nw), nw, rcy, Align::Start, text_c);
                if i == current {
                    ui.glyph(glyph::CHECK, 13.0, ui.at(row, row[2] - 22.0, 14.0) + 7.0, rcy, accent);
                }
            }
        });
        y += view[3] + 4.0;
        let row = [r[0], y, r[2], row_h - 2.0];
        let rcy = y + (row_h - 2.0) / 2.0;
        if ui.row(row) {
            ui.close_flyout = true;
            ui.act(Act::NewDesktop);
        }
        ui.glyph(glyph::ADD, 13.0, ui.at(row, 8.0, 16.0) + 8.0, rcy, muted);
        ui.label(cx.t("desktops.new"), 12.5, 500, ui.at(row, 34.0, row[2] - 40.0), row[2] - 40.0, rcy, Align::Start, text_c);
        y += row_h;
        let row = [r[0], y, r[2], row_h - 2.0];
        let rcy = y + (row_h - 2.0) / 2.0;
        if ui.row(row) {
            ui.close_flyout = true;
            ui.act(Act::TaskView);
        }
        ui.glyph(glyph::DESKTOPS, 13.0, ui.at(row, 8.0, 16.0) + 8.0, rcy, muted);
        ui.label(cx.t("desktops.move"), 12.5, 500, ui.at(row, 34.0, row[2] - 40.0), row[2] - 40.0, rcy, Align::Start, text_c);
        y += row_h + 4.0;
        y += ui.wrapped(cx.t("desktops.hint"), 10.5, 400, r[0] + 6.0, r[2] - 12.0, y, 14.0, faint);
        y - r[1]
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Desktops]
    }
}

// ---------------------------------------------------------------- shelf

/// Pointer travel that turns a press on a file into a drag, CSS px.
const DRAG_FROM: f32 = 6.0;

#[derive(Default)]
struct Shelf {
    asked: bool,
    /// The file whose menu replaces the list.
    menu: Option<String>,
    /// The name being typed for it.
    rename: Option<(String, Caret)>,
    /// « Delete » was pressed once: the next press does it.
    confirm: bool,
    /// The press under way already started a drag.
    dragging: bool,
    /// When the flyout opened (ms): older notes (copied / errors) are not shown again.
    opened_at: i64,
}

impl DockWidget for Shelf {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        if !self.asked {
            self.asked = true;
            ui.act(Act::LoadShelf);
        }
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let n = cx.data.get("shelf").as_array().map_or(0, Vec::len);
        let cy = r[1] + r[3] / 2.0;
        let (accent, text_c, muted) = (cx.theme.accent, cx.theme.text, cx.theme.muted);
        let label = if n > 0 { cx.tf("shelf.count", &[("n", &n.to_string())]) } else { cx.t("shelf.emptyShort").to_string() };
        if span == Span::One {
            let gx = r[0] + r[2] / 2.0;
            ui.glyph(glyph::INBOX, 17.0, gx, cy, accent);
            if n > 0 {
                let s = n.to_string();
                let bw = (ui.measure(&s, 9.0, 700) + 8.0).max(14.0);
                // The badge sits at the icon's top end corner.
                let bx = if cx.rtl { gx - 8.5 - bw / 2.0 - 4.0 } else { gx + 8.5 - bw / 2.0 + 4.0 };
                ui.quad(Quad::new(bx, cy - crate::widgets::ls(8.5) - 6.0, bw, 14.0, accent).radius(7.0));
                ui.label_ltr(&s, 9.0, 700, bx, bw, cy - crate::widgets::ls(8.5) + 1.0, Align::Center, crate::ui::theme::ink_on(accent));
            }
            return;
        }
        ui.glyph(glyph::INBOX, 17.0, ui.at(r, 10.0, 17.0) + 8.5, cy, accent);
        let x = 10.0 + 17.0 + 8.0;
        // The first files' own icons at the far end, so the tile shows what it keeps.
        let items = cx.data.get("shelf").as_array().map_or(&[][..], Vec::as_slice);
        let side = (r[3] - 16.0).clamp(14.0, 22.0);
        let shown = items.len().min(((r[2] - x - 70.0) / (side + 3.0)).max(0.0) as usize).min(3);
        let mut end = r[2] - 10.0;
        for item in items.iter().take(shown) {
            end -= side;
            ui.loaded_icon(text(item, "path"), [ui.at(r, end, side), cy - side / 2.0, side, side]);
            end -= 3.0;
        }
        let w = end - x - 4.0;
        ui.label(cx.t("widget.shelf.name"), cx.size.font, 600, ui.at(r, x, w), w, cy - crate::widgets::ls(7.0), Align::Start, text_c);
        ui.label(&label, cx.size.small, 400, ui.at(r, x, w), w, cy + crate::widgets::ls(8.0), Align::Start, muted);
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(340.0)
    }

    fn opened(&mut self, acts: &mut Vec<Act>) {
        self.opened_at = chrono::Local::now().timestamp_millis();
        self.show_menu(None);
        acts.push(Act::LoadShelf);
    }

    fn wants_focus(&self) -> bool {
        self.rename.is_some()
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let items = cx.data.get("shelf").as_array().map_or(&[][..], Vec::as_slice);
        let (text_c, muted, faint, accent) = (cx.theme.text, cx.theme.muted, cx.theme.faint, cx.theme.accent);
        if !ui.input.down {
            self.dragging = false;
        }
        // Renamed or deleted: its path is gone, the list is back.
        if let Some(item) = self.menu.as_deref().and_then(|p| items.iter().find(|i| text(i, "path") == p)) {
            return self.file_menu(ui, r, item);
        }
        self.show_menu(None);
        let mut y = r[1];
        let hcy = y + 14.0;
        let mut end = r[2];
        if !items.is_empty() {
            end -= 28.0;
            let clear = [ui.at(r, end, 28.0), y, 28.0, 28.0];
            if ui.icon_button(clear, glyph::DELETE, 12.0, text_c, None) {
                ui.act(Act::ShelfRemove(None));
            }
            let label = cx.t("shelf.copyAll");
            let pw = ui.measure(label, 11.0, 600) + 16.0;
            end -= pw + 4.0;
            let p = [ui.at(r, end, pw), y, pw, 28.0];
            if ui.hovered(p) {
                ui.quad(Quad::new(p[0], p[1], pw, 28.0, cx.theme.card_hover).radius(8.0));
            }
            ui.label(label, 11.0, 600, p[0], pw, hcy, Align::Center, text_c);
            if ui.clicked(p) {
                ui.act(Act::ShelfCopy(None));
            }
        }
        let label = s(cx.lang, "Coller", "Paste");
        let pw = ui.measure(label, 11.0, 600) + 16.0;
        end -= pw + 4.0;
        let p = [ui.at(r, end, pw), y, pw, 28.0];
        if ui.hovered(p) {
            ui.quad(Quad::new(p[0], p[1], pw, 28.0, cx.theme.card_hover).radius(8.0));
        }
        ui.label(label, 11.0, 600, p[0], pw, hcy, Align::Center, text_c);
        if ui.clicked(p) {
            ui.act(Act::ShelfPaste);
        }
        ui.label(cx.t("widget.shelf.name"), cx.size.font, 600, ui.at(r, 0.0, end - 8.0), end - 8.0, hcy, Align::Start, text_c);
        y += 32.0;
        y += self.note(ui, r, y);
        if items.is_empty() {
            y += ui.wrapped(s(cx.lang, "Glisse des fichiers ou du texte sélectionné sur la tuile pour les garder ici.", "Drag files or selected text onto the tile to keep them here."), 12.0, 400, r[0] + 8.0, r[2] - 16.0, y + 16.0, 16.0, muted) + 32.0;
        } else {
            let row_h = 32.0;
            let content = items.len() as f32 * row_h;
            let view = [r[0], y, r[2], content.min(320.0)];
            let mut menu = None;
            let mut drag = None;
            ui.scroll(1, view, content, |ui, off| {
                for (i, item) in items.iter().enumerate() {
                    let ry = view[1] - off + i as f32 * row_h;
                    if ry + row_h < view[1] || ry > view[1] + view[3] {
                        continue;
                    }
                    let row = [r[0], ry, r[2], row_h - 2.0];
                    let rcy = ry + (row_h - 2.0) / 2.0;
                    if ui.hovered(row) {
                        ui.quad(Quad::new(row[0], row[1], row[2], row[3], cx.theme.card_hover).radius(8.0));
                    }
                    let dir = flag(item, "isDir");
                    let path = text(item, "path");
                    // The file's own icon (an app's, a picture type's), the glyph until it is loaded.
                    if !ui.loaded_icon(path, [ui.at(row, 6.0, 20.0), rcy - 10.0, 20.0, 20.0]) {
                        ui.glyph(if dir { glyph::FOLDER } else { glyph::DOC }, 15.0, ui.at(row, 8.0, 15.0) + 7.5, rcy, if dir { AMBER } else { accent });
                    }
                    // « ⋯ »: the right-click menu, for the keyboard too.
                    let more = [ui.at(row, row[2] - 28.0, 24.0), rcy - 12.0, 24.0, 24.0];
                    let nw = row[2] - 28.0 - 32.0 - 4.0;
                    ui.label(text(item, "name"), 12.5, 500, ui.at(row, 32.0, nw), nw, rcy, Align::Start, text_c);
                    if ui.icon_button(more, '\u{E712}', 12.0, muted, None) || (ui.clicked_with(row, Button::Right) && super::ui::inside(view, ui.input.cursor)) {
                        menu = Some(path.to_string());
                    } else if !self.dragging && ui.clicked(row) && !super::ui::inside(more, ui.input.cursor) {
                        ui.act(Act::ShelfOpen(path.to_string()));
                    }
                    // Pressed on it and pulled away.
                    if let Some((px, py, Button::Left)) = ui.input.press_at.filter(|&(px, py, _)| ui.enabled && ui.input.down && super::ui::inside(row, (px, py)) && super::ui::inside(view, (px, py))) {
                        let (x, y) = ui.input.cursor;
                        if (x - px).hypot(y - py) > DRAG_FROM {
                            drag = Some(path.to_string());
                        }
                    }
                }
            });
            if menu.is_some() {
                self.show_menu(menu);
                ui.moving = true;
            }
            if let Some(path) = drag.filter(|_| !self.dragging) {
                self.dragging = true;
                // The press is the drag's now: it must not end as a click on the row.
                ui.input.press_at = None;
                ui.act(Act::ShelfDrag(path, unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }));
            }
            y += view[3];
        }
        y += 6.0;
        y += ui.wrapped(s(cx.lang, "Ce sont tes vrais fichiers. Glisse-en un dehors pour le copier, clic droit pour le renommer ou le supprimer.", "These are your real files. Drag one out to copy it, right-click to rename or delete it."), 10.5, 400, r[0] + 6.0, r[2] - 12.0, y, 14.0, faint);
        y - r[1]
    }
}

impl Shelf {
    fn show_menu(&mut self, path: Option<String>) {
        self.menu = path;
        self.rename = None;
        self.confirm = false;
    }

    /// The last action's answer (copied, or why it failed); returns the height used.
    fn note(&self, ui: &mut Ui, r: [f32; 4], y: f32) -> f32 {
        let cx = ui.cx;
        let note = cx.data.get("shelf:note");
        if num(note, "at").is_some_and(|at| at as i64 >= self.opened_at) {
            let (line, c) = match (note.get("error").and_then(Value::as_str), text(note, "done")) {
                (Some(e), _) => (e.to_string(), RED),
                (None, "copied") => (cx.t("shelf.copied").to_string(), cx.theme.muted),
                _ => (String::new(), cx.theme.muted),
            };
            if !line.is_empty() {
                return ui.wrapped(&line, 11.5, 400, r[0], r[2], y, 15.0, c) + 2.0;
            }
        }
        0.0
    }

    /// The right-click menu of one file, in place of the list.
    fn file_menu(&mut self, ui: &mut Ui, r: [f32; 4], item: &Value) -> f32 {
        let cx = ui.cx;
        let lang = cx.lang;
        let path = text(item, "path").to_string();
        let name = text(item, "name");
        let mut y = r[1];
        let back = ui.icon_button([ui.at(r, 0.0, 28.0), y, 28.0, 28.0], if cx.rtl { glyph::CHEVRON_RIGHT } else { glyph::CHEVRON_LEFT }, 12.0, cx.theme.text, None);
        ui.label(name, cx.size.font, 600, ui.at(r, 32.0, r[2] - 32.0), r[2] - 32.0, y + 14.0, Align::Start, cx.theme.text);
        y += 34.0;
        y += self.note(ui, r, y);
        if let Some((typed, caret)) = &mut self.rename {
            let (mut save, mut cancel) = (false, false);
            for k in ui.keys() {
                match k {
                    KeyIn::Enter => save = true,
                    KeyIn::Escape => cancel = true,
                    k => {
                        caret.key(typed, &k);
                    }
                }
            }
            ui.text_field([r[0], y, r[2], 34.0], typed, name, Some(caret), 12.5);
            y += 44.0;
            let (_, ok) = ui.pill_button(r[0], y + 12.0, s(lang, "Renommer", "Rename"), 12.0, false);
            let (_, no) = ui.pill_button(r[0] + r[2], y + 12.0, s(lang, "Annuler", "Cancel"), 12.0, true);
            if save || ok {
                if typed.trim() != name {
                    ui.act(Act::ShelfRename(path, typed.clone()));
                }
                self.rename = None;
            } else if cancel || no {
                self.rename = None;
            }
            ui.moving = true;
            return y + 28.0 - r[1];
        }
        let rows = [
            (glyph::OPEN, s(lang, "Ouvrir", "Open")),
            ('\u{E8AC}', s(lang, "Renommer", "Rename")),
            (glyph::COPY, s(lang, "Copier", "Copy")),
            ('\u{E71B}', s(lang, "Copier le chemin d'accès", "Copy path")),
            (glyph::CLOSE, s(lang, "Retirer de l'étagère (garde le fichier)", "Take off the shelf (keeps the file)")),
            (glyph::DELETE, if self.confirm { s(lang, "Cliquer encore pour mettre à la corbeille", "Click again to send to the Recycle Bin") } else { s(lang, "Supprimer le fichier", "Delete the file") }),
        ];
        let mut picked = None;
        for (i, (g, label)) in rows.into_iter().enumerate() {
            let row = [r[0], y, r[2], 32.0];
            if ui.hovered(row) {
                ui.quad(Quad::new(row[0], row[1], row[2], row[3], cx.theme.card_hover).radius(8.0));
            }
            let c = if i == 5 { RED } else { cx.theme.text };
            ui.glyph(g, 14.0, ui.at(row, 8.0, 16.0) + 8.0, y + 16.0, c);
            ui.label(label, 12.5, 500, ui.at(row, 34.0, row[2] - 42.0), row[2] - 42.0, y + 16.0, Align::Start, c);
            if ui.clicked(row) {
                picked = Some(i);
            }
            y += 32.0;
        }
        match picked {
            Some(0) => ui.act(Act::ShelfOpen(path)),
            Some(1) => {
                // The name is selected without its extension, like Explorer.
                let mut caret = Caret::default();
                caret.sync(name);
                caret.anchor = Some(0);
                caret.at = match name.rfind('.') {
                    Some(dot) if dot > 0 && !flag(item, "isDir") => name[..dot].chars().count(),
                    _ => name.chars().count(),
                };
                self.rename = Some((name.to_string(), caret));
            }
            Some(2) => ui.act(Act::ShelfCopy(Some(path))),
            Some(3) => ui.act(Act::CopyText(path)),
            Some(4) => ui.act(Act::ShelfRemove(Some(path))),
            Some(5) if self.confirm => {
                ui.act(Act::ShelfDelete(path));
            }
            _ => {}
        }
        if picked.is_some() {
            self.confirm = picked == Some(5) && !self.confirm;
            ui.moving = true;
        }
        // Done with this file: the list shows the answer.
        if back || matches!(picked, Some(0 | 2 | 3)) {
            self.show_menu(None);
            ui.moving = true;
        }
        y - r[1]
    }
}
