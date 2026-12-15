//! Settings › About › Diagnostics: the live summary (OS, GPU, screens, rendering, memory, recent errors) and the
//! exported snapshot, sanitized by `lucent_core::diagnostics` before it is shown or written. Nothing is ever sent.

use std::time::{Duration, Instant};

use lucent_core::diagnostics;
use lucent_core::graphics;
use lucent_core::host::HostRef;
use lucent_core::i18n::{Lang, Text, bi, tr, ui};
use lucent_core::storage::settings::Settings;
use lucent_core::win32::os;
use parking_lot::Mutex;
use serde_json::{Value, json};

/// Each wgpu adapter in use, noted when its device is made.
static GPUS: Mutex<Vec<Value>> = Mutex::new(Vec::new());

pub fn note_gpu(name: &str, backend: &str, kind: &str, driver: &str, driver_info: &str) {
    let mut g = GPUS.lock();
    if !g.iter().any(|v| v["name"] == name) {
        g.push(json!({ "name": name, "backend": backend, "type": kind, "driver": driver, "driverInfo": driver_info }));
    }
}

/// The adapters in use, « name (type) »; « — » before the first device.
pub fn gpu_line() -> String {
    let g = GPUS.lock();
    if g.is_empty() { return "—".into(); }
    g.iter().map(|v| format!("{} ({})", v["name"].as_str().unwrap_or_default(), v["type"].as_str().unwrap_or("?"))).collect::<Vec<_>>().join(", ")
}

/// This process's working set and private bytes, in MB.
pub fn memory_mb() -> (f64, f64) {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb) }.is_ok();
    let mb = |b: usize| (b as f64 / 1_048_576.0 * 10.0).round() / 10.0;
    if ok { (mb(c.WorkingSetSize), mb(c.PrivateUsage)) } else { (0.0, 0.0) }
}

fn windows_line() -> String {
    let v = os::version();
    format!("{} {}.{} build {}", v.name(), v.major, v.minor, v.build)
}

/// « 2560×1440 · 100 % (primary) », one per monitor. Pure.
pub fn screens_line(monitors: &[Value]) -> String {
    monitors
        .iter()
        .map(|m| {
            let r = &m["rect"];
            let scale = m["scale"].as_f64().map(|s| format!(" · {} %", (s * 100.0).round())).unwrap_or_default();
            let hz = m["refreshHz"].as_u64().map(|h| format!(" · {h} Hz")).unwrap_or_default();
            format!("{}×{}{scale}{hz}{}", r[2], r[3], if m["primary"] == true { " ★" } else { "" })
        })
        .collect::<Vec<_>>()
        .join("   ")
}

/// The summary rows of Settings › About, label and value; read again at most every 2 s.
pub fn summary(s: &Settings, lang: Lang) -> Vec<(String, String)> {
    static CACHE: Mutex<Option<(Instant, String, Vec<(String, String)>)>> = Mutex::new(None);
    let mut cache = CACHE.lock();
    if let Some((at, key, rows)) = cache.as_ref() {
        if at.elapsed() < Duration::from_secs(2) && *key == format!("{}{}", s.theme, lang.code()) {
            return rows.clone();
        }
    }
    let gpus = GPUS.lock().iter().map(|g| g["name"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>().join(", ");
    let (ws, private) = memory_mb();
    let errors = diagnostics::errors();
    let last = errors.last().map(|e| format!(" · {} {}", e["at"].as_str().unwrap_or_default(), e["message"].as_str().unwrap_or_default())).unwrap_or_default();
    let mut rows = vec![
        ("Windows".to_string(), windows_line()),
        ("GPU".to_string(), if gpus.is_empty() { "—".into() } else { format!("{gpus} · DX12") }),
        (tr(lang, Text::DiagScreens).to_string(), screens_line(&diagnostics::monitors())),
        (tr(lang, Text::DiagRender).to_string(), format!("{} · {}", s.theme, if s.capture_visible { bi(lang, "instantané", "snapshot") } else { bi(lang, "en direct", "live") })),
        (
            tr(lang, Text::DiagMemory).to_string(),
            bi(lang, "{ws} Mo utilisés · {private} Mo privés", "{ws} MB working set · {private} MB private")
                .replace("{ws}", &ws.to_string())
                .replace("{private}", &private.to_string()),
        ),
        (tr(lang, Text::DiagErrors).to_string(), format!("{}{last}", errors.len())),
    ];
    // Masked like the export: a path in an error line never shows the user's folder.
    for r in rows.iter_mut() {
        let mut v = Value::String(std::mem::take(&mut r.1));
        diagnostics::sanitize_snapshot(&mut v);
        r.1 = v.as_str().unwrap_or_default().to_string();
    }
    *cache = Some((Instant::now(), format!("{}{}", s.theme, lang.code()), rows.clone()));
    rows
}

/// The full snapshot, sanitized.
pub fn snapshot(host: &HostRef, trigger: &str) -> Value {
    let s = host.settings();
    let settings = serde_json::to_value(&s).unwrap_or(Value::Null);
    let layout: Vec<Value> = host
        .db()
        .kv_get("layout")
        .and_then(|j| serde_json::from_str::<Vec<Value>>(&j).ok())
        .unwrap_or_default()
        .iter()
        .map(|i| json!({ "widget": i["widgetId"], "span": i["span"] }))
        .collect();
    let (ws, private) = memory_mb();
    let (used, total, load) = lucent_core::win32::telemetry::memory();
    let mut v = json!({
        "capturedAt": chrono::Local::now().format("%Y-%m-%d %H:%M:%S %:z").to_string(),
        "trigger": trigger,
        "lucentObsidian": {
            "version": env!("CARGO_PKG_VERSION"),
            "build": if cfg!(debug_assertions) { "debug" } else { "release" },
            "arch": std::env::consts::ARCH,
            "uptimeSeconds": diagnostics::uptime_secs(),
            "workingSetMB": ws,
            "privateMB": private,
        },
        "system": {
            "windows": windows_line(),
            "webview2": "none (native wgpu)",
            "logicalProcessors": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
            "memoryGiB": { "used": (used * 10.0).round() / 10.0, "total": (total * 10.0).round() / 10.0, "loadPercent": load },
            "gpus": GPUS.lock().clone(),
            "monitors": diagnostics::monitors(),
        },
        "glass": graphics::status(),
        "settings": diagnostics::picked_settings(&settings),
        "dockWidgets": layout,
        "recentActivity": diagnostics::activity(),
        "mediaPlayers": lucent_core::win32::media_smtc::players(),
        "recentErrors": diagnostics::errors(),
        "exitLog": diagnostics::exit_log_tail(20),
    });
    diagnostics::sanitize_snapshot(&mut v);
    v
}

/// Windows' Save dialog over Settings, then the snapshot written there and a toast that opens it.
pub fn export(host: &HostRef, owner: isize, lang: Lang) -> Result<(), String> {
    let name = format!("lucent-obsidian-diagnostics-{}.json", chrono::Local::now().format("%Y%m%d-%H%M%S"));
    let Some(path) = crate::overlay::pick_save(owner, tr(lang, Text::DiagExport), &name)? else { return Ok(()) };
    let text = serde_json::to_string_pretty(&snapshot(host, "settings")).map_err(|e| e.to_string())?;
    diagnostics::write(&path, &text)?;
    diagnostics::action("settings", "exported diagnostics");
    let shown = path.to_string_lossy().to_string();
    let toast = json!({
        "id": format!("diag-{}", chrono::Utc::now().timestamp_millis()),
        "kind": "success",
        "title": tr(lang, Text::DiagExport),
        "subtitle": ui(lang, "report.saved").replace("{path}", &shown),
        "actionLabel": ui(lang, "report.open"),
        "action": { "kind": "open", "target": shown },
    });
    host.emit("toast", toast);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screens_read_size_scale_rate_and_primary() {
        let m = vec![
            json!({ "rect": [0, 0, 2560, 1440], "scale": 1.25, "refreshHz": 144, "primary": true }),
            json!({ "rect": [-2560, 0, 2560, 1440], "scale": null, "refreshHz": null, "primary": false }),
        ];
        assert_eq!(screens_line(&m), "2560×1440 · 125 % · 144 Hz ★   2560×1440");
    }

    #[test]
    fn the_memory_of_this_process_is_read() {
        let (ws, private) = memory_mb();
        assert!(ws > 0.0 && private > 0.0);
    }
}
