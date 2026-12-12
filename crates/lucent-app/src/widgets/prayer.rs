//! Prayer times (PrayerTimesWidget.tsx): the `prayer` provider (Mawaqit timetable or Aladhan by city). The tile shows
//! the next prayer and the time left; the flyout lists the day's six times with their iqama, a bell per prayer and
//! the reminder lead time (saved to the settings).
//
// The alerts (`due`) run in automations.rs. The place (Mawaqit mosque or city) is picked from the flyout (`place_picker`).

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveTime, TimeZone};
use lucent_render::{Quad, Rgba};
use serde_json::Value;

use super::data::{flag, list, text};
use super::format;
use super::provider::{Mark, state_tile, view};
use super::ui::{AMBER, Ui, glyph};
use super::act::PrayerPlace;
use super::caret::Caret;
use super::{Act, Cx, DockWidget, Need, Span};
use crate::KeyIn;
use lucent_core::providers::prayer_times;
use crate::ui::paint::Align;
use crate::ui::theme::{oklch, with_alpha};

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    (id == "prayer").then(|| Box::new(Prayer::default()) as Box<dyn DockWidget>)
}

const KEYS: [&str; 6] = ["fajr", "sunrise", "dhuhr", "asr", "maghrib", "isha"];

#[derive(Clone, Debug, PartialEq)]
struct Slot {
    key: &'static str,
    date: NaiveDate,
    at: DateTime<Local>,
    iqama: Option<DateTime<Local>>,
}

fn local(date: NaiveDate, hhmm: &str) -> Option<DateTime<Local>> {
    let t = NaiveTime::parse_from_str(hhmm.trim(), "%H:%M").ok()?;
    Local.from_local_datetime(&date.and_time(t)).earliest()
}

/// Mawaqit iqama is "+10" (minutes after the adhan) or a fixed "HH:MM"; sunrise has none (`iqamaAt`).
fn iqama_at(date: NaiveDate, adhan: DateTime<Local>, raw: &str) -> Option<DateTime<Local>> {
    match raw.strip_prefix('+') {
        Some(m) => m.parse::<i64>().ok().filter(|m| *m > 0).map(|m| adhan + Duration::minutes(m)),
        None => local(date, raw),
    }
}

/// `prayerSlots`.
fn slots(data: &Value) -> Vec<Slot> {
    let mut out = Vec::new();
    for day in list(data, "days") {
        let Ok(date) = NaiveDate::parse_from_str(text(day, "date"), "%Y-%m-%d") else { continue };
        let times = list(day, "times");
        let iqama = list(day, "iqama");
        for (i, key) in KEYS.iter().enumerate() {
            let Some(at) = times.get(i).and_then(Value::as_str).and_then(|t| local(date, t)) else { continue };
            let raw = if *key == "sunrise" { None } else { iqama.get(if i == 0 { 0 } else { i - 1 }).and_then(Value::as_str) };
            out.push(Slot { key, date, at, iqama: raw.and_then(|r| iqama_at(date, at, r)) });
        }
    }
    out
}

/// An alert is still delivered if the app was busy for up to a minute past its time (`WINDOW_MS`).
const ALERT_WINDOW: i64 = 60;

/// One prayer alert due now: the reminder before the adhan (`pre`) or the adhan itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Due {
    /// Fired once (`prayer:<date>:<key>:pre|adhan`).
    pub once: String,
    pub key: &'static str,
    pub date: NaiveDate,
    pub at: DateTime<Local>,
    pub pre: bool,
}

/// `PrayerScheduler`: the alerts due at `now` for the prayers that have a bell, and when the next one is due.
pub fn due(data: &Value, alerts: &[String], reminder_minutes: u32, now: DateTime<Local>) -> (Vec<Due>, Option<DateTime<Local>>) {
    let mut out = Vec::new();
    let mut next: Option<DateTime<Local>> = None;
    for s in slots(data).into_iter().filter(|s| alerts.iter().any(|a| a == s.key)) {
        let pre = (reminder_minutes > 0).then(|| s.at - Duration::minutes(reminder_minutes as i64));
        for (when, is_pre) in pre.map(|p| (p, true)).into_iter().chain([(s.at, false)]) {
            if now >= when && now < when + Duration::seconds(ALERT_WINDOW) {
                let tag = if is_pre { "pre" } else { "adhan" };
                out.push(Due { once: format!("prayer:{}:{}:{tag}", s.date, s.key), key: s.key, date: s.date, at: s.at, pre: is_pre });
            } else if when > now {
                next = Some(next.map_or(when, |n| n.min(when)));
            }
        }
    }
    (out, next)
}

/// Next adhan after `now` (sunrise is listed but is not a prayer).
fn next(slots: &[Slot], now: DateTime<Local>) -> Option<&Slot> {
    slots.iter().find(|s| s.key != "sunrise" && s.at > now)
}

/// Dawn rose, midday sky, sunset amber, night indigo (`prayerPhase` + `PHASE_TINT`).
fn tint(slots: &[Slot], now: DateTime<Local>) -> Rgba {
    let today = now.date_naive();
    let t = |k: &str| slots.iter().find(|s| s.date == today && s.key == k).map(|s| s.at);
    let h = Duration::hours(1);
    match (t("fajr"), t("sunrise"), t("maghrib")) {
        (Some(f), Some(s), Some(_)) if now >= f && now < s + h => oklch(0.72, 0.09, 15.0, 0.30),
        (Some(_), Some(s), Some(m)) if now >= s && now < m - h => oklch(0.72, 0.09, 235.0, 0.26),
        (Some(_), Some(_), Some(m)) if now >= m - h && now < m + Duration::minutes(45) => oklch(0.74, 0.12, 65.0, 0.30),
        _ => oklch(0.45, 0.10, 275.0, 0.34),
    }
}

/// `countdown`: "01:02:03".
fn countdown(secs: i64) -> String {
    let s = secs.max(0);
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

#[derive(Default)]
struct Prayer {
    /// Bells and reminder as last set here (shown until the settings agree).
    alerts: Option<Vec<String>>,
    reminder: Option<u32>,
    /// The place search open in the flyout: (mosque = Mawaqit, else a city; the query).
    editing: Option<(bool, String)>,
    caret: Caret,
}

impl Prayer {
    fn alerts(&mut self, cx: &Cx) -> Vec<String> {
        if self.alerts.as_ref() == Some(&cx.settings.prayer.alerts) {
            self.alerts = None;
        }
        self.alerts.clone().unwrap_or_else(|| cx.settings.prayer.alerts.clone())
    }
}

/// The tile's tint, from the reading start (`linear-gradient(120deg, tint, transparent 75%)`).
fn tinted(ui: &mut Ui, r: [f32; 4], c: Rgba, radius: f32) {
    let clear = with_alpha(c, 0.0);
    let (a, b) = if ui.rtl() { (clear, c) } else { (c, clear) };
    let stops = if ui.rtl() { [0.25, 0.62, 1.0] } else { [0.0, 0.38, 0.75] };
    ui.quad(Quad::new(r[0], r[1], r[2], r[3], a).radius(radius).ramp(1.0, stops, [a, [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0, (a[2] + b[2]) / 2.0, (a[3] + b[3]) / 2.0], b]));
}

impl DockWidget for Prayer {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        let v = view(cx, "prayer");
        let Some(d) = v.data else {
            if v.status == "unconfigured" {
                ui.card(r, false);
                let cy = r[1] + r[3] / 2.0;
                ui.glyph(glyph::MOON, 18.0, ui.at(r, 10.0, 18.0) + 9.0, cy, cx.theme.text);
                let w = r[2] - 44.0;
                ui.label(cx.t("prayer.name"), cx.size.font, 600, ui.at(r, 36.0, w), w, cy - crate::widgets::ls(7.0), Align::Start, cx.theme.text);
                ui.label(cx.t("prayer.setup"), cx.size.small, 400, ui.at(r, 36.0, w), w, cy + crate::widgets::ls(8.0), Align::Start, cx.theme.muted);
            } else {
                state_tile(ui, r, span, "prayer", Mark::Glyph(glyph::MOON), cx.t("prayer.name"), &v);
            }
            return;
        };
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let now = cx.now;
        let all = slots(d);
        let nx = next(&all, now);
        tinted(ui, r, tint(&all, now), cx.card_radius);
        let cy = r[1] + r[3] / 2.0;
        let (text_c, muted) = (cx.theme.text, cx.theme.muted);
        let gs = if span == Span::One { 18.0 } else { 20.0 };
        ui.glyph(glyph::MOON, gs, ui.at(r, 10.0, gs) + gs / 2.0, cy, oklch(0.84, 0.1, 85.0, 1.0));
        let x = 10.0 + gs + 8.0;
        let place = match text(d, "name") {
            "" => text(d, "city"),
            n => n,
        };
        let tf = &cx.settings.time_format;
        let Some(n) = nx else {
            let w = r[2] - x - 8.0;
            ui.label(cx.t("prayer.name"), cx.size.font, 600, ui.at(r, x, w), w, cy - crate::widgets::ls(7.0), Align::Start, text_c);
            ui.label(place, cx.size.small, 400, ui.at(r, x, w), w, cy + crate::widgets::ls(8.0), Align::Start, muted);
            return;
        };
        let name = cx.t(match n.key {
            "fajr" => "prayer.fajr",
            "dhuhr" => "prayer.dhuhr",
            "asr" => "prayer.asr",
            "maghrib" => "prayer.maghrib",
            _ => "prayer.isha",
        });
        let at = format::time(cx.lang, tf, &n.at);
        let secs = (n.at - now).num_seconds();
        let minutes = (secs + 59) / 60;
        if span == Span::One {
            let w = r[2] - x - 8.0;
            ui.label_ltr(&at, cx.size.font, 600, ui.at(r, x, w), w, cy - crate::widgets::ls(7.0), if cx.rtl { Align::End } else { Align::Start }, text_c);
            ui.label(name, cx.size.small, 400, ui.at(r, x, w), w, cy + crate::widgets::ls(8.0), Align::Start, muted);
            return;
        }
        // The pill: the time left (seconds on 3x1).
        let left = if span == Span::Three {
            format!("-{}", countdown(secs))
        } else if minutes < 60 {
            cx.tf("prayer.inMinutes", &[("minutes", &minutes.to_string())])
        } else {
            cx.tf("prayer.inHours", &[("hours", &(minutes / 60).to_string()), ("minutes", &format!("{:02}", minutes % 60))])
        };
        let small = cx.size.small;
        let pw = ui.measure(&left, small, 600) + 16.0;
        let pill = [ui.at(r, r[2] - 10.0 - pw, pw), cy - (small + 6.0) / 2.0, pw, small + 6.0];
        ui.quad(Quad::new(pill[0], pill[1], pill[2], pill[3], cx.theme.track).radius(pill[3] / 2.0));
        ui.label_ltr(&left, small, 600, pill[0], pill[2], cy, Align::Center, if minutes <= 10 { AMBER } else { text_c });
        let w = r[2] - x - pw - 18.0;
        ui.label(&format!("{name} · {at}"), cx.size.font, 600, ui.at(r, x, w), w, cy - crate::widgets::ls(7.0), Align::Start, text_c);
        ui.label(place, small, 400, ui.at(r, x, w), w, cy + crate::widgets::ls(8.0), Align::Start, muted);
    }

    fn flyout_width(&self, cx: &Cx) -> Option<f32> {
        view(cx, "prayer").data.map(|_| 340.0)
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let Some(d) = view(cx, "prayer").data else { return 0.0 };
        let (text_c, muted, faint, accent, track, hover, card) = (cx.theme.text, cx.theme.muted, cx.theme.faint, cx.theme.accent, cx.theme.track, cx.theme.card_hover, cx.theme.card);
        let now = cx.now;
        let all = slots(d);
        let nx = next(&all, now).cloned();
        let tf = cx.settings.time_format.clone();
        let mut y = r[1];
        let place = match text(d, "name") {
            "" => text(d, "city"),
            n => n,
        };
        // The place is a button: it opens the mosque / city search below it.
        let pw = ui.measure(place, 14.0, 700).min(r[2] - 60.0);
        let pr = [ui.at(r, 0.0, pw + 22.0), y - 2.0, pw + 22.0, 24.0];
        if ui.row(pr) {
            self.editing = match self.editing {
                Some(_) => None,
                None => Some((cx.settings.prayer.source != "city", String::new())),
            };
            self.caret = Caret::default();
        }
        ui.label(place, 14.0, 700, ui.at(pr, 0.0, pw), pw, y + 10.0, Align::Start, text_c);
        ui.glyph(glyph::SEARCH, 11.0, ui.at(pr, pw + 6.0, 11.0) + 5.5, y + 10.0, muted);
        if ui.icon_button([ui.at(r, r[2] - 28.0, 28.0), y - 4.0, 28.0, 28.0], glyph::CLOSE, 12.0, muted, None) {
            ui.close_flyout = true;
        }
        y += 22.0;
        let mut date = format::full_date(cx.lang, now.date_naive());
        if flag(d, "offline") {
            date = format!("{date} · {}", cx.t("prayer.offline"));
        }
        // shortcut: the Hijri date line (Intl Umm al-Qura calendar) is not shown; Windows' calendar API could give it.
        ui.label(&date, 11.5, 400, r[0], r[2], y + 8.0, Align::Start, muted);
        y += 24.0;
        if self.editing.is_some() {
            y += self.place_picker(ui, r, y);
        }
        if let Some(n) = &nx {
            let b = [r[0], y, r[2], 56.0];
            ui.quad(Quad::new(b[0], b[1], b[2], b[3], card).radius(8.0));
            tinted(ui, b, tint(&all, now), 8.0);
            ui.glyph(glyph::MOON, 26.0, ui.at(b, 12.0, 26.0) + 13.0, y + 28.0, oklch(0.86, 0.1, 85.0, 1.0));
            let secs = (n.at - now).num_seconds();
            let cd = format!("-{}", countdown(secs));
            let cw = ui.measure(&cd, 15.0, 600);
            ui.label_ltr(&cd, 15.0, 600, ui.at(b, b[2] - 12.0 - cw, cw), cw + 1.0, y + 28.0, Align::Start, text_c);
            let x = 12.0 + 26.0 + 12.0;
            let w = b[2] - x - cw - 24.0;
            ui.label(&cx.t("prayer.next").to_uppercase(), 11.0, 600, ui.at(b, x, w), w, y + 18.0, Align::Start, muted);
            let name = cx.t(prayer_key(n.key));
            ui.label(&format!("{name} · {}", format::time(cx.lang, &tf, &n.at)), 17.0, 700, ui.at(b, x, w), w, y + 37.0, Align::Start, text_c);
            y += 62.0;
            // Seconds tick while the flyout is open.
            ui.wake_in(1.0 - (now.timestamp_subsec_millis() as f32 / 1000.0));
        }
        let alerts = self.alerts(cx);
        let today = now.date_naive();
        for s in all.iter().filter(|s| s.date == today) {
            let is_next = nx.as_ref() == Some(s);
            let past = s.at < now && !is_next;
            let b = [r[0], y, r[2], 32.0];
            if is_next {
                ui.quad(Quad::new(b[0], b[1], b[2], b[3], with_alpha(accent, 0.22)).radius(8.0).border(1.0, with_alpha(accent, 0.45)));
            }
            let a = if past { 0.55 } else { 1.0 };
            let cy = y + 16.0;
            let on = alerts.iter().any(|k| k == s.key);
            let bell = [ui.at(b, b[2] - 4.0 - 28.0, 28.0), y + 2.0, 28.0, 28.0];
            if ui.icon_button(bell, if on { glyph::BELL } else { glyph::BELL_OFF }, 13.0, if on { accent } else { faint }, None) {
                let mut next_alerts: Vec<String> = alerts.iter().filter(|k| *k != s.key).cloned().collect();
                if !on {
                    next_alerts.push(s.key.to_string());
                }
                self.alerts = Some(next_alerts.clone());
                ui.act(Act::PrayerAlerts(next_alerts));
            }
            let time = format::time(cx.lang, &tf, &s.at);
            let tw = ui.measure(&time, 13.0, 600).max(46.0);
            let tx = 4.0 + 28.0 + 8.0 + tw;
            ui.label_ltr(&time, 13.0, 600, ui.at(b, b[2] - tx, tw), tw, cy, Align::End, with_alpha(text_c, a));
            let mut used = tx + 8.0;
            if let Some(iq) = s.iqama {
                let l = cx.tf("prayer.iqama", &[("time", &format::time(cx.lang, &tf, &iq))]);
                let iw = ui.measure(&l, 11.0, 400);
                ui.label(&l, 11.0, 400, ui.at(b, b[2] - used - iw, iw), iw + 1.0, cy, Align::Start, with_alpha(muted, a));
                used += iw + 8.0;
            }
            let w = b[2] - used - 10.0;
            ui.label(cx.t(prayer_key(s.key)), 12.5, if is_next { 700 } else { 500 }, ui.at(b, 10.0, w), w, cy, Align::Start, with_alpha(text_c, a));
            y += 34.0;
        }
        y += 4.0;
        ui.hairline(r[0], y, r[2]);
        y += 10.0;
        // Reminder lead time: Off / 5 / 10 / 15 min.
        let reminder = self.reminder.filter(|m| *m != cx.settings.prayer.reminder_minutes).unwrap_or(cx.settings.prayer.reminder_minutes);
        let opts = [0u32, 5, 10, 15];
        let labels: Vec<String> = opts.iter().map(|m| if *m == 0 { cx.t("prayer.off").to_string() } else { cx.tf("prayer.minutesShort", &[("minutes", &m.to_string())]) }).collect();
        let widths: Vec<f32> = labels.iter().map(|l| ui.measure(l, 11.5, 600) + 16.0).collect();
        let total: f32 = widths.iter().sum::<f32>() + 4.0;
        let seg = [ui.at(r, r[2] - total, total), y, total, 24.0];
        ui.quad(Quad::new(seg[0], seg[1], seg[2], seg[3], track).radius(12.0));
        let mut off = 2.0;
        for (i, m) in opts.iter().enumerate() {
            let b = [ui.at(seg, off, widths[i]), y + 2.0, widths[i], 20.0];
            let sel = *m == reminder;
            if sel {
                ui.quad(Quad::new(b[0], b[1], b[2], b[3], hover).radius(10.0));
            }
            ui.label(&labels[i], 11.5, if sel { 650 } else { 450 }, b[0], b[2], y + 12.0, Align::Center, text_c);
            if ui.clicked(b) && !sel {
                self.reminder = Some(*m);
                ui.act(Act::PrayerReminder(*m));
            }
            off += widths[i];
        }
        let lw = r[2] - total - 8.0;
        ui.label(cx.t("prayer.reminder"), 12.0, 400, ui.at(r, 0.0, lw), lw, y + 12.0, Align::Start, muted);
        y += 28.0;
        y - r[1]
    }

    fn wants_focus(&self) -> bool {
        self.editing.is_some()
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Providers]
    }

    fn tick(&self, cx: &Cx, open: bool) -> Option<f32> {
        view(cx, "prayer").data?;
        // Minute readouts flip on the minute; the flyout's countdown (and a 3x1 tile) every second.
        let sub = cx.now.timestamp_subsec_millis() as f32 / 1000.0;
        Some(if open { 1.0 - sub } else { 60.0 - (cx.now.timestamp() % 60) as f32 - sub })
    }
}

impl Prayer {
    /// Mosque / City switch, the search field and up to 5 results; a pick saves the place. Returns its height.
    fn place_picker(&mut self, ui: &mut Ui, r: [f32; 4], y0: f32) -> f32 {
        let cx = ui.cx;
        let t = cx.theme;
        let Some((mosque, mut q)) = self.editing.clone() else { return 0.0 };
        let mut y = y0;
        // Source switch.
        let labels = [cx.t("prayer.sourceMawaqit"), cx.t("prayer.sourceCity")];
        let half = r[2] / 2.0;
        ui.quad(Quad::new(r[0], y, r[2], 26.0, t.track).radius(13.0));
        for (i, l) in labels.iter().enumerate() {
            let b = [ui.at(r, i as f32 * half + 2.0, half - 4.0), y + 2.0, half - 4.0, 22.0];
            let sel = (i == 0) == mosque;
            if sel {
                ui.quad(Quad::new(b[0], b[1], b[2], b[3], t.card_hover).radius(11.0));
            }
            ui.label(l, 11.5, if sel { 650 } else { 450 }, b[0], b[2], y + 13.0, Align::Center, t.text);
            if ui.clicked(b) && !sel {
                self.editing = Some((i == 0, String::new()));
                self.caret = Caret::default();
                ui.moving = true;
                return 32.0;
            }
        }
        y += 32.0;
        // Typing.
        let mut changed = false;
        for k in ui.keys() {
            if k == KeyIn::Escape {
                self.editing = None;
                ui.moving = true;
                return y - y0;
            }
            let before = q.clone();
            if self.caret.key(&mut q, &k) && q != before {
                changed = true;
            }
        }
        let trimmed = q.trim().to_string();
        if changed {
            ui.moving = true;
            if trimmed.chars().count() >= 2 {
                if !mosque {
                    ui.act(Act::Geocode("prayer", trimmed.clone(), cx.lang.code()));
                } else if prayer_times::mawaqit_slug(&trimmed).is_none() {
                    ui.act(Act::Mosques(trimmed.clone()));
                }
            }
        }
        let f = [r[0], y, r[2], 34.0];
        ui.text_field(f, &q, cx.t(if mosque { "prayer.searchMosque" } else { "prayer.searchCity" }), Some(&mut self.caret), 12.5);
        y += 38.0;
        // Results (same sources as Settings).
        let mut found: Vec<(String, String, PrayerPlace)> = Vec::new();
        let mut error = false;
        if trimmed.chars().count() >= 2 {
            if mosque {
                if let Some(slug) = prayer_times::mawaqit_slug(&trimmed) {
                    found.push((slug.clone(), "mawaqit.net".into(), PrayerPlace::Mosque { name: slug.clone(), slug }));
                } else {
                    let v = cx.data.get("mosques");
                    if text(v, "query") == trimmed {
                        found = list(v, "list").iter().map(|m| (text(m, "name").to_string(), text(m, "location").to_string(), PrayerPlace::Mosque { slug: text(m, "slug").into(), name: text(m, "name").into() })).collect();
                        error = !v["error"].is_null();
                    }
                }
            } else {
                let v = cx.data.get("geocode");
                if text(v, "target") == "prayer" && text(v, "query") == trimmed {
                    found = list(v, "places")
                        .iter()
                        .map(|pl| {
                            let sub = [text(pl, "admin"), text(pl, "country")].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join(", ");
                            let num = |k: &str| pl[k].as_f64().unwrap_or(0.0);
                            (text(pl, "name").to_string(), sub, PrayerPlace::City { name: text(pl, "name").into(), lat: num("latitude"), lon: num("longitude") })
                        })
                        .collect();
                    error = !v["error"].is_null();
                }
            }
        }
        let mut pick = None;
        for (n, (title, sub, _)) in found.iter().take(5).enumerate() {
            let row = [r[0], y, r[2], 32.0];
            if ui.row(row) {
                pick = Some(n);
            }
            let w = r[2] / 2.0 - 12.0;
            ui.label(title, 12.5, 500, ui.at(row, 10.0, w), w, y + 16.0, Align::Start, t.text);
            ui.label(sub, 11.5, 400, ui.at(row, r[2] / 2.0, w), w, y + 16.0, Align::End, t.faint);
            y += 34.0;
        }
        if error {
            ui.label(cx.t(if mosque { "prayer.pasteLink" } else { "settings.status.error" }), 11.5, 400, r[0], r[2], y + 10.0, Align::Start, t.muted);
            y += 22.0;
        }
        if let Some(p) = pick.and_then(|n| found.into_iter().nth(n)) {
            ui.act(Act::PrayerPlace(p.2));
            self.editing = None;
            ui.moving = true;
        } else if self.editing.is_some() {
            self.editing = Some((mosque, q));
        }
        y += 6.0;
        ui.hairline(r[0], y, r[2]);
        y + 10.0 - y0
    }
}

fn prayer_key(k: &str) -> &'static str {
    match k {
        "fajr" => "prayer.fajr",
        "sunrise" => "prayer.sunrise",
        "dhuhr" => "prayer.dhuhr",
        "asr" => "prayer.asr",
        "maghrib" => "prayer.maghrib",
        _ => "prayer.isha",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn slots_iqama_and_the_next_prayer() {
        let d = json!({ "days": [{ "date": "2026-12-05", "times": ["06:10", "07:45", "12:30", "15:02", "17:20", "18:50"], "iqama": ["+20", "+10", "15:15", "+5", "bad"] }] });
        let s = slots(&d);
        assert_eq!(s.len(), 6);
        let at = |h, m| Local.with_ymd_and_hms(2026, 12, 5, h, m, 0).unwrap();
        assert_eq!(s[0].iqama, Some(at(6, 30)));
        assert_eq!(s[1].iqama, None, "sunrise has no iqama");
        assert_eq!(s[3].iqama, Some(at(15, 15)), "a fixed time");
        assert_eq!(s[5].iqama, None, "unreadable");
        // Sunrise is skipped: after Fajr comes Dhuhr.
        assert_eq!(next(&s, at(7, 0)).map(|x| x.key), Some("dhuhr"));
        assert_eq!(next(&s, at(19, 0)), None);
        assert_eq!(countdown(3723), "01:02:03");
    }

    #[test]
    fn alerts_fire_in_their_minute_only() {
        let d = json!({ "days": [{ "date": "2026-12-05", "times": ["06:10", "07:45", "12:30", "15:02", "17:20", "18:50"] }] });
        let at = |h, m, s| Local.with_ymd_and_hms(2026, 12, 5, h, m, s).unwrap();
        let alerts = vec!["dhuhr".to_string()];
        let (now, next) = due(&d, &alerts, 10, at(12, 20, 30));
        assert_eq!(now.len(), 1);
        assert!(now[0].pre && now[0].once == "prayer:2026-12-05:dhuhr:pre");
        assert_eq!(next, Some(at(12, 30, 0)));
        let (now, next) = due(&d, &alerts, 10, at(12, 31, 5));
        assert!(now.is_empty(), "a minute late is too late");
        assert_eq!(next, None, "only dhuhr has a bell");
        assert!(due(&d, &alerts, 0, at(12, 20, 10)).0.is_empty(), "no reminder at 0");
    }
}
