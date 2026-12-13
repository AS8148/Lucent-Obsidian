//! IDXGIOutputDuplication capture of the desktop region directly behind the dock.
//!
//! * Only the dock's bounding rectangle is copied (CopySubresourceRegion into a small staging
//!   texture), never the full desktop.
//! * Zero per-frame heap allocations: one staging `ID3D11Texture2D` and one pixel buffer are
//!   allocated up front and reused; they are only re-created when the dock rect changes size.
//!   Rows are copied as-is (BGRA): the WebGL shader swizzles, so there is no per-pixel CPU work.
//! * Idle gating: frames whose `AccumulatedFrames` is zero, that only moved the cursor, or whose
//!   dirty/move rects do not intersect the dock rect are released without any readback, so a
//!   static desktop costs no GPU copies and no IPC.
//! * Full pause: while the theme is not liquid glass, or the dock is hidden (fullscreen app, auto-hide),
//!   the duplication and D3D device are released and the thread parks on a condition variable
//!   (0% CPU, 0% GPU) until something changes. A failing duplication (DXGI_ERROR_ACCESS_LOST: mode
//!   change, secure desktop, another app's exclusive fullscreen) is released and retried with a growing
//!   back-off (`backoff`), never re-created in a tight loop.
//! * The dock window is excluded from capture (WDA_EXCLUDEFROMCAPTURE) only while its live glass is on
//!   screen, so the shader sees what is *behind* the dock rather than the dock itself. Hidden (fullscreen
//!   app, auto-hide) the exclusion is dropped (WDA_NONE): NVIDIA ShadowPlay / the NVIDIA App treat any
//!   window with a capture affinity as protected content and stopped recording games because of the
//!   hidden dock. WDA_MONITOR is never used. Before Windows 10
//!   2004 (8.1, early 10) that flag acts as WDA_MONITOR (a black window in its own capture), so
//!   nothing is captured there: the dock and Settings keep their frosted fallback surfaces.
//! * Each new frame is announced through the `EventSink` given to `start` (`glass:frame` to `dock`); the Tauri app
//!   serves it to WebGL as `glass://capture?t=<seq>`, the native app uploads it to a wgpu texture.
//! * Second region, the Settings window ("panel"): captured exactly behind it so its clear glass can blur and
//!   refract the desktop. Same thread and same duplication (one per output per process); served as
//!   `glass://capture?panel=1`, announced to the Settings window with `glass:panel`. The window is excluded from
//!   capture and its glass follows the live desktop; with « Visible dans les captures » (`SNAPSHOT`) it takes one
//!   still per placement instead, excluded only until that picture is taken (`PANEL_DONE`), then it shows in
//!   screenshots and streams again; moving it takes a new one. Runs whenever Settings is open, whatever the theme. Half
//!   resolution RGBA (no per-pixel work in the page), at most ~15 fps, and never refreshed while the
//!   pointer is over Settings: a software cursor is baked into the desktop image and showed up behind
//!   the glass (frames that must be taken then, on open / move, get the pointer box painted over).
//! * « Verre liquide sur tous les écrans » (off by default): each extra dock (`dock-1`…, one per other
//!   monitor) gets its own thread, D3D device and duplication of its own output (`extra_loop`), excluded
//!   from capture like the main dock, served as `glass://capture?dock=<label>`. Same idle gating, at most 30 fps (15 in eco mode); it polls
//!   every 250 ms instead of parking while its dock is hidden. Snapshot mode takes a still on that
//!   output and releases the duplication. Off: threads end, exclusions are dropped.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use parking_lot::{Condvar, Mutex};
use crate::events::Sink;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, DXGI_OUTPUT_DESC,
    IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowDisplayAffinity, IsWindow, IsWindowVisible, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WINDOW_DISPLAY_AFFINITY};
use windows::core::Interface;

use super::FrameBuffer;

/// Last logged AcquireNextFrame failure code (0 = none), so a failing loop logs once.
static LAST_ERROR: AtomicI32 = AtomicI32::new(0);
static ENABLED: AtomicBool = AtomicBool::new(false);
/// « Visible dans les captures »: the dock glass refracts one snapshot instead of the live desktop.
static SNAPSHOT: AtomicBool = AtomicBool::new(false);
/// The snapshot for the current rect is taken: the dock is capturable again and nothing is duplicated.
static SNAP_DONE: AtomicBool = AtomicBool::new(false);
/// Screen region the snapshot was read from (a full-width band, so a wider pill still fits): a new rect inside it
/// re-points the same still instead of taking a new one, so the glass keeps the background of the moment it was turned on.
static SNAP_READ: Lazy<Mutex<Option<RECT>>> = Lazy::new(|| Mutex::new(None));
/// When the dock's exclusion last went on (DWM applies it on a later composition).
static EXCLUDED_AT: Lazy<Mutex<Instant>> = Lazy::new(|| Mutex::new(Instant::now()));
/// Wait this long after excluding a dock before capturing behind it, so it is not in the picture.
const EXCLUDE_SETTLE: Duration = Duration::from_millis(150);
/// Dock hidden behind a fullscreen app: nothing to composite, so nothing to capture.
static PAUSED: AtomicBool = AtomicBool::new(false);
static FORCE_FULL: AtomicBool = AtomicBool::new(true);
static SEQ: AtomicU64 = AtomicU64::new(0);
static CAPTURE_RECT: Lazy<Mutex<Option<RECT>>> = Lazy::new(|| Mutex::new(None));
static LATEST: Lazy<Mutex<FrameBuffer>> = Lazy::new(|| Mutex::new(FrameBuffer::empty()));
static STATUS: Lazy<Mutex<String>> = Lazy::new(|| Mutex::new("idle".into()));
/// Parks the capture thread while there is nothing to do.
static WAKE: Lazy<(Mutex<()>, Condvar)> = Lazy::new(|| (Mutex::new(()), Condvar::new()));

/// Dock window the capture exclusion is applied to (0 = unknown).
static DOCK_HWND: AtomicIsize = AtomicIsize::new(0);

/// Where frame announcements go (set once by `start`).
static SINK: once_cell::sync::OnceCell<Sink> = once_cell::sync::OnceCell::new();

/// Announce frame `seq` to `target` (`glass:frame` to a dock, `glass:panel` to Settings).
fn notify(target: &str, event: &str, seq: u64) {
    if let Some(sink) = SINK.get() {
        sink.emit_to(target, event, seq.into());
    }
}

/// Settings window ("panel"): its screen rect, its latest frame, and whether it needs a full frame.
static PANEL_RECT: Lazy<Mutex<Option<RECT>>> = Lazy::new(|| Mutex::new(None));
static PANEL: Lazy<Mutex<FrameBuffer>> = Lazy::new(|| Mutex::new(FrameBuffer::empty()));
static PANEL_FORCE: AtomicBool = AtomicBool::new(true);
/// The region behind Settings changed but was not refreshed yet (pointer over it, or throttled).
static PANEL_PENDING: AtomicBool = AtomicBool::new(false);
/// Window the panel belongs to (Settings, or the dock for its Start menu), excluded until its still is taken.
static PANEL_HWND: AtomicIsize = AtomicIsize::new(0);
/// Snapshot mode only: the still behind the panel is taken, its window is capturable again and nothing is read for it.
static PANEL_DONE: AtomicBool = AtomicBool::new(false);
/// When the panel's exclusion went on (DWM applies it on a later composition).
static PANEL_EXCLUDED_AT: Lazy<Mutex<Instant>> = Lazy::new(|| Mutex::new(Instant::now()));
/// Settings frames are downsampled by this factor (seen through blurred, distorted glass).
const PANEL_SCALE: usize = 2;
/// Settings refreshes at most this often; the dock keeps MAX_FPS.
const PANEL_MIN_INTERVAL: Duration = Duration::from_millis(66);
/// Box painted over a baked-in pointer, physical px from its hotspot (covers large accessibility cursors).
const POINTER_BOX: (i32, i32, i32, i32) = (-16, -16, 112, 112);

const MAX_FPS: u64 = 30;
/// « Mode économie » or Windows battery saver: the dock's glass refreshes at most this often.
const ECO_MAX_FPS: u64 = 15;
/// Extra desktop captured around the pill (physical px, clamped to the monitor) so the blur can
/// pull in colour from outside the pill instead of smearing its own edge pixels.
const BLUR_MARGIN: i32 = 64;
/// Safety net for the parked thread; every state change also notifies it explicitly.
const PARK_TIMEOUT: Duration = Duration::from_secs(5);
/// How long AcquireNextFrame blocks (in the kernel) waiting for the desktop to change.
const ACQUIRE_TIMEOUT_MS: u32 = 250;

/// Run `f` on the latest frame, if there is one.
pub fn with_latest<T>(f: impl FnOnce(&FrameBuffer) -> T) -> Option<T> {
    let frame = LATEST.lock();
    (frame.seq != 0).then(|| f(&frame))
}

/// Run `f` on the latest Settings-window frame, if there is one.
pub fn with_panel<T>(f: impl FnOnce(&FrameBuffer) -> T) -> Option<T> {
    let frame = PANEL.lock();
    (frame.seq != 0).then(|| f(&frame))
}

pub fn status() -> String {
    STATUS.lock().clone()
}

fn set_status(s: &str) {
    let mut status = STATUS.lock();
    if *status != s {
        *status = s.to_string();
    }
}

fn wake() {
    let _guard = WAKE.0.lock();
    WAKE.1.notify_all();
}

/// What to capture: the dock region (liquid-glass theme, known rect, visible dock) and the
/// Settings window region (while it is open).
fn targets() -> (Option<RECT>, Option<RECT>) {
    let frozen = SNAPSHOT.load(Ordering::SeqCst) && SNAP_DONE.load(Ordering::SeqCst);
    let dock = if !ENABLED.load(Ordering::SeqCst) || PAUSED.load(Ordering::SeqCst) || frozen { None } else { *CAPTURE_RECT.lock() };
    let panel = if PANEL_DONE.load(Ordering::SeqCst) { None } else { *PANEL_RECT.lock() };
    (dock, panel)
}

/// Track the Settings window (`hwnd`, screen-space physical `rect`): exclude it from capture (in snapshot mode until
/// the still behind it is taken). `None` (window destroyed) stops and frees the frame.
pub fn set_panel(hwnd: isize, rect: Option<RECT>) {
    let rect = rect.filter(|_| live_supported());
    let mut current = PANEL_RECT.lock();
    if *current == rect && PANEL_HWND.load(Ordering::SeqCst) == hwnd {
        return;
    }
    *current = rect;
    drop(current);
    let previous = PANEL_HWND.swap(hwnd, Ordering::SeqCst);
    if previous != 0 && previous != hwnd {
        release_panel(previous);
    }
    PANEL_DONE.store(false, Ordering::SeqCst);
    if rect.is_some() && hwnd != 0 {
        set_affinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        *PANEL_EXCLUDED_AT.lock() = Instant::now();
    }
    if rect.is_none() {
        let mut frame = PANEL.lock();
        frame.seq = 0;
        frame.bgra = Vec::new();
    }
    PANEL_FORCE.store(true, Ordering::SeqCst);
    wake();
}

/// The panel's window shows in captures again: Settings plainly, the dock with its own rule (`apply_affinity`).
fn release_panel(hwnd: isize) {
    if hwnd == DOCK_HWND.load(Ordering::SeqCst) {
        apply_affinity();
    } else {
        set_affinity(hwnd, WDA_NONE);
    }
}

/// Screen-space physical rect behind the dock pill.
pub fn set_rect(rect: RECT) {
    let mut current = CAPTURE_RECT.lock();
    if *current != Some(rect) {
        *current = Some(rect);
        FORCE_FULL.store(true, Ordering::SeqCst);
        drop(current);
        if SNAPSHOT.load(Ordering::SeqCst) && SNAP_DONE.load(Ordering::SeqCst) {
            if let Some(seq) = SNAP_READ.lock().and_then(|read| republish(&LATEST, &read, &rect)) {
                notify("dock", "glass:frame", seq);
                return;
            }
        }
        rearm_snapshot();
        wake();
    }
}

/// Pause while the dock is hidden (fullscreen app, auto-hide): the duplication is released and the
/// dock is capturable again; resume re-excludes it and takes a fresh full frame once that settled.
pub fn set_paused(paused: bool) {
    if PAUSED.swap(paused, Ordering::SeqCst) != paused {
        FORCE_FULL.store(true, Ordering::SeqCst);
        // Snapshot mode keeps its still across a hide / reveal (same place, same picture).
        if !paused && !SNAP_DONE.load(Ordering::SeqCst) {
            rearm_snapshot();
        }
        apply_affinity();
        wake();
    }
}

/// The dock's affinity: excluded from capture only while its live glass is shown (enabled, not paused,
/// not a finished snapshot), WDA_NONE otherwise. Idempotent.
fn wanted_affinity(enabled: bool, paused: bool, frozen: bool) -> WINDOW_DISPLAY_AFFINITY {
    if enabled && !paused && !frozen { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }
}

fn apply_affinity() {
    let raw = DOCK_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let frozen = SNAPSHOT.load(Ordering::SeqCst) && SNAP_DONE.load(Ordering::SeqCst);
    // The Start menu's still is being taken behind the dock: it stays excluded until then.
    let menu_still = raw == PANEL_HWND.load(Ordering::SeqCst) && !PANEL_DONE.load(Ordering::SeqCst) && PANEL_RECT.lock().is_some();
    let wanted = if menu_still { WDA_EXCLUDEFROMCAPTURE } else { wanted_affinity(ENABLED.load(Ordering::SeqCst), PAUSED.load(Ordering::SeqCst), frozen) };
    if set_affinity(raw, wanted) && wanted == WDA_EXCLUDEFROMCAPTURE {
        *EXCLUDED_AT.lock() = Instant::now();
    }
}

/// Called from the 500 ms watcher: re-assert the wanted affinity if a style change dropped it.
/// (Extra docks re-assert their own on every pass of their capture thread.)
pub fn verify_affinity() {
    apply_affinity();
}

/// Set `wanted` on `raw` if it differs; true when it changed.
fn set_affinity(raw: isize, wanted: WINDOW_DISPLAY_AFFINITY) -> bool {
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    unsafe {
        let mut current = 0u32;
        if GetWindowDisplayAffinity(hwnd, &mut current).is_ok() && current == wanted.0 {
            return false;
        }
        SetWindowDisplayAffinity(hwnd, wanted).is_ok()
    }
}

/// Delay before retrying a duplication that failed `failures` times in a row: 250 ms doubling up to 5 s.
/// DXGI_ERROR_ACCESS_LOST repeats for as long as a secure desktop / exclusive fullscreen app holds the
/// output; re-creating the device and duplication every 250 ms then fought other capture software.
fn backoff(failures: u32) -> Duration {
    Duration::from_millis((250u64 << failures.saturating_sub(1).min(5)).min(5_000))
}

// ------------------------------------------------------------------ extra docks (other monitors)

/// « Verre liquide sur tous les écrans ».
static EXTRA_ENABLED: AtomicBool = AtomicBool::new(false);
/// One live capture per extra dock, by window label.
static EXTRAS: Lazy<Mutex<HashMap<String, Arc<ExtraSlot>>>> = Lazy::new(|| Mutex::new(HashMap::new()));

struct ExtraSlot {
    hwnd: isize,
    rect: Mutex<RECT>,
    frame: Mutex<FrameBuffer>,
    force: AtomicBool,
    refresh: AtomicBool,
}

pub fn set_extra_enabled(enabled: bool) {
    let enabled = enabled && live_supported();
    if EXTRA_ENABLED.swap(enabled, Ordering::SeqCst) == enabled || enabled {
        return;
    }
    // Off: each thread sees its slot gone and ends; the docks show in captures again.
    let slots: Vec<_> = EXTRAS.lock()
        .extract_if(|label, _| label.starts_with("dock"))
        .map(|(_, slot)| slot)
        .collect();
    for slot in slots {
        set_affinity(slot.hwnd, WDA_NONE);
    }
}

/// An extra dock reported its pill (screen px): start its capture, or move it.
pub fn set_extra_rect(label: &str, hwnd: isize, rect: RECT) {
    if !EXTRA_ENABLED.load(Ordering::SeqCst) {
        return;
    }
    set_overlay_rect(label, hwnd, rect);
}

/// A floating card with live glass (the mini player): its own capture behind `rect`, whatever « tous les écrans » says.
/// With capture visibility enabled, use a still behind the card.
pub fn set_overlay_rect(label: &str, hwnd: isize, rect: RECT) {
    if !live_supported() {
        return;
    }
    let mut map = EXTRAS.lock();
    if let Some(slot) = map.get(label).filter(|s| s.hwnd == hwnd) {
        let mut current = slot.rect.lock();
        if *current != rect {
            *current = rect;
            slot.force.store(true, Ordering::SeqCst);
        }
        return;
    }
    // New dock, or its window was rebuilt (monitor change): a fresh slot; the old thread sees it replaced.
    let slot = Arc::new(ExtraSlot { hwnd, rect: Mutex::new(rect), frame: Mutex::new(FrameBuffer::empty()), force: AtomicBool::new(true), refresh: AtomicBool::new(false) });
    map.insert(label.to_string(), slot.clone());
    drop(map);
    let label = label.to_string();
    let _ = std::thread::Builder::new().name(format!("lucent-dxgi-{label}")).spawn(move || extra_loop(label, slot));
}

/// A floating card closed or left live glass: end its capture (its thread sees the slot gone).
pub fn clear_overlay(label: &str) {
    if let Some(slot) = EXTRAS.lock().remove(label) {
        set_affinity(slot.hwnd, WDA_NONE);
    }
}

/// Run `f` on an extra dock's latest frame, if there is one.
pub fn with_extra<T>(label: &str, f: impl FnOnce(&FrameBuffer) -> T) -> Option<T> {
    let slot = EXTRAS.lock().get(label).cloned()?;
    let frame = slot.frame.lock();
    (frame.seq != 0).then(|| f(&frame))
}

fn extra_loop(label: String, slot: Arc<ExtraSlot>) {
    let hwnd = HWND(slot.hwnd as *mut core::ffi::c_void);
    let mut capture: Option<Capture> = None;
    let mut failures = 0u32;
    let overlay = !label.starts_with("dock");
    let mut snapped: Option<RECT> = None;
    let mut was_snapshot = false;
    let mut extending = false;
    loop {
        let current = EXTRAS.lock().get(&label).is_some_and(|s| Arc::ptr_eq(s, &slot));
        if !current || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            let mut map = EXTRAS.lock();
            if map.get(&label).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                map.remove(&label);
            }
            return;
        }
        let snap = SNAPSHOT.load(Ordering::SeqCst);
        let glass = if overlay { ENABLED.load(Ordering::SeqCst) } else { EXTRA_ENABLED.load(Ordering::SeqCst) };
        let active = glass && unsafe { IsWindowVisible(hwnd) }.as_bool();
        let refresh = slot.refresh.swap(false, Ordering::SeqCst);
        if was_snapshot != snap || refresh || (!active && (!snap || overlay)) {
            was_snapshot = snap;
            snapped = None;
            extending = false;
            capture = None;
            slot.force.store(true, Ordering::SeqCst);
        }
        if let Some(read) = snapped {
            // A changing clock, track title or lyrics line can resize a dock without
            // changing the screen pixels behind it. Reuse this monitor's own still.
            if slot.force.load(Ordering::SeqCst) {
                let rect = slot.rect.lock();
                if !overlay && let Some(seq) = republish(&slot.frame, &read, &rect) {
                    slot.force.store(false, Ordering::SeqCst);
                    drop(rect);
                    notify(&label, "glass:frame", seq);
                } else {
                    extending = !overlay;
                    snapped = None;
                }
            }
            if snapped.is_some() {
                capture = None;
                set_affinity(slot.hwnd, WDA_NONE);
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        }
        // Excluded only while its live glass is on screen (see the module notes on NVIDIA capture).
        if set_affinity(slot.hwnd, if active { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }) && active {
            // DWM applies the exclusion on a later composition: a capture now would still contain the dock.
            capture = None;
            std::thread::sleep(EXCLUDE_SETTLE);
            continue;
        }
        if !active {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        let rect = *slot.rect.lock();
        let (cx, cy) = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
        if capture.as_ref().is_none_or(|c| !contains_point(&c.desktop, cx, cy)) {
            match Capture::create(&rect) {
                Ok(c) => {
                    capture = Some(c);
                    slot.force.store(true, Ordering::SeqCst);
                }
                Err(_) => {
                    capture = None;
                    failures += 1;
                    std::thread::sleep(backoff(failures).max(Duration::from_millis(1000)));
                    continue;
                }
            }
        }
        let Some(cap) = capture.as_mut() else { continue };
        let region = dock_region(&rect, &cap.desktop, snap && !overlay);
        let Some((local, pill)) = cap.local_rect(&region).zip(cap.local_rect(&rect)) else {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        };
        let started = Instant::now();
        let force = slot.force.load(Ordering::SeqCst);
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        match unsafe { cap.duplication.AcquireNextFrame(if force { 100 } else { ACQUIRE_TIMEOUT_MS }, &mut info, &mut resource) } {
            Ok(()) => failures = 0,
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                if force {
                    // Static desktop: the frame held is still current, republished if the pill fits in it (see
                    // `republish`). Otherwise a new duplication, whose first frame is the whole image.
                    match cap.dock_read.and_then(|read| republish(&slot.frame, &read, &pill)) {
                        Some(seq) => {
                            let current = slot.rect.lock();
                            if *current == rect {
                                slot.force.store(false, Ordering::SeqCst);
                            }
                            drop(current);
                            notify(&label, "glass:frame", seq);
                        }
                        None => capture = None,
                    }
                }
                continue;
            }
            Err(_) => {
                capture = None;
                failures += 1;
                std::thread::sleep(backoff(failures));
                continue;
            }
        }
        let presented = info.AccumulatedFrames > 0 && info.LastPresentTime != 0;
        if let Some(texture) = resource.as_ref().and_then(|r| r.cast::<ID3D11Texture2D>().ok()) {
            let watch = cap.dock_read.map_or(local, |read| union(&read, &local));
            if force || (presented && (cap.read_at.elapsed() >= STALE_READ || cap.region_changed(&info, &watch))) {
                if let Ok(seq) = cap.read_region(&texture, &local, inner_rect(&local, &pill), 0, &slot.frame, snap && extending) {
                    extending = false;
                    cap.dock_read = Some(local);
                    cap.read_at = Instant::now();
                    if force {
                        // A new placement may have arrived while acquiring this frame.
                        let current = slot.rect.lock();
                        if *current == rect {
                            slot.force.store(false, Ordering::SeqCst);
                        }
                        if snap {
                            let d = cap.desktop;
                            snapped = Some(RECT { left: local.left + d.left, top: local.top + d.top, right: local.right + d.left, bottom: local.bottom + d.top });
                        }
                    }
                    if let Some(seq) = seq {
                        notify(&label, "glass:frame", seq);
                    }
                }
            }
        }
        drop(resource);
        unsafe {
            let _ = cap.duplication.ReleaseFrame();
        }
        // Extra docks follow the desktop at 30 fps like the main one (frames identical to the last are still dropped,
        // so a still wallpaper costs nothing); eco mode keeps them at 15 (an animated wallpaper re-reads, sends and
        // re-blurs a frame every tick: ~40 % of one core at 30 fps in a debug build).
        let budget = Duration::from_millis(1000 / if crate::win32::os::eco() { ECO_MAX_FPS } else { MAX_FPS });
        if let Some(rest) = budget.checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}

/// Reacquire only this monitor after fullscreen. The renderer keeps displaying
/// the last good frame until the replacement arrives.
pub fn refresh_dock_snapshot(label: &str) {
    if !SNAPSHOT.load(Ordering::SeqCst) {
        return;
    }
    if label == "dock" {
        *SNAP_READ.lock() = None;
        FORCE_FULL.store(true, Ordering::SeqCst);
        rearm_snapshot();
        wake();
    } else if let Some(slot) = EXTRAS.lock().get(label) {
        slot.refresh.store(true, Ordering::SeqCst);
    }
}

/// Snapshot mode: exclude the dock again and take a fresh snapshot (new rect, resume, mode switch).
fn rearm_snapshot() {
    if SNAPSHOT.load(Ordering::SeqCst) && SNAP_DONE.swap(false, Ordering::SeqCst) {
        FORCE_FULL.store(true, Ordering::SeqCst);
        apply_affinity();
    }
}

/// « Visible dans les captures » on / off.
pub fn set_snapshot(enabled: bool) {
    if SNAPSHOT.swap(enabled, Ordering::SeqCst) == enabled {
        return;
    }
    SNAP_DONE.store(false, Ordering::SeqCst);
    *SNAP_READ.lock() = None;
    FORCE_FULL.store(true, Ordering::SeqCst);
    apply_affinity();
    rearm_panel();
    wake();
}

/// The open panel (Settings, or the dock's Start menu) takes a new picture: excluded again until it is read, then
/// released in snapshot mode or kept live otherwise.
fn rearm_panel() {
    let hwnd = PANEL_HWND.load(Ordering::SeqCst);
    if hwnd == 0 || PANEL_RECT.lock().is_none() {
        return;
    }
    PANEL_DONE.store(false, Ordering::SeqCst);
    if hwnd == DOCK_HWND.load(Ordering::SeqCst) {
        apply_affinity();
    } else {
        set_affinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
    *PANEL_EXCLUDED_AT.lock() = Instant::now();
    PANEL_FORCE.store(true, Ordering::SeqCst);
}

fn inflate(rect: &RECT, by: i32) -> RECT {
    RECT { left: rect.left - by, top: rect.top - by, right: rect.right + by, bottom: rect.bottom + by }
}

/// Bounding box of two rects.
fn union(a: &RECT, b: &RECT) -> RECT {
    RECT { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) }
}

/// A still covers the dock's long axis so that changes along the bar can reuse it.
/// Keep absolute screen coordinates, including monitors left of or above the primary.
fn dock_region(rect: &RECT, desktop: &RECT, snapshot: bool) -> RECT {
    let mut region = inflate(rect, BLUR_MARGIN);
    if snapshot {
        if rect.right - rect.left >= rect.bottom - rect.top {
            (region.left, region.right) = (desktop.left, desktop.right);
        } else {
            (region.top, region.bottom) = (desktop.top, desktop.bottom);
        }
    }
    region
}

/// A forced refresh on a static desktop (the pill resized or moved a few px, nothing presented since): when the new
/// pill lies inside `read`, the region the frame already holds, point `inner` at it and publish that frame again.
/// Re-creating the D3D device and duplication instead re-captured everything for each small move and flickered on
/// multi-monitor setups. `None`: the pill reaches past it, or there is no frame.
fn republish(frame: &Mutex<FrameBuffer>, read: &RECT, pill: &RECT) -> Option<u64> {
    if pill.left < read.left || pill.top < read.top || pill.right > read.right || pill.bottom > read.bottom {
        return None;
    }
    let mut frame = frame.lock();
    let (w, h) = ((read.right - read.left) as u32, (read.bottom - read.top) as u32);
    if frame.seq == 0 || frame.width != w || frame.height != h {
        return None;
    }
    frame.inner = inner_rect(read, pill);
    frame.seq = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    Some(frame.seq)
}

/// Where the pill sits inside the captured (padded, monitor-clamped) region: `[x, y, w, h]`.
fn inner_rect(captured: &RECT, pill: &RECT) -> [u32; 4] {
    let x = (pill.left - captured.left).max(0);
    let y = (pill.top - captured.top).max(0);
    let w = (pill.right.min(captured.right) - pill.left.max(captured.left)).max(1);
    let h = (pill.bottom.min(captured.bottom) - pill.top.max(captured.top)).max(1);
    [x as u32, y as u32, w as u32, h as u32]
}

/// The live backdrop needs WDA_EXCLUDEFROMCAPTURE (Windows 10 2004+).
pub fn live_supported() -> bool {
    crate::win32::os::version().capture_exclusion()
}

/// Toggle capture and the dock's capture exclusion together. `dock_hwnd`: the dock window, when known.
pub fn set_enabled(dock_hwnd: Option<isize>, enabled: bool) {
    let enabled = enabled && live_supported();
    let was = ENABLED.swap(enabled, Ordering::SeqCst);
    // Bars made again (after sleep, a monitor or « dock on every screen » change) with the glass still on: the new
    // window must be the one excluded from capture, or the glass captured the dock itself and froze.
    let new_hwnd = dock_hwnd.is_some_and(|raw| DOCK_HWND.swap(raw, Ordering::SeqCst) != raw);
    if was == enabled {
        if new_hwnd && enabled {
            SNAP_DONE.store(false, Ordering::SeqCst);
            FORCE_FULL.store(true, Ordering::SeqCst);
            apply_affinity();
            wake();
        }
        return;
    }
    // Snapshot mode: the still frame is dropped when liquid glass is left (below), so coming back must take a new
    // one. A leftover SNAP_DONE kept the dock "frozen" on an empty frame: no glass, no bulge, CSS fallback.
    SNAP_DONE.store(false, Ordering::SeqCst);
    *SNAP_READ.lock() = None;
    FORCE_FULL.store(true, Ordering::SeqCst);
    apply_affinity();
    if !enabled {
        // Leaving liquid glass: drop the frame and give its memory back.
        let mut frame = LATEST.lock();
        frame.seq = 0;
        frame.bgra = Vec::new();
    }
    wake();
}

struct Capture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    desktop: RECT,
    /// One reused staging texture per region (0 = dock, 1 = Settings window).
    staging: [Option<(ID3D11Texture2D, u32, u32)>; 2],
    metadata: Vec<u8>,
    /// Settings frame being built; swapped with the published buffer (no per-frame allocation).
    scratch: Vec<u8>,
    /// Output-local region the dock frame was last read from (`None` once it may be stale): see `republish`.
    dock_read: Option<RECT>,
    /// When the dock region was last read: `STALE_READ` later a presented frame re-reads it whatever its dirty rects
    /// say (Wallpaper Engine's transitions left the glass on the previous wallpaper).
    read_at: Instant,
}

/// See `Capture::read_at`. Frames identical to the published one are still dropped, so a still desktop costs nothing.
const STALE_READ: Duration = Duration::from_secs(2);

fn contains_point(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Offset in bytes and rows when a snapshot grows around its entire old band.
/// A new monitor, a move or a smaller region needs a fresh image instead.
fn retained_band(frame: &FrameBuffer, origin: [i32; 2], w: u32, h: u32) -> Option<(usize, usize)> {
    if frame.seq == 0 || frame.bgra.len() != frame.width as usize * frame.height as usize * 4
        || (frame.width == w && frame.height == h) {
        return None;
    }
    let dx = u32::try_from(frame.origin[0].checked_sub(origin[0])?).ok()?;
    let dy = u32::try_from(frame.origin[1].checked_sub(origin[1])?).ok()?;
    (dx.checked_add(frame.width)? <= w && dy.checked_add(frame.height)? <= h).then_some((dx as usize * 4, dy as usize))
}

/// Refresh a dock from a desktop read, preserving its old pixels only when
/// an overlay has expanded a valid still on the same output.
fn copy_dock_pixels<'a>(frame: &mut FrameBuffer, origin: [i32; 2], w: u32, h: u32, extending: bool, row: impl Fn(usize) -> &'a [u8]) {
    let row_bytes = w as usize * 4;
    let keep = extending.then(|| retained_band(frame, origin, w, h)).flatten();
    // No-op (no allocation) unless the dock rect changed size.
    frame.bgra.resize(row_bytes * h as usize, 0);
    if let Some((dx, dy)) = keep {
        // Relocate the old pixels from bottom to top in the same allocation.
        // Each destination row starts at or after its original offset.
        let old_stride = frame.width as usize * 4;
        let old_height = frame.height as usize;
        for y in (0..old_height).rev() {
            let start = y * old_stride;
            frame.bgra.copy_within(start..start + old_stride, (y + dy) * row_bytes + dx);
        }
        for (y, out) in frame.bgra.chunks_exact_mut(row_bytes).enumerate() {
            if (dy..dy + old_height).contains(&y) {
                out[..dx].copy_from_slice(&row(y)[..dx]);
                let end = dx + old_stride;
                out[end..].copy_from_slice(&row(y)[end..]);
            } else {
                out.copy_from_slice(row(y));
            }
        }
    } else {
        for (y, out) in frame.bgra.chunks_exact_mut(row_bytes).enumerate() {
            out.copy_from_slice(row(y));
        }
    }
}

fn intersects(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// PCI vendor / device id of the GPU that scans out the monitor under `rect`: a renderer on any other adapter
/// (the APU's iGPU next to a discrete card) pays a cross-adapter copy on every present.
pub fn adapter_ids_for(rect: &RECT) -> Option<(u32, u32)> {
    let (adapter, _, _) = find_output(rect)?;
    let desc = unsafe { adapter.GetDesc1() }.ok()?;
    Some((desc.VendorId, desc.DeviceId))
}

fn find_output(target: &RECT) -> Option<(IDXGIAdapter1, IDXGIOutput1, DXGI_OUTPUT_DESC)> {
    let cx = (target.left + target.right) / 2;
    let cy = (target.top + target.bottom) / 2;
    // The output under the dock's centre, else the one it overlaps most (a centre just off every output, as with a
    // reserved band or a rect taken mid-move, logged « no DXGI output under the dock » forever).
    let mut best: Option<(i64, IDXGIAdapter1, windows::Win32::Graphics::Dxgi::IDXGIOutput, DXGI_OUTPUT_DESC)> = None;
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                if let Ok(desc) = output.GetDesc() {
                    if desc.AttachedToDesktop.as_bool() {
                        if contains_point(&desc.DesktopCoordinates, cx, cy) {
                            let output1: IDXGIOutput1 = output.cast().ok()?;
                            return Some((adapter, output1, desc));
                        }
                        let area = overlap(&desc.DesktopCoordinates, target);
                        if area > 0 && best.as_ref().is_none_or(|b| area > b.0) {
                            best = Some((area, adapter.clone(), output.clone(), desc));
                        }
                    }
                }
                o += 1;
            }
            a += 1;
        }
    }
    let (_, adapter, output, desc) = best?;
    Some((adapter, output.cast().ok()?, desc))
}

/// Area two rects share (0 when apart).
fn overlap(a: &RECT, b: &RECT) -> i64 {
    let w = (a.right.min(b.right) - a.left.max(b.left)).max(0) as i64;
    let h = (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0) as i64;
    w * h
}

impl Capture {
    fn create(target: &RECT) -> Result<Capture, String> {
        let (adapter, output, desc) = find_output(target).ok_or("no DXGI output under the dock")?;
        if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
            return Err("rotated displays are not supported by liquid glass".into());
        }
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
            let device = device.ok_or("no D3D11 device")?;
            let context = context.ok_or("no D3D11 context")?;
            let duplication = output.DuplicateOutput(&device).map_err(|e| format!("DuplicateOutput: {e}"))?;
            Ok(Capture { device, context, duplication, desktop: desc.DesktopCoordinates, staging: [None, None], metadata: Vec::new(), scratch: Vec::new(), dock_read: None, read_at: Instant::now() })
        }
    }

    /// Dock rect clamped to this output, in output-relative coordinates.
    fn local_rect(&self, screen: &RECT) -> Option<RECT> {
        let left = screen.left.max(self.desktop.left) - self.desktop.left;
        let top = screen.top.max(self.desktop.top) - self.desktop.top;
        let right = screen.right.min(self.desktop.right) - self.desktop.left;
        let bottom = screen.bottom.min(self.desktop.bottom) - self.desktop.top;
        if right - left < 4 || bottom - top < 4 { None } else { Some(RECT { left, top, right, bottom }) }
    }

    /// True if any dirty or move rect of the current frame touches `local`.
    fn region_changed(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, local: &RECT) -> bool {
        let size = info.TotalMetadataBufferSize as usize;
        if size == 0 {
            return false;
        }
        if self.metadata.len() < size {
            self.metadata.resize(size, 0);
        }
        unsafe {
            let mut required = 0u32;
            if self
                .duplication
                .GetFrameMoveRects(size as u32, self.metadata.as_mut_ptr() as *mut DXGI_OUTDUPL_MOVE_RECT, &mut required)
                .is_ok()
            {
                let count = required as usize / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
                let moves = std::slice::from_raw_parts(self.metadata.as_ptr() as *const DXGI_OUTDUPL_MOVE_RECT, count);
                if moves.iter().any(|m| intersects(&m.DestinationRect, local)) {
                    return true;
                }
            }
            let mut required = 0u32;
            if self
                .duplication
                .GetFrameDirtyRects(size as u32, self.metadata.as_mut_ptr() as *mut RECT, &mut required)
                .is_ok()
            {
                let count = required as usize / std::mem::size_of::<RECT>();
                let dirty = std::slice::from_raw_parts(self.metadata.as_ptr() as *const RECT, count);
                return dirty.iter().any(|d| intersects(d, local));
            }
        }
        // Metadata unreadable: be safe and refresh.
        true
    }

    fn staging_for(&mut self, slot: usize, w: u32, h: u32) -> Result<ID3D11Texture2D, String> {
        if let Some((tex, sw, sh)) = &self.staging[slot] {
            if *sw == w && *sh == h {
                return Ok(tex.clone());
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }.map_err(|e| format!("CreateTexture2D: {e}"))?;
        let tex = tex.ok_or("no staging texture")?;
        self.staging[slot] = Some((tex.clone(), w, h));
        Ok(tex)
    }

    /// Copy the dock region into the shared, reused frame buffer. Returns the new sequence number,
    /// or `None` when the pixels are identical to the frame already published.
    ///
    /// The identity check is what keeps the capture idle: the dock repainting its own glass makes
    /// DWM report the dock rect as dirty even though the dock is excluded from the captured image,
    /// so without it every published frame would trigger a repaint, which triggers a "changed"
    /// frame, and so on at `MAX_FPS` forever.
    fn read_region(&mut self, frame_tex: &ID3D11Texture2D, local: &RECT, inner: [u32; 4], slot: usize, target: &Mutex<FrameBuffer>, extending: bool) -> Result<Option<u64>, String> {
        let w = (local.right - local.left) as u32;
        let h = (local.bottom - local.top) as u32;
        let staging = self.staging_for(slot, w, h)?;
        let region = D3D11_BOX {
            left: local.left as u32,
            top: local.top as u32,
            front: 0,
            right: local.right as u32,
            bottom: local.bottom as u32,
            back: 1,
        };
        unsafe {
            self.context.CopySubresourceRegion(&staging, 0, 0, 0, 0, frame_tex, 0, Some(&region));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("Map: {e}"))?;
            let row_bytes = w as usize * 4;
            let mut frame = target.lock();
            let src = mapped.pData as *const u8;
            let row = |y: usize| std::slice::from_raw_parts(src.add(y * mapped.RowPitch as usize), row_bytes);
            let origin = [self.desktop.left + local.left, self.desktop.top + local.top];
            let same_size = frame.seq != 0 && frame.origin == origin && frame.inner == inner && frame.width == w && frame.height == h && frame.bgra.len() == row_bytes * h as usize;
            if same_size && frame.bgra.chunks_exact(row_bytes).enumerate().all(|(y, old)| old == row(y)) {
                self.context.Unmap(&staging, 0);
                return Ok(None);
            }
            copy_dock_pixels(&mut frame, origin, w, h, extending, row);
            self.context.Unmap(&staging, 0);
            frame.width = w;
            frame.height = h;
            frame.inner = inner;
            frame.origin = origin;
            frame.seq = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(Some(frame.seq))
        }
    }

    /// The Settings region, downsampled to RGBA into `PANEL` with its mean luminance. `pointer` (output-
    /// local px): a baked-in cursor to paint over. `inner` is in full-resolution window px. `None` when
    /// the pixels match the published frame.
    fn read_panel(&mut self, frame_tex: &ID3D11Texture2D, local: &RECT, inner: [u32; 4], pointer: Option<(i32, i32)>) -> Result<Option<u64>, String> {
        let w = (local.right - local.left) as u32;
        let h = (local.bottom - local.top) as u32;
        let staging = self.staging_for(1, w, h)?;
        let region = D3D11_BOX { left: local.left as u32, top: local.top as u32, front: 0, right: local.right as u32, bottom: local.bottom as u32, back: 1 };
        let (w2, h2) = (w as usize / PANEL_SCALE, h as usize / PANEL_SCALE);
        if w2 == 0 || h2 == 0 {
            return Ok(None);
        }
        unsafe {
            self.context.CopySubresourceRegion(&staging, 0, 0, 0, 0, frame_tex, 0, Some(&region));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("Map: {e}"))?;
            let pitch = mapped.RowPitch as usize;
            let src = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * (h as usize - 1) + w as usize * 4);
            downsample_bgra_to_rgba(src, pitch, w2, h2, &mut self.scratch);
            self.context.Unmap(&staging, 0);
        }
        if let Some((px, py)) = pointer {
            let (x0, y0, x1, y1) = POINTER_BOX;
            let s = PANEL_SCALE as i32;
            let (lx, ly) = (px - local.left, py - local.top);
            fill_from_above(&mut self.scratch, w2, h2, ((lx + x0) / s, (ly + y0) / s, (lx + x1) / s, (ly + y1) / s));
        }
        let inner = inner.map(|v| v / PANEL_SCALE as u32);
        let mut frame = PANEL.lock();
        if frame.seq != 0 && frame.width as usize == w2 && frame.height as usize == h2 && frame.inner == inner && frame.bgra == self.scratch {
            return Ok(None);
        }
        std::mem::swap(&mut frame.bgra, &mut self.scratch);
        frame.width = w2 as u32;
        frame.height = h2 as u32;
        frame.inner = inner;
        frame.lum = mean_luminance(&frame.bgra, w2, h2);
        frame.seq = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(Some(frame.seq))
    }
}

/// 2×2 box downsample of BGRA rows (`pitch` bytes apart) into tightly packed opaque RGBA, `w2`×`h2`.
fn downsample_bgra_to_rgba(src: &[u8], pitch: usize, w2: usize, h2: usize, out: &mut Vec<u8>) {
    out.resize(w2 * h2 * 4, 0);
    for y in 0..h2 {
        let (r0, r1) = (&src[2 * y * pitch..], &src[(2 * y + 1) * pitch..]);
        let dst = &mut out[y * w2 * 4..(y + 1) * w2 * 4];
        for x in 0..w2 {
            let i = 8 * x;
            let avg = |c: usize| ((r0[i + c] as u16 + r0[i + 4 + c] as u16 + r1[i + c] as u16 + r1[i + 4 + c] as u16 + 2) / 4) as u8;
            dst[4 * x] = avg(2);
            dst[4 * x + 1] = avg(1);
            dst[4 * x + 2] = avg(0);
            dst[4 * x + 3] = 255;
        }
    }
}

/// Paint the box `(x0, y0, x1, y1)` (exclusive end, clamped) with the row just above it (below it at
/// the top edge): behind blurred, distorted glass a baked-in pointer simply disappears.
fn fill_from_above(px: &mut [u8], w: usize, h: usize, (x0, y0, x1, y1): (i32, i32, i32, i32)) {
    let clamp = |v: i32, max: usize| v.clamp(0, max as i32) as usize;
    let (x0, x1, y0, y1) = (clamp(x0, w), clamp(x1, w), clamp(y0, h), clamp(y1, h));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let source = if y0 > 0 { y0 - 1 } else if y1 < h { y1 } else { return };
    let row = px[(source * w + x0) * 4..(source * w + x1) * 4].to_vec();
    for y in y0..y1 {
        px[(y * w + x0) * 4..(y * w + x1) * 4].copy_from_slice(&row);
    }
}

/// Mean relative luminance (WCAG, linearised sRGB) of an RGBA image, sampled every 4th pixel each way.
fn mean_luminance(rgba: &[u8], w: usize, h: usize) -> f32 {
    static LINEAR: Lazy<[f32; 256]> = Lazy::new(|| {
        std::array::from_fn(|v| {
            let c = v as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        })
    });
    let (mut sum, mut n) = (0.0f32, 0u32);
    for y in (0..h).step_by(4) {
        for x in (0..w).step_by(4) {
            let i = (y * w + x) * 4;
            sum += 0.2126 * LINEAR[rgba[i] as usize] + 0.7152 * LINEAR[rgba[i + 1] as usize] + 0.0722 * LINEAR[rgba[i + 2] as usize];
            n += 1;
        }
    }
    if n == 0 { 0.0 } else { sum / n as f32 }
}

fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y))
}

pub fn start(sink: Sink) {
    let _ = SINK.set(sink);
    std::thread::Builder::new()
        .name("lucent-dxgi".into())
        .spawn(move || {
            let mut capture: Option<Capture> = None;
            let mut last_panel = Instant::now() - PANEL_MIN_INTERVAL;
            let mut failures = 0u32;
            loop {
                let (dock, panel) = targets();
                let Some(anchor) = dock.or(panel) else {
                    // Fully paused: release the duplication + device and park until woken.
                    capture = None;
                    set_status(if PAUSED.load(Ordering::SeqCst) && ENABLED.load(Ordering::SeqCst) { "paused (fullscreen)" } else { "idle" });
                    let mut guard = WAKE.0.lock();
                    if targets() == (None, None) {
                        WAKE.1.wait_for(&mut guard, PARK_TIMEOUT);
                    }
                    continue;
                };

                // (Re)create when missing or when the dock (or, without it, Settings) moved to another
                // output. A Settings window on another output than the dock gets no frames: its page
                // falls back to frosted glass.
                let stale = capture.as_ref().is_some_and(|c| {
                    let cx = (anchor.left + anchor.right) / 2;
                    let cy = (anchor.top + anchor.bottom) / 2;
                    !contains_point(&c.desktop, cx, cy)
                });
                if capture.is_none() || stale {
                    match Capture::create(&anchor) {
                        Ok(c) => {
                            capture = Some(c);
                            FORCE_FULL.store(true, Ordering::SeqCst);
                            PANEL_FORCE.store(true, Ordering::SeqCst);
                            set_status("running");
                        }
                        Err(err) => {
                            set_status(&format!("error: {err}"));
                            capture = None;
                            failures += 1;
                            std::thread::sleep(backoff(failures).max(Duration::from_millis(1000)));
                            continue;
                        }
                    }
                }
                let Some(cap) = capture.as_mut() else { continue };
                // Dock: a margin around the pill; `inner` tells the shader where the pill is.
                // Snapshot mode reads a band once: later pill sizes re-point that still (`set_rect`).
                let snap = SNAPSHOT.load(Ordering::SeqCst);
                let dock_region = dock.and_then(|rect| {
                    let wide = dock_region(&rect, &cap.desktop, snap);
                    Some((cap.local_rect(&wide)?, cap.local_rect(&rect)?))
                });
                // Settings: exactly its own rect (clamped to this output).
                let panel_region = panel.and_then(|rect| cap.local_rect(&rect).map(|local| (local, rect)));
                if dock_region.is_none() {
                    // Not read meanwhile (Settings alone keeps the duplication): the dock frame may go stale.
                    cap.dock_read = None;
                }
                if dock_region.is_none() && panel_region.is_none() {
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }

                let started = Instant::now();
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource: Option<IDXGIResource> = None;
                // A forced refresh (new rect, resume) cannot wait for the desktop to change: a static
                // desktop never presents again, so the duplication is re-created below; its first
                // AcquireNextFrame always returns the complete current image.
                let dock_force = dock_region.is_some() && FORCE_FULL.load(Ordering::SeqCst);
                // Give DWM time to apply a fresh exclusion (start, resume, snapshot) before taking the picture.
                if dock_force && EXCLUDED_AT.lock().elapsed() < EXCLUDE_SETTLE {
                    std::thread::sleep(Duration::from_millis(30));
                    continue;
                }
                let panel_force = panel_region.is_some() && PANEL_FORCE.load(Ordering::SeqCst);
                if panel_force && PANEL_EXCLUDED_AT.lock().elapsed() < EXCLUDE_SETTLE {
                    std::thread::sleep(Duration::from_millis(30));
                    continue;
                }
                let forced = dock_force || panel_force;
                let timeout = if forced { 100 } else { ACQUIRE_TIMEOUT_MS };
                match unsafe { cap.duplication.AcquireNextFrame(timeout, &mut info, &mut resource) } {
                    Ok(()) => failures = 0,
                    Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                        // Static desktop: the frame held is still current, republished if the new pill fits in it.
                        // (Snapshot mode needs its real capture: the exclusion flips around it.)
                        if dock_force && !panel_force && !SNAPSHOT.load(Ordering::SeqCst) {
                            if let Some(seq) = cap.dock_read.zip(dock_region).and_then(|(read, (_, pill))| republish(&LATEST, &read, &pill)) {
                                FORCE_FULL.store(false, Ordering::SeqCst);
                                notify("dock", "glass:frame", seq);
                                continue;
                            }
                        }
                        if forced {
                            capture = None;
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        continue;
                    }
                    Err(err) => {
                        // DXGI_ERROR_ACCESS_LOST (mode change, secure desktop, UAC) or similar.
                        // Logged once per distinct code: a GPU reset or device removal leaves a trace in exit.log.
                        let code = err.code().0;
                        if LAST_ERROR.swap(code, Ordering::Relaxed) != code {
                            crate::win32::exit_log(&format!("dxgi: AcquireNextFrame failed 0x{:08X}", code as u32));
                        }
                        // Released at once (another app may want the output); retried after a growing pause.
                        capture = None;
                        failures += 1;
                        let wait = backoff(failures);
                        set_status(&format!("lost (0x{:08X}), retry in {} ms", code as u32, wait.as_millis()));
                        std::thread::sleep(wait);
                        continue;
                    }
                }

                let presented = info.AccumulatedFrames > 0 && info.LastPresentTime != 0;
                let texture = resource.as_ref().and_then(|r| r.cast::<ID3D11Texture2D>().ok());
                if let (Some(texture), Some((local, pill))) = (texture.as_ref(), dock_region) {
                    // After a republish the frame still holds the older region: a change in either refreshes it.
                    let watch = cap.dock_read.map_or(local, |read| union(&read, &local));
                    if dock_force || (presented && (cap.read_at.elapsed() >= STALE_READ || cap.region_changed(&info, &watch))) {
                        let extending = snap && SNAP_READ.lock().is_some();
                        match cap.read_region(texture, &local, inner_rect(&local, &pill), 0, &LATEST, extending) {
                            Ok(seq) => {
                                cap.dock_read = Some(local);
                                cap.read_at = Instant::now();
                                if dock_force {
                                    FORCE_FULL.store(false, Ordering::SeqCst);
                                }
                                if let Some(seq) = seq {
                                    notify("dock", "glass:frame", seq);
                                }
                                // Snapshot taken: the dock shows in captures again, the duplication parks.
                                if dock_force && SNAPSHOT.load(Ordering::SeqCst) {
                                    let d = cap.desktop;
                                    *SNAP_READ.lock() = Some(RECT { left: local.left + d.left, top: local.top + d.top, right: local.right + d.left, bottom: local.bottom + d.top });
                                    SNAP_DONE.store(true, Ordering::SeqCst);
                                    apply_affinity();
                                }
                            }
                            Err(err) => set_status(&format!("error: {err}")),
                        }
                    }
                }
                if let (Some(texture), Some((local, rect))) = (texture.as_ref(), panel_region) {
                    if presented && cap.region_changed(&info, &local) {
                        PANEL_PENDING.store(true, Ordering::SeqCst);
                    }
                    // Never refresh while the pointer is over Settings (a software cursor would be in the
                    // picture, and every pointer move would cost a frame); catch up once it leaves.
                    let pointer = cursor_pos().filter(|&(x, y)| contains_point(&rect, x, y));
                    let due = PANEL_PENDING.load(Ordering::SeqCst) && pointer.is_none() && last_panel.elapsed() >= PANEL_MIN_INTERVAL;
                    if panel_force || due {
                        // `inner` = where the captured (output-clamped) area sits inside the window.
                        let screen = RECT { left: local.left + cap.desktop.left, top: local.top + cap.desktop.top, right: local.right + cap.desktop.left, bottom: local.bottom + cap.desktop.top };
                        let baked = pointer.map(|(x, y)| (x - cap.desktop.left, y - cap.desktop.top));
                        match cap.read_panel(texture, &local, inner_rect(&rect, &screen), baked) {
                            Ok(seq) => {
                                // Only the read that consumed the flag clears it: one set meanwhile (switch, move) still counts.
                                if panel_force {
                                    PANEL_FORCE.store(false, Ordering::SeqCst);
                                }
                                PANEL_PENDING.store(false, Ordering::SeqCst);
                                last_panel = Instant::now();
                                if let Some(seq) = seq {
                                    notify("settings", "glass:panel", seq);
                                }
                                // « Visible dans les captures »: still taken, the panel's window shows in screenshots
                                // again until it moves. Otherwise it stays excluded and its glass stays live.
                                if panel_force && SNAPSHOT.load(Ordering::SeqCst) {
                                    PANEL_DONE.store(true, Ordering::SeqCst);
                                    release_panel(PANEL_HWND.load(Ordering::SeqCst));
                                }
                            }
                            Err(err) => set_status(&format!("error: {err}")),
                        }
                    }
                }
                drop(texture);
                drop(resource);
                unsafe {
                    let _ = cap.duplication.ReleaseFrame();
                }
                // Cap the loop at MAX_FPS whether or not a region changed: changes elsewhere on screen
                // (video, scrolling) would otherwise wake this thread at the refresh rate. DXGI
                // accumulates dirty rects across the frames skipped meanwhile.
                let frame_budget = Duration::from_millis(1000 / if crate::win32::os::eco() { ECO_MAX_FPS } else { MAX_FPS });
                let spent = started.elapsed();
                if spent < frame_budget {
                    std::thread::sleep(frame_budget - spent);
                }
            }
        })
        .expect("spawn DXGI capture thread");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dock_is_only_excluded_from_capture_while_its_live_glass_shows() {
        assert_eq!(wanted_affinity(true, false, false), WDA_EXCLUDEFROMCAPTURE);
        // Hidden behind a fullscreen game / auto-hidden: capturable, so NVIDIA ShadowPlay keeps recording.
        assert_eq!(wanted_affinity(true, true, false), WDA_NONE);
        // Snapshot taken, or another theme.
        assert_eq!(wanted_affinity(true, false, true), WDA_NONE);
        assert_eq!(wanted_affinity(false, false, false), WDA_NONE);
    }

    #[test]
    fn failed_duplications_back_off_instead_of_spinning() {
        let waits: Vec<u128> = (1..=8).map(|n| backoff(n).as_millis()).collect();
        assert_eq!(waits, [250, 500, 1000, 2000, 4000, 5000, 5000, 5000]);
        assert_eq!(backoff(0).as_millis(), 250);
    }

    #[test]
    fn a_pill_inside_the_held_region_republishes_that_frame() {
        let read = RECT { left: 100, top: 900, right: 1300, bottom: 1080 };
        let old = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
        let frame = Mutex::new(FrameBuffer { seq: old, width: 1200, height: 180, inner: [64, 64, 1072, 52], origin: [100, 900], bgra: vec![0; 1200 * 180 * 4], lum: 0.0 });
        // Three px wider on the right: same pixels, the pill now ends further inside them.
        let pill = RECT { left: 164, top: 964, right: 1239, bottom: 1016 };
        let seq = republish(&frame, &read, &pill).expect("republished");
        assert!(seq > old && frame.lock().seq == seq);
        assert_eq!(frame.lock().inner, [64, 64, 1075, 52]);
        // Past the held region, or no frame at all: a real capture is needed.
        assert!(republish(&frame, &read, &RECT { right: 1301, ..pill }).is_none());
        assert!(republish(&frame, &read, &RECT { top: 899, ..pill }).is_none());
        frame.lock().seq = 0;
        assert!(republish(&frame, &read, &pill).is_none());
        assert_eq!(union(&read, &RECT { left: 50, top: 950, right: 1200, bottom: 1100 }), RECT { left: 50, top: 900, right: 1300, bottom: 1100 });
    }

    #[test]
    fn popup_extension_keeps_the_dock_but_fullscreen_exit_replaces_it() {
        let fresh = [99; 16];
        for (origin, dx, dy) in [([-2, 10], 0, 0), ([-3, 8], 1, 2), ([-4, 10], 2, 0)] {
            let mut frame = FrameBuffer { seq: 1, width: 2, height: 2, inner: [0, 0, 2, 2], origin: [-2, 10],
                bgra: (1..=16).collect(), lum: 0.0 };
            let old = frame.bgra.clone();
            copy_dock_pixels(&mut frame, origin, 4, 4, true, |_| &fresh);
            let mut expected = vec![99; 64];
            for i in 0..2 {
                let start = (dy + i) * 16 + dx * 4;
                expected[start..start + 8].copy_from_slice(&old[i * 8..i * 8 + 8]);
            }
            assert_eq!(frame.bgra, expected);
            copy_dock_pixels(&mut frame, origin, 4, 4, false, |_| &fresh);
            assert_eq!(frame.bgra, vec![99; 64]);
        }
    }

    #[test]
    fn snapshot_bands_follow_their_own_output_and_axis() {
        let desktop = RECT { left: -1920, top: -240, right: 0, bottom: 840 };
        let pill = RECT { left: -1100, top: 700, right: -820, bottom: 750 };
        let band = dock_region(&pill, &desktop, true);
        assert_eq!((band.left, band.right), (-1920, 0));
        assert_eq!((band.top, band.bottom), (700 - BLUR_MARGIN, 750 + BLUR_MARGIN));
        assert_eq!(dock_region(&pill, &desktop, false), inflate(&pill, BLUR_MARGIN));
        let side = RECT { left: -1900, top: 10, right: -1850, bottom: 600 };
        let vertical = dock_region(&side, &desktop, true);
        assert_eq!((vertical.top, vertical.bottom), (-240, 840));
        assert_eq!((vertical.left, vertical.right), (-1900 - BLUR_MARGIN, -1850 + BLUR_MARGIN));
    }

    #[test]
    #[ignore = "requires a Windows desktop with two DXGI outputs, run in its own process"]
    fn two_monitors_keep_independent_glass_snapshots() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;
        // Test windows are offscreen. Inspect frame geometry only, never save desktop pixels.
        let mut screens = Vec::new();
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
            let mut a = 0;
            while let Ok(adapter) = factory.EnumAdapters1(a) {
                let mut o = 0;
                while let Ok(output) = adapter.EnumOutputs(o) {
                    let desc = output.GetDesc().unwrap();
                    if desc.AttachedToDesktop.as_bool() {
                        screens.push(desc.DesktopCoordinates);
                    }
                    o += 1;
                }
                a += 1;
            }
        }
        screens.sort_by_key(|r| (r.left != 0 || r.top != 0, r.left));
        assert!(screens.len() >= 2, "{screens:?}");
        let windows = [0, 1].map(|_| unsafe {
            CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED, w!("Static"), w!(""),
                WS_POPUP | WS_VISIBLE, -32000, -32000, 32, 32, None, None, None, None).unwrap()
        });
        let pill = |r: RECT| RECT { left: r.left + 100, right: r.left + 480, top: r.bottom - 100, bottom: r.bottom - 50 };
        start(Arc::new(crate::events::NullSink));
        set_snapshot(true);
        set_enabled(Some(windows[0].0 as isize), true);
        set_paused(false);
        set_rect(pill(screens[0]));
        set_extra_enabled(true);
        set_extra_rect("dock-1", windows[1].0 as isize, pill(screens[1]));
        let wait = |ready: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !ready() {
                assert!(start.elapsed() < Duration::from_secs(8), "DXGI timeout on {screens:?}, {}", status());
                unsafe {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let info = |f: &FrameBuffer| (f.origin, f.width, f.inner, f.seq);
        wait(&|| with_latest(info).is_some() && with_extra("dock-1", info).is_some());
        let frames = [with_latest(info).unwrap(), with_extra("dock-1", info).unwrap()];
        for (i, (origin, width, inner, _)) in frames.iter().enumerate() {
            eprintln!("dock {i} on {:?}: origin {origin:?}, width {width}, inner {inner:?}", screens[i]);
            assert_eq!(origin[0], screens[i].left);
            assert_eq!(*width as i32, screens[i].right - screens[i].left);
            assert_eq!(inner[0], 100);
        }
        let mut wide = pill(screens[1]);
        wide.right += 100;
        set_extra_rect("dock-1", windows[1].0 as isize, wide);
        wait(&|| with_extra("dock-1", info).is_some_and(|f| f.2[2] == 480));
        assert_eq!(with_latest(info).unwrap(), frames[0]);
        wait(&|| windows.iter().all(|hwnd| unsafe {
            let mut value = 0;
            GetWindowDisplayAffinity(*hwnd, &mut value).is_ok() && value == WDA_NONE.0
        }));
        // Both frozen monitors can be refreshed without geometry changes.
        refresh_dock_snapshot("dock");
        refresh_dock_snapshot("dock-1");
        wait(&|| SNAP_DONE.load(Ordering::SeqCst) && !EXTRAS.lock()["dock-1"].refresh.load(Ordering::SeqCst));
        wait(&|| windows.iter().all(|hwnd| unsafe {
            let mut value = 0;
            GetWindowDisplayAffinity(*hwnd, &mut value).is_ok() && value == WDA_NONE.0
        }));
        // Turning off glass on the primary must leave the other screen independent.
        set_enabled(Some(windows[0].0 as isize), false);
        set_snapshot(false);
        wait(&|| with_extra("dock-1", info).is_some_and(|f| f.1 < frames[1].1));
        set_snapshot(true);
        wait(&|| with_extra("dock-1", info).is_some_and(|f| f.1 == frames[1].1));
        set_extra_enabled(false);
        set_enabled(None, false);
        for hwnd in windows { unsafe { DestroyWindow(hwnd).unwrap() } }
    }

    #[test]
    fn inner_rect_locates_the_pill_inside_the_padded_capture() {
        // Margin fully available on every side.
        let pill = RECT { left: 400, top: 700, right: 2157, bottom: 758 };
        assert_eq!(inner_rect(&inflate(&pill, 48), &pill), [48, 48, 1757, 58]);
        // Dock near the bottom of a 1440px monitor: the margin below is clamped to 10px.
        let pill = RECT { left: 401, top: 1372, right: 2158, bottom: 1430 };
        let captured = RECT { left: 353, top: 1324, right: 2206, bottom: 1440 };
        assert_eq!(inner_rect(&captured, &pill), [48, 48, 1757, 58]);
        assert_eq!(captured.bottom - captured.top, 116);
        // Dock flush with the top-left corner: no margin above or to the left.
        let pill = RECT { left: 0, top: 0, right: 800, bottom: 58 };
        assert_eq!(inner_rect(&RECT { left: 0, top: 0, right: 848, bottom: 106 }, &pill), [0, 0, 800, 58]);
    }

    #[test]
    fn panel_frames_are_half_resolution_rgba() {
        // 4×2 BGRA, pitch 20 (4 bytes of row padding): two 2×2 blocks, solid blue and mid grey.
        let mut src = vec![0u8; 40];
        for y in 0..2 {
            for x in 0..4 {
                let px = if x < 2 { [255, 0, 0, 255] } else { [100, 100, 100, 255] };
                src[y * 20 + x * 4..y * 20 + x * 4 + 4].copy_from_slice(&px);
            }
        }
        let mut out = Vec::new();
        downsample_bgra_to_rgba(&src, 20, 2, 1, &mut out);
        assert_eq!(out, vec![0, 0, 255, 255, 100, 100, 100, 255]);
        assert!(mean_luminance(&[255; 16], 2, 2) > 0.999);
        assert_eq!(mean_luminance(&[0, 0, 0, 255], 1, 1), 0.0);
    }

    #[test]
    fn a_baked_pointer_is_painted_over_from_the_row_above() {
        // 3×3 image, rows 10, 20, 30 (all channels); a pointer box over the centre pixel.
        let mut px: Vec<u8> = [10u8, 20, 30].iter().flat_map(|&v| [v; 12]).collect();
        fill_from_above(&mut px, 3, 3, (1, 1, 2, 2));
        assert_eq!(&px[16..20], &[10, 10, 10, 10]);
        assert_eq!(&px[12..16], &[20, 20, 20, 20]);
        // Box at the top edge: filled from the row below; out-of-range boxes are clamped or ignored.
        fill_from_above(&mut px, 3, 3, (0, -5, 3, 1));
        assert_eq!(&px[0..12], &px[12..24]);
        assert_eq!(&px[0..4], &[20, 20, 20, 20]);
        fill_from_above(&mut px, 3, 3, (5, 5, 9, 9));
    }

    #[test]
    fn panel_capture_offset_is_the_captured_area_inside_the_window() {
        // Settings fully on the output: the capture is the whole window.
        let window = RECT { left: 780, top: 380, right: 1780, bottom: 1060 };
        assert_eq!(inner_rect(&window, &window), [0, 0, 1000, 680]);
        // Hanging 200 px off the left edge of an output starting at x = 0: the capture starts 200 px in.
        let window = RECT { left: -200, top: 100, right: 800, bottom: 780 };
        let captured = RECT { left: 0, top: 100, right: 800, bottom: 780 };
        assert_eq!(inner_rect(&window, &captured), [200, 0, 800, 680]);
    }
}
