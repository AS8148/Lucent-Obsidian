//! Calendar (CalendarWidget.tsx): day badge, next event and live countdown on the tile; a 640 px flyout with the month
//! grid (event dots, per-calendar badges), the selected day's agenda with a calendar filter, and a quick add. Events
//! (ICS feeds + quick-added ones) come from the `calendar` provider; `Event` / `events` also feed the Day Timeline.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, TimeZone, Timelike, Utc};
use lucent_render::{Quad, Rgba};
use serde_json::Value;

use super::data::{flag, list, num, text};
use super::provider;
use super::caret::Caret;
use super::ui::{KeyIn, RED, Ui, glyph};
use super::{Act, Cx, DockWidget, Need, Span, format};
use crate::ui::paint::Align;
use crate::ui::theme::{ink_on, lighten, rgba, with_alpha};

pub const EVENT_BLUE: Rgba = rgba(0x3B, 0x82, 0xF6, 1.0);
const ALL_DAY_PURPLE: Rgba = rgba(0x8B, 0x5C, 0xF6, 1.0);
/// The backend loads feeds for this many days ahead (ical_parser.rs).
const LOADED_DAYS: i64 = 14;

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    (id == "calendar").then(|| Box::new(Calendar::default()) as Box<dyn DockWidget>)
}

pub struct Event<'a> {
    pub uid: &'a str,
    pub title: &'a str,
    pub start: DateTime<Local>,
    pub end: DateTime<Local>,
    pub all_day: bool,
    pub location: &'a str,
    pub url: &'a str,
    pub calendar: &'a str,
}

/// The provider's events by start time (unreadable dates dropped).
pub fn events(data: &Value) -> Vec<Event<'_>> {
    let at = |s: &str| DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Local));
    let mut v: Vec<Event> = list(data, "events")
        .iter()
        .filter_map(|e| {
            Some(Event {
                uid: text(e, "uid"),
                title: text(e, "title"),
                start: at(text(e, "start"))?,
                end: at(text(e, "end"))?,
                all_day: flag(e, "allDay"),
                location: text(e, "location"),
                url: text(e, "url"),
                calendar: text(e, "calendar"),
            })
        })
        .collect();
    v.sort_by_key(|e| e.start);
    v
}

/// Local midnight starting `d` (the earliest one across a DST change).
pub fn day_start(d: NaiveDate) -> DateTime<Local> {
    let midnight = d.and_hms_opt(0, 0, 0).unwrap_or_default();
    Local.from_local_datetime(&midnight).earliest().unwrap_or_else(|| Local.from_utc_datetime(&midnight))
}

/// Events overlapping the local day, all-day ones first (all-day ends are exclusive midnights).
pub(crate) fn events_on<'e, 'a>(events: &'e [&'e Event<'a>], day: NaiveDate) -> Vec<&'e Event<'a>> {
    let (from, to) = (day_start(day), day_start(day + Duration::days(1)));
    let mut v: Vec<&Event> = events.iter().copied().filter(|e| e.start < to && e.end > from).collect();
    v.sort_by(|a, b| b.all_day.cmp(&a.all_day).then(a.start.cmp(&b.start)));
    v
}

/// Whole weeks covering the month of `first`, starting on the locale's first weekday (`week_start` days from Monday).
pub(crate) fn month_grid(first: NaiveDate, week_start: u32) -> Vec<NaiveDate> {
    let lead = (first.weekday().num_days_from_monday() + 7 - week_start) % 7;
    let next = add_months(first, 1);
    let days = (next - first).num_days() as u32;
    let weeks = (lead + days).div_ceil(7);
    let start = first - Duration::days(lead as i64);
    (0..weeks * 7).map(|i| start + Duration::days(i as i64)).collect()
}

/// `d` moved by `n` months, its day clamped to 28 (PageUp / PageDown, month arrows on day 1).
pub(crate) fn add_months(d: NaiveDate, n: i32) -> NaiveDate {
    let m = d.year() * 12 + d.month0() as i32 + n;
    NaiveDate::from_ymd_opt(m.div_euclid(12), m.rem_euclid(12) as u32 + 1, d.day().min(28)).unwrap_or(d)
}

/// Badge colour per calendar: iCloud red, Outlook / Google blue, quick-added green, others hashed like the WebView.
fn calendar_color(name: &str) -> Rgba {
    let n = name.to_lowercase();
    if n.contains("icloud") {
        return RED;
    }
    if n.contains("outlook") || n.contains("office") {
        return rgba(0x0A, 0x84, 0xFF, 1.0);
    }
    if n.contains("google") || n.contains("gmail") {
        return EVENT_BLUE;
    }
    if n == "lucent" {
        return rgba(0x30, 0xD1, 0x58, 1.0);
    }
    const PALETTE: [Rgba; 5] = [EVENT_BLUE, ALL_DAY_PURPLE, rgba(0x14, 0xB8, 0xA6, 1.0), rgba(0xF5, 0x9E, 0x0B, 1.0), rgba(0xEC, 0x48, 0x99, 1.0)];
    let h = n.chars().fold(0u32, |h, c| h.wrapping_mul(31).wrapping_add(c.encode_utf16(&mut [0; 2])[0] as u32));
    PALETTE[h as usize % PALETTE.len()]
}

/// Minutes after midnight of the next quarter hour after `now` (quick add default).
fn next_quarter(now: DateTime<Local>) -> u32 {
    (now.hour() * 60 + (now.minute() + 1).div_ceil(15) * 15) % 1440
}

/// A typed time ("17:30", "5:30 PM", "5pm", "17h30", "1730", "9") as minutes after midnight. `am` / `pm`: the marks
/// the language writes, letters only and lower case (empty in a 24 h format).
fn parse_time(s: &str, am: &str, pm: &str) -> Option<u32> {
    let digit = |c: char| match c as u32 {
        n @ 0x30..=0x39 => Some(n - 0x30),
        n @ 0x660..=0x669 => Some(n - 0x660),
        n @ 0x6f0..=0x6f9 => Some(n - 0x6f0),
        _ => None,
    };
    let (mut groups, mut inside): (Vec<(u32, u32)>, bool) = (Vec::new(), false);
    for c in s.chars() {
        match (digit(c), groups.last_mut().filter(|_| inside)) {
            (Some(d), Some(g)) if g.1 < 4 => *g = (g.0 * 10 + d, g.1 + 1),
            (Some(_), Some(_)) => return None,
            (Some(d), None) => groups.push((d, 1)),
            _ => {}
        }
        inside = digit(c).is_some();
    }
    let (h, m) = match groups[..] {
        [(h, 1 | 2)] => (h, 0),
        [(v, _)] => (v / 100, v % 100),
        [(h, 1 | 2), (m, 2)] => (h, m),
        _ => return None,
    };
    let word = letters(s);
    let h = if word.starts_with('p') || (!pm.is_empty() && word == pm) {
        if h == 0 { return None } else if h < 12 { h + 12 } else { h }
    } else if word.starts_with('a') || (!am.is_empty() && word == am) {
        if h == 0 || h > 12 { return None } else { h % 12 }
    } else {
        h
    };
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn letters(s: &str) -> String {
    s.chars().filter(|c| c.is_alphabetic()).collect::<String>().to_lowercase()
}

#[derive(Default)]
struct Calendar {
    /// First day of the shown month and the selected day (today when the flyout opens).
    month: Option<NaiveDate>,
    selected: Option<NaiveDate>,
    hidden: Vec<String>,
    filter_open: bool,
    /// Quick-add time, minutes after midnight.
    minutes: Option<u32>,
    /// The time as it is being typed (`None` = not edited), with its caret.
    typed: Option<String>,
    time_caret: Caret,
    draft: String,
    caret: Caret,
    /// A quick add on its way: its title and when it was sent (ms).
    pending: Option<(String, i64)>,
    error: Option<String>,
}

impl Calendar {
    fn select(&mut self, day: NaiveDate) {
        self.selected = Some(day);
        self.month = day.with_day(1);
    }

    fn time_text(cx: &Cx, minutes: u32) -> String {
        format::time(cx.lang, &cx.settings.time_format, &cx.now.date_naive().and_hms_opt(minutes / 60, minutes % 60, 0).unwrap_or_default())
    }

    fn typed_time(&self, cx: &Cx) -> Option<u32> {
        parse_time(self.typed.as_deref()?, &letters(&Self::time_text(cx, 0)), &letters(&Self::time_text(cx, 720)))
    }

    /// Takes the typed time; false while it is no time (the field stays open).
    fn take_time(&mut self, cx: &Cx) -> bool {
        if self.typed.is_none() {
            return true;
        }
        let Some(m) = self.typed_time(cx) else { return false };
        self.minutes = Some(m);
        self.typed = None;
        true
    }

    fn submit(&mut self, ui: &mut Ui, day: NaiveDate) {
        if !self.take_time(ui.cx) {
            return;
        }
        let title = self.draft.trim().to_string();
        if title.is_empty() || self.pending.is_some() {
            return;
        }
        let start = day_start(day) + Duration::minutes(self.minutes.unwrap_or(0) as i64);
        let end = start + Duration::minutes(30);
        let iso = |t: DateTime<Local>| t.with_timezone(&Utc).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        ui.act(Act::EventAdd(title.clone(), iso(start), iso(end)));
        self.pending = Some((title, ui.cx.now.timestamp_millis()));
        self.draft.clear();
        self.error = None;
    }
}

impl DockWidget for Calendar {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        let v = provider::view(cx, "calendar");
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let (text_c, muted) = (cx.theme.text, cx.theme.muted);
        // Weekday over day number.
        let bs = r[3] - 8.0;
        let b = [ui.at(r, 4.0, bs), r[1] + 4.0, bs, bs];
        ui.quad(Quad::new(b[0], b[1], bs, bs, cx.theme.card_hover).radius(9.0));
        let wd = format::weekday_short(cx.lang, cx.now.weekday().num_days_from_monday()).to_uppercase();
        ui.label(&wd, cx.size.small - 1.0, 700, b[0], bs, b[1] + bs * 0.3, Align::Center, RED);
        ui.label_ltr(&cx.now.day().to_string(), cx.size.font + 5.0, 700, b[0], bs, b[1] + bs * 0.66, Align::Center, text_c);

        let x = 4.0 + bs + 8.0;
        let w = (r[2] - x - 10.0).max(0.0);
        let cy = r[1] + r[3] / 2.0;
        let (font, small) = (cx.size.font, cx.size.small);
        let title_and_sub = |ui: &mut Ui, title: &str, sub: &str, c: Rgba| {
            ui.label(title, font, 600, ui.at(r, x, w), w, cy - crate::widgets::ls(7.0), Align::Start, text_c);
            ui.label(sub, small, 400, ui.at(r, x, w), w, cy + crate::widgets::ls(8.0), Align::Start, c);
        };
        let Some(data) = v.data else {
            let sub = match v.status {
                "loading" => cx.t("common.loading"),
                "error" => v.error.unwrap_or(cx.t("common.error")),
                _ => cx.t("calendar.addFeed"),
            };
            title_and_sub(ui, &format::month_day(cx.lang, cx.now.date_naive()), sub, muted);
            return;
        };
        let all = events(data);
        let upcoming: Vec<&Event> = all.iter().filter(|e| e.end > cx.now).collect();
        let Some(next) = upcoming.iter().find(|e| !e.all_day).or(upcoming.first()) else {
            title_and_sub(ui, cx.t("calendar.noMore"), cx.t("calendar.free"), muted);
            return;
        };
        let title = if v.sample() { cx.t("toast.test.sampleMeeting") } else { next.title };
        ui.label(title, font, 600, ui.at(r, x, w), w, cy - crate::widgets::ls(7.0), Align::Start, text_c);
        let minutes = (next.start - cx.now).num_seconds() as f64 / 60.0;
        let one = span == Span::One;
        let mut used = 0.0;
        if !one {
            let when = format::start_time(cx.lang, &cx.settings.time_format, next.start.naive_local(), next.all_day, cx.now.date_naive());
            let room = if next.all_day { w } else { w * 0.6 };
            used = ui.label(&when, small, 400, ui.at(r, x, room), room, cy + crate::widgets::ls(8.0), Align::Start, muted) + 4.0;
        }
        if !next.all_day {
            let soon = minutes > 0.0 && minutes <= 10.0;
            let cd = format::countdown(cx.lang, minutes, one);
            let cd = if one { cd } else { format!("· {cd}") };
            let room = (w - used).max(0.0);
            ui.label(&cd, small, 600, ui.at(r, x + used, room), room, cy + crate::widgets::ls(8.0), Align::Start, if soon { RED } else { EVENT_BLUE });
        }
    }

    /// The notch's large agenda (open notch only): today, then the next events with their time and calendar colour.
    fn expanded(&mut self, ui: &mut Ui, r: [f32; 4]) -> bool {
        let cx = ui.cx;
        let (text_c, muted) = (cx.theme.text, cx.theme.muted);
        let (font, small) = (cx.size.font, cx.size.small);
        let pad = 14.0;
        let today = cx.now.date_naive();
        let head_y = r[1] + 20.0;
        let wd = format::weekday_short(cx.lang, today.weekday().num_days_from_monday()).to_uppercase();
        let wd_w = ui.label(&wd, small, 700, ui.at(r, pad, 60.0), 60.0, head_y, Align::Start, RED);
        let dw = r[2] - 2.0 * pad - wd_w - 6.0;
        ui.label(&format::month_day(cx.lang, today), font, 700, ui.at(r, pad + wd_w + 6.0, dw), dw, head_y, Align::Start, text_c);
        let w = r[2] - 2.0 * pad;
        let v = provider::view(cx, "calendar");
        let Some(data) = v.data else {
            let sub = match v.status {
                "loading" => cx.t("common.loading"),
                "error" => v.error.unwrap_or(cx.t("common.error")),
                _ => cx.t("calendar.addFeed"),
            };
            ui.label(sub, small, 400, ui.at(r, pad, w), w, r[1] + 48.0, Align::Start, muted);
            return true;
        };
        let all = events(data);
        let upcoming: Vec<&Event> = all.iter().filter(|e| e.end > cx.now).take(4).collect();
        if upcoming.is_empty() {
            ui.label(cx.t("calendar.noMore"), font, 600, ui.at(r, pad, w), w, r[1] + 48.0, Align::Start, text_c);
            ui.label(cx.t("calendar.free"), small, 400, ui.at(r, pad, w), w, r[1] + 66.0, Align::Start, muted);
            return true;
        }
        // One row per event: colour bar, start time, title.
        let tw = 112.0;
        let tx = pad + 10.0 + tw + 6.0;
        let title_w = (r[2] - tx - pad).max(0.0);
        let mut y = r[1] + 48.0;
        for e in upcoming {
            ui.quad(Quad::new(ui.at(r, pad, 3.0), y - 9.0, 3.0, 18.0, calendar_color(e.calendar)).radius(1.5));
            let when = format::start_time(cx.lang, &cx.settings.time_format, e.start.naive_local(), e.all_day, today);
            ui.label(&when, small, 500, ui.at(r, pad + 10.0, tw), tw, y, Align::Start, muted);
            let title = if v.sample() { cx.t("toast.test.sampleMeeting") } else { e.title };
            ui.label(title, font, 600, ui.at(r, tx, title_w), title_w, y, Align::Start, text_c);
            y += 28.0;
        }
        true
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Providers]
    }

    fn tick(&self, cx: &Cx, _open: bool) -> Option<f32> {
        Some(super::clock::to_next_minute(cx))
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(640.0)
    }

    fn opened(&mut self, _acts: &mut Vec<Act>) {
        self.month = None;
        self.selected = None;
        self.minutes = None;
        self.typed = None;
        self.filter_open = false;
        self.error = None;
    }

    fn wants_focus(&self) -> bool {
        true
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let today = cx.now.date_naive();
        if self.selected.is_none() {
            self.select(today);
        }
        self.minutes.get_or_insert_with(|| next_quarter(cx.now));
        if let Some((title, sent)) = &self.pending {
            let answer = cx.data.get("calendar:added");
            if num(answer, "at").is_some_and(|a| a as i64 >= *sent) {
                if let Some(e) = answer.get("error").and_then(Value::as_str) {
                    self.error = Some(e.to_string());
                    if self.draft.is_empty() {
                        self.draft = title.clone();
                    }
                }
                self.pending = None;
            }
        }
        // Arrows move by day / week (the grid mirrors right to left), PageUp / PageDown by month, Home to today.
        let selected = self.selected.unwrap_or(today);
        let back = if cx.rtl { 1 } else { -1 };
        for k in ui.keys() {
            // The time field has the keys while it is open.
            if let Some(typed) = &mut self.typed {
                match k {
                    KeyIn::Enter => self.submit(ui, selected),
                    KeyIn::Escape => self.typed = None,
                    KeyIn::Tab | KeyIn::BackTab => {
                        self.take_time(cx);
                    }
                    KeyIn::Text(t) if typed.chars().count() + t.chars().count() > 12 => {}
                    k => {
                        self.time_caret.key(typed, &k);
                    }
                }
                continue;
            }
            match k {
                KeyIn::Text(t) if self.draft.chars().count() + t.chars().count() > 200 => {}
                KeyIn::Enter => self.submit(ui, selected),
                KeyIn::Escape if self.filter_open => self.filter_open = false,
                KeyIn::Escape => ui.close_flyout = true,
                KeyIn::Left => self.select(selected + Duration::days(back)),
                KeyIn::Right => self.select(selected - Duration::days(back)),
                KeyIn::Up => self.select(selected - Duration::days(7)),
                KeyIn::Down => self.select(selected + Duration::days(7)),
                KeyIn::PageUp => self.select(add_months(selected, -1)),
                KeyIn::PageDown => self.select(add_months(selected, 1)),
                KeyIn::Home => self.select(today),
                KeyIn::Tab => {}
                // Typing and the rest of the editing keys go to the quick-add title (plain arrows and Home move the day).
                k => {
                    self.caret.key(&mut self.draft, &k);
                }
            }
        }
        let selected = self.selected.unwrap_or(today);
        let month = self.month.unwrap_or(today);

        let v = provider::view(cx, "calendar");
        let all = v.data.map(events).unwrap_or_default();
        let default_name = cx.t("calendar.default");
        let name_of = |e: &Event| if e.calendar.is_empty() { default_name.to_string() } else { e.calendar.to_string() };
        let mut calendars: Vec<String> = Vec::new();
        for e in &all {
            let n = name_of(e);
            if !calendars.contains(&n) {
                calendars.push(n);
            }
        }
        let shown: Vec<&Event> = all.iter().filter(|e| !self.hidden.contains(&name_of(e))).collect();
        let t = cx.theme;
        let (text_c, muted, faint, accent) = (t.text, t.muted, t.faint, t.accent);

        // ------------------------------------------------ month grid
        let lw = 292.0;
        let left = [ui.at(r, 0.0, lw), r[1], lw, r[3]];
        let mut y = r[1];
        let cy = y + 11.0;
        let legend = [(EVENT_BLUE, cx.t("calendar.legendEvents")), (ALL_DAY_PURPLE, cx.t("calendar.allDay"))];
        let mut off = lw;
        for (c, label) in legend.iter().rev() {
            let w = ui.measure(label, 10.5, 400) + 10.0;
            off -= w;
            let dot = ui.at(left, off, 6.0);
            ui.quad(Quad::new(dot, cy - crate::widgets::ls(3.0), 6.0, 6.0, *c).radius(3.0));
            ui.label(label, 10.5, 400, ui.at(left, off + 10.0, w - 10.0), w - 10.0, cy, Align::Start, muted);
            off -= 8.0;
        }
        ui.label(&format::month_year(cx.lang, month.year(), month.month()), 14.0, 700, ui.at(left, 0.0, off), off, cy, Align::Start, text_c);
        y += 22.0 + 8.0;

        let cw = (lw - 6.0 * 4.0) / 7.0;
        let week_start = format::first_weekday(cx.lang);
        for i in 0..7u32 {
            let c = [ui.at(left, i as f32 * (cw + 4.0), cw), y, cw, 16.0];
            ui.quad(Quad::new(c[0], c[1], c[2], c[3], t.card).radius(8.0));
            let name: String = format::weekday_short(cx.lang, (week_start + i) % 7).replace('.', "").chars().take(3).collect();
            ui.label(&name.to_uppercase(), 9.5, 600, c[0], cw, y + 8.0, Align::Center, muted);
        }
        y += 16.0 + 4.0;
        let days = month_grid(month, week_start);
        for (k, day) in days.iter().enumerate() {
            let (row, col) = (k / 7, k % 7);
            let c = [ui.at(left, col as f32 * (cw + 4.0), cw), y + row as f32 * 42.0, cw, 38.0];
            let in_month = day.month() == month.month();
            let (is_today, is_sel) = (*day == today, *day == selected);
            let hover = ui.hovered(c);
            let bg = if !in_month { if hover { t.card } else { [0.0; 4] } } else if hover { t.card_hover } else { t.card };
            let mut q = Quad::new(c[0], c[1], cw, 38.0, bg).radius(8.0);
            if is_sel {
                q = q.border(1.5, accent);
            }
            ui.quad(q);
            let n = day.day().to_string();
            let nw = (ui.measure(&n, 11.0, 700) + 6.0).max(18.0);
            let chip = [c[0] + (cw - nw) / 2.0, c[1] + 3.0, nw, 18.0];
            if is_sel {
                ui.quad(Quad::new(chip[0], chip[1], nw, 18.0, accent).radius(9.0));
            }
            let color = if is_sel { ink_on(accent) } else if is_today { accent } else if in_month { text_c } else { faint };
            ui.label_ltr(&n, 11.0, if is_sel || is_today { 700 } else { 500 }, chip[0], nw, chip[1] + 9.0, Align::Center, color);
            let on = events_on(&shown, *day);
            if !on.is_empty() {
                let dot = if on.iter().any(|e| e.all_day) { ALL_DAY_PURPLE } else { EVENT_BLUE };
                ui.quad(Quad::new(ui.at(c, cw - 9.0, 5.0), c[1] + 4.0, 5.0, 5.0, dot).radius(2.5));
                let mut sources: Vec<&str> = Vec::new();
                for e in &on {
                    if !sources.contains(&e.calendar) {
                        sources.push(e.calendar);
                    }
                }
                let overflow = on.len() - sources.len().min(2);
                let more = (overflow > 0).then(|| format!("+{overflow}"));
                let mw = more.as_ref().map_or(0.0, |m| ui.measure(m, 8.0, 600) + 2.0);
                let bw = sources.len().min(2) as f32 * 8.0 - 2.0 + mw;
                let mut bx = c[0] + (cw - bw) / 2.0;
                for s in sources.iter().take(2) {
                    ui.quad(Quad::new(bx, c[1] + 26.0, 6.0, 6.0, calendar_color(s)).radius(2.0));
                    bx += 8.0;
                }
                if let Some(m) = more {
                    ui.text(&m, 8.0, 600, bx, c[1] + 29.0, muted);
                }
            }
            if ui.clicked(c) {
                self.select(*day);
            }
        }
        let left_h = y + (days.len() / 7) as f32 * 42.0 - 4.0 - r[1];

        // ------------------------------------------------ agenda
        let rw = r[2] - lw - 12.0;
        let right = [ui.at(r, lw + 12.0, rw), r[1], rw, r[3]];
        let mut y = r[1];
        let cy = y + 14.0;
        let mut start_off = 0.0;
        if !calendars.is_empty() {
            let label = cx.t("calendar.calendars");
            let count = (!self.hidden.is_empty()).then(|| format!("· {}", calendars.len().saturating_sub(self.hidden.len())));
            let tw = ui.measure(label, 11.5, 600);
            let cw2 = count.as_ref().map_or(0.0, |c| ui.measure(c, 11.5, 600) + 4.0);
            let pw = 10.0 + 11.0 + 5.0 + tw + cw2 + 10.0;
            let p = [ui.at(right, 0.0, pw), y + 2.0, pw, 24.0];
            let hover = ui.hovered(p);
            ui.quad(Quad::new(p[0], p[1], pw, 24.0, if hover || self.filter_open { t.card_hover } else { t.card }).radius(12.0));
            ui.glyph(glyph::FILTER, 11.0, ui.at(p, 10.0, 11.0) + 5.5, cy, text_c);
            ui.label(label, 11.5, 600, ui.at(p, 26.0, tw), tw, cy, Align::Start, text_c);
            if let Some(c) = &count {
                ui.label(c, 11.5, 600, ui.at(p, 26.0 + tw + 4.0, cw2), cw2, cy, Align::Start, muted);
            }
            if ui.clicked(p) {
                self.filter_open = !self.filter_open;
            }
            start_off = pw;
        }
        let mut end_off = rw;
        let mut button = |ui: &mut Ui, g: char| {
            end_off -= 28.0;
            let b = [ui.at(right, end_off, 28.0), y, 28.0, 28.0];
            end_off -= 4.0;
            ui.icon_button(b, g, 13.0, text_c, None)
        };
        if button(ui, glyph::CLOSE) {
            ui.close_flyout = true;
        }
        let (fwd, bwd) = if cx.rtl { (glyph::CHEVRON_LEFT, glyph::CHEVRON_RIGHT) } else { (glyph::CHEVRON_RIGHT, glyph::CHEVRON_LEFT) };
        if button(ui, fwd) {
            self.month = Some(add_months(month, 1));
        }
        if button(ui, bwd) {
            self.month = Some(add_months(month, -1));
        }
        let current_month = month.year() == today.year() && month.month() == today.month();
        if !current_month || selected != today {
            let label = cx.t("common.today");
            let pw = ui.measure(label, 11.5, 600) + 20.0;
            if end_off - pw > start_off + 4.0 {
                let p = [ui.at(right, end_off - pw, pw), y + 2.0, pw, 24.0];
                let fill = if ui.hovered(p) { lighten(accent, -0.07) } else { accent };
                ui.quad(Quad::new(p[0], p[1], pw, 24.0, fill).radius(12.0));
                ui.label(label, 11.5, 600, p[0], pw, cy, Align::Center, ink_on(fill));
                if ui.clicked(p) {
                    self.select(today);
                }
            }
        }
        y += 28.0 + 8.0;

        let panel = [right[0], y, rw, 8.0 + 20.0 + 6.0 + 214.0 + 8.0];
        ui.panel(panel);
        let inner = [panel[0] + 8.0, y + 8.0, rw - 16.0, 0.0];
        let day_events = events_on(&shown, selected);
        let head = if selected == today { cx.t("common.today").to_string() } else { format::full_date(cx.lang, selected) };
        let count = if day_events.len() == 1 { cx.t("calendar.oneEvent").to_string() } else { cx.tf("calendar.eventCount", &[("count", &day_events.len().to_string())]) };
        let count_w = ui.measure(&count, 11.0, 400) + 4.0;
        let hy = inner[1] + 10.0;
        ui.label(&head, 13.0, 700, ui.at(inner, 4.0, inner[2] - count_w - 8.0), inner[2] - count_w - 8.0, hy, Align::Start, text_c);
        ui.label(&count, 11.0, 400, ui.at(inner, inner[2] - count_w - 4.0, count_w), count_w, hy, Align::End, muted);
        let body = [inner[0], inner[1] + 26.0, inner[2], 214.0];
        if self.filter_open {
            // shortcut: the calendar filter replaces the agenda list instead of dropping a menu over it (text draws
            // after quads, so an overlay would let the rows' labels show through); fine until a layered popover exists.
            for (i, name) in calendars.iter().enumerate() {
                let row = [body[0], body[1] + i as f32 * 28.0, body[2], 26.0];
                if row[1] + row[3] > body[1] + body[3] {
                    break;
                }
                let on = !self.hidden.contains(name);
                let c = calendar_color(name);
                let ry = row[1] + 13.0;
                let check = [ui.at(row, 8.0, 14.0), ry - 7.0, 14.0, 14.0];
                ui.quad(Quad::new(check[0], check[1], 14.0, 14.0, if on { c } else { [0.0; 4] }).radius(4.0).border(1.5, c));
                if on {
                    ui.glyph(glyph::CHECK, 8.0, check[0] + 7.0, ry, [1.0; 4]);
                }
                ui.label(name, 12.0, 400, ui.at(row, 30.0, row[2] - 36.0), row[2] - 36.0, ry, Align::Start, text_c);
                if ui.row(row) {
                    if on {
                        self.hidden.push(name.clone());
                    } else {
                        self.hidden.retain(|h| h != name);
                    }
                }
            }
        } else if v.data.is_none() && day_events.is_empty() {
            // shortcut: « Add calendar feed » refetches until the Settings window lands (Step 3b), like `state_tile`.
            let label = cx.t("calendar.addFeed");
            let pw = ui.measure(label, 12.0, 600) + 20.0;
            let p = [ui.at(body, 4.0, pw), body[1] + 4.0, pw, 26.0];
            let fill = if ui.hovered(p) { t.track } else { t.card_hover };
            ui.quad(Quad::new(p[0], p[1], pw, 26.0, fill).radius(13.0));
            ui.label(label, 12.0, 600, p[0], pw, p[1] + 13.0, Align::Center, accent);
            if ui.clicked(p) {
                ui.act(Act::Refresh("calendar".into()));
            }
        } else if day_events.is_empty() {
            let beyond = v.data.is_some() && selected >= today + Duration::days(LOADED_DAYS);
            let msg = if beyond { cx.t("calendar.outOfRange") } else { cx.t("calendar.dayEmpty") };
            ui.label(msg, 12.0, 400, ui.at(body, 4.0, body[2] - 8.0), body[2] - 8.0, body[1] + 12.0, Align::Start, muted);
        } else {
            let row_h = 38.0;
            let tf = &cx.settings.time_format;
            ui.scroll(1, body, day_events.len() as f32 * row_h, |ui, off| {
                for (i, e) in day_events.iter().enumerate() {
                    let ry = body[1] - off + i as f32 * row_h;
                    if ry + row_h < body[1] || ry > body[1] + body[3] {
                        continue;
                    }
                    let row = [body[0], ry, body[2], row_h - 2.0];
                    let rcy = ry + (row_h - 2.0) / 2.0;
                    let local = e.uid.starts_with("local-");
                    let del = [ui.at(row, row[2] - 30.0, 24.0), rcy - 12.0, 24.0, 24.0];
                    let hover = ui.hovered(row);
                    if hover {
                        ui.quad(Quad::new(row[0], row[1], row[2], row[3], t.card_hover).radius(6.0));
                    }
                    let when = if e.all_day { cx.t("calendar.allDay").to_string() } else { format::time(cx.lang, tf, &e.start) };
                    ui.label(&when, 11.0, 600, ui.at(row, 6.0, 52.0), 52.0, rcy, Align::Start, muted);
                    let color = if e.all_day { ALL_DAY_PURPLE } else { calendar_color(e.calendar) };
                    let sq = [ui.at(row, 62.0, 24.0), rcy - 12.0, 24.0, 24.0];
                    ui.quad(Quad::new(sq[0], sq[1], 24.0, 24.0, color).radius(6.0));
                    ui.glyph(glyph::CALENDAR, 12.0, sq[0] + 12.0, rcy, [1.0; 4]);
                    let tw = row[2] - 94.0 - if local { 34.0 } else { 6.0 };
                    let title = e.title;
                    let sub = [e.calendar, e.location].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ");
                    let ty = if sub.is_empty() { rcy } else { rcy - 7.0 };
                    ui.label(title, 12.5, 600, ui.at(row, 94.0, tw), tw, ty, Align::Start, text_c);
                    if !sub.is_empty() {
                        ui.label(&sub, 11.0, 400, ui.at(row, 94.0, tw), tw, rcy + 8.0, Align::Start, muted);
                    }
                    if local && hover {
                        if ui.icon_button(del, glyph::DELETE, 11.0, muted, None) {
                            ui.act(Act::EventDelete(e.uid.to_string()));
                            continue;
                        }
                    }
                    if ui.clicked(row) && !(local && ui.hovered(del)) {
                        ui.act(Act::OpenTarget(if e.url.is_empty() { "calendar-app".into() } else { e.url.to_string() }));
                    }
                }
            });
        }
        y += panel[3] + 8.0;

        // ------------------------------------------------ quick add
        let bar = [right[0], y, rw, 36.0];
        ui.quad(Quad::new(bar[0], bar[1], rw, 36.0, t.card).radius(18.0));
        let qcy = y + 18.0;
        // The time pill: a click types it, the wheel steps it by 15 min.
        let minutes = self.minutes.unwrap_or(0);
        let time = Self::time_text(cx, minutes);
        let tw = ui.measure(self.typed.as_deref().unwrap_or(""), 11.5, 600).max(ui.measure(&time, 11.5, 600)) + 18.0;
        let pill = [ui.at(bar, 4.0, tw), y + 4.0, tw, 28.0];
        let fill = if self.typed.is_some() || ui.hovered(pill) { t.track } else { t.card_hover };
        let wrong = self.typed.is_some() && self.typed_time(cx).is_none();
        let rim = if wrong { RED } else if self.typed.is_some() { accent } else { [0.0; 4] };
        ui.quad(Quad::new(pill[0], pill[1], tw, 28.0, fill).radius(14.0).border(1.0, rim));
        if let Some(typed) = &self.typed {
            ui.edit_line([pill[0] + 9.0, pill[1], tw - 18.0, 28.0], typed, "", Some(&mut self.time_caret), 11.5);
        } else {
            ui.label_ltr(&time, 11.5, 600, pill[0], tw, qcy, Align::Center, text_c);
            let wheel = ui.wheel(pill);
            if wheel != 0.0 {
                self.minutes = Some((minutes + if wheel < 0.0 { 1440 - 15 } else { 15 }) % 1440);
            }
            if ui.clicked(pill) {
                let mut typed = time;
                self.time_caret = Caret::default();
                self.time_caret.key(&mut typed, &KeyIn::SelectAll);
                self.typed = Some(typed);
            }
        }
        let can_add = !self.draft.trim().is_empty() && self.pending.is_none();
        let add = [ui.at(bar, rw - 32.0, 28.0), y + 4.0, 28.0, 28.0];
        let fx = 4.0 + tw + 8.0;
        let fw = rw - fx - 40.0;
        let placeholder = if selected == today { cx.t("calendar.newEventToday").to_string() } else { cx.tf("calendar.newEventOn", &[("date", &format::month_day(cx.lang, selected))]) };
        let title = [ui.at(bar, fx, fw), qcy - 14.0, fw, 28.0];
        // Back to the title with a click; a time that is none goes back to what it was.
        if self.typed.is_some() && ui.clicked(title) && !self.take_time(cx) {
            self.typed = None;
        }
        ui.edit_line(title, &self.draft, &placeholder, self.typed.is_none().then_some(&mut self.caret), 12.5);
        ui.quad(Quad::new(add[0], add[1], 28.0, 28.0, with_alpha(accent, if can_add { 1.0 } else { 0.5 })).radius(14.0));
        ui.glyph(glyph::ADD, 13.0, add[0] + 14.0, qcy, [1.0; 4]);
        if ui.clicked(add) && can_add {
            self.submit(ui, selected);
        }
        y += 36.0;
        if let Some(e) = &self.error {
            ui.label(e, 11.0, 400, ui.at(right, 8.0, rw - 16.0), rw - 16.0, y + 10.0, Align::Start, RED);
            y += 18.0;
        }
        left_h.max(y - r[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn month_grid_starts_on_the_locale_week_start() {
        let nov = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap(); // a Sunday
        let monday = month_grid(nov, 0);
        assert_eq!(monday[0], NaiveDate::from_ymd_opt(2026, 10, 26).unwrap());
        assert_eq!(monday.len(), 42, "1 Nov on a Sunday needs six Monday-first weeks");
        let sunday = month_grid(nov, 6);
        assert_eq!(sunday[0], nov);
        assert_eq!(sunday.len(), 35);
        assert_eq!(add_months(NaiveDate::from_ymd_opt(2026, 1, 31).unwrap(), 1), NaiveDate::from_ymd_opt(2026, 2, 28).unwrap());
        assert_eq!(add_months(NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(), -1), NaiveDate::from_ymd_opt(2025, 12, 5).unwrap());
    }

    #[test]
    fn quick_add_defaults_to_the_next_quarter() {
        let at = |h, m| Local.with_ymd_and_hms(2026, 12, 6, h, m, 0).unwrap();
        assert_eq!(next_quarter(at(9, 0)), 9 * 60 + 15);
        assert_eq!(next_quarter(at(9, 14)), 9 * 60 + 15);
        assert_eq!(next_quarter(at(9, 59)), 10 * 60);
        assert_eq!(next_quarter(at(23, 50)), 0);
    }

    #[test]
    fn a_typed_time_is_read_as_people_write_it() {
        let t = |s| parse_time(s, "am", "pm");
        for (s, h, m) in [("17:30", 17, 30), ("5:30 PM", 17, 30), ("5:07pm", 17, 7), ("5 p.m.", 17, 0), ("17h30", 17, 30), ("1730", 17, 30), ("930", 9, 30), ("9", 9, 0), ("12 am", 0, 0), ("12:15 PM", 12, 15), ("00:05", 0, 5)] {
            assert_eq!(t(s), Some(h * 60 + m), "{s}");
        }
        for s in ["", "pm", "24:00", "9:60", "9:5", "13 am", "0 pm", "1:2:3", "123456"] {
            assert_eq!(t(s), None, "{s}");
        }
        // Arabic digits and marks, as Windows writes them.
        assert_eq!(parse_time("٥:٣٠ م", "ص", "م"), Some(17 * 60 + 30));
        assert_eq!(parse_time("12:10 ص", "ص", "م"), Some(10));
    }

    #[test]
    fn calendar_colors_follow_the_webview() {
        assert_eq!(calendar_color("iCloud Perso"), RED);
        assert_eq!(calendar_color("lucent"), rgba(0x30, 0xD1, 0x58, 1.0));
        // "work": the WebView's hash is 3655441, % 5 = 1 (purple).
        assert_eq!(calendar_color("Work"), ALL_DAY_PURPLE);
    }
}
