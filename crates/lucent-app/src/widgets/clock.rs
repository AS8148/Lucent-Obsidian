//! Clock and World Clocks (UtilityWidgets.tsx): the tile flips on the minute, the flyout holds the seconds, an analog
//! dial, three time zones and a quick timer / stopwatch.

use std::time::{Duration, Instant};

use chrono::Timelike;
use lucent_render::{Quad, Rgba};

use super::format;
use super::ui::{RED, Ui, glyph, text_w};
use super::{Act, Cx, DockWidget, Span};
use crate::ui::paint::Align;
use crate::ui::theme::{ink_on, with_alpha};

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    match id {
        "clock" => Some(Box::new(Clock { timer: None, month: None, selected: None })),
        "world-clocks" => Some(Box::new(WorldClocks)),
        _ => None,
    }
}

const TIMER_MINUTES: [u32; 3] = [5, 15, 25];
const DEFAULT_ZONES: [(&str, &str); 3] = [("NYC", "America/New_York"), ("LDN", "Europe/London"), ("TYO", "Asia/Tokyo")];

/// Seconds to the next wall-clock minute.
pub(super) fn to_next_minute(cx: &Cx) -> f32 {
    60.0 - cx.now.second() as f32 - cx.now.nanosecond().min(999_999_999) as f32 / 1e9 + 0.02
}

fn to_next_second(cx: &Cx) -> f32 {
    1.0 - cx.now.nanosecond().min(999_999_999) as f32 / 1e9 + 0.01
}

/// The settings' world clocks (or the default three), as (label, zone).
fn zones(cx: &Cx) -> Vec<(String, String)> {
    if cx.settings.world_clocks.is_empty() {
        DEFAULT_ZONES.iter().map(|(l, z)| (l.to_string(), z.to_string())).collect()
    } else {
        cx.settings.world_clocks.iter().map(|c| (c.label.clone(), c.time_zone.clone())).collect()
    }
}

/// Wall time in `zone` (None: not an IANA zone).
fn in_zone(cx: &Cx, zone: &str) -> Option<chrono::NaiveDateTime> {
    if zone == "UTC" {
        return Some(cx.now.naive_utc());
    }
    let tz: chrono_tz::Tz = zone.parse().ok()?;
    Some(cx.now.with_timezone(&tz).naive_local())
}

/// A round stroke from `len0` to `len1` px along `angle` (degrees, clockwise from 12), as a row of discs: quads have
/// no rotation, and overlapping round dots read as an anti-aliased line.
fn hand(ui: &mut Ui, c: (f32, f32), angle: f32, len0: f32, len1: f32, width: f32, color: Rgba) {
    let (s, k) = angle.to_radians().sin_cos();
    let mut t = len0;
    while t <= len1 {
        let (x, y) = (c.0 + s * t, c.1 - k * t);
        ui.quad(Quad::new(x - width / 2.0, y - width / 2.0, width, width, color).radius(width / 2.0));
        t += (width * 0.45).max(0.6);
    }
}

/// World Clocks dial: the face distinguishes day and night within the dock palette.
pub fn small_dial(ui: &mut Ui, c: (f32, f32), size: f32, t: chrono::NaiveDateTime) {
    let night = !(6..18).contains(&t.hour());
    let r = size / 2.0;
    let theme = ui.t();
    let face = if night { theme.track } else { theme.card_hover };
    let (ink, accent) = (theme.text, theme.accent);
    ui.quad(Quad::new(c.0 - r, c.1 - r, size, size, face).radius(r));
    let (h, m) = (t.hour() as f32, t.minute() as f32);
    hand(ui, c, ((h % 12.0) + m / 60.0) * 30.0, 0.0, r * 0.5, 1.8, ink);
    hand(ui, c, m * 6.0, 0.0, r * 0.75, 1.3, ink);
    ui.quad(Quad::new(c.0 - 1.4, c.1 - 1.4, 2.8, 2.8, accent).radius(1.4));
}

#[derive(Clone, Copy)]
enum Timer {
    Countdown { ends: Instant, minutes: u32 },
    Stopwatch { started: Instant },
}

struct Clock {
    // shortcut: in memory only (the WebView kept it in localStorage), so a restart drops a running timer; persist it
    // in the notes table if that matters.
    timer: Option<Timer>,
    /// First day of the month the flyout's calendar shows (None = this month).
    month: Option<chrono::NaiveDate>,
    /// The day clicked in that calendar: its date and first events show under it.
    selected: Option<chrono::NaiveDate>,
}

impl Clock {
    fn readout(&self) -> Option<String> {
        match self.timer? {
            Timer::Countdown { ends, .. } => Some(format::clock(ends.saturating_duration_since(Instant::now()).as_secs_f64())),
            Timer::Stopwatch { started } => Some(format::clock(started.elapsed().as_secs_f64())),
        }
    }
}

impl DockWidget for Clock {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        // A countdown that ran out ends here, with a toast.
        if let Some(Timer::Countdown { ends, minutes }) = self.timer {
            if Instant::now() >= ends {
                let title = cx.tf("clock.timerDone", &[("minutes", &minutes.to_string())]);
                let at = super::format::time(cx.lang, &cx.settings.time_format, &cx.now);
                ui.act(Act::Toast(crate::toast::Toast::new(format!("clock-timer-{}", cx.now.timestamp_millis()), "system", title, Some(at))));
                self.timer = None;
            }
        }
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let cy = r[1] + r[3] / 2.0;
        let one = span == Span::One;
        let big = if one { cx.size.font } else { cx.size.font + 4.0 };
        let small = cx.size.small;
        let time = format::time(cx.lang, &cx.settings.time_format, &cx.now);
        let today = cx.now.date_naive();
        let date = format::ordered_date(&cx.settings.date_format, today).unwrap_or_else(|| if one { format::numeric_date(cx.lang, today) } else { format::medium_date(cx.lang, today) });
        let gap = 1.0;
        let top = cy - (big * 1.2 + small * 1.2 + gap) / 2.0;
        ui.label_ltr(&time, big, 600, r[0] + 4.0, r[2] - 8.0, top + big * 0.6, Align::Center, cx.theme.text);
        ui.label(&date, small, 400, r[0] + 4.0, r[2] - 8.0, top + big * 1.2 + gap + small * 0.6, Align::Center, cx.theme.muted);
    }

    fn flyout_width(&self, _cx: &Cx) -> Option<f32> {
        Some(316.0)
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let (text_c, muted, faint, track, accent) = (cx.theme.text, cx.theme.muted, cx.theme.faint, cx.theme.track, cx.theme.accent);
        let now = cx.now;
        // Big time + full date, the dial at the reading end.
        let tw = r[2] - 84.0 - 12.0;
        let tx = ui.at(r, 0.0, tw);
        ui.label_ltr(&format::time_seconds(cx.lang, &now), 30.0, 600, tx, tw, r[1] + 22.0, if cx.rtl { Align::End } else { Align::Start }, text_c);
        ui.label(&capitalize(&format::full_date(cx.lang, now.date_naive())), cx.size.small, 400, tx, tw, r[1] + 50.0, Align::Start, muted);
        let dx = ui.at(r, r[2] - 84.0, 84.0);
        let c = (dx + 42.0, r[1] + 42.0);
        ui.quad(Quad::new(c.0 - 40.5, c.1 - 40.5, 81.0, 81.0, with_alpha(text_c, 0.06)).radius(40.5).border(1.0, with_alpha(text_c, 0.22)));
        ui.quad(Quad::new(c.0 - 37.0, c.1 - 37.0, 74.0, 74.0, [0.0; 4]).radius(37.0).border(1.0, with_alpha(text_c, 0.08)));
        for i in 0..12 {
            let major = i % 3 == 0;
            hand(ui, c, i as f32 * 30.0, 29.0, if major { 35.0 } else { 32.0 }, if major { 2.0 } else { 1.2 }, with_alpha(text_c, if major { 0.7 } else { 0.35 }));
        }
        let (h, m, s) = (now.hour() as f32, now.minute() as f32, now.second() as f32);
        hand(ui, c, ((h % 12.0) + m / 60.0) * 30.0, 0.0, 18.0, 3.0, text_c);
        hand(ui, c, (m + s / 60.0) * 6.0, 0.0, 27.0, 2.2, text_c);
        // The second hand ticks once a second (a 60 fps sweep would present the window at the display rate).
        hand(ui, c, s * 6.0 + 180.0, 0.0, 8.0, 1.2, RED);
        hand(ui, c, s * 6.0, 0.0, 32.0, 1.2, RED);
        ui.quad(Quad::new(c.0 - 2.4, c.1 - 2.4, 4.8, 4.8, RED).radius(2.4));
        ui.wake_in(to_next_second(cx));
        let mut y = r[1] + 84.0 + 12.0;

        // Month calendar, Windows' clock flyout way: today in the accent, arrows step months.
        {
            use chrono::Datelike;
            let today = now.date_naive();
            let this = today.with_day(1).unwrap_or(today);
            let month = self.month.unwrap_or(this);
            let cy = y + 12.0;
            ui.label(&capitalize(&format::month_year(cx.lang, month.year(), month.month())), 13.0, 700, ui.at(r, 0.0, r[2] - 60.0), r[2] - 60.0, cy, Align::Start, text_c);
            let (prev, next) = if cx.rtl { (glyph::CHEVRON_RIGHT, glyph::CHEVRON_LEFT) } else { (glyph::CHEVRON_LEFT, glyph::CHEVRON_RIGHT) };
            if ui.icon_button([ui.at(r, r[2] - 56.0, 24.0), cy - crate::widgets::ls(12.0), 24.0, 24.0], prev, 11.0, text_c, None) {
                self.month = Some(super::calendar::add_months(month, -1)).filter(|m| *m != this);
            }
            if ui.icon_button([ui.at(r, r[2] - 24.0, 24.0), cy - crate::widgets::ls(12.0), 24.0, 24.0], next, 11.0, text_c, None) {
                self.month = Some(super::calendar::add_months(month, 1)).filter(|m| *m != this);
            }
            y += 30.0;
            let week_start = format::first_weekday(cx.lang);
            let cw = r[2] / 7.0;
            for i in 0..7u32 {
                let name: String = format::weekday_short(cx.lang, (week_start + i) % 7).replace('.', "").chars().take(2).collect();
                ui.label(&name, 10.5, 600, ui.at(r, i as f32 * cw, cw), cw, y + 6.0, Align::Center, muted);
            }
            y += 18.0;
            let days = super::calendar::month_grid(month, week_start);
            for (k, day) in days.iter().enumerate() {
                let (row, col) = ((k / 7) as f32, (k % 7) as f32);
                let x = ui.at(r, col * cw, cw);
                let c = (x + cw / 2.0, y + row * 34.0 + 15.0);
                let in_month = day.month() == month.month();
                let cell = [c.0 - 14.0, c.1 - 14.0, 28.0, 28.0];
                if *day == today {
                    ui.quad(Quad::new(cell[0], cell[1], 28.0, 28.0, accent).radius(14.0));
                } else if ui.hovered(cell) {
                    ui.quad(Quad::new(cell[0], cell[1], 28.0, 28.0, cx.theme.card_hover).radius(14.0));
                }
                if self.selected == Some(*day) {
                    ui.quad(Quad::new(cell[0], cell[1], 28.0, 28.0, [0.0; 4]).radius(14.0).border(1.5, if *day == today { [1.0; 4] } else { accent }));
                }
                let ink = if *day == today { ink_on(accent) } else if in_month { text_c } else { faint };
                ui.label_ltr(&day.day().to_string(), 12.0, if *day == today { 700 } else { 400 }, x, cw, c.1, Align::Center, ink);
                if ui.clicked(cell) {
                    self.selected = (self.selected != Some(*day)).then_some(*day);
                }
            }
            y += (days.len() / 7) as f32 * 34.0 + 8.0;
            // The clicked day: its date, then its first events from the Calendar feed (or that nothing is planned).
            if let Some(day) = self.selected {
                let v = super::provider::view(cx, "calendar");
                let all = v.data.map(super::calendar::events).unwrap_or_default();
                let refs: Vec<&super::calendar::Event> = all.iter().collect();
                let on = super::calendar::events_on(&refs, day);
                ui.label(&capitalize(&format::full_date(cx.lang, day)), 12.0, 600, r[0], r[2], y + 8.0, Align::Start, text_c);
                y += 20.0;
                if on.is_empty() {
                    ui.label(cx.t("calendar.dayEmpty"), cx.size.small, 400, r[0], r[2], y + 8.0, Align::Start, muted);
                    y += 18.0;
                }
                for e in on.iter().take(3) {
                    let when = if e.all_day { cx.t("calendar.allDay").to_string() } else { format::time(cx.lang, &cx.settings.time_format, &e.start) };
                    ui.label(&format!("{when}  {}", e.title), cx.size.small, 400, r[0], r[2], y + 8.0, Align::Start, muted);
                    y += 18.0;
                }
                y += 6.0;
            }
            ui.quad(Quad::new(r[0], y, r[2], 1.0, track));
            y += 12.0;
        }

        // UTC + two world clocks.
        let mut list = vec![("UTC".to_string(), "UTC".to_string())];
        list.extend(zones(cx).into_iter().take(2));
        let n = list.len() as f32;
        let cw = (r[2] - 6.0 * (n - 1.0)) / n;
        for (i, (label, zone)) in list.iter().enumerate() {
            let x = ui.at(r, i as f32 * (cw + 6.0), cw);
            ui.quad(Quad::new(x, y, cw, 40.0, track).radius(8.0));
            let time = in_zone(cx, zone).map_or_else(|| cx.t("worldClocks.badZone").to_string(), |t| format::time(cx.lang, &cx.settings.time_format, &t));
            ui.label(label, cx.size.small, 600, x + 6.0, cw - 12.0, y + 13.0, Align::Center, faint);
            ui.label_ltr(&time, 12.5, 400, x + 6.0, cw - 12.0, y + 28.0, Align::Center, text_c);
        }
        y += 40.0 + 12.0;

        // Quick timer.
        let readout = self.readout();
        let cy = y + 12.0;
        match &readout {
            Some(s) => {
                ui.label_ltr(s, 13.0, 600, ui.at(r, 0.0, 120.0), 120.0, cy, if cx.rtl { Align::End } else { Align::Start }, text_c);
            }
            None => {
                ui.label(cx.t("clock.quickTimer"), cx.size.small, 400, r[0], r[2] - 30.0, cy, Align::Start, muted);
            }
        }
        if self.timer.is_some() && ui.icon_button([ui.at(r, r[2] - 24.0, 24.0), cy - crate::widgets::ls(12.0), 24.0, 24.0], glyph::CLOSE, 12.0, text_c, None) {
            self.timer = None;
        }
        y += 24.0 + 6.0;
        let bw = (r[2] - 6.0 * 3.0) / 4.0;
        for (i, minutes) in TIMER_MINUTES.iter().copied().chain([0]).enumerate() {
            let x = ui.at(r, i as f32 * (bw + 6.0), bw);
            let b = [x, y, bw, 28.0];
            let active = match self.timer {
                Some(Timer::Countdown { minutes: m, .. }) => minutes != 0 && m == minutes,
                Some(Timer::Stopwatch { .. }) => minutes == 0,
                None => false,
            };
            let hover = ui.hovered(b);
            let fill = if active { accent } else if hover { cx.theme.card_hover } else { track };
            ui.quad(Quad::new(b[0], b[1], b[2], b[3], fill).radius(14.0));
            let ink = if active { ink_on(accent) } else { text_c };
            if minutes == 0 {
                ui.glyph(glyph::TIMER, 13.0, x + bw / 2.0, y + 14.0, ink);
            } else {
                let label = format::minutes_short(cx.lang, minutes as i64);
                ui.label(&label, 12.0, 600, x, bw, y + 14.0, Align::Center, ink);
            }
            if ui.clicked(b) {
                self.timer = Some(if minutes == 0 {
                    Timer::Stopwatch { started: Instant::now() }
                } else {
                    Timer::Countdown { ends: Instant::now() + Duration::from_secs(minutes as u64 * 60), minutes }
                });
            }
        }
        y += 28.0;
        y - r[1]
    }

    fn tick(&self, cx: &Cx, open: bool) -> Option<f32> {
        // Seconds only while they show (flyout) or while a countdown must end on time.
        if open || matches!(self.timer, Some(Timer::Countdown { .. })) { Some(to_next_second(cx)) } else { Some(to_next_minute(cx)) }
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().collect::<String>() + c.as_str())
}

/// One to three time zones with a small analog face each.
struct WorldClocks;

impl DockWidget for WorldClocks {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        ui.card(r, false);
        let n = match span {
            Span::One => 1,
            Span::Two => 2,
            _ => 3,
        };
        let clocks: Vec<_> = zones(cx).into_iter().take(n).collect();
        let cy = r[1] + r[3] / 2.0;
        let small = cx.size.small;
        let cell = (r[2] - 8.0) / clocks.len().max(1) as f32;
        for (i, (label, zone)) in clocks.iter().enumerate() {
            let x = ui.at([r[0] + 4.0, r[1], r[2] - 8.0, r[3]], i as f32 * cell, cell);
            let t = in_zone(cx, zone);
            let time = t.map_or_else(|| cx.t("worldClocks.badZone").to_string(), |t| format::time(cx.lang, &cx.settings.time_format, &t));
            let tw = text_w(ui.m, label, small, 600).max(text_w(ui.m, &time, small, 400)).min(cell - 30.0);
            let total = if t.is_some() { 22.0 + 6.0 + tw } else { tw };
            let x0 = x + (cell - total) / 2.0;
            let (dial_x, text_x) = if cx.rtl { (x0 + total - 11.0, x0) } else { (x0 + 11.0, x0 + 28.0) };
            if let Some(t) = t {
                small_dial(ui, (dial_x, cy), 22.0, t);
            }
            let tx = if t.is_some() { text_x } else { x0 };
            ui.label(label, small, 600, tx, tw + 1.0, cy - small * 0.6, Align::Start, cx.theme.text);
            ui.label_ltr(&time, small, 400, tx, tw + 1.0, cy + small * 0.6, if cx.rtl { Align::End } else { Align::Start }, cx.theme.muted);
        }
    }

    fn tick(&self, cx: &Cx, _open: bool) -> Option<f32> {
        Some(to_next_minute(cx))
    }
}
