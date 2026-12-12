//! Weather (WeatherWidget.tsx): Open-Meteo through the `weather` provider. A themed tile with the condition,
//! city and temperature; the flyout has the hourly strip and the 7-day forecast.
//
// shortcut: the inline city search (Open-Meteo geocoding + a settings write) is not ported; the city is set in the
// Tauri app's Settings until the native Settings window lands (Step 3b).

use chrono::{NaiveDate, NaiveDateTime};
use lucent_render::Quad;
use serde_json::Value;

use super::data::{list, num, text};
use super::format;
use super::provider::{Mark, state_tile, view};
use super::ui::{Ui, glyph};
use super::{DockWidget, Need, Span};
use crate::ui::paint::Align;
use crate::ui::theme::oklch;

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    (id == "weather").then(|| Box::new(Weather) as Box<dyn DockWidget>)
}

/// WMO weather code -> condition label (`conditionKey`).
fn condition_key(code: Option<i64>) -> &'static str {
    match code {
        None => "weather.cond.unknown",
        Some(0) => "weather.cond.clear",
        Some(1) => "weather.cond.mainlyClear",
        Some(2) => "weather.cond.partlyCloudy",
        Some(3) => "weather.cond.overcast",
        Some(45 | 48) => "weather.cond.fog",
        Some(51..=57) => "weather.cond.drizzle",
        Some(61..=67 | 80..=82) => "weather.cond.rain",
        Some(71..=77 | 85 | 86) => "weather.cond.snow",
        Some(95..) => "weather.cond.thunder",
        _ => "weather.cond.unknown",
    }
}

fn deg(v: Option<f64>) -> String {
    // + 0.0 turns -0 into 0 (Math.round prints "0").
    v.map_or_else(|| "–".to_string(), |v| format!("{}°", v.round() + 0.0))
}

fn code(v: &Value) -> Option<i64> {
    num(v, "code").map(|c| c as i64)
}

/// The condition drawn from Segoe Fluent's sun / moon / cloud plus marks under the cloud (rain streaks, snow dots,
/// a bolt, fog lines). Use the dock's foreground for neutral icons and adapt the warm sun to light themes.
fn weather_glyph(ui: &mut Ui, code: Option<i64>, is_day: bool, cx: f32, cy: f32, size: f32) {
    let ink = ui.t().text;
    let sun = oklch(if ink[0] > 0.5 { 0.86 } else { 0.52 }, 0.15, 85.0, 1.0);
    let c = code.unwrap_or(3);
    match c {
        0 => ui.glyph(if is_day { glyph::SUN } else { glyph::MOON }, size, cx, cy, if is_day { sun } else { ink }),
        1 | 2 => {
            ui.glyph(if is_day { glyph::SUN } else { glyph::MOON }, size * 0.72, cx - size * 0.18, cy - size * 0.16, if is_day { sun } else { ink });
            ui.glyph(glyph::CLOUD, size * 0.82, cx + size * 0.08, cy + size * 0.1, ink);
        }
        _ => {
            let wet = !matches!(c, 3 | 45 | 48);
            let (gy, gs) = if wet || matches!(c, 45 | 48) { (cy - size * 0.16, size * 0.85) } else { (cy, size) };
            ui.glyph(glyph::CLOUD, gs, cx, gy, ink);
            let base = cy + size * 0.3;
            let unit = (size / 10.0).max(1.0);
            match c {
                45 | 48 => {
                    for k in 0..2 {
                        ui.quad(Quad::new(cx - size * 0.32, base + k as f32 * unit * 1.8, size * 0.64, unit, ink).radius(unit / 2.0));
                    }
                }
                51..=57 | 71..=77 | 85 | 86 => {
                    let r = if matches!(c, 51..=57) { unit * 0.9 } else { unit * 1.3 };
                    for k in -1..=1 {
                        ui.quad(Quad::new(cx + k as f32 * size * 0.24 - r / 2.0, base - r / 2.0 + (k as f32).abs() * unit, r, r, ink).radius(r / 2.0));
                    }
                }
                95.. => ui.glyph(glyph::BOLT, size * 0.5, cx, base + unit, sun),
                _ => {
                    for k in -1..=1 {
                        ui.quad(Quad::new(cx + k as f32 * size * 0.24 - unit / 2.0, base - unit, unit, unit * 2.6, ink).radius(unit / 2.0));
                    }
                }
            }
        }
    }
}

struct Weather;

impl DockWidget for Weather {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        let v = view(cx, "weather");
        let Some(d) = v.data else {
            state_tile(ui, r, span, "weather", Mark::Glyph(glyph::CLOUD), cx.t("weather.name"), &v);
            return;
        };
        if ui.card(r, true) {
            ui.toggle_flyout = true;
        }
        let is_day = d.get("isDay").and_then(Value::as_bool).unwrap_or(true);
        let cy = r[1] + r[3] / 2.0;
        let c = code(d);
        let temp = deg(num(d, "current"));
        let big = cx.size.font + 2.0;
        if span == Span::One {
            let tw = ui.measure(&temp, big, 300);
            let w = 20.0 + 6.0 + tw;
            let x0 = r[0] + (r[2] - w) / 2.0;
            weather_glyph(ui, c, is_day, x0 + 10.0, cy, 20.0);
            ui.label_ltr(&temp, big, 300, x0 + 26.0, tw + 1.0, cy, Align::Start, cx.theme.text);
            return;
        }
        let gs = if span == Span::Three { 26.0 } else { 22.0 };
        let big = big + 4.0;
        let tw = ui.measure(&temp, big, 300);
        weather_glyph(ui, c, is_day, ui.at(r, r[2] - 10.0 - gs, gs) + gs / 2.0, cy, gs);
        ui.label_ltr(&temp, big, 300, ui.at(r, r[2] - 10.0 - gs - 8.0 - tw, tw), tw + 1.0, cy, Align::Start, cx.theme.text);
        let w = r[2] - 10.0 - gs - 8.0 - tw - 8.0 - 10.0;
        ui.label(cx.t(condition_key(c)), cx.size.font, 600, ui.at(r, 10.0, w), w, cy - crate::widgets::ls(7.0), Align::Start, cx.theme.text);
        ui.label(text(d, "city"), cx.size.small, 400, ui.at(r, 10.0, w), w, cy + crate::widgets::ls(8.0), Align::Start, cx.theme.muted);
    }

    fn flyout_width(&self, cx: &super::Cx) -> Option<f32> {
        view(cx, "weather").data.map(|_| 340.0)
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let Some(d) = view(cx, "weather").data else { return 0.0 };
        let (text_c, muted, card) = (cx.theme.text, cx.theme.muted, cx.theme.card);
        let is_day = d.get("isDay").and_then(Value::as_bool).unwrap_or(true);
        let mut y = r[1];
        ui.label(text(d, "city"), 14.0, 700, r[0], r[2] - 36.0, y + 12.0, Align::Start, text_c);
        if ui.icon_button([ui.at(r, r[2] - 28.0, 28.0), y - 2.0, 28.0, 28.0], glyph::CLOSE, 12.0, muted, None) {
            ui.close_flyout = true;
        }
        y += 32.0;
        // Now: glyph, temperature, condition · H / L.
        weather_glyph(ui, code(d), is_day, ui.at(r, 4.0, 40.0) + 20.0, y + 20.0, 40.0);
        let temp = deg(num(d, "current"));
        let tw = ui.measure(&temp, 34.0, 300);
        ui.label_ltr(&temp, 34.0, 300, ui.at(r, 56.0, tw), tw + 1.0, y + 20.0, Align::Start, text_c);
        let hl = cx.tf("weather.highLow", &[("high", &deg(num(d, "high"))), ("low", &deg(num(d, "low")))]);
        let line = format!("{} · {hl}", cx.t(condition_key(code(d))));
        let lx = 56.0 + tw + 12.0;
        ui.label(&line, 12.5, 400, ui.at(r, lx, r[2] - lx), r[2] - lx, y + 20.0, Align::Start, muted);
        y += 50.0;
        // Hourly strip: 7 columns, time runs left to right.
        let hours = list(d, "hourly");
        if !hours.is_empty() {
            ui.quad(Quad::new(r[0], y, r[2], 66.0, card).radius(8.0));
            let n = hours.len().min(7);
            let cw = (r[2] - 8.0) / 7.0;
            for (i, h) in hours.iter().take(n).enumerate() {
                let x = r[0] + 4.0 + i as f32 * cw;
                let label = if i == 0 {
                    cx.t("weather.now").to_string()
                } else {
                    NaiveDateTime::parse_from_str(text(h, "time"), "%Y-%m-%dT%H:%M").map(|t| format::time(cx.lang, &cx.settings.time_format, &t)).unwrap_or_default()
                };
                ui.label_ltr(&label, 11.0, if i == 0 { 650 } else { 450 }, x, cw, y + 13.0, Align::Center, muted);
                weather_glyph(ui, code(h), true, x + cw / 2.0, y + 33.0, 16.0);
                ui.label_ltr(&deg(num(h, "temp")), 11.0, 600, x, cw, y + 54.0, Align::Center, text_c);
            }
            y += 74.0;
        }
        for (i, day) in list(d, "daily").iter().enumerate() {
            let cy = y + 13.0;
            let name = if i == 0 {
                cx.t("common.today").to_string()
            } else {
                NaiveDate::parse_from_str(text(day, "date"), "%Y-%m-%d").map(|dt| format::weekday_short(cx.lang, chrono::Datelike::weekday(&dt).num_days_from_monday())).unwrap_or_default()
            };
            ui.label(&name, 12.5, 500, ui.at(r, 8.0, 72.0), 72.0, cy, Align::Start, text_c);
            weather_glyph(ui, code(day), true, ui.at(r, 8.0 + 72.0 + 12.0, 16.0) + 8.0, cy, 16.0);
            ui.label_ltr(&deg(num(day, "high")), 12.5, 600, ui.at(r, r[2] - 8.0 - 34.0, 34.0), 34.0, cy, Align::End, text_c);
            ui.label_ltr(&deg(num(day, "low")), 12.5, 400, ui.at(r, r[2] - 8.0 - 34.0 - 4.0 - 34.0, 34.0), 34.0, cy, Align::End, muted);
            y += 26.0;
        }
        y - r[1]
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Providers]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wmo_codes_map_like_the_webview() {
        assert_eq!(condition_key(Some(0)), "weather.cond.clear");
        assert_eq!(condition_key(Some(48)), "weather.cond.fog");
        assert_eq!(condition_key(Some(81)), "weather.cond.rain");
        assert_eq!(condition_key(Some(86)), "weather.cond.snow");
        assert_eq!(condition_key(Some(99)), "weather.cond.thunder");
        assert_eq!(condition_key(None), "weather.cond.unknown");
        assert_eq!(deg(Some(-0.4)), "0°");
        assert_eq!(deg(Some(21.6)), "22°");
    }
}
