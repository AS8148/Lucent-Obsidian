//! AI usage-limit trackers: Claude, ChatGPT, Gemini, Grok, DeepSeek, GLM (AiUsageWidgets.tsx). Tiles show slim bars
//! (green, amber / red near the limit) with reset times and an alert ring past the Settings › Automations thresholds;
//! a click opens the telemetry flyout: every tier, this window's burn chart with its projection to 100 %, the plan
//! and a Refresh that re-reads the provider at once.
//
// shortcut: the burn chart's history lives in memory (the WebView kept it in localStorage), so after a restart the
// chart starts as a straight line from the window's start; persist the samples in `kv` if that matters.

use chrono::{DateTime, Datelike, Local, TimeZone};
use lucent_core::automations::burn;
use lucent_render::{Quad, Rgba};
use serde_json::Value;

use super::data::{list, num, text};
use super::provider::{self, parts};
use lucent_core::i18n::Lang;
use super::ui::{AMBER, RED, Ui, glyph};
use super::{Act, Cx, DockWidget, Need, Span, brand, format};
use crate::ui::paint::Align;
use crate::ui::theme::{rgba, with_alpha};

const GREEN: Rgba = rgba(0x22, 0xC5, 0x5E, 1.0);
const CORAL: Rgba = rgba(0xEF, 0x44, 0x44, 1.0);

/// An AI provider's id and display name.
pub fn provider(id: &str) -> Option<(&'static str, &'static str)> {
    Some(match id {
        "claude" => ("claude", "Claude"),
        "chatgpt" => ("chatgpt", "ChatGPT"),
        "gemini" => ("gemini", "Gemini"),
        "grok" => ("grok", "Grok"),
        "deepseek" => ("deepseek", "DeepSeek"),
        "glm" => ("glm", "GLM"),
        _ => return None,
    })
}

pub fn make(id: &str) -> Option<Box<dyn DockWidget>> {
    let (id, name) = provider(id)?;
    Some(Box::new(AiUsage { id, name, history: Vec::new() }))
}

/// One usage tier as the provider reports it (`UsageTier`).
struct Tier<'a> {
    key: &'a str,
    label: &'a str,
    percent: f64,
    missing: bool,
    /// Unix ms of the next reset.
    resets: Option<i64>,
    window_secs: Option<f64>,
}

fn tiers(d: &Value) -> Vec<Tier<'_>> {
    list(d, "tiers")
        .iter()
        .map(|t| Tier {
            key: text(t, "key"),
            label: text(t, "label"),
            percent: num(t, "percent").unwrap_or(0.0),
            missing: t["usageMissing"] == true || num(t, "percent").is_none(),
            resets: DateTime::parse_from_rfc3339(text(t, "resetsAt")).ok().map(|d| d.timestamp_millis()),
            window_secs: num(t, "windowSeconds").filter(|w| *w > 0.0),
        })
        .collect()
}

impl Tier<'_> {
    // The burn chart and all warnings still use consumed quota.
    fn display(&self) -> f64 {
        if self.missing { 0.0 } else if self.key == "credits" { self.percent } else { 100.0 - self.percent }
    }

    fn depleted(&self) -> bool {
        !self.missing && self.key != "credits" && self.display().round() == 0.0
    }

    fn color(&self, normal: Rgba) -> Rgba {
        if self.missing || self.key == "credits" { return normal; }
        // Keep the thresholds in sync with the rounded percentage on screen.
        usage_color(100.0 - self.display().round(), normal)
    }

    fn weight(&self) -> u16 {
        if self.depleted() { 800 } else { 700 }
    }

    fn progress(&self, ui: &mut Ui, r: [f32; 4]) {
        if self.depleted() {
            // A zero-width fill can't convey urgency. Only tint the empty track.
            ui.quad(Quad::new(r[0], r[1], r[2], r[3], with_alpha(RED, 0.30)).radius(r[3] / 2.0));
        } else {
            let color = if self.key == "credits" { usage_color(self.percent, GREEN) } else { self.color(GREEN) };
            ui.progress(r, (self.display() / 100.0) as f32, color);
        }
    }

    fn percentage(&self, lang: Lang) -> String {
        if self.missing { "--".into() } else { format::percent(lang, self.display()) }
    }
}

/// Remaining quota below 10% is red, 10–30% is amber.
fn usage_color(p: f64, base: Rgba) -> Rgba {
    if p > 90.0 {
        RED
    } else if p >= 70.0 {
        AMBER
    } else {
        base
    }
}

/// Straight-line burn since the window opened (usage is 0 % at every reset): `lucent_core::automations::burn`.
fn projection(t: &Tier, now: i64) -> Option<burn::Projection> {
    if t.missing { return None; }
    burn::projection(t.percent, t.resets, t.window_secs, now)
}

/// The tier the chart follows: the longest window, the first of equals (Weekly before Opus, like the stable JS sort).
fn chart_tier<'t, 'a>(tiers: &'t [Tier<'a>]) -> Option<&'t Tier<'a>> {
    tiers.iter().filter(|t| !t.missing && t.window_secs.is_some() && t.resets.is_some()).min_by(|a, b| b.window_secs.partial_cmp(&a.window_secs).unwrap_or(std::cmp::Ordering::Equal))
}

/// Known tiers are localized by key; others keep the backend's English label.
fn tier_label<'a>(cx: &Cx, t: &Tier<'a>) -> &'a str {
    lucent_core::i18n::ui_dyn(cx.lang, &format!("tier.{}", t.key)).unwrap_or(t.label)
}

/// "Mon 16:05".
fn when(cx: &Cx, ms: i64) -> String {
    let Some(d) = Local.timestamp_millis_opt(ms).single() else { return String::new() };
    let wd = format::weekday_short(cx.lang, d.weekday().num_days_from_monday());
    format!("{} {}", wd.trim_end_matches('.'), format::time(cx.lang, &cx.settings.time_format, &d))
}

fn reset_label(cx: &Cx, t: &Tier, now: i64, long: bool) -> String {
    let Some(reset) = t.resets else { return String::new() };
    let short = format::reset_in(cx.lang, (reset - now) as f64 / 1000.0);
    if !long {
        return short;
    }
    if (reset - now) < 24 * 3_600_000 { cx.tf("ai.resetIn", &[("time", &short)]) } else { when(cx, reset) }
}

struct AiUsage {
    id: &'static str,
    name: &'static str,
    /// (ms, %) samples of the chart tier in its current window.
    history: Vec<(i64, f64)>,
}

impl AiUsage {
    /// One sample per ≥ 10 min, or on any change, kept for the current window only.
    fn record(&mut self, t: &Tier, now: i64) {
        if let Some(p) = projection(t, now) {
            burn::record_history(&mut self.history, t.percent, &p, now);
        }
    }
}

/// `TierRow`: label, bar, reset (or balance), percent.
#[allow(clippy::too_many_arguments)]
fn tier_row(ui: &mut Ui, r: [f32; 4], x: f32, w: f32, cy: f32, t: &Tier, now: i64, long: bool, balance: Option<&str>) {
    let cx = ui.cx;
    let small = cx.size.small;
    let (muted, faint, text_c) = (cx.theme.muted, cx.theme.faint, cx.theme.text);
    let row = [ui.at(r, x, w), cy - crate::widgets::ls(7.0), w, 14.0];
    ui.label(tier_label(cx, t), small, 400, ui.at(row, 0.0, 44.0), 44.0, cy, Align::Start, muted);
    let pct = t.percentage(cx.lang);
    ui.label_ltr(&pct, small, t.weight(), ui.at(row, w - 34.0, 34.0), 34.0, cy, if cx.rtl { Align::Start } else { Align::End }, t.color(if t.missing { muted } else { text_c }));
    let mut end = w - 34.0 - 6.0;
    let reset = balance.map_or_else(|| reset_label(cx, t, now, long), str::to_string);
    let rw = if reset.is_empty() { 0.0 } else { ui.measure(&reset, small, 400) + 2.0 };
    // A Small / Extra small dock has no room for it beside the 14 px bar (it was drawn under the bar): the
    // flyout still shows it.
    if rw > 0.0 && end - rw - 6.0 - 50.0 >= 14.0 {
        end -= rw;
        ui.label_ltr(&reset, small, 400, ui.at(row, end, rw), rw, cy, Align::Start, faint);
        end -= 6.0;
    }
    let bw = (end - 50.0).max(14.0);
    let bar = [ui.at(row, 50.0, bw), cy - crate::widgets::ls(2.0), bw, 4.0];
    t.progress(ui, bar);
}

/// A dashed line from `a` to `b`: `on` px dashes, `off` px gaps.
fn dashed(ui: &mut Ui, a: (f32, f32), b: (f32, f32), w: f32, on: f32, off: f32, color: Rgba) {
    let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
    let mut s = 0.0;
    while s < len {
        let e = (s + on).min(len);
        let at = |d: f32| (a.0 + (b.0 - a.0) * d / len, a.1 + (b.1 - a.1) * d / len);
        brand::stroke(ui, at(s), at(e), w, color);
        s += on + off;
    }
}

impl AiUsage {
    fn usage_accent(&self, cx: &Cx) -> Rgba {
        if self.id == "chatgpt" { cx.theme.accent } else { GREEN }
    }

    /// `BurnChart` in `[x, y, w, 104]`; returns its height with the caption.
    fn burn_chart(&self, ui: &mut Ui, x: f32, y: f32, w: f32, t: &Tier, now: i64) -> f32 {
        let cx = ui.cx;
        let accent = self.usage_accent(cx);
        let Some(p) = projection(t, now) else { return 0.0 };
        let h = 104.0;
        // Time runs left to right in every language.
        let px = |ms: i64| x + (ms - p.start) as f32 / (p.end - p.start) as f32 * w;
        let py = |pct: f64| y + h - (pct.clamp(0.0, 100.0) as f32 / 100.0) * (h - 8.0);
        let faint = cx.theme.faint;
        dashed(ui, (x, py(100.0)), (x + w, py(100.0)), 1.0, 2.0, 4.0, faint);
        ui.label_ltr("100%", 9.0, 400, x + w - 40.0, 40.0, py(100.0) - 7.0, Align::End, faint);
        let mut pts: Vec<(i64, f64)> = vec![(p.start, 0.0)];
        pts.extend(self.history.iter().copied().filter(|&(ts, _)| ts > p.start && ts < now));
        pts.push((now, t.percent));
        // Area under the line: one column per 2 px, fading down.
        let (x0, x1) = (px(p.start), px(now));
        let mut cxp = x0;
        let mut seg = 0;
        while cxp < x1 {
            let ms = p.start + ((cxp - x) / w * (p.end - p.start) as f32) as i64;
            while seg + 1 < pts.len() - 1 && pts[seg + 1].0 < ms {
                seg += 1;
            }
            let (a, b) = (pts[seg], pts[(seg + 1).min(pts.len() - 1)]);
            let f = if b.0 > a.0 { (ms - a.0) as f64 / (b.0 - a.0) as f64 } else { 1.0 };
            let top = py(a.1 + (b.1 - a.1) * f.clamp(0.0, 1.0));
            let cw = 2.0_f32.min(x1 - cxp);
            ui.quad(Quad::new(cxp, top, cw, y + h - top, with_alpha(accent, 0.32)).ramp(0.0, [0.0, 0.5, 1.0], [with_alpha(accent, 0.32), with_alpha(accent, 0.14), with_alpha(accent, 0.0)]));
            cxp += 2.0;
        }
        let line: Vec<(f32, f32)> = pts.iter().map(|&(ts, pct)| (px(ts), py(pct))).collect();
        brand::polyline(ui, &line, 2.2, accent);
        let end_pct = if p.out_at.is_some() { 100.0 } else { t.percent + p.pace * (p.end - now) as f64 };
        let end_x = px(p.out_at.unwrap_or(p.end));
        dashed(ui, (px(now), py(t.percent)), (end_x, py(end_pct)), 2.0, 4.0, 4.0, if p.out_at.is_some() { CORAL } else { cx.theme.muted });
        let (nx, ny) = (px(now), py(t.percent));
        ui.quad(Quad::new(nx - 8.0, ny - 8.0, 16.0, 16.0, with_alpha(accent, 0.22)).radius(8.0));
        ui.quad(Quad::new(nx - 3.6, ny - 3.6, 7.2, 7.2, accent).radius(3.6));
        let cy = y + h + 12.0;
        let start = when(cx, p.start);
        let sw = ui.measure(&start, 11.0, 400) + 4.0;
        let row = [x, y, w, h];
        ui.label_ltr(&start, 11.0, 400, ui.at(row, 0.0, sw), sw, cy, Align::Start, faint);
        let summary = match p.out_at {
            Some(o) => cx.tf("ai.outByPace", &[("when", &when(cx, o))]),
            None => cx.tf("ai.safePace", &[("when", &when(cx, p.end))]),
        };
        let c = if p.out_at.is_some() { CORAL } else { cx.theme.muted };
        ui.label(&summary, 11.0, 400, ui.at(row, sw + 8.0, w - sw - 8.0), w - sw - 8.0, cy, Align::End, c);
        h + 20.0
    }
}

/// Small uppercase section heading.
fn heading(ui: &mut Ui, r: [f32; 4], y: f32, label: &str) {
    let faint = ui.cx.theme.faint;
    let up = label.to_uppercase();
    ui.label(&up, 10.5, 600, r[0], r[2], y + 6.0, Align::Start, faint);
}

fn retry_note(v: &provider::View, zh: bool) -> &'static str {
    let err = v.error.unwrap_or("").to_ascii_lowercase();
    if v.status == "unconfigured" {
        if zh { "请先配置账号" } else { "Set up account" }
    } else if err.starts_with("http 401") || err.contains("expired") || err.contains("invalid_grant") {
        if zh { "请重新登录" } else { "Sign in again" }
    } else if err.starts_with("http 429") {
        if zh { "请求频繁，请稍后重试" } else { "Rate limited" }
    } else if err.contains("timeout") || err.contains("timed out") {
        if zh { "请求超时" } else { "Timed out" }
    } else if zh { "获取失败" } else { "Update failed" }
}

fn progress_label(cx: &Cx) -> String {
    let dots = ["·", "··", "···"][(cx.now.timestamp_millis().div_euclid(350).rem_euclid(3)) as usize];
    format!("{} {dots}", if cx.lang == Lang::Zh { "刷新中" } else { "Updating" })
}

impl DockWidget for AiUsage {
    fn tile(&mut self, ui: &mut Ui, r: [f32; 4], span: Span) {
        let cx = ui.cx;
        let v = provider::view(cx, self.id);
        let Some(d) = v.data else {
            let busy = v.status == "refreshing";
            if ui.card(r, !busy) {
                ui.act(Act::Refresh(self.id.to_string()));
            }
            let x = provider::mark(ui, r, self.id, 22.0);
            let w = r[2] - x - 6.0;
            let cy = r[1] + r[3] * 0.5;
            let zh = cx.lang == Lang::Zh;
            let top = if busy || v.status == "loading" { self.name } else { retry_note(&v, zh) };
            let line = if busy { progress_label(cx) } else if zh { "点击重试".into() } else { "Retry".into() };
            let small = cx.size.small;
            ui.label(top, small, 600, ui.at(r, x, w), w, cy - 7.0, Align::Start, cx.theme.text);
            ui.label(&line, small, 500, ui.at(r, x, w), w, cy + 7.0, Align::Start, if busy { cx.theme.muted } else { AMBER });
            return;
        };
        let now = cx.now.timestamp_millis();
        let all = tiers(d);
        if v.status == "ok" {
            if let Some(t) = chart_tier(&all) {
                self.record(t, now);
            }
        }
        let click = ui.card(r, true);
        // No alert ring round the tile (removed on request: a red / amber outline clashed with the bar); the quota
        // toasts still warn at the thresholds.
        let one = span == Span::One;
        let s = if one { 26.0 } else { 24.0 };
        let cy = r[1] + r[3] / 2.0;
        let busy = v.status == "refreshing";
        let stale = v.status == "error";
        let icon = [ui.at(r, 4.0, s + 12.0), r[1], s + 12.0, r[3]];
        let x = if !busy && ui.hovered(icon) {
            ui.glyph(glyph::REFRESH, 15.0, icon[0] + icon[2] / 2.0, cy, cx.theme.text);
            10.0 + s + 8.0
        } else {
            provider::mark(ui, r, self.id, s)
        };
        if click {
            if ui.clicked(icon) && !busy {
                ui.act(Act::Refresh(self.id.to_string()));
            } else {
                ui.toggle_flyout = true;
            }
        }
        if busy || stale {
            let zh = cx.lang == Lang::Zh;
            let label = if busy {
                ["·","··","···"][cx.now.timestamp_millis().div_euclid(350).rem_euclid(3) as usize]
            } else if zh { "旧" } else { "!" };
            provider::badge(ui, r, s, label, if busy { GREEN } else { AMBER });
        }
        let w = r[2] - x - 10.0;
        let (text_c, muted, small) = (cx.theme.text, cx.theme.muted, cx.size.small);
        if one {
            let top = all.iter().filter(|t| !t.missing).max_by(|a, b| a.percent.total_cmp(&b.percent));
            let big = top.map_or_else(|| "--".to_string(), |t| t.percentage(cx.lang));
            let c = top.map_or(muted, |t| if t.key == "credits" { usage_color(t.percent, text_c) } else { t.color(text_c) });
            ui.label_ltr(&big, cx.size.font + 5.0, top.map_or(700, |t| t.weight()), ui.at(r, x, w), w, cy - crate::widgets::ls(6.0), if cx.rtl { Align::End } else { Align::Start }, c);
            let sub = top.map_or(self.name, |t| tier_label(cx, t));
            ui.label(sub, small, 400, ui.at(r, x, w), w, cy + crate::widgets::ls(9.0), Align::Start, muted);
            return;
        }
        let long = span == Span::Three;
        let shown = &all[..all.len().min(if long { 3 } else { 2 })];
        let cur = d.get("currency").and_then(Value::as_str).unwrap_or("USD");
        let balance = match (num(d, "balance"), num(d, "budget")) {
            (Some(b), Some(_)) => {
                let m = format::money(cx.lang, b, cur, false);
                // The word only fits on the wide card; the amount alone is clear next to the bar.
                Some(if long { cx.tf("ai.left", &[("amount", &m)]) } else { m })
            }
            _ => None,
        };
        let mut rows = shown.len() as f32;
        if shown.len() < 2 {
            rows += 1.0;
        }
        let pitch = small + 4.0;
        let mut ry = cy - (rows - 1.0) * pitch / 2.0;
        if shown.len() < 2 {
            let plan = text(d, "plan");
            parts(ui, r, x, w, ry, small, 600, &[(self.name, text_c), (plan, cx.theme.faint)]);
            ry += pitch;
        }
        for t in shown {
            let b = (t.key == "credits").then_some(balance.as_deref()).flatten();
            tier_row(ui, r, x, w, ry, t, now, long, b);
            ry += pitch;
        }
    }

    fn tick(&self, cx: &Cx, _open: bool) -> Option<f32> {
        if provider::view(cx, self.id).status == "refreshing" { return Some(0.35); }
        // Reset countdowns and the burn chart move by the minute.
        Some(super::clock::to_next_minute(cx))
    }

    fn needs(&self, _open: bool) -> Vec<Need> {
        vec![Need::Providers]
    }

    fn flyout_width(&self, cx: &Cx) -> Option<f32> {
        provider::view(cx, self.id).data.map(|_| 340.0)
    }

    fn flyout(&mut self, ui: &mut Ui, r: [f32; 4]) -> f32 {
        let cx = ui.cx;
        let v = provider::view(cx, self.id);
        let Some(d) = v.data else { return 0.0 };
        let now = cx.now.timestamp_millis();
        let all = tiers(d);
        let (text_c, muted, faint) = (cx.theme.text, cx.theme.muted, cx.theme.faint);
        let mut y = r[1];
        // Header: brand, name, plan, close.
        let hcy = y + 14.0;
        brand::brand(ui, self.id, ui.at(r, 0.0, 26.0), y + 1.0, 26.0);
        let nw = ui.measure(self.name, 14.0, 700) + 2.0;
        ui.label(self.name, 14.0, 700, ui.at(r, 34.0, nw), nw, hcy, Align::Start, text_c);
        let plan = text(d, "plan");
        if !plan.is_empty() {
            let pw = (ui.measure(plan, 11.0, 600) + 16.0).min(r[2] - 34.0 - nw - 8.0 - 36.0);
            let pr = [ui.at(r, 34.0 + nw + 8.0, pw), hcy - 10.0, pw, 20.0];
            ui.quad(Quad::new(pr[0], pr[1], pw, 20.0, cx.theme.card_hover).radius(10.0));
            ui.label(plan, 11.0, 600, pr[0], pw, hcy, Align::Center, text_c);
        }
        if ui.icon_button([ui.at(r, r[2] - 28.0, 28.0), y, 28.0, 28.0], glyph::CLOSE, 13.0, text_c, None) {
            ui.close_flyout = true;
        }
        y += 28.0 + 12.0;

        if v.status == "error" || v.status == "refreshing" {
            let zh = cx.lang == Lang::Zh;
            let note = if v.status == "refreshing" { progress_label(cx) } else {
                format!("{} · {}", retry_note(&v, zh), if zh { "显示上次数据" } else { "Last known data" })
            };
            ui.label(&note, 12.0, 600, r[0], r[2], y + 7.0, Align::Start, AMBER);
            y += 22.0;
        }
        let heading_text = if self.id == "grok" || self.id == "deepseek" {
            cx.t("ai.section.usage")
        } else if cx.lang == Lang::Zh { "剩余额度" } else { "Remaining quota" };
        heading(ui, r, y, heading_text);
        y += 12.0 + 8.0;
        let cur = d.get("currency").and_then(Value::as_str).unwrap_or("USD");
        for t in &all {
            let p = projection(t, now);
            let note = if let (true, Some(b)) = (t.key == "credits", num(d, "balance")) {
                cx.tf("ai.left", &[("amount", &format::money(cx.lang, b, cur, false))])
            } else if let Some(o) = p.as_ref().and_then(|p| p.out_at) {
                cx.tf("ai.outBy", &[("when", &when(cx, o))])
            } else if t.resets.is_some() {
                cx.tf("ai.resets", &[("when", &reset_label(cx, t, now, true))])
            } else {
                String::new()
            };
            let rcy = y + 8.0;
            let label = tier_label(cx, t);
            let lw = ui.measure(label, 12.5, 600) + 2.0;
            ui.label(label, 12.5, 600, ui.at(r, 0.0, lw), lw, rcy, Align::Start, text_c);
            let pct = t.percentage(cx.lang);
            ui.label_ltr(&pct, 12.5, t.weight(), ui.at(r, r[2] - 38.0, 38.0), 38.0, rcy, if cx.rtl { Align::Start } else { Align::End }, t.color(if t.missing { muted } else { text_c }));
            let room = r[2] - lw - 38.0 - 16.0;
            let c = if p.as_ref().is_some_and(|p| p.out_at.is_some()) { AMBER } else { muted };
            ui.label(&note, 11.5, 400, ui.at(r, lw + 8.0, room), room, rcy, Align::End, c);
            t.progress(ui, [r[0], y + 18.0, r[2], 6.0]);
            y += 18.0 + 6.0 + 10.0;
        }
        y += 2.0;

        if let Some(t) = chart_tier(&all) {
            if projection(t, now).is_some() {
                let panel_y = y;
                let week = t.window_secs.unwrap_or(0.0) >= 6.0 * 86_400.0;
                let inner = [r[0] + 10.0, y + 10.0, r[2] - 20.0, 0.0];
                // The panel goes under what follows: draw it first at its known height.
                ui.panel([r[0], panel_y, r[2], 10.0 + 12.0 + 8.0 + 104.0 + 20.0 + 10.0]);
                heading(ui, inner, inner[1], cx.t(if week { "ai.section.week" } else { "ai.section.window" }));
                let h = self.burn_chart(ui, inner[0], inner[1] + 20.0, inner[2], t, now);
                y = panel_y + 10.0 + 20.0 + h + 10.0 + 12.0;
            }
        }

        heading(ui, r, y, cx.t("ai.section.subscription"));
        let busy = v.status == "refreshing";
        let label = if busy { cx.t("common.loading") } else { cx.t("ai.refresh") };
        let bw = ui.measure(label, 12.0, 600) + 12.0 + 22.0;
        let br = [ui.at(r, r[2] - bw, bw), y + 8.0, bw, 28.0];
        let lw = r[2] - bw - 10.0;
        let plan = if plan.is_empty() { cx.t("ai.planUnknown").to_string() } else { plan.to_string() };
        ui.label(&plan, 12.5, 600, ui.at(r, 0.0, lw), lw, y + 22.0, Align::Start, text_c);
        ui.label(&cx.tf("ai.sourceCaption", &[("name", self.name)]), 11.0, 400, ui.at(r, 0.0, lw), lw, y + 37.0, Align::Start, faint);
        let fill = if ui.hovered(br) { cx.theme.track } else { cx.theme.card_hover };
        ui.quad(Quad::new(br[0], br[1], bw, 28.0, fill).radius(14.0));
        ui.glyph(glyph::REFRESH, 11.0, ui.at(br, 11.0, 12.0) + 6.0, br[1] + 14.0, text_c);
        ui.label(label, 12.0, 600, ui.at(br, 28.0, bw - 34.0), bw - 34.0, br[1] + 14.0, Align::Start, text_c);
        if !busy && ui.clicked(br) {
            ui.act(Act::Refresh(self.id.to_string()));
        }
        y + 46.0 - r[1]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = 3_600_000;

    fn tier(percent: f64, resets: i64, window_h: f64) -> Tier<'static> {
        Tier { key: "five_hour", label: "Session", percent, missing: false, resets: Some(resets), window_secs: Some(window_h * 3600.0) }
    }

    #[test]
    fn quota_colors_distinguish_empty_low_and_unknown() {
        for (remaining, color) in [(0.0, RED), (1.0, RED), (9.0, RED), (10.0, AMBER), (30.0, AMBER), (31.0, GREEN), (100.0, GREEN)] {
            let t = tier(100.0 - remaining, 5 * H, 5.0);
            assert_eq!(t.color(GREEN), color);
            assert_eq!(t.depleted(), remaining == 0.0);
            assert_eq!(t.weight(), if remaining == 0.0 { 800 } else { 700 });
        }
        let mut t = tier(99.9, 5 * H, 5.0);
        assert_eq!(t.percentage(Lang::Zh), "0%");
        assert!(t.depleted());
        t.missing = true;
        assert!(!t.depleted());
        assert_eq!(t.color(GREEN), GREEN);
        assert_eq!(t.percentage(Lang::Zh), "--");
        t.missing = false;
        t.key = "credits";
        assert!(!t.depleted());
        assert_eq!(t.color(GREEN), GREEN);
    }

    #[test]
    fn remaining_display_does_not_change_warning_inputs() {
        for (used, expected) in [(20.0, "80%"), (39.0, "61%"), (100.0, "0%"), (0.0, "100%")] {
            let t = tier(used, 5 * H, 5.0);
            assert_eq!(t.percentage(Lang::Zh), expected);
            assert_eq!(t.percent, used);
        }
        let v = serde_json::json!({"tiers":[{"key":"x","percent":0,"usageMissing":true},{"key":"credits","percent":12}]});
        let parsed = tiers(&v);
        assert_eq!(parsed[0].percentage(Lang::Zh), "--");
        assert_eq!(parsed[1].percentage(Lang::Zh), "12%");
        assert_eq!(usage_color(90.0, GREEN), AMBER);
        assert_eq!(usage_color(70.0, GREEN), AMBER);
    }

    #[test]
    fn retry_messages_do_not_display_raw_server_errors() {
        for (err, label) in [("HTTP 401: private", "请重新登录"), ("quota timeout", "请求超时"),
            ("HTTP 429: private", "请求频繁，请稍后重试"), ("network error: private", "获取失败")] {
            let v = provider::View { status: "error", error: Some(err), data: None };
            assert_eq!(retry_note(&v, true), label);
        }
    }

    #[test]
    fn detail_projection_predicts_depletion() {
        // 5 h window, 1 h in (20 % elapsed): 50 % used is 30 points ahead.
        let now = 10 * H;
        let t = tier(50.0, now + 4 * H, 5.0);
        let p = projection(&t, now).unwrap();
        assert_eq!((p.start, p.end), (9 * H, 14 * H));
        // 50 % in 1 h: the other 50 % lasts another hour, before the reset.
        assert_eq!(p.out_at, Some(11 * H));
        // 10 % in 1 h lasts 9 more hours: past the reset, no out time.
        assert_eq!(projection(&tier(10.0, now + 4 * H, 5.0), now).unwrap().out_at, None);
        // Outside the window: nothing to project.
        assert_eq!(projection(&t, 15 * H), None);
    }

    #[test]
    fn the_chart_follows_the_longest_window() {
        let ts = [tier(10.0, 5 * H, 5.0), tier(20.0, 100 * H, 168.0), Tier { key: "credits", label: "Credits", percent: 5.0, missing: false, resets: None, window_secs: None }];
        assert_eq!(chart_tier(&ts).map(|t| t.percent), Some(20.0));
        let weekly_then_opus = [tier(10.0, 5 * H, 5.0), tier(86.0, 100 * H, 168.0), tier(35.0, 90 * H, 168.0)];
        assert_eq!(chart_tier(&weekly_then_opus).map(|t| t.percent), Some(86.0), "equal windows keep the first");
        assert_eq!(usage_color(95.0, GREEN), RED);
        assert_eq!(usage_color(75.0, GREEN), AMBER);
        assert_eq!(usage_color(10.0, GREEN), GREEN);
    }
}
