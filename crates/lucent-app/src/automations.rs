//! The automations that end in a toast (AutomationEngine.ts + PrayerScheduler.ts): prayer reminders and adhans, AI
//! quota warnings (levels and burn-rate projection), the pre-meeting music pause, renewal reminders and revenue
//! milestones. When a rule fires is `lucent_core::automations`; this module turns it into toasts in the UI language.
//! Every alert fires once: its key is kept in `kv.toast_fired` for 45 days, like the WebView's localStorage.

use chrono::{DateTime, Local, TimeZone};
use lucent_core::automations::{self as core, Burns, Fired, Revenue};
use lucent_core::i18n::{Lang, ui, ui_dyn, ui_fill};
use lucent_core::storage::db::Db;
use lucent_core::storage::settings::Settings;
use serde_json::Value;

use crate::toast::{Toast, ToastAction};
use crate::widgets::data::{list, num, text};
use crate::widgets::{ai, format, prayer};

pub struct Automations {
    fired: Fired,
    burns: Burns,
    revenue: Revenue,
    pending: Vec<(&'static str, &'static str, String)>,
    pub reset_due: Option<std::time::Instant>,
    /// The song last seen playing (None until the first one).
    track: Option<String>,
}

/// What a calendar check asks for: toasts, a media pause, and when to look again.
#[derive(Default)]
pub struct CalendarOut {
    pub toasts: Vec<Toast>,
    pub pause: bool,
    pub next: Option<DateTime<Local>>,
}

impl Automations {
    pub fn load(db: &Db, now_ms: i64) -> Automations {
        Automations {
            fired: Fired::load(db.kv_get(core::KV_FIRED).as_deref(), now_ms),
            burns: Burns::load(db.kv_get(core::KV_BURN).as_deref()),
            revenue: Revenue::load(db.kv_get(core::KV_REVENUE).as_deref()),
            pending: Vec::new(),
            reset_due: None,
            track: None,
        }
    }

    /// Another song plays (`v` = the `media:state` event). Not the one already playing when Lucent starts, nor the same
    /// one after a pause.
    pub fn track(&mut self, v: &Value, on: bool) -> Option<Toast> {
        let title = text(v, "title");
        if text(v, "status") != "Playing" || title.is_empty() || self.track.as_deref() == Some(title) {
            return None;
        }
        let first = self.track.replace(title.to_string()).is_none();
        (on && !first).then(|| Toast::new("track", "track", title, Some(text(v, "artist").to_string())).lasting(5_000))
    }

    /// The `kv` documents to save, once something changed.
    pub fn take_saves(&mut self) -> Vec<(&'static str, String)> {
        [(core::KV_FIRED, self.fired.take_save()), (core::KV_BURN, self.burns.take_save()), (core::KV_REVENUE, self.revenue.take_save())]
            .into_iter()
            .filter_map(|(k, v)| Some((k, v?)))
            .collect()
    }

    /// Settings › Automations « Reset fired history ».
    pub fn reset_history(&mut self) {
        self.fired.clear();
        self.burns.clear();
        self.pending.clear();
        self.reset_due = None;
    }

    /// Prayer alerts due now (`data` = the `prayer` provider's data), each with « is the adhan » (the chime rings for
    /// those), and when the next one is due.
    pub fn prayer(&mut self, data: &Value, settings: &Settings, lang: Lang, now: DateTime<Local>) -> (Vec<(Toast, bool)>, Option<DateTime<Local>>) {
        let prefs = &settings.prayer;
        let (due, next) = prayer::due(data, &prefs.alerts, prefs.reminder_minutes, now);
        let place = [text(data, "name"), text(data, "city")].into_iter().find(|s| !s.is_empty()).unwrap_or_default().to_string();
        let mut out = Vec::new();
        for d in due {
            if !self.fired.once(&d.once, now.timestamp_millis()) {
                continue;
            }
            let name = ui_dyn(lang, &format!("prayer.{}", d.key)).unwrap_or(d.key);
            let time = format::time(lang, &settings.time_format, &d.at);
            out.push(if d.pre {
                let title = ui_fill(lang, "prayer.toast.soon", &[("name", name), ("minutes", &prefs.reminder_minutes.to_string())]);
                let sub = ui_fill(lang, "prayer.toast.at", &[("time", &time), ("place", &place)]);
                (Toast::new(format!("prayer-pre-{}-{}", d.date, d.key), "prayer", title, Some(sub)).lasting(12_000), false)
            } else {
                let title = if d.key == "sunrise" { ui_fill(lang, "prayer.toast.sunrise", &[("time", &time)]) } else { ui_fill(lang, "prayer.toast.now", &[("name", name), ("time", &time)]) };
                (Toast::new(format!("prayer-{}-{}", d.date, d.key), "prayer", title, Some(place.clone())).lasting(20_000), true)
            });
        }
        (out, next)
    }

    /// Only call for live successful reads. Check the previous cycle before
    /// record() discards expired samples, including after an overnight sleep.
    pub fn observe_reset(&mut self, id: &str, event: &Value, settings: &Settings, lang: Lang, now: i64) {
        if text(event, "status") != "ok" || settings.simulation { return; }
        let Some((id, provider)) = ai::provider(id) else { return };
        let data = &event["data"];
        if !matches!(id, "claude" | "chatgpt" | "gemini" | "glm" | "antigravity") { return; }
        let name = if id == "chatgpt" { "Codex" } else { provider };
        for t in list(data, "tiers") {
            let key = text(t, "key");
            let reset = text(t, "resetsAt");
            let Some(used) = num(t, "percent").filter(|v| (0.0..=100.0).contains(v)) else { continue };
            if key.is_empty() || t["usageMissing"] == true { continue; }
            let Ok(end) = DateTime::parse_from_rfc3339(reset) else { continue };
            if end.timestamp_millis() <= now { continue; }
            // Keep a single real observation separate from warning projections and simulation.
            let slot = format!("reset:{id}:{key}");
            let previous = self.burns.map.remove(&slot).and_then(|mut v| v.pop());
            self.burns.record(&slot, used, Some(reset), now);
            let Some(old) = previous else { continue };
            let Some(until) = old.reset.and_then(|s| DateTime::parse_from_rfc3339(&s).ok()) else { continue };
            let at = until.timestamp_millis();
            if old.t >= at || now < at || used >= old.p || !settings.automations.ai_reset.allows(id) {
                continue;
            }
            if !self.fired.once(&format!("restored:{id}:{key}:{at}"), now) { continue; }
            let label = ui_dyn(lang, &format!("tier.{key}")).unwrap_or(text(t, "label"));
            let left = ui_fill(lang, "ai.left", &[("amount", &format::percent(lang, 100.0 - used))]);
            let line = format!("{name} · {label} · {left}");
            self.pending.push((id, name, line));
            self.reset_due.get_or_insert_with(|| std::time::Instant::now() + std::time::Duration::from_secs(5));
        }
    }

    pub fn take_reset(&mut self, settings: &Settings, lang: Lang) -> Option<Toast> {
        self.reset_due = None;
        let mut lines = Vec::new();
        let mut names = Vec::new();
        for (id, name, line) in self.pending.drain(..) {
            if !settings.automations.ai_reset.allows(id) { continue; }
            if !names.contains(&name) { names.push(name); }
            lines.push(line);
        }
        let detail = if lines.len() > 1 { names.join(", ") } else { lines.pop()? };
        Some(Toast::new("ai-restored", "success", ui(lang, "settings.aiQuotaRestored"), Some(detail)).lasting(5_000))
    }

    /// AI quota warnings for one provider's usage data (`onAiUsage`): one toast per level per reset window, or one
    /// when the burn rate runs the tier out before its reset within the rule's horizon.
    pub fn ai(&mut self, id: &str, data: &Value, settings: &Settings, lang: Lang, now: DateTime<Local>) -> Vec<Toast> {
        let rule = &settings.automations.ai_limit_warning;
        let Some((_, provider)) = ai::provider(id) else { return Vec::new() };
        if !rule.enabled {
            return Vec::new();
        }
        let now_ms = now.timestamp_millis();
        let mut out = Vec::new();
        for t in list(data, "tiers") {
            let percent = num(t, "percent").unwrap_or(0.0);
            let key = text(t, "key");
            let resets = Some(text(t, "resetsAt")).filter(|r| !r.is_empty());
            let alert = {
                let samples = self.burns.record(&format!("{id}:{key}"), percent, resets, now_ms);
                core::ai_alert(id, key, percent, resets, samples, rule, now_ms)
            };
            let Some(alert) = alert.filter(|a| self.fired.once(&a.once, now_ms)) else { continue };
            let critical = alert.level == Some(core::AiLevel::Critical);
            out.push(ai_toast(lang, &settings.time_format, provider, key, text(t, "label"), percent, alert.depletion, resets, critical, now));
        }
        out
    }

    /// Rules 1 and 4 on the calendar feed (`onCalendarTick`): the music pause before a meeting (only while something
    /// plays) and renewal reminders, plus when an event next enters a window.
    pub fn calendar(&mut self, data: &Value, settings: &Settings, lang: Lang, playing: bool, now: DateTime<Local>) -> CalendarOut {
        let rules = &settings.automations;
        let events = core::upcoming(data, now);
        let now_ms = now.timestamp_millis();
        let mut out = CalendarOut { next: core::next_check(&events, rules, now), ..CalendarOut::default() };
        for e in core::meeting_due(&events, &rules.pre_meeting_pause, playing, now) {
            if self.fired.once(&format!("meeting:{}", e.uid), now_ms) {
                out.pause = true;
                out.toasts.push(meeting_toast(lang, &settings.time_format, e, rules.pre_meeting_pause.minutes));
            }
        }
        for e in core::renewal_due(&events, &rules.renewal_reminder, now) {
            if self.fired.once(&format!("renewal:{}", e.uid), now_ms) {
                out.toasts.push(renewal_toast(lang, &settings.time_format, e, now));
            }
        }
        out
    }

    /// Rule 3 (`onRevenue`): the largest milestone the 30-day revenue just crossed, once per 30 days.
    pub fn revenue(&mut self, id: &str, data: &Value, settings: &Settings, lang: Lang, now_ms: i64) -> Option<Toast> {
        if !core::REVENUE_PROVIDERS.contains(&id) {
            return None;
        }
        let total = num(data, "total30d")?;
        let previous = self.revenue.swap(id, total);
        let rule = &settings.automations.revenue_milestone;
        let crossed = core::milestone_crossed(previous.filter(|_| rule.enabled)?, total, &rule.milestones)?;
        if !self.fired.once(&format!("revenue:{id}:{crossed}:{}", core::revenue_bucket(now_ms)), now_ms) {
            return None;
        }
        let sub = [ui(lang, "toast.revenue.subtitle"), text(data, "provider")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        let title = ui_fill(lang, "toast.revenue.title", &[("amount", &format::money(lang, crossed, text(data, "currency"), false))]);
        Some(Toast::new(format!("revenue-{id}-{crossed}"), "revenue", title, Some(sub)).lasting(12_000))
    }
}

fn open_or_calendar(url: Option<&String>) -> ToastAction {
    ToastAction::Open { target: url.cloned().unwrap_or_else(|| "calendar-app".into()) }
}

fn meeting_toast(lang: Lang, time_format: &str, e: &core::Upcoming, minutes: u32) -> Toast {
    Toast {
        action_label: Some(ui(lang, "toast.meeting.action").into()),
        action: Some(open_or_calendar(e.url.as_ref())),
        ..Toast::new(
            format!("meeting-{}", e.uid),
            "calendar",
            ui_fill(lang, "toast.meeting.title", &[("title", &e.title), ("minutes", &minutes.to_string())]),
            Some(ui_fill(lang, "toast.meeting.subtitle", &[("time", &format::time(lang, time_format, &e.start))])),
        )
        .lasting(12_000)
    }
}

/// Keep or cancel: « Garder » acknowledges (this occurrence never fires again), « Résilier » opens the subscription's
/// page from the event, else the calendar.
fn renewal_toast(lang: Lang, time_format: &str, e: &core::Upcoming, now: DateTime<Local>) -> Toast {
    let today = now.date_naive();
    let when = if e.all_day {
        format::start_time(lang, time_format, e.start.naive_local(), true, today)
    } else {
        ui_fill(lang, "toast.renewal.subtitle", &[("time", &format::time(lang, time_format, &e.start))])
    };
    let prompt = ui(lang, if e.recurring { "toast.renewal.promptRecurring" } else { "toast.renewal.prompt" });
    Toast {
        action_label: Some(ui(lang, "toast.renewal.keep").into()),
        action: Some(ToastAction::Dismiss),
        secondary_label: Some(ui(lang, "toast.renewal.cancel").into()),
        secondary_action: Some(open_or_calendar(e.url.as_ref())),
        ..Toast::new(
            format!("renewal-{}", e.uid),
            "renewal",
            ui_fill(lang, "toast.renewal.title", &[("title", &e.title), ("day", &format::relative_day(lang, e.start.date_naive(), today))]),
            Some(format!("{when} · {prompt}")),
        )
        .lasting(20_000)
    }
}

/// `fireAiWarning`. Tier names come from the providers in English; known tiers are localized by key.
#[allow(clippy::too_many_arguments)]
fn ai_toast(lang: Lang, time_format: &str, provider: &str, key: &str, label: &str, percent: f64, depletion: Option<i64>, resets: Option<&str>, critical: bool, now: DateTime<Local>) -> Toast {
    let tier = ui_dyn(lang, &format!("tier.{key}")).unwrap_or(label);
    let day_time = |at: DateTime<Local>| format::start_time(lang, time_format, at.naive_local(), false, now.date_naive());
    let title = if percent >= 100.0 {
        ui_fill(lang, "toast.ai.reached", &[("provider", provider), ("tier", tier)])
    } else if critical {
        ui_fill(lang, "toast.ai.critical", &[("provider", provider), ("tier", tier), ("percent", &format::percent(lang, percent))])
    } else if let Some(at) = depletion.and_then(|d| Local.timestamp_millis_opt(d).single()) {
        ui_fill(lang, "toast.ai.title", &[("provider", provider), ("tier", tier), ("when", &day_time(at))])
    } else {
        ui_fill(lang, "toast.ai.titleSoon", &[("provider", provider), ("tier", tier)])
    };
    let reset = match resets.and_then(|r| DateTime::parse_from_rfc3339(r).ok()) {
        Some(r) => day_time(r.with_timezone(&Local)),
        None => ui(lang, "toast.ai.nextCycle").to_string(),
    };
    Toast::new(format!("ai-{provider}-{key}{}", if critical { "-critical" } else { "" }), "ai", title, Some(ui_fill(lang, "toast.ai.subtitle", &[("reset", &reset)]))).lasting(14_000)
}

/// Settings › Automations « Test »: the rule's toast with sample data (`test`), and the line Settings shows after.
pub fn test(rule: &str, settings: &Settings, lang: Lang, playing: bool, now: DateTime<Local>) -> Option<(Toast, String)> {
    let tf = &settings.time_format;
    let n = now.timestamp_millis();
    let sample = |title: &'static str, minutes: i64, recurring: bool| core::Upcoming {
        uid: format!("test-{n}"),
        title: ui(lang, title).into(),
        start: now + chrono::Duration::minutes(minutes),
        all_day: false,
        url: None,
        recurring,
    };
    Some(match rule {
        "preMeetingPause" => {
            let t = meeting_toast(lang, tf, &sample("toast.test.sampleMeeting", 5, false), settings.automations.pre_meeting_pause.minutes);
            (t, ui(lang, if playing { "toast.test.meetingPaused" } else { "toast.test.meeting" }).into())
        }
        "aiLimitWarning" => {
            let at = (now.date_naive() + chrono::Duration::days(1)).and_hms_opt(16, 0, 0).and_then(|d| Local.from_local_datetime(&d).earliest())?;
            let reset = (at + chrono::Duration::hours(41)).date_naive().and_hms_opt(9, 0, 0).and_then(|d| Local.from_local_datetime(&d).earliest())?;
            let t = ai_toast(lang, tf, "Claude", "seven_day", "Weekly", 88.0, Some(at.timestamp_millis()), Some(&reset.to_rfc3339()), false, now);
            (t, ui(lang, "toast.test.ai").into())
        }
        "revenueMilestone" => {
            let title = ui_fill(lang, "toast.revenue.title", &[("amount", &format::money(lang, 3000.0, "USD", false))]);
            (Toast::new(format!("revenue-test-{n}"), "revenue", title, Some(ui(lang, "toast.revenue.subtitle").into())).lasting(10_000), ui(lang, "toast.test.revenue").into())
        }
        "renewalReminder" => (renewal_toast(lang, tf, &sample("toast.test.sampleRenewal", 20 * 60, true), now), ui(lang, "toast.test.renewal").into()),
        _ => return None,
    })
}

/// The provider a `provider:update` event is about: its name is in the payload, never in the topic.
pub fn provider_of<'a>(topic: &str, v: &'a Value) -> Option<&'a str> {
    (topic == "provider:update").then(|| text(v, "id"))
}

/// Toasts for results that come back as events: a failed act, an ejected drive.
pub fn from_event(topic: &str, v: &Value, usb: &Value, lang: Lang) -> Option<Toast> {
    match topic {
        "act:failed" => {
            let what = text(v, "what");
            // The act's code name, in the UI language when it has one.
            let action = ui_dyn(lang, &format!("act.{what}")).unwrap_or(what);
            Some(Toast::new(format!("act-{what}"), "warning", ui_fill(lang, "sysmenu.failed", &[("action", action)]), Some(text(v, "error").to_string())))
        }
        "usb:ejected" => {
            let id = text(v, "id");
            let drive = usb.as_array().into_iter().flatten().find(|d| text(d, "id") == id).map(|d| {
                let label = [text(d, "label"), ui(lang, "usb.drive")].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
                format!("{label} ({})", text(d, "letter"))
            });
            Some(match v.get("error").and_then(Value::as_str) {
                None => Toast::new(format!("usb-{id}"), "success", ui(lang, "usb.safe"), drive),
                Some("Device is currently in use") => Toast::new(format!("usb-{id}"), "warning", ui(lang, "usb.inUse"), drive),
                Some(e) => Toast::new(format!("usb-{id}"), "warning", ui_fill(lang, "sysmenu.failed", &[("action", ui(lang, "usb.eject"))]), Some(e.to_string())),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fresh() -> Automations {
        Automations { fired: Fired::default(), burns: Burns::default(), revenue: Revenue::default(), pending: Vec::new(), reset_due: None, track: None }
    }

    #[test]
    fn a_new_song_is_announced_once() {
        let mut a = fresh();
        let song = |title: &str, status: &str| json!({ "title": title, "artist": "Nina", "status": status });
        assert_eq!(a.track(&song("One", "Playing"), true), None, "already playing when Lucent started");
        assert_eq!(a.track(&song("Two", "Changing"), true), None);
        let t = a.track(&song("Two", "Playing"), true).expect("a new song");
        assert_eq!((t.title.as_str(), t.subtitle.as_deref()), ("Two", Some("Nina")));
        assert_eq!(a.track(&song("Two", "Paused"), true), None);
        assert_eq!(a.track(&song("Two", "Playing"), true), None, "the same one after a pause");
        assert_eq!(a.track(&song("Three", "Playing"), false), None, "off by default");
        assert!(!Settings::default().automations.track_toast);
        assert_eq!(a.track(&json!({ "status": "Playing" }), true), None);
    }

    #[test]
    fn provider_events_name_their_provider_in_the_payload() {
        assert_eq!(provider_of("provider:update", &json!({ "id": "prayer" })), Some("prayer"));
        assert_eq!(provider_of("media:state", &json!({ "id": "prayer" })), None);
    }

    #[test]
    fn quota_reset_defaults_and_saved_preferences() {
        assert!(!Settings::default().automations.ai_reset.sound, "silent until asked for");
        let (mut old, _) = Settings::parse(r#"{"altTab":true}"#);
        assert!(old.alt_tab && old.automations.ai_reset.enabled);
        old.automations.ai_reset.glm = false;
        old.automations.ai_reset.sound = true;
        let (saved, _) = Settings::parse(&serde_json::to_string(&old).unwrap());
        assert!(saved.alt_tab && !saved.automations.ai_reset.glm && saved.automations.ai_reset.sound);
    }

    fn usage(id: &str, p: f64, end: i64) -> Value {
        let reset = chrono::Utc.timestamp_millis_opt(end).unwrap().to_rfc3339();
        json!({"id": id, "status":"ok", "data":{"tiers":[
            {"key":"five_hour","label":"5h","percent":p,"resetsAt":reset}
        ]}})
    }

    #[test]
    fn antigravity_reset_can_be_disabled_separately() {
        let mut s = Settings::default();
        let mut a = fresh();
        s.automations.ai_reset.antigravity = false;
        a.observe_reset("antigravity", &usage("antigravity", 90.0, 1000), &s, Lang::Zh, 1);
        a.observe_reset("antigravity", &usage("antigravity", 0.0, 2000), &s, Lang::Zh, 1001);
        assert!(a.take_reset(&s, Lang::Zh).is_none());
        assert!(s.automations.ai_reset.allows("gemini"));
    }

    #[test]
    fn quota_reset_after_sleep_merges_and_deduplicates() {
        let mut a = fresh();
        let mut s = Settings::default();
        s.automations.ai_limit_warning.enabled = false;
        let end = 3_600_000;
        for id in ["claude","chatgpt","gemini","glm","antigravity"] {
            a.observe_reset(id, &usage(id, 30.0, end), &s, Lang::Zh, 1);
        }
        assert!(a.reset_due.is_none());
        let stored = a.burns.take_save().unwrap();
        a = fresh();
        a.burns = Burns::load(Some(&stored));
        for id in ["claude","chatgpt","gemini","glm","antigravity"] {
            let v = usage(id, 2.0, 12 * end);
            a.observe_reset(text(&v, "id"), &v, &s, Lang::Zh, 10 * end);
            a.observe_reset(text(&v, "id"), &v, &s, Lang::Zh, 10 * end + 1);
        }
        let t = a.take_reset(&s, Lang::Zh).unwrap();
        assert_eq!(t.duration_ms, Some(5000));
        assert_eq!(t.subtitle.unwrap(), "Claude, Codex, Gemini, GLM, Antigravity");
        assert!(a.take_reset(&s, Lang::Zh).is_none() && a.reset_due.is_none());
    }

    #[test]
    fn quota_reset_requires_fresh_evidence_and_enabled_rule() {
        for mode in ["early","error","simulated","unused","unchanged","off","muted_provider","missing","no_time","valid"] {
            let mut a = fresh();
            let mut s = Settings::default();
            s.automations.ai_reset.enabled = mode != "off";
            s.automations.ai_reset.claude = mode != "muted_provider";
            let p = if mode == "unused" { 0.0 } else { 30.0 };
            a.observe_reset("claude", &usage("claude", p, 1000), &s, Lang::Zh, 1);
            let mut v = usage("claude", if mode == "unchanged" { p } else { 0.0 }, 3000);
            match mode {
                "error" | "simulated" => v["status"] = json!(mode),
                "missing" => v["data"]["tiers"][0]["usageMissing"] = json!(true),
                "no_time" => v["data"]["tiers"][0]["resetsAt"] = Value::Null,
                _ => {}
            }
            a.observe_reset(text(&v, "id"), &v, &s, Lang::Zh, if mode == "early" { 999 } else { 1001 });
            let result = a.take_reset(&s, Lang::Zh);
            assert_eq!(result.is_some(), mode == "valid", "{mode}");
            if let Some(t) = result { assert!(t.subtitle.unwrap().contains("100%")); }
        }
    }

    #[test]
    fn an_ai_level_warns_once_per_reset_window() {
        let mut a = fresh();
        let s = Settings::default();
        let now = Local.with_ymd_and_hms(2026, 12, 6, 10, 0, 0).unwrap();
        let d = |p: f64, reset: &str| json!({ "tiers": [{ "key": "weekly", "label": "Weekly", "percent": p, "resetsAt": reset }] });
        let r1 = "2026-12-08T10:00:00Z";
        assert!(a.ai("claude", &d(40.0, r1), &s, Lang::En, now).is_empty());
        assert_eq!(a.ai("claude", &d(s.automations.ai_limit_warning.threshold_percent + 1.0, r1), &s, Lang::En, now).len(), 1);
        assert!(a.ai("claude", &d(s.automations.ai_limit_warning.threshold_percent + 2.0, r1), &s, Lang::En, now).is_empty(), "same level, same window");
        let crit = a.ai("claude", &d(100.0, r1), &s, Lang::En, now);
        assert_eq!(crit.len(), 1);
        assert!(crit[0].title.contains("reached"), "{}", crit[0].title);
        assert_eq!(a.ai("claude", &d(100.0, "2026-12-15T10:00:00Z"), &s, Lang::En, now).len(), 1, "a new window warns again");
        assert!(a.ai("nope", &d(100.0, r1), &s, Lang::En, now).is_empty());
        let saves = a.take_saves();
        assert!(saves.iter().any(|(k, _)| *k == core::KV_FIRED) && saves.iter().any(|(k, _)| *k == core::KV_BURN));
    }

    #[test]
    fn a_fast_burn_warns_before_any_level() {
        let mut a = fresh();
        let s = Settings::default();
        let t0 = Local.with_ymd_and_hms(2026, 12, 6, 10, 0, 0).unwrap();
        let d = |p: f64| json!({ "tiers": [{ "key": "five_hour", "label": "5h", "percent": p, "resetsAt": "2026-12-07T14:00:00Z" }] });
        assert!(a.ai("claude", &d(40.0), &s, Lang::En, t0).is_empty());
        let out = a.ai("claude", &d(60.0), &s, Lang::En, t0 + chrono::Duration::minutes(10));
        assert_eq!(out.len(), 1, "20 points in 10 min: out in 20 min");
        assert!(out[0].title.contains("Claude"), "{}", out[0].title);
    }

    #[test]
    fn the_calendar_pauses_music_once_and_reminds_renewals() {
        let mut a = fresh();
        let s = Settings::default();
        let now = Local.with_ymd_and_hms(2026, 12, 6, 10, 0, 0).unwrap();
        let at = |m: i64| (now + chrono::Duration::minutes(m)).to_rfc3339();
        let data = json!({ "events": [
            { "uid": "m", "title": "Standup", "start": at(1), "allDay": false, "url": "https://meet.example/x" },
            { "uid": "r", "title": "Netflix renewal", "start": at(600), "allDay": false, "recurring": true },
        ]});
        let quiet = a.calendar(&data, &s, Lang::En, false, now);
        assert!(!quiet.pause && quiet.toasts.len() == 1, "nothing plays: the renewal only");
        assert_eq!(quiet.toasts[0].secondary_label.as_deref(), Some(ui(Lang::En, "toast.renewal.cancel")));
        let out = a.calendar(&data, &s, Lang::En, true, now);
        assert!(out.pause && out.toasts.len() == 1);
        assert_eq!(out.toasts[0].action, Some(ToastAction::Open { target: "https://meet.example/x".into() }));
        assert!(!a.calendar(&data, &s, Lang::En, true, now).pause, "once per event");
    }

    #[test]
    fn revenue_needs_a_previous_reading_and_a_crossing() {
        let mut a = fresh();
        let s = Settings::default();
        let d = |t: f64| json!({ "total30d": t, "currency": "USD", "provider": "Stripe" });
        assert!(a.revenue("stripe", &d(2500.0), &s, Lang::En, 0).is_none(), "first reading");
        let t = a.revenue("stripe", &d(3100.0), &s, Lang::En, 0).unwrap();
        assert!(t.subtitle.unwrap().ends_with("· Stripe"));
        assert!(a.revenue("stripe", &d(3200.0), &s, Lang::En, 0).is_none());
        assert!(a.revenue("github", &d(9e9), &s, Lang::En, 0).is_none(), "not a revenue provider");
    }

    #[test]
    fn every_rule_has_a_test_toast() {
        let s = Settings::default();
        let now = Local.with_ymd_and_hms(2026, 12, 6, 10, 0, 0).unwrap();
        for rule in ["preMeetingPause", "aiLimitWarning", "revenueMilestone", "renewalReminder"] {
            let (t, msg) = test(rule, &s, Lang::Fr, false, now).unwrap();
            assert!(!t.title.is_empty() && !msg.is_empty(), "{rule}");
        }
        assert!(test("nope", &s, Lang::En, false, now).is_none());
    }

    #[test]
    fn eject_results_name_the_drive() {
        let usb = json!([{ "id": "USB\\1", "letter": "E:", "label": "KEY" }]);
        let ok = from_event("usb:ejected", &json!({ "id": "USB\\1", "error": null }), &usb, Lang::En).unwrap();
        assert_eq!((ok.kind.as_deref(), ok.subtitle.as_deref()), (Some("success"), Some("KEY (E:)")));
        let busy = from_event("usb:ejected", &json!({ "id": "USB\\1", "error": "Device is currently in use" }), &usb, Lang::En).unwrap();
        assert_eq!(busy.kind.as_deref(), Some("warning"));
        let failed = from_event("act:failed", &json!({ "what": "volume", "error": "no device" }), &Value::Null, Lang::En).unwrap();
        assert_eq!(failed.title, "volume failed");
    }
}
