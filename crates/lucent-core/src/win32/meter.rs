//! « Onde sonore »: the level of the app that plays the current media (its own audio sessions'
//! `IAudioMeterInformation`, no capture stream opened), never the whole output. Sampled ~60 times a second on its
//! own MTA thread while the dock asks for it; the dock turns it into the glass bulge. When no session of the player
//! is found the whole output's meter stands in.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::Interface;

use super::apps_enum;

/// Latest peak, `f32` bits.
static LEVEL: AtomicU32 = AtomicU32::new(0);
/// The playing app (`exe_key` of the SMTC source); empty = nothing plays.
static SOURCE: Lazy<Mutex<String>> = Lazy::new(|| Mutex::new(String::new()));
static STARTED: AtomicBool = AtomicBool::new(false);
/// Last time the dock asked (ms since start); the thread idles once nobody has asked for a second.
static ASKED: AtomicU64 = AtomicU64::new(0);
static T0: Lazy<Instant> = Lazy::new(Instant::now);

fn now_ms() -> u64 {
    T0.elapsed().as_millis() as u64
}

/// An app path, AUMID or exe name -> lower-case exe name without `.exe`.
pub fn exe_key(name: &str) -> String {
    let base = name.rsplit('!').next().unwrap_or(name);
    let base = base.rsplit(['\\', '/']).next().unwrap_or(base).to_lowercase();
    base.strip_suffix(".exe").map(str::to_string).unwrap_or(base)
}

/// The SMTC source and a mixer exe are the same app: equal keys, or a reverse-domain AUMID ending in the exe's name
/// (Liner reports « com.hkamori.liner », its session is « liner.exe »).
pub fn same_app(source: &str, exe: &str) -> bool {
    !exe.is_empty() && (source == exe || source.rsplit('.').next() == Some(exe))
}

/// The playing app's peak level now, 0..1 (`source`: its `exe_key`, empty = silent). Starts the sampler on first use.
pub fn level(source: &str) -> f32 {
    ASKED.store(now_ms(), Ordering::Relaxed);
    {
        let mut s = SOURCE.lock();
        if *s != source {
            *s = source.to_string();
        }
    }
    if !STARTED.swap(true, Ordering::Relaxed) {
        let _ = std::thread::Builder::new().name("lucent-meter".into()).spawn(run);
    }
    if source.is_empty() { 0.0 } else { f32::from_bits(LEVEL.load(Ordering::Relaxed)) }
}

/// The meters of every session of `source` on the default output.
fn meters(source: &str) -> Vec<IAudioMeterInformation> {
    let mut out = Vec::new();
    if source.is_empty() {
        return out;
    }
    unsafe {
        let Ok(e) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return out };
        let Ok(device) = e.GetDefaultAudioEndpoint(eRender, eConsole) else { return out };
        let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { return out };
        let Ok(list) = manager.GetSessionEnumerator() else { return out };
        for i in 0..list.GetCount().unwrap_or(0) {
            let Ok(control) = list.GetSession(i) else { continue };
            let Ok(c2) = control.cast::<IAudioSessionControl2>() else { continue };
            let pid = c2.GetProcessId().unwrap_or(0);
            let exe = exe_key(&apps_enum::process_image_path(pid).unwrap_or_default());
            if same_app(source, &exe) {
                if let Ok(m) = control.cast::<IAudioMeterInformation>() {
                    out.push(m);
                }
            }
        }
        // No session of the player on this output (a browser or Store player whose SMTC id is not its exe, a player
        // routed through another process): follow the output itself rather than show no bulge at all.
        if out.is_empty() {
            if let Ok(m) = device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None) {
                out.push(m);
            }
        }
    }
    out
}

fn run() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut key = String::new();
    let mut ms = Vec::new();
    let mut fresh = Instant::now();
    loop {
        if now_ms().saturating_sub(ASKED.load(Ordering::Relaxed)) > 1000 {
            LEVEL.store(0, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        // A new player, a new session (browser tab, track crossfade) or a new default device: look again every second.
        let refresh = {
            let source = SOURCE.lock();
            if *source != key {
                key.clone_from(&source);
                true
            } else {
                fresh.elapsed() > Duration::from_secs(1)
            }
        };
        if refresh {
            ms = meters(&key);
            fresh = Instant::now();
        }
        let v = ms.iter().filter_map(|m| unsafe { m.GetPeakValue() }.ok()).fold(0.0f32, f32::max).clamp(0.0, 1.0);
        LEVEL.store(v.to_bits(), Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(if key.is_empty() { 120 } else { 16 }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_player_matches_its_own_sessions_only() {
        assert_eq!(exe_key(r"C:\Program Files\Spotify\Spotify.exe"), "spotify");
        assert_eq!(exe_key("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "microsoft.zunemusic");
        assert!(same_app("com.hkamori.liner", "liner"));
        assert!(same_app("chrome", "chrome"));
        assert!(!same_app("spotify", "discord"));
        assert!(!same_app("spotify", ""));
    }
}

#[cfg(test)]
mod live {
    /// Leak check: `cargo test -p lucent-core --lib live_meter_leak -- --ignored --nocapture`, memory watched outside.
    #[test]
    #[ignore]
    fn live_meter_leak() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let t = std::time::Instant::now();
        for i in 0..3000 {
            let n = super::meters("liner").len();
            if i % 500 == 0 {
                println!("{i} {n} {:?}", t.elapsed());
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
    }

    /// Hand check with music playing: `cargo test -p lucent-core --lib live_meter -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_meter() {
        for app in ["liner", "msedge", "chrome", "spotify"] {
            let mut peak = 0f32;
            for _ in 0..40 {
                peak = peak.max(super::level(app));
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            println!("{app}: peak {peak:.3}");
        }
    }
}
