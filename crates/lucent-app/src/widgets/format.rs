//! Locale-aware numbers, sizes, times and dates (src/lib/format.ts). Names of days and months come from Windows'
//! own locale data for the Gregorian calendar (`GetCalendarInfoEx`), times from `GetTimeFormatEx`, so every UI
//! language reads like the WebView's `Intl` output without a locale table of our own.

use chrono::{Datelike, NaiveDate, Timelike};
use lucent_core::i18n::Lang;
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{CAL_GREGORIAN, CAL_SABBREVDAYNAME1, CAL_SABBREVMONTHNAME1, CAL_SDAYNAME1, CAL_SMONTHNAME1, DATE_LONGDATE, DATE_SHORTDATE, ENUM_DATE_FORMATS_FLAGS, GetCalendarInfoEx, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS};
use windows::core::{HSTRING, PCWSTR};

/// `LANGUAGES[].locale` of translations.ts, with a Gregorian Arabic locale (Windows' bare `ar` is ar-SA, Hijri).
pub fn locale(lang: Lang) -> &'static str {
    match lang {
        Lang::Fr => "fr-FR",
        Lang::En => "en-US",
        Lang::Es => "es-ES",
        Lang::De => "de-DE",
        Lang::Tr => "tr-TR",
        Lang::Ar => "ar-EG",
        Lang::Ja => "ja-JP",
        Lang::Pt => "pt-BR",
        Lang::It => "it-IT",
        Lang::Ru => "ru-RU",
        Lang::Uk => "uk-UA",
        Lang::Ko => "ko-KR",
        Lang::Zh => "zh-CN",
        Lang::Nl => "nl-NL",
        Lang::Fa => "fa-IR",
        Lang::Pl => "pl-PL",
        Lang::He => "he-IL",
    }
}

/// Languages that write `3,5` rather than `3.5`.
fn comma(lang: Lang) -> bool {
    matches!(lang, Lang::Fr | Lang::Es | Lang::De | Lang::Tr | Lang::Pt | Lang::It | Lang::Ru | Lang::Uk | Lang::Nl | Lang::Pl)
}

/// `v` with exactly `digits` decimals, locale separator.
pub fn decimal(lang: Lang, v: f64, digits: usize) -> String {
    let s = format!("{v:.digits$}");
    if comma(lang) { s.replace('.', ",") } else { s }
}

/// At most `digits` decimals (Intl `maximumFractionDigits`).
pub fn max_decimal(lang: Lang, v: f64, digits: usize) -> String {
    let mut s = format!("{v:.digits$}");
    if s.contains('.') {
        s = s.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if comma(lang) { s.replace('.', ",") } else { s }
}

/// `formatPercent`: "12 %" in French, "12%" elsewhere.
pub fn percent(lang: Lang, v: f64) -> String {
    let r = v.round() as i64;
    if lang == Lang::Fr { format!("{r} %") } else { format!("{r}%") }
}

/// `formatGb`.
pub fn gb(lang: Lang, v: f64) -> String {
    let digits = if v >= 100.0 { 0 } else { 1 };
    format!("{} {}", max_decimal(lang, v, digits), if lang == Lang::Fr { "Go" } else { "GB" })
}

/// `formatBytesPerSecond`.
pub fn bps(lang: Lang, v: f64) -> String {
    let fr = lang == Lang::Fr;
    if v >= 1024.0 * 1024.0 {
        format!("{} {}", decimal(lang, v / (1024.0 * 1024.0), 1), if fr { "Mo/s" } else { "MB/s" })
    } else if v >= 1024.0 {
        format!("{} {}", decimal(lang, v / 1024.0, 0), if fr { "Ko/s" } else { "KB/s" })
    } else {
        format!("{} {}", v.round(), if fr { "o/s" } else { "B/s" })
    }
}

/// Short minute label ("5 min" / "5 мин" / "5 分"), using the locale's dictionary.
pub fn minutes_short(lang: Lang, minutes: i64) -> String {
    lucent_core::i18n::ui_fill(lang, "prayer.minutesShort", &[("minutes", &minutes.to_string())])
}

/// Short (hour, minute, second, spaced) units matching each locale's `fmt.*` strings.
fn time_units(lang: Lang) -> (&'static str, &'static str, &'static str, bool) {
    match lang {
        Lang::Nl => ("u", "m", "s", false),
        Lang::Tr => ("sa", "dk", "sn", true),
        Lang::Ru => ("ч", "мин", "с", true),
        Lang::Uk => ("год", "хв", "с", true),
        Lang::Ar => ("س", "د", "ث", true),
        Lang::Fa => ("ساعت", "دقیقه", "ثانیه", true),
        Lang::Ja => ("時間", "分", "秒", false),
        Lang::Ko => ("시간", "분", "초", false),
        Lang::Zh => ("小时", "分", "秒", false),
        _ => ("h", "m", "s", false),
    }
}

/// `formatDuration`: 21900 -> "6h 05m" (fr) / "6h 5m" (en) / "6 ч 5 мин" (ru).
pub fn duration(lang: Lang, secs: f64) -> String {
    let s = secs.max(0.0).round() as i64;
    let (h, m) = (s / 3600, (s % 3600) / 60);
    let (hu, mu, su, spaced) = time_units(lang);
    let sp = if spaced { " " } else { "" };
    if h > 0 {
        if lang == Lang::Fr { format!("{h}{sp}{hu} {m:02}{sp}{mu}") } else { format!("{h}{sp}{hu} {m}{sp}{mu}") }
    } else if m > 0 {
        format!("{m}{sp}{mu}")
    } else {
        format!("{s}{sp}{su}")
    }
}

/// Whole number with the locale's grouping ("12,345" / "12 345" / "12.345").
pub fn int(lang: Lang, v: f64) -> String {
    let n = v.round() as i64;
    let digits = n.unsigned_abs().to_string();
    let sep = match lang {
        Lang::Fr => "\u{202F}",
        Lang::Ru | Lang::Uk | Lang::Pl => "\u{00A0}",
        Lang::De | Lang::Es | Lang::It | Lang::Pt | Lang::Nl | Lang::Tr => ".",
        _ => ",",
    };
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push_str(sep);
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// `formatCount`: grouped below 10 000, compact above (one decimal, none from 100 k to 1 M and from 10 M).
pub fn count(lang: Lang, v: f64) -> String {
    let a = v.abs();
    if a < 10_000.0 {
        return int(lang, v);
    }
    let digits = if (100_000.0..1_000_000.0).contains(&a) || a >= 10_000_000.0 { 0 } else { 1 };
    let (n, unit) = if a >= 1e6 { (v / 1e6, "M") } else { (v / 1e3, "k") };
    let unit = if lang == Lang::Fr { format!("\u{202F}{unit}") } else { unit.to_uppercase() };
    format!("{}{unit}", max_decimal(lang, n, digits))
}

/// `formatSigned`: "+12" / "−3" (a real minus sign).
pub fn signed(lang: Lang, v: f64) -> String {
    let r = v.round();
    format!("{}{}", if r >= 0.0 { "+" } else { "−" }, count(lang, r.abs()))
}

/// `formatMoney` (narrow symbol, no cents; `compact` from 10 000: "$12.3K" / "12,3 k €").
// shortcut: a symbol table for the common currencies and a prefix / suffix rule per language instead of ICU's
// currency patterns; other currencies print their ISO code. Use ICU4X if a market needs exact local patterns.
pub fn money(lang: Lang, v: f64, currency: &str, compact: bool) -> String {
    let code = currency.to_uppercase();
    let sym = match code.as_str() {
        "USD" | "CAD" | "AUD" | "MXN" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "JPY" | "CNY" => "¥",
        "INR" => "₹",
        "KRW" => "₩",
        "BRL" => "R$",
        "TRY" => "₺",
        "RUB" => "₽",
        _ => code.as_str(),
    };
    let body = if compact && v.abs() >= 10_000.0 {
        let (n, unit) = if v.abs() >= 1e6 { (v / 1e6, "M") } else { (v / 1e3, "K") };
        let unit = if lang == Lang::Fr { format!("\u{202F}{}", unit.to_lowercase()) } else { unit.to_string() };
        format!("{}{unit}", max_decimal(lang, n.abs(), 1))
    } else {
        int(lang, v.abs())
    };
    let neg = if v < 0.0 { "-" } else { "" };
    match lang {
        Lang::En | Lang::Ja | Lang::Ko | Lang::Zh | Lang::Tr | Lang::Ar | Lang::Fa => format!("{neg}{sym}{body}"),
        Lang::Pt | Lang::Nl => format!("{neg}{sym}\u{00A0}{body}"),
        _ => format!("{neg}{body}\u{00A0}{sym}"),
    }
}

/// `formatCountdown`: "In 5 min", "In 2h 10m", "Now", "Started 3 min ago"; `short` = "5 min", "2h 10m" (1x1).
pub fn countdown(lang: Lang, minutes: f64, short: bool) -> String {
    let fill = |k: &'static str, a: &[(&str, &str)]| lucent_core::i18n::ui_fill(lang, k, a);
    let total = minutes.ceil() as i64;
    if short && minutes > 0.0 {
        if minutes < 60.0 {
            return minutes_short(lang, total.max(1));
        }
        let h = total / 60;
        if h < 24 {
            let (hu, mu, _, spaced) = time_units(lang);
            let sp = if spaced { " " } else { "" };
            return format!("{h}{sp}{hu} {:02}{sp}{mu}", total % 60);
        }
        return format!("{} {}", (h as f64 / 24.0).round(), lucent_core::i18n::ui(lang, "fmt.unitDay"));
    }
    if minutes <= 0.0 && minutes > -1.0 {
        return lucent_core::i18n::ui(lang, "fmt.now").to_string();
    }
    if minutes < 0.0 {
        return fill("fmt.startedAgo", &[("n", &(-minutes).round().to_string())]);
    }
    if minutes < 60.0 {
        return fill("fmt.inMinutes", &[("n", &total.max(1).to_string())]);
    }
    let (h, m) = (total / 60, total % 60);
    if h >= 24 {
        return fill("fmt.inDays", &[("d", &((h as f64 / 24.0).round()).to_string())]);
    }
    if m == 0 {
        return fill("fmt.inHours", &[("h", &h.to_string())]);
    }
    let m = if lang == Lang::Fr { format!("{m:02}") } else { m.to_string() };
    fill("fmt.inHoursMinutes", &[("h", &h.to_string()), ("m", &m)])
}

/// `formatResetIn`: "2h 14m", "3d 4h" / "3j 4h", "now".
pub fn reset_in(lang: Lang, secs: f64) -> String {
    if secs <= 0.0 {
        return lucent_core::i18n::ui(lang, "fmt.nowLower").to_string();
    }
    let (hu, mu, _, spaced) = time_units(lang);
    let sp = if spaced { " " } else { "" };
    let minutes = (secs / 60.0).floor() as i64;
    if minutes < 60 {
        return format!("{minutes}{sp}{mu}");
    }
    let h = minutes / 60;
    if h < 24 {
        return if lang == Lang::Fr { format!("{h}{sp}{hu} {:02}{sp}{mu}", minutes % 60) } else { format!("{h}{sp}{hu} {}{sp}{mu}", minutes % 60) };
    }
    format!("{}{sp}{} {}{sp}{hu}", h / 24, lucent_core::i18n::ui(lang, "fmt.unitDay"), h % 24)
}

/// `formatHour`: "16h" (French, 24 h) / "4pm".
pub fn hour(lang: Lang, time_format: &str, h: u32) -> String {
    let h24 = time_format == "24h" || (time_format != "12h" && lang == Lang::Fr);
    if h24 {
        format!("{h}h")
    } else {
        let h12 = if h % 12 == 0 { 12 } else { h % 12 };
        format!("{h12}{}", if h < 12 { "am" } else { "pm" })
    }
}

/// `formatMonthYear`, capitalized: "Novembre 2026" / "November 2026".
pub fn month_year(lang: Lang, y: i32, m: u32) -> String {
    match lang {
        Lang::Ja | Lang::Zh => format!("{y}年{m}月"),
        Lang::Ko => format!("{y}년 {m}월"),
        _ => {
            let name = month(lang, m);
            let mut c = name.chars();
            let cap = c.next().map_or_else(String::new, |f| f.to_uppercase().collect::<String>() + c.as_str());
            format!("{cap} {y}")
        }
    }
}

/// `formatLongDate`: month and day ("October 20" / "20 octobre").
pub fn month_day(lang: Lang, d: NaiveDate) -> String {
    let mo = month(lang, d.month());
    match lang {
        Lang::En => format!("{mo} {}", d.day()),
        Lang::Ja | Lang::Zh => format!("{}月{}日", d.month(), d.day()),
        Lang::Ko => format!("{}월 {}일", d.month(), d.day()),
        Lang::De => format!("{}. {mo}", d.day()),
        Lang::Es | Lang::Pt => format!("{} de {mo}", d.day()),
        _ => format!("{} {mo}", d.day()),
    }
}

/// `firstDayOfWeek` as days from Monday: Monday in French, Sunday otherwise (as the WebView).
pub fn first_weekday(lang: Lang) -> u32 {
    if lang == Lang::Fr { 0 } else { 6 }
}

/// `formatRelativeDay`: "today" / "tomorrow" / "on Thursday".
pub fn relative_day(lang: Lang, d: NaiveDate, today: NaiveDate) -> String {
    match (d - today).num_days() {
        0 => lucent_core::i18n::ui(lang, "fmt.today").to_string(),
        1 => lucent_core::i18n::ui(lang, "fmt.tomorrow").to_string(),
        _ => lucent_core::i18n::ui_fill(lang, "fmt.onWeekday", &[("weekday", &weekday(lang, d.weekday().num_days_from_monday()))]),
    }
}

/// `startTimeFormatted`: "4:00 PM" today, "Tomorrow · 4:00 PM", else "Mon, Oct 20 · 4:00 PM"; all-day events
/// read "All day today" or their date.
pub fn start_time(lang: Lang, time_format: &str, start: chrono::NaiveDateTime, all_day: bool, today: NaiveDate) -> String {
    let days = (start.date() - today).num_days();
    let word = match days {
        0 => Some("fmt.today"),
        1 => Some("fmt.tomorrow"),
        _ => None,
    };
    if all_day {
        return match word {
            Some(w) => lucent_core::i18n::ui_fill(lang, "fmt.allDay", &[("day", lucent_core::i18n::ui(lang, w))]),
            None => medium_date(lang, start.date()),
        };
    }
    let t = time(lang, time_format, &start);
    match days {
        0 => t,
        1 => lucent_core::i18n::ui_fill(lang, "fmt.tomorrowAt", &[("time", &t)]),
        _ => format!("{} · {t}", medium_date(lang, start.date())),
    }
}

fn system_time(t: &impl Timelike, d: &impl Datelike) -> SYSTEMTIME {
    SYSTEMTIME {
        wYear: d.year() as u16,
        wMonth: d.month() as u16,
        wDayOfWeek: d.weekday().num_days_from_sunday() as u16,
        wDay: d.day() as u16,
        wHour: t.hour() as u16,
        wMinute: t.minute() as u16,
        wSecond: t.second() as u16,
        wMilliseconds: 0,
    }
}

/// `formatTime`: `timeFormat` "24h" / "12h" force the clock, "auto" is 24 h in French and the locale's default
/// elsewhere (`12:05 ص` in Arabic, never an en-US "AM" that bidi reorders).
pub fn time(lang: Lang, time_format: &str, t: &(impl Timelike + Datelike)) -> String {
    let st = system_time(t, t);
    let picture = match (time_format, lang) {
        ("24h", _) | ("auto", Lang::Fr) => Some("HH:mm"),
        ("12h", _) => Some("h:mm tt"),
        _ => None,
    };
    let loc = HSTRING::from(locale(lang));
    let pic = picture.map(HSTRING::from);
    let mut buf = [0u16; 64];
    let n = unsafe {
        GetTimeFormatEx(&loc, if picture.is_none() { TIME_NOSECONDS } else { Default::default() }, Some(&st), pic.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())), Some(&mut buf))
    };
    if n > 1 {
        String::from_utf16_lossy(&buf[..n as usize - 1])
    } else {
        format!("{:02}:{:02}", t.hour(), t.minute())
    }
}

/// `formatTimeSeconds`: "16:05:09" (24 h in every language, as the WebView).
pub fn time_seconds(lang: Lang, t: &(impl Timelike + Datelike)) -> String {
    let st = system_time(t, t);
    let loc = HSTRING::from(locale(lang));
    let pic = HSTRING::from("HH:mm:ss");
    let mut buf = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(&loc, Default::default(), Some(&st), PCWSTR(pic.as_ptr()), Some(&mut buf)) };
    if n > 1 { String::from_utf16_lossy(&buf[..n as usize - 1]) } else { format!("{:02}:{:02}:{:02}", t.hour(), t.minute(), t.second()) }
}

fn windows_date(lang: Lang, d: NaiveDate, flags: ENUM_DATE_FORMATS_FLAGS) -> String {
    let st = SYSTEMTIME { wYear: d.year() as u16, wMonth: d.month() as u16, wDayOfWeek: d.weekday().num_days_from_sunday() as u16, wDay: d.day() as u16, ..Default::default() };
    let loc = HSTRING::from(locale(lang));
    let mut buf = [0u16; 96];
    let n = unsafe { GetDateFormatEx(&loc, flags, Some(&st), PCWSTR::null(), Some(&mut buf), None) };
    if n > 1 { String::from_utf16_lossy(&buf[..n as usize - 1]) } else { d.format("%Y-%m-%d").to_string() }
}

/// The date in the order picked in Settings (`date_format`); None = the language's own (`auto`).
pub fn ordered_date(order: &str, d: NaiveDate) -> Option<String> {
    Some(match order {
        "dmy" => d.format("%d/%m/%Y").to_string(),
        "mdy" => d.format("%m/%d/%Y").to_string(),
        "ymd" => d.format("%Y-%m-%d").to_string(),
        _ => return None,
    })
}

/// `formatNumericDate`: the locale's short date ("05/12/2026", "12/5/2026").
pub fn numeric_date(lang: Lang, d: NaiveDate) -> String {
    windows_date(lang, d, DATE_SHORTDATE)
}

/// `formatFullDate`: weekday, day, month and year in the locale's long form.
pub fn full_date(lang: Lang, d: NaiveDate) -> String {
    windows_date(lang, d, DATE_LONGDATE)
}

/// `formatMediumDate`: short weekday, short month, day ("Sat, Dec 5" / "sam. 5 déc.").
pub fn medium_date(lang: Lang, d: NaiveDate) -> String {
    ordered(lang, d, weekday_short(lang, d.weekday().num_days_from_monday()), month_short(lang, d.month()))
}

/// `"{h}:{mm}:{ss}"` or `"{m}:{ss}"` (timers, stopwatch).
pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0).floor() as i64;
    let (h, m, s) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }
}

fn calendar_name(lang: Lang, caltype: u32) -> String {
    let loc = HSTRING::from(locale(lang));
    let mut buf = [0u16; 80];
    let n = unsafe { GetCalendarInfoEx(&loc, CAL_GREGORIAN, PCWSTR::null(), caltype, Some(&mut buf), None) };
    if n > 1 { String::from_utf16_lossy(&buf[..n as usize - 1]) } else { String::new() }
}

/// Full month name, `m` 1..12.
pub fn month(lang: Lang, m: u32) -> String {
    calendar_name(lang, CAL_SMONTHNAME1 + m.clamp(1, 12) - 1)
}

pub fn month_short(lang: Lang, m: u32) -> String {
    calendar_name(lang, CAL_SABBREVMONTHNAME1 + m.clamp(1, 12) - 1)
}

/// Weekday name, `d` = days from Monday (0..6).
pub fn weekday(lang: Lang, d: u32) -> String {
    calendar_name(lang, CAL_SDAYNAME1 + d.min(6))
}

pub fn weekday_short(lang: Lang, d: u32) -> String {
    calendar_name(lang, CAL_SABBREVDAYNAME1 + d.min(6))
}

/// Weekday, day and month names in each language's order.
fn ordered(lang: Lang, d: NaiveDate, wd: String, mo: String) -> String {
    let (day, m) = (d.day(), d.month());
    match lang {
        Lang::En => format!("{wd}, {mo} {day}"),
        Lang::De => format!("{wd}, {day}. {mo}"),
        Lang::Es => format!("{wd}, {day} de {mo}"),
        Lang::Pt => format!("{wd}, {day} de {mo}"),
        Lang::Ru | Lang::Uk => format!("{wd}, {day} {mo}"),
        Lang::Tr => format!("{day} {mo} {wd}"),
        Lang::Ja | Lang::Zh => format!("{m}月{day}日{wd}"),
        Lang::Ko => format!("{m}월 {day}일 {wd}"),
        Lang::Ar => format!("{wd}، {day} {mo}"),
        Lang::He => format!("{wd}, {day} {mo}"),
        _ => format!("{wd} {day} {mo}"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_date_follows_the_chosen_order() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        assert_eq!(super::ordered_date("dmy", d).as_deref(), Some("03/12/2026"));
        assert_eq!(super::ordered_date("mdy", d).as_deref(), Some("12/03/2026"));
        assert_eq!(super::ordered_date("ymd", d).as_deref(), Some("2026-12-03"));
        assert_eq!(super::ordered_date("auto", d), None);
    }

    use super::*;

    #[test]
    fn numbers_follow_the_webview_format() {
        assert_eq!(percent(Lang::Fr, 12.4), "12 %");
        assert_eq!(percent(Lang::En, 99.6), "100%");
        assert_eq!(gb(Lang::Fr, 11.24), "11,2 Go");
        assert_eq!(gb(Lang::En, 4.0), "4 GB");
        assert_eq!(gb(Lang::En, 476.4), "476 GB");
        assert_eq!(bps(Lang::En, 2.5 * 1024.0 * 1024.0), "2.5 MB/s");
        assert_eq!(bps(Lang::Fr, 3000.0), "3 Ko/s");
        assert_eq!(duration(Lang::Fr, 21900.0), "6h 05m");
        assert_eq!(duration(Lang::En, 21900.0), "6h 5m");
        assert_eq!(int(Lang::En, 1234567.0), "1,234,567");
        assert_eq!(count(Lang::En, 9999.0), "9,999");
        assert_eq!(count(Lang::En, 23640.0), "23.6K");
        assert_eq!(count(Lang::En, 250_000.0), "250K");
        assert_eq!(signed(Lang::En, -3.2), "−3");
        assert_eq!(money(Lang::En, 1234.0, "usd", false), "$1,234");
        assert_eq!(money(Lang::En, 12345.0, "USD", true), "$12.3K");
        assert_eq!(money(Lang::Fr, 1234.0, "EUR", false), "1\u{202F}234\u{00A0}€");
        assert_eq!(countdown(Lang::En, 4.2, false), "In 5 min");
        assert_eq!(countdown(Lang::En, 119.6, true), "2h 00m");
        assert_eq!(countdown(Lang::En, -3.0, false), "Started 3 min ago");
        assert_eq!(reset_in(Lang::En, 2.0 * 3600.0 + 14.0 * 60.0), "2h 14m");
        assert_eq!(reset_in(Lang::Fr, 76.0 * 3600.0), "3j 4h");
        assert_eq!(minutes_short(Lang::En, 5), "5 min");
        assert_eq!(minutes_short(Lang::Ru, 5), "5 мин");
        assert_eq!(minutes_short(Lang::Uk, 5), "5 хв");
        assert_eq!(minutes_short(Lang::Ja, 5), "5 分");
        assert_eq!(countdown(Lang::Ru, 4.2, true), "5 мин");
        assert_eq!(duration(Lang::Ru, 21900.0), "6 ч 5 мин");
        assert_eq!(reset_in(Lang::Ru, 76.0 * 3600.0), "3 дн. 4 ч");
        assert_eq!(hour(Lang::En, "auto", 16), "4pm");
        assert_eq!(hour(Lang::Fr, "auto", 16), "16h");
        assert_eq!(month_year(Lang::Fr, 2026, 11), "Novembre 2026");
    }

    #[test]
    fn times_and_names_come_from_windows() {
        let t = chrono::NaiveDate::from_ymd_opt(2026, 12, 4).unwrap().and_hms_opt(16, 5, 0).unwrap();
        assert_eq!(time(Lang::Fr, "auto", &t), "16:05");
        assert_eq!(time(Lang::En, "24h", &t), "16:05");
        assert!(time(Lang::En, "12h", &t).starts_with("4:05"), "{}", time(Lang::En, "12h", &t));
        assert_eq!(month(Lang::Fr, 12), "décembre");
        assert_eq!(weekday(Lang::En, 4), "Friday");
        assert!(!month(Lang::Ar, 1).is_ascii());
        assert_eq!(time_seconds(Lang::En, &t), "16:05:00");
        assert_eq!(numeric_date(Lang::Fr, t.date()), "04/12/2026");
        assert!(full_date(Lang::En, t.date()).contains("2026"));
        assert_eq!(medium_date(Lang::En, t.date()), "Fri, Dec 4");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(clock(65.0), "01:05");
    }
}
