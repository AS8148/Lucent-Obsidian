//! Individual notification icons in the app strip. appOrder keeps `tray-item:<app>|<tray id>`: the id tells the icons of
//! one app apart, the app's name finds it again when Windows gives the icon another id (an update, a new session).
//! The executable never becomes an app pin and never claims the app's windows.
use super::*;
use crate::widgets::{data::{Data, flag, text}, tray};
use lucent_core::win32::tray_icons::Action as TrayAction;
use serde_json::Value;

pub(super) const PREFIX: &str = "tray-item:";

pub(crate) fn enabled(order: &[String]) -> bool {
    order.iter().any(|id| id.starts_with(PREFIX))
}

/// The icon listed with this tray id.
fn find<'a>(data: &'a Data, id: &str) -> Option<&'a Value> {
    tray::icons(data).find(|icon| text(icon, "id") == id)
}

/// The icon a pin (`<app>|<tray id>`) stands for now.
fn pinned<'a>(data: &'a Data, pin: &str) -> Option<&'a Value> {
    let (app, id) = pin.split_once('|')?;
    find(data, id).or_else(|| tray::icons(data).find(|icon| tray::pin_name(icon) == app))
}

/// An animated tray icon should not refresh every app on the dock unless that icon is pinned.
pub(crate) fn affects_strip(topic: &str, order: &[String], data: &Data) -> bool {
    if topic == "tray" {
        return enabled(order);
    }
    let Some(exe) = topic.strip_prefix("tray:icon:") else { return false };
    order.iter().filter_map(|key| key.strip_prefix(PREFIX)).any(|pin| {
        pinned(data, pin).is_some_and(|icon| text(icon, "exe").eq_ignore_ascii_case(exe) || text(icon, "id") == exe)
    })
}

fn icon_key(data: &Data, icon: &Value) -> String {
    tray::picture(data, icon).filter(|key| !key.is_empty()).unwrap_or_else(|| text(icon, "exe")).to_owned()
}

/// Merge the live tray snapshot with the ordinary apps before ordering and applying the icon limit.
/// A stopped service disappears but retains its slot when its icon comes back.
pub(crate) fn sync(apps: &mut Vec<AppEntry>, order: &[String], data: &Data) {
    apps.retain(|a| !a.id.starts_with(PREFIX));
    let mut shown: Vec<&str> = Vec::new();
    for key in order {
        let Some(icon) = key.strip_prefix(PREFIX).and_then(|pin| pinned(data, pin)) else { continue };
        let id = text(icon, "id");
        if id.is_empty() || shown.contains(&id) {
            continue;
        }
        shown.push(id);
        let name = text(icon, "name");
        apps.push(AppEntry {
            id: key.clone(),
            name: if name.is_empty() { tray::pin_name(icon) } else { name.to_owned() },
            icon_key: icon_key(data, icon),
            exe_path: None, pinned_path: None, launch_path: None,
            windows: Vec::new(), is_active: false,
        });
    }
}

pub(super) struct TrayPress {
    id: String,
    at: (f32, f32),
    cursor: (f32, f32),
    dragging: bool,
}

impl Dock {
    pub(super) fn press_tray(&mut self, p: (f32, f32), screen: (f32, f32)) -> bool {
        let Some(id) = tray::hit(&self.widgets, &self.size, &self.settings.tray_icon_size, self.rtl(), p) else { return false };
        self.tray_press = Some(TrayPress { id, at: screen, cursor: screen, dragging: false });
        true
    }

    pub(super) fn move_tray(&mut self, p: (f32, f32)) -> bool {
        let Some(press) = &mut self.tray_press else { return false };
        press.cursor = p;
        if !press.dragging && (p.0 - press.at.0).hypot(p.1 - press.at.1) > drag::START_PX {
            press.dragging = true;
            self.mag.reset();
            self.widgets.close();
        }
        if press.dragging {
            self.preview_pin(self.pin_destination(p));
        }
        true
    }

    pub(super) fn release_tray(&mut self, p: (f32, f32)) -> Option<Command> {
        self.move_tray(p);
        let press = self.tray_press.take()?;
        let command = self.tray_drop_command(press, p);
        self.preview_pin(None);
        command
    }

    fn tray_drop_command(&mut self, press: TrayPress, p: (f32, f32)) -> Option<Command> {
        if !press.dragging {
            if tray::hit(&self.widgets, &self.size, &self.settings.tray_icon_size, self.rtl(), self.unfold(p)).as_deref() == Some(&press.id) {
                match find(&self.widgets.data, &press.id).filter(|icon| flag(icon, "hasMenu")) {
                    // The app answers clicks on its icon: a real one, the card staying for a double click.
                    Some(icon) => self.pending_acts.push(tray::click_action(&mut self.last_tray_click, icon)),
                    None => {
                        self.pending_acts.push(Act::Tray(press.id, TrayAction::Open));
                        self.widgets.close();
                    }
                }
            }
            return None;
        }
        let slot = self.pin_destination(p)?;
        let icon = find(&self.widgets.data, &press.id)?;
        let key = format!("{PREFIX}{}|{}", tray::pin_name(icon), press.id);
        // Keep the relative order of hidden pins. Rank only the previously unranked prefix.
        let mut order = self.settings.app_order.clone();
        order.retain(|v| v != &key && !self.stands_for(v, &press.id));
        for app in self.apps.iter().take(slot) {
            if app.id != key && !order.contains(&app.id) {
                order.push(app.id.clone());
            }
        }
        let next = self.apps.iter().skip(slot).find(|a| a.id != key);
        let at = next.and_then(|a| order.iter().position(|v| v == &a.id)).unwrap_or(order.len());
        order.insert(at, key);
        Some(Command::TrayOrder { order, compact: tray::pin_name(icon) })
    }

    pub(crate) fn tray_dragging(&self) -> bool {
        self.tray_press.as_ref().is_some_and(|press| press.dragging)
    }

    pub(super) fn paint_tray_drag(&self, p: &mut Painter, m: &mut dyn Measure) {
        use widgets::ui::{GREEN, RED, glyph};
        use crate::ui::paint::Align;

        let Some(press) = &self.tray_press else { return };
        let icon = find(&self.widgets.data, &press.id);
        let pinning = self.pin_slot.is_some() && icon.is_some();
        let (status, symbol) = if pinning { (GREEN, glyph::CHECK) } else { (RED, glyph::CLOSE) };
        let pin = i18n::ui(self.lang, "tray.dropPin");
        let cancel = i18n::ui(self.lang, "tray.dropCancel");
        let hint = i18n::ui(self.lang, "tray.dragToPin");
        let action = i18n::ui(self.lang, "sysmenu.cancel");

        // Match both states so the card stays still when crossing a drop boundary.
        let key_w = p.measure(m, "Esc", 11.0, 600, false) + 12.0;
        let label_w = p.measure(m, pin, 13.0, 600, false)
            .max(p.measure(m, cancel, 13.0, 600, false))
            .max(p.measure(m, hint, 11.5, 400, false))
            .max(key_w + 6.0 + p.measure(m, action, 11.5, 400, false)).ceil();
        let size = self.size.icon.clamp(26.0, 34.0);
        let w = (label_w + size + 38.0).min(self.screen.0 - 20.0);
        let h = 56.0;
        if w < size + 50.0 || self.screen.1 < h + 20.0 { return; }

        // Follow the captured cursor in window coordinates, clear of the insertion line.
        let (mx, my) = press.cursor;
        let [px, py, pw, ph] = self.screen_pill();
        let (x, y) = if self.side() {
            let x = if self.settings.position == "left" { (mx + 16.0).max(px + pw + 10.0) }
                else { (mx - w - 16.0).min(px - w - 10.0) };
            (x, my - h / 2.0)
        } else {
            let y = if self.top() { (my + 16.0).max(py + ph + 10.0) }
                else { (my - h - 16.0).min(py - h - 10.0) };
            (mx - w / 2.0, y)
        };
        let x = x.clamp(10.0, (self.screen.0 - w - 10.0).max(10.0));
        let y = y.clamp(10.0, self.screen.1 - h - 10.0);
        let cy = y + h / 2.0;
        let t = &self.theme;
        let mut bg = t.menu;
        bg[3] = 0.98;
        p.quad(Quad::new(x, y + 3.0, w, h, [0.0, 0.0, 0.0, 0.22]).radius(16.0).soft(7.0));
        p.quad(Quad::new(x, y, w, h, bg).radius(16.0).border(1.5, with_alpha(status, 0.8)));

        let rtl = self.rtl();
        let ix = if rtl { x + w - size - 12.0 } else { x + 12.0 };
        if let Some(layer) = icon.and_then(|v| self.icons.peek(&icon_key(&self.widgets.data, v))) {
            p.quad(Quad::new(ix, cy - size / 2.0, size, size, [0.0; 4]).icon(layer));
        } else {
            p.glyph(m, glyph::LAYERS, size * 0.72, ix + size / 2.0, cy, t.text);
        }
        let bx = if rtl { ix + 2.0 } else { ix + size - 2.0 };
        let by = cy + size / 2.0 - 2.0;
        p.quad(Quad::new(bx - 9.5, by - 9.5, 19.0, 19.0, status).radius(9.5).border(1.5, bg));
        p.glyph(m, symbol, 10.0, bx, by, [0.0, 0.0, 0.0, 1.0]);

        let align = if rtl { Align::End } else { Align::Start };
        let tx = if rtl { x + 12.0 } else { ix + size + 14.0 };
        let tw = w - size - 38.0;
        p.label(m, if pinning { pin } else { cancel }, 13.0, 600, tx, tw, cy - 10.0, align, t.text);
        if pinning {
            let kx = if rtl { tx + tw - key_w } else { tx };
            p.quad(Quad::new(kx, cy + 1.0, key_w, 18.0, with_alpha(t.text, 0.12)).radius(5.0).border(1.0, t.border));
            p.label(m, "Esc", 11.0, 600, kx, key_w, cy + 10.0, Align::Center, t.text);
            let ax = if rtl { tx } else { tx + key_w + 6.0 };
            p.label(m, action, 11.5, 400, ax, tw - key_w - 6.0, cy + 10.0, align, t.text);
        } else if icon.is_some() {
            p.label(m, hint, 11.5, 400, tx, tw, cy + 10.0, align, t.text);
        }
    }

    pub(super) fn click_tray(&mut self, key: &str) -> bool {
        let Some(pin) = key.strip_prefix(PREFIX) else { return false };
        if let Some(icon) = pinned(&self.widgets.data, pin) {
            self.pending_acts.push(tray::click_action(&mut self.last_tray_click, icon));
        }
        true
    }

    pub(super) fn tray_menu(&mut self, key: &str, m: &mut dyn Measure, s: f32) -> bool {
        let Some(pin) = key.strip_prefix(PREFIX) else { return false };
        if let Some(icon) = pinned(&self.widgets.data, pin) {
            self.open_popup(Act::TrayMenu(text(icon, "id").to_owned(), tray::pin_name(icon), true, flag(icon, "hasMenu")), m, s);
        }
        true
    }

    /// Whether the appOrder entry `key` is the pin of the icon listed as `id`.
    fn stands_for(&self, key: &str, id: &str) -> bool {
        key.strip_prefix(PREFIX).and_then(|pin| pinned(&self.widgets.data, pin)).is_some_and(|icon| text(icon, "id") == id)
    }

    pub(super) fn tray_on_strip(&self, id: &str) -> bool {
        self.settings.app_order.iter().any(|v| self.stands_for(v, id))
    }

    pub(super) fn unpin_tray(&self, id: &str, pin: &str) -> Command {
        let mut order = self.settings.app_order.clone();
        order.retain(|v| !self.stands_for(v, id));
        Command::TrayOrder { order, compact: pin.to_owned() }
    }

    /// Reordering currently visible apps must not forget a tray item that is temporarily offline.
    pub(super) fn preserve_tray_slots(&self, order: &mut Vec<String>) {
        for (i, id) in self.settings.app_order.iter().enumerate() {
            if id.starts_with(PREFIX) && !order.contains(id) {
                order.insert(i.min(order.len()), id.clone());
            }
        }
    }
}
