//! Diagnostics shared with the native app: the error / activity rings, the settings diff for the trail, the
//! sanitizer (profile path, user name, keys and tokens masked before anything is shown or saved), the monitor list
//! and the exit.log tail. A copy of the Tauri-free half of `src-tauri/src/diagnostics.rs` (that crate keeps its own
//! until it re-exports this one); the snapshot itself is assembled by each app, which knows its windows and GPU.

use std::collections::VecDeque;

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{Value, json};

const RING: usize = 50;
const MASK: &str = "***REDACTED***";

static ERRORS: Lazy<Mutex<VecDeque<Value>>> = Lazy::new(|| Mutex::new(VecDeque::with_capacity(RING)));
static ACTIVITY: Lazy<Mutex<VecDeque<Value>>> = Lazy::new(|| Mutex::new(VecDeque::with_capacity(RING)));
static STARTED: Lazy<std::time::Instant> = Lazy::new(std::time::Instant::now);

/// Starts the uptime clock (called first thing in `main`; lazily it would start at the first report).
pub fn mark_start() {
    Lazy::force(&STARTED);
}

/// Seconds since `mark_start`.
pub fn uptime_secs() -> u64 {
    STARTED.elapsed().as_secs()
}

/// The error ring, oldest first.
pub fn errors() -> Vec<Value> {
    ERRORS.lock().iter().cloned().collect()
}

/// The activity trail, oldest first.
pub fn activity() -> Vec<Value> {
    ACTIVITY.lock().iter().cloned().collect()
}

/// Keep an error or warning (backend, or a page via `report_client_error`) for the next report. The last 50 only.
pub fn note(source: &str, level: &str, message: &str) {
    let message: String = message.chars().take(600).collect();
    let mut ring = ERRORS.lock();
    if ring.back().is_some_and(|last| last["message"] == message.as_str() && last["source"] == source) {
        return;
    }
    if ring.len() == RING {
        ring.pop_front();
    }
    ring.push_back(json!({ "at": chrono::Local::now().format("%H:%M:%S").to_string(), "source": source, "level": level, "message": message }));
}

/// One of Lucent's own actions, for the report's « what happened before » trail (memory only, the last 50; a repeat of
/// the last one counts up). Only code names: never keystrokes, window titles or other apps' content.
/// `source`: a window label for clicks / menus, "settings", "winkey", "hotkey", or "system" for state changes.
pub fn action(source: &str, what: &str) {
    let what: String = what.chars().take(240).collect();
    let at = chrono::Local::now().format("%H:%M:%S").to_string();
    let mut ring = ACTIVITY.lock();
    if let Some(last) = ring.back_mut().filter(|last| last["what"] == what.as_str() && last["source"] == source) {
        last["times"] = json!(last["times"].as_u64().unwrap_or(1) + 1);
        last["at"] = json!(at);
        return;
    }
    if ring.len() == RING {
        ring.pop_front();
    }
    ring.push_back(json!({ "at": at, "source": source, "what": what, "times": 1 }));
}

/// « settings changed: theme "rose" -> "white", accounts »: whitelisted settings with their values, the rest by name. Pure.
pub fn settings_changes(before: &Value, after: &Value) -> Option<String> {
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else { return None };
    // Sorted: the map's order depends on serde_json's `preserve_order` feature.
    let mut parts: Vec<String> = after
        .iter()
        .filter(|(key, value)| before.get(*key) != Some(*value))
        .map(|(key, value)| match before.get(key) {
            Some(old) if SETTINGS_KEYS.contains(&key.as_str()) => format!("{key} {old} -> {value}"),
            _ => key.clone(),
        })
        .collect();
    parts.sort();
    (!parts.is_empty()).then(|| format!("settings changed: {}", parts.join(", ")))
}

/// A saved settings document, into the trail.
pub fn settings_saved<T: serde::Serialize>(before: &T, after: &T) {
    if let (Ok(before), Ok(after)) = (serde_json::to_value(before), serde_json::to_value(after)) {
        if let Some(what) = settings_changes(&before, &after) {
            action("settings", &what);
        }
    }
}

/// Mask what must not leave the PC: the profile folder, the user name, keys and tokens. Pure.
pub fn sanitize(text: &str, profile: Option<&str>, user: Option<&str>) -> String {
    let mut out = text.to_string();
    if let Some(profile) = profile.filter(|p| p.len() > 3) {
        out = replace_ci(&out, profile, "%USERPROFILE%");
        out = replace_ci(&out, &profile.replace('\\', "/"), "%USERPROFILE%");
    }
    if let Some(user) = user.filter(|u| u.chars().count() >= 3) {
        out = replace_ci(&out, user, "<user>");
    }
    mask_secrets(&out)
}

fn replace_ci(text: &str, needle: &str, with: &str) -> String {
    let lower = text.to_lowercase();
    let needle = needle.to_lowercase();
    // to_lowercase can change byte lengths (non-ASCII): only replace when offsets line up.
    if needle.is_empty() || lower.len() != text.len() {
        return text.replace(&needle, with);
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(i) = lower[at..].find(&needle) {
        out.push_str(&text[at..at + i]);
        out.push_str(with);
        at += i + needle.len();
    }
    out.push_str(&text[at..]);
    out
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '_' | '=' | '-' | '.' | '~')
}

/// `key=value` / `Bearer value` after a secret-sounding word, and long opaque runs (API keys, JWTs, base64 blobs).
fn mask_secrets(text: &str) -> String {
    const WORDS: [&str; 9] = ["api_key", "apikey", "api-key", "token", "secret", "password", "passwd", "authorization", "bearer"];
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = text.to_lowercase().chars().collect();
    let words: Vec<Vec<char>> = WORDS.iter().map(|w| w.chars().collect()).collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let word = if lower.len() == chars.len() { words.iter().find(|w| lower[i..].starts_with(w)) } else { None };
        if let Some(word) = word {
            let end = i + word.len();
            let mut start = end;
            while start < chars.len() && matches!(chars[start], ' ' | ':' | '=' | '"' | '\'') {
                start += 1;
            }
            let mut k = start;
            while k < chars.len() && !chars[k].is_whitespace() && !matches!(chars[k], '"' | '\'' | ',' | ';' | '&' | '}') {
                k += 1;
            }
            let value: String = lower[start..k].iter().collect();
            // « Authorization: Bearer x »: the value is « Bearer », whose own value is the secret (next turn).
            if start > end && WORDS.contains(&value.as_str()) {
                out.extend(&chars[i..start]);
                i = start;
                continue;
            }
            if start > end && k - start >= 4 {
                out.extend(&chars[i..start]);
                out.push_str(MASK);
                i = k;
                continue;
            }
        }
        if token_char(chars[i]) {
            let start = i;
            while i < chars.len() && token_char(chars[i]) {
                i += 1;
            }
            let run = &chars[start..i];
            let letters = run.iter().any(|c| c.is_ascii_alphabetic());
            let digits = run.iter().any(|c| c.is_ascii_digit());
            if run.len() >= 32 && letters && digits {
                out.push_str(MASK);
            } else {
                out.extend(run);
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn sanitize_value(value: &mut Value, profile: Option<&str>, user: Option<&str>) {
    match value {
        Value::String(s) => *s = sanitize(s, profile, user),
        Value::Array(items) => items.iter_mut().for_each(|v| sanitize_value(v, profile, user)),
        Value::Object(map) => map.values_mut().for_each(|v| sanitize_value(v, profile, user)),
        _ => {}
    }
}

/// Appearance and behaviour settings only: no location, accounts, providers, paths or custom CSS.
const SETTINGS_KEYS: [&str; 44] = [
    "theme", "size", "position", "monitorPinned", "taskbarMode", "hideOnFullscreen", "fullscreenDwellReveal", "autoHideDock",
    "dockAllMonitors", "glassAllMonitors", "macosWindowAnimation", "windowAnimationStyle", "windowAnimationSpeed", "glassTint",
    "simulation", "doNotDisturb", "launchAtLogin", "ecoMode", "language", "glassFrostLevel", "clearMode", "musicAmbiance",
    "glassBulge", "iconMagnify", "soundWave", "musicBulge", "captureVisible", "disabledModules", "appsScope", "winKeySearch", "winKeyMenu", "altTab", "altTabHover", "adminKeys", "searchHotkey", "windowOverlap",
    "dockOffset", "fullWidth", "barOutline", "startButtonWidth", "startButtonFit", "dockRadius", "glassRefraction", "schema",
];

/// Every monitor: device, primary, rect, work area, refresh rate and effective DPI scale.
pub fn monitors() -> Vec<Value> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
    };
    use windows::core::{BOOL, PCWSTR};
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<Value>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info as *mut MONITORINFOEXW as *mut _) }.as_bool() {
            let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
            let hz = unsafe { EnumDisplaySettingsW(PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool().then_some(mode.dmDisplayFrequency);
            let (m, w) = (info.monitorInfo.rcMonitor, info.monitorInfo.rcWork);
            let (mut dx, mut dy) = (0u32, 0u32);
            let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForMonitor(monitor, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_ok().then_some(dx);
            out.push(json!({
                "device": crate::win32::from_wide(&info.szDevice),
                "primary": info.monitorInfo.dwFlags & 1 != 0,
                "rect": [m.left, m.top, m.right - m.left, m.bottom - m.top],
                "workArea": [w.left, w.top, w.right - w.left, w.bottom - w.top],
                "refreshHz": hz,
                "scale": dpi.map(|d| d as f64 / 96.0),
            }));
        }
        true.into()
    }
    let mut out: Vec<Value> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut Vec<Value> as isize));
    }
    out
}

/// Last lines of `%APPDATA%\lucent\exit.log` (quits, panics, DXGI failures, watchdog notes).
pub fn exit_log_tail(lines: usize) -> Vec<String> {
    let Some(path) = std::env::var_os("APPDATA").map(|a| std::path::PathBuf::from(a).join("lucent").join("exit.log")) else { return Vec::new() };
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].iter().map(|l| l.to_string()).collect()
}

/// Mask the profile path and user name of this session (`USERPROFILE`, `USERNAME`) and every key / token in `v`.
pub fn sanitize_snapshot(v: &mut Value) {
    let profile = std::env::var("USERPROFILE").ok();
    let user = std::env::var("USERNAME").ok();
    sanitize_value(v, profile.as_deref(), user.as_deref());
}

/// The whitelisted appearance / behaviour keys of a settings document, plus two booleans that say only whether a
/// custom CSS and a Start picture are set.
pub fn picked_settings(settings: &Value) -> Value {
    let mut picked = serde_json::Map::new();
    for key in SETTINGS_KEYS {
        if let Some(v) = settings.get(key) {
            picked.insert(key.to_string(), v.clone());
        }
    }
    picked.insert("customCss".into(), json!(settings.get("customCss").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())));
    picked.insert("startButtonImage".into(), json!(settings.get("startButtonImagePath").and_then(Value::as_str).is_some_and(|s| !s.is_empty())));
    Value::Object(picked)
}

/// Writes `text`, sanitized once more, to `path`.
pub fn write(path: &std::path::Path, text: &str) -> Result<(), String> {
    let profile = std::env::var("USERPROFILE").ok();
    let user = std::env::var("USERNAME").ok();
    std::fs::write(path, sanitize(text, profile.as_deref(), user.as_deref())).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_paths_and_the_user_name_are_masked() {
        let profile = Some(r"C:\Users\Ayoub");
        let user = Some("Ayoub");
        assert_eq!(sanitize(r"open c:\users\ayoub\AppData\x.log failed", profile, user), r"open %USERPROFILE%\AppData\x.log failed");
        assert_eq!(sanitize("C:/Users/Ayoub/Desktop", profile, user), "%USERPROFILE%/Desktop");
        assert_eq!(sanitize("signed in as ayoub", profile, user), "signed in as <user>");
        // Too short to mask without wrecking ordinary words.
        assert_eq!(sanitize("a bc", None, Some("bc")), "a bc");
    }

    #[test]
    fn keys_and_tokens_are_redacted() {
        assert_eq!(sanitize("Authorization: Bearer abc123def456", None, None), "Authorization: Bearer ***REDACTED***");
        assert_eq!(sanitize("token=s3cr3tValue&x=1", None, None), "token=***REDACTED***&x=1");
        assert_eq!(sanitize(r#"{"apiKey": "sk-ant-api03-AbCdEfGh1234567890abcdefXYZ"}"#, None, None), r#"{"apiKey": "***REDACTED***"}"#);
        assert_eq!(sanitize("key sk-proj-0123456789abcdefABCDEF0123456789 end", None, None), "key ***REDACTED*** end");
        // Versions, build numbers, window classes and short ids stay readable.
        assert_eq!(sanitize("WebView2 158.0.4370.45 Chrome_WidgetWin_1 build 26200", None, None), "WebView2 158.0.4370.45 Chrome_WidgetWin_1 build 26200");
    }

    #[test]
    fn the_error_ring_keeps_the_last_fifty_and_skips_repeats() {
        for i in 0..60 {
            note("test", "error", &format!("e{i}"));
            note("test", "error", &format!("e{i}"));
        }
        let ring = ERRORS.lock();
        assert_eq!(ring.len(), RING);
        assert_eq!(ring.back().unwrap()["message"], "e59");
        assert_eq!(ring.front().unwrap()["message"], "e10");
    }

    #[test]
    fn settings_changes_show_whitelisted_values_and_only_names_otherwise() {
        let before = json!({ "theme": "rose", "barOutline": true, "weatherCity": "Paris", "size": "large" });
        let after = json!({ "theme": "white", "barOutline": false, "weatherCity": "Lyon", "size": "large" });
        assert_eq!(settings_changes(&before, &after).unwrap(), r#"settings changed: barOutline true -> false, theme "rose" -> "white", weatherCity"#);
        assert_eq!(settings_changes(&before, &before), None);
    }

    #[test]
    fn a_repeated_action_counts_up_instead_of_taking_a_slot() {
        action("test-repeat", "clicked widget clock");
        action("test-repeat", "clicked widget clock");
        let ring = ACTIVITY.lock();
        let last = ring.back().unwrap();
        assert_eq!((last["what"].as_str(), last["times"].as_u64()), (Some("clicked widget clock"), Some(2)));
    }
}
