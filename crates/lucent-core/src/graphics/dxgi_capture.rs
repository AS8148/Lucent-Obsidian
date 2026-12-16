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
//!   every 250 ms instead of parking while its dock is hidden. Snapshot mode: one still of its screen edge. Off: threads end, exclusions are dropped.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use parking_lot::{Condvar, Mutex, MutexGuard};
use crate::events::Sink;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_BIND_SHADER_RESOURCE, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, DXGI_OUTPUT_DESC,
    IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowDisplayAffinity, IsWindow, IsWindowVisible, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WINDOW_DISPLAY_AFFINITY};
use windows::core::Interface;

use super::FrameBuffer;
use crate::win32::{exit_log, from_wide, wide};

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
}

pub fn set_extra_enabled(enabled: bool) {
    let enabled = enabled && live_supported();
    if EXTRA_ENABLED.swap(enabled, Ordering::SeqCst) == enabled || enabled {
        return;
    }
    // Off: each thread sees its slot gone and ends; the docks show in captures again. Floating cards keep theirs.
    let slots: Vec<Arc<ExtraSlot>> = EXTRAS.lock().extract_if(|label, _| label.starts_with("dock")).map(|(_, s)| s).collect();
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
/// Like every live glass it needs a liquid-glass theme; with « Visible dans les captures » it is a still.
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
    let slot = Arc::new(ExtraSlot { hwnd, rect: Mutex::new(rect), frame: Mutex::new(FrameBuffer::empty()), force: AtomicBool::new(true) });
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
    // Snapshot mode: one still per placement, then capturable (like Settings). An extra dock's is a band along its whole
    // edge, so a clock or a track title that resizes the dock reuses it. `snapped`: the screen region it holds.
    let overlay = !label.starts_with("dock");
    let mut snapped: Option<RECT> = None;
    let mut was_snap = false;
    loop {
        let current = EXTRAS.lock().get(&label).is_some_and(|s| Arc::ptr_eq(s, &slot));
        if !current || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            let mut map = EXTRAS.lock();
            if map.get(&label).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                map.remove(&label);
            }
            return;
        }
        // Nothing to draw: not liquid glass, or the dock hidden (fullscreen on its screen).
        // An extra dock keeps its glass when the main one has a flat look of its own (bars per screen).
        let glass = if overlay { &ENABLED } else { &EXTRA_ENABLED };
        let active = glass.load(Ordering::SeqCst) && unsafe { IsWindowVisible(hwnd) }.as_bool();
        let snap = SNAPSHOT.load(Ordering::SeqCst);
        if std::mem::replace(&mut was_snap, snap) != snap || !active {
            snapped = None;
            capture = None;
            slot.force.store(true, Ordering::SeqCst);
        }
        if let Some(read) = snapped {
            if slot.force.load(Ordering::SeqCst) {
                let rect = slot.rect.lock();
                match (!overlay).then(|| republish(&slot.frame, &read, &rect)).flatten() {
                    Some(seq) => {
                        slot.force.store(false, Ordering::SeqCst);
                        drop(rect);
                        notify(&label, "glass:frame", seq);
                    }
                    None => snapped = None,
                }
            }
            if snapped.is_some() {
                // Still taken: shows in captures, nothing duplicated until the dock or the card moves.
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
        let region = if snap && !overlay { still_band(&rect, &cap.desktop) } else { inflate(&rect, BLUR_MARGIN) };
        let Some((local, pill)) = cap.local_rect(&region).zip(cap.local_rect(&rect)) else {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        };
        let started = Instant::now();
        let force = slot.force.load(Ordering::SeqCst);
        let screen = cap.screen.clone();
        let frame = match screen.next(&mut cap.seen, if force { 100 } else { ACQUIRE_TIMEOUT_MS }) {
            Ok(f) => {
                failures = 0;
                f
            }
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                if force {
                    // Static desktop: the frame held is still current, republished if the pill fits in it (see
                    // `republish`). Otherwise a new duplication, whose first frame is the whole image.
                    match cap.dock_read.and_then(|read| republish(&slot.frame, &read, &pill)) {
                        Some(seq) => {
                            slot.force.store(false, Ordering::SeqCst);
                            notify(&label, "glass:frame", seq);
                        }
                        None => screen.refresh(),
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
        };
        if let Some(texture) = &frame.texture {
            let watch = cap.dock_read.map_or(local, |read| union(&read, &local));
            if force || frame.changed(&watch) || (frame.presented() && cap.read_at.elapsed() >= STALE_READ) {
                if let Ok(seq) = cap.read_region(texture, &local, inner_rect(&local, &pill), 0, &slot.frame) {
                    cap.dock_read = Some(local);
                    cap.read_at = Instant::now();
                    if force {
                        // Moved meanwhile: asked again for the new place.
                        let placed = slot.rect.lock();
                        slot.force.store(*placed != rect, Ordering::SeqCst);
                        drop(placed);
                        let d = cap.desktop;
                        snapped = snap.then(|| RECT { left: local.left + d.left, top: local.top + d.top, right: local.right + d.left, bottom: local.bottom + d.top });
                    }
                    if let Some(seq) = seq {
                        notify(&label, "glass:frame", seq);
                    }
                }
            }
        }
        drop(frame);
        // Extra docks follow the desktop at 30 fps like the main one (frames identical to the last are still dropped,
        // so a still wallpaper costs nothing); eco mode keeps them at 15 (an animated wallpaper re-reads, sends and
        // re-blurs a frame every tick: ~40 % of one core at 30 fps in a debug build).
        let budget = Duration::from_millis(1000 / if crate::win32::os::eco() { ECO_MAX_FPS } else { MAX_FPS });
        if let Some(rest) = budget.checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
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

/// An extra dock's still in snapshot mode: its whole screen edge, whatever the dock's length.
fn still_band(rect: &RECT, desktop: &RECT) -> RECT {
    let r = inflate(rect, BLUR_MARGIN);
    if rect.right - rect.left >= rect.bottom - rect.top {
        RECT { left: desktop.left, right: desktop.right, ..r }
    } else {
        RECT { top: desktop.top, bottom: desktop.bottom, ..r }
    }
}

/// Bounding box of two rects.
fn union(a: &RECT, b: &RECT) -> RECT {
    RECT { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) }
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

/// One monitor's duplication. Windows refuses a second one of the same output in one process (E_INVALIDARG), so the bar,
/// the notch and every floating card on a monitor share it: each used to open its own, and all but the first stayed solid.
struct Screen {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    desktop: RECT,
    /// Captures reading this monitor.
    users: AtomicUsize,
    state: Mutex<ScreenState>,
}

struct ScreenState {
    /// None: made again by the next `next`, whose first frame is the whole current image.
    duplication: Option<IDXGIOutputDuplication>,
    fresh: bool,
    /// Lost (mode change, secure desktop): every capture drops it and finds its output again.
    dead: bool,
    /// Frames acquired so far, what each of the last ones changed (None = everything), and the last whole image. The last
    /// two are kept only while several captures share the monitor: one of them acquires a frame, the others read the copy.
    seq: u64,
    log: VecDeque<(u64, Option<Vec<RECT>>)>,
    latest: Option<ID3D11Texture2D>,
    metadata: Vec<u8>,
}

// COM pointers of a free-threaded device; the duplication and the immediate context are only used under `state`.
unsafe impl Send for Screen {}
unsafe impl Sync for Screen {}

static SCREENS: Lazy<Mutex<Vec<Weak<Screen>>>> = Lazy::new(|| Mutex::new(Vec::new()));

/// How many frames back a capture can ask what changed; older than that, everything did.
const CHANGE_LOG: usize = 16;

/// A desktop image, held (with the monitor's lock) until dropped.
struct Frame<'a> {
    state: MutexGuard<'a, ScreenState>,
    texture: Option<ID3D11Texture2D>,
    /// Acquired by this call (to release), not another capture's copy.
    held: bool,
    /// What changed since this capture's previous frame; None = everything.
    changes: Option<Vec<RECT>>,
}

impl Frame<'_> {
    fn presented(&self) -> bool {
        self.changes.as_ref().is_none_or(|c| !c.is_empty())
    }

    fn changed(&self, local: &RECT) -> bool {
        self.changes.as_ref().is_none_or(|c| c.iter().any(|r| intersects(r, local)))
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        self.texture = None;
        if self.held {
            if let Some(d) = &self.state.duplication {
                let _ = unsafe { d.ReleaseFrame() };
            }
        }
    }
}

/// What changed after frame `seen`: the rects of every later frame, None when one changed everything or is forgotten.
fn changes_since(log: &VecDeque<(u64, Option<Vec<RECT>>)>, seen: u64) -> Option<Vec<RECT>> {
    if log.front().is_none_or(|f| f.0 > seen + 1) {
        return None;
    }
    log.iter().filter(|f| f.0 > seen).map(|f| f.1.clone()).collect::<Option<Vec<_>>>().map(|v| v.concat())
}

impl Screen {
    /// The next image newer than frame `seen`: another capture's copy at once, else the duplication's next one.
    fn next(&self, seen: &mut u64, timeout: u32) -> windows::core::Result<Frame<'_>> {
        let mut st = self.state.lock();
        if st.dead {
            return Err(DXGI_ERROR_ACCESS_LOST.into());
        }
        if st.seq > *seen {
            if let Some(texture) = st.latest.clone() {
                let changes = changes_since(&st.log, *seen);
                *seen = st.seq;
                return Ok(Frame { state: st, texture: Some(texture), held: false, changes });
            }
        }
        let lose = |st: &mut ScreenState, err| {
            (st.dead, st.duplication, st.latest) = (true, None, None);
            Err(err)
        };
        if st.duplication.is_none() {
            match unsafe { self.output.DuplicateOutput(&self.device) } {
                Ok(d) => (st.duplication, st.fresh) = (Some(d), true),
                Err(err) => return lose(&mut st, err),
            }
        }
        let duplication = st.duplication.clone().expect("duplication");
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let asked = Instant::now();
        loop {
            if let Err(err) = unsafe { duplication.AcquireNextFrame(timeout, &mut info, &mut resource) } {
                return if err.code() == DXGI_ERROR_WAIT_TIMEOUT { Err(err) } else { lose(&mut st, err) };
            }
            // A new duplication can open on a frame nothing was presented in: an all black image, not the desktop.
            if !st.fresh || info.LastPresentTime != 0 {
                break;
            }
            resource = None;
            let _ = unsafe { duplication.ReleaseFrame() };
            if asked.elapsed() >= Duration::from_millis(timeout as u64) {
                return Err(DXGI_ERROR_WAIT_TIMEOUT.into());
            }
        }
        let texture = resource.and_then(|r| r.cast::<ID3D11Texture2D>().ok());
        let presented = info.AccumulatedFrames > 0 && info.LastPresentTime != 0;
        let changes = if std::mem::take(&mut st.fresh) {
            None
        } else if presented {
            changed_rects(&duplication, info.TotalMetadataBufferSize as usize, &mut st.metadata)
        } else {
            Some(Vec::new())
        };
        st.seq += 1;
        *seen = st.seq;
        if self.users.load(Ordering::SeqCst) > 1 {
            let entry = (st.seq, changes.clone());
            st.log.push_back(entry);
            if st.log.len() > CHANGE_LOG {
                st.log.pop_front();
            }
            // A pointer move alone changes no pixel: the copy stays good.
            if st.latest.is_none() || changes.as_ref().is_none_or(|c| !c.is_empty()) {
                st.latest = texture.as_ref().and_then(|t| self.copy(t, st.latest.take()));
            }
        } else {
            st.latest = None;
            st.log.clear();
        }
        Ok(Frame { state: st, texture, held: true, changes })
    }

    /// The whole image, kept in `into` (reused) for the other captures of this monitor.
    fn copy(&self, from: &ID3D11Texture2D, into: Option<ID3D11Texture2D>) -> Option<ID3D11Texture2D> {
        let tex = into.or_else(|| {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { from.GetDesc(&mut desc) };
            let desc = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, CPUAccessFlags: 0, MiscFlags: 0, ..desc };
            let mut tex = None;
            unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }.ok()?;
            tex
        })?;
        unsafe { self.context.CopyResource(&tex, from) };
        Some(tex)
    }

    /// The next frame is the whole current image, even on a desktop where nothing moves.
    fn refresh(&self) {
        let mut st = self.state.lock();
        // One still waiting for its first image would only start waiting again.
        if !st.fresh {
            (st.duplication, st.latest) = (None, None);
        }
    }
}

/// The dirty and move rects of the acquired frame; None (everything) when they cannot be read.
fn changed_rects(duplication: &IDXGIOutputDuplication, size: usize, metadata: &mut Vec<u8>) -> Option<Vec<RECT>> {
    // A presented image without rects (an app taking the screen over directly): all of it may be new. `read_region`
    // still drops one that is the same.
    if size == 0 {
        return None;
    }
    if metadata.len() < size {
        metadata.resize(size, 0);
    }
    let mut out = Vec::new();
    let mut required = 0u32;
    unsafe {
        if duplication.GetFrameMoveRects(size as u32, metadata.as_mut_ptr() as *mut DXGI_OUTDUPL_MOVE_RECT, &mut required).is_ok() {
            let count = required as usize / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
            out.extend(std::slice::from_raw_parts(metadata.as_ptr() as *const DXGI_OUTDUPL_MOVE_RECT, count).iter().map(|m| m.DestinationRect));
        }
        duplication.GetFrameDirtyRects(size as u32, metadata.as_mut_ptr() as *mut RECT, &mut required).ok()?;
        out.extend_from_slice(std::slice::from_raw_parts(metadata.as_ptr() as *const RECT, required as usize / std::mem::size_of::<RECT>()));
    }
    Some(out)
}

struct Capture {
    screen: Arc<Screen>,
    /// The last frame of `screen` this capture read.
    seen: u64,
    desktop: RECT,
    /// One reused staging texture per region (0 = dock, 1 = Settings window).
    staging: [Option<(ID3D11Texture2D, u32, u32)>; 2],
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

pub fn intersects(a: &RECT, b: &RECT) -> bool {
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

impl Drop for Capture {
    fn drop(&mut self) {
        self.screen.users.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Capture {
    fn create(target: &RECT) -> Result<Capture, String> {
        let (adapter, output, desc) = find_output(target).ok_or("no DXGI output under the dock")?;
        let desktop = desc.DesktopCoordinates;
        let mut screens = SCREENS.lock();
        screens.retain(|s| s.strong_count() > 0);
        let shared = screens.iter().filter_map(Weak::upgrade).find(|s| s.desktop == desktop && !s.state.lock().dead);
        let screen = match shared {
            Some(s) => s,
            None => {
                let s = Arc::new(Screen::new(adapter, output, &desc)?);
                screens.push(Arc::downgrade(&s));
                s
            }
        };
        // Counted before the refresh: every later frame is copied for this capture too.
        screen.users.fetch_add(1, Ordering::SeqCst);
        screen.refresh();
        let seen = screen.state.lock().seq;
        Ok(Capture { screen, seen, desktop, staging: [None, None], scratch: Vec::new(), dock_read: None, read_at: Instant::now() })
    }
}

/// A PC with two graphics cards only lets the one that drives the screen capture it, and Windows picks the card per
/// program: ask for that one (« power saving », as in Windows' own graphics settings), from the next start on. A choice
/// the user already made stays.
fn prefer_the_screens_gpu() {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW};
    use windows::core::{PCWSTR, w};
    let Ok(exe) = std::env::current_exe() else { return };
    let key = w!(r"Software\Microsoft\DirectX\UserGpuPreferences");
    let (exe, value) = (wide(&exe.to_string_lossy()), wide("GpuPreference=1;"));
    let asked = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key, PCWSTR(exe.as_ptr()), RRF_RT_REG_SZ, None, None, None).is_err()
            && RegSetKeyValueW(HKEY_CURRENT_USER, key, PCWSTR(exe.as_ptr()), REG_SZ.0, Some(value.as_ptr() as *const _), (value.len() * 2) as u32).is_ok()
    };
    if asked {
        exit_log("live glass: this graphics card cannot capture the screen, Lucent uses the screen's own card from the next start");
    }
}

impl Screen {
    fn new(adapter: IDXGIAdapter1, output: IDXGIOutput1, desc: &DXGI_OUTPUT_DESC) -> Result<Screen, String> {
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
            let duplication = output.DuplicateOutput(&device).map_err(|e| {
                if e.code() == DXGI_ERROR_UNSUPPORTED {
                    prefer_the_screens_gpu();
                }
                format!("DuplicateOutput: {e} ({})", adapter.GetDesc1().map(|d| from_wide(&d.Description)).unwrap_or_default())
            })?;
            let state = ScreenState { duplication: Some(duplication), fresh: true, dead: false, seq: 0, log: VecDeque::new(), latest: None, metadata: Vec::new() };
            Ok(Screen { device, context, output, desktop: desc.DesktopCoordinates, users: AtomicUsize::new(0), state: Mutex::new(state) })
        }
    }
}

impl Capture {
    /// Dock rect clamped to this output, in output-relative coordinates.
    fn local_rect(&self, screen: &RECT) -> Option<RECT> {
        let left = screen.left.max(self.desktop.left) - self.desktop.left;
        let top = screen.top.max(self.desktop.top) - self.desktop.top;
        let right = screen.right.min(self.desktop.right) - self.desktop.left;
        let bottom = screen.bottom.min(self.desktop.bottom) - self.desktop.top;
        if right - left < 4 || bottom - top < 4 { None } else { Some(RECT { left, top, right, bottom }) }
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
        unsafe { self.screen.device.CreateTexture2D(&desc, None, Some(&mut tex)) }.map_err(|e| format!("CreateTexture2D: {e}"))?;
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
    fn read_region(&mut self, frame_tex: &ID3D11Texture2D, local: &RECT, inner: [u32; 4], slot: usize, target: &Mutex<FrameBuffer>) -> Result<Option<u64>, String> {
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
            self.screen.context.CopySubresourceRegion(&staging, 0, 0, 0, 0, frame_tex, 0, Some(&region));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.screen.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("Map: {e}"))?;
            let row_bytes = w as usize * 4;
            let mut frame = target.lock();
            let src = mapped.pData as *const u8;
            let row = |y: usize| std::slice::from_raw_parts(src.add(y * mapped.RowPitch as usize), row_bytes);
            let same_size = frame.seq != 0 && frame.inner == inner && frame.width == w && frame.height == h && frame.bgra.len() == row_bytes * h as usize;
            if same_size {
                // One read of the mapped texture: only the rows from the first different one down are copied.
                let first_diff = frame.bgra.chunks_exact(row_bytes).enumerate().find_map(|(y, old)| (old != row(y)).then_some(y));
                let Some(y0) = first_diff else {
                    self.screen.context.Unmap(&staging, 0);
                    return Ok(None);
                };
                for (dy, out) in frame.bgra[y0 * row_bytes..].chunks_exact_mut(row_bytes).enumerate() {
                    out.copy_from_slice(row(y0 + dy));
                }
            } else {
                // No-op (no allocation) unless the dock rect changed size.
                frame.bgra.resize(row_bytes * h as usize, 0);
                for (y, out) in frame.bgra.chunks_exact_mut(row_bytes).enumerate() {
                    out.copy_from_slice(row(y));
                }
            }
            self.screen.context.Unmap(&staging, 0);
            frame.width = w;
            frame.height = h;
            frame.inner = inner;
            frame.origin = [self.desktop.left + local.left, self.desktop.top + local.top];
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
            self.screen.context.CopySubresourceRegion(&staging, 0, 0, 0, 0, frame_tex, 0, Some(&region));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.screen.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("Map: {e}"))?;
            let pitch = mapped.RowPitch as usize;
            let src = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * (h as usize - 1) + w as usize * 4);
            downsample_bgra_to_rgba(src, pitch, w2, h2, &mut self.scratch);
            self.screen.context.Unmap(&staging, 0);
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
                            // A bar placed meanwhile is tried at once, not after the whole pause (up to 5 s of flat glass).
                            {
                                let mut guard = WAKE.0.lock();
                                if targets() == (dock, panel) {
                                    WAKE.1.wait_for(&mut guard, backoff(failures).max(Duration::from_millis(1000)));
                                }
                            }
                            if targets() != (dock, panel) {
                                failures = 0;
                                std::thread::sleep(Duration::from_millis(100));
                            }
                            continue;
                        }
                    }
                }
                let Some(cap) = capture.as_mut() else { continue };
                // Dock: a margin around the pill; `inner` tells the shader where the pill is.
                // Snapshot mode reads the whole screen width once: later pill sizes re-point that still (`set_rect`).
                let snap = SNAPSHOT.load(Ordering::SeqCst);
                let dock_region = dock.and_then(|rect| {
                    let mut wide = inflate(&rect, BLUR_MARGIN);
                    if snap {
                        (wide.left, wide.right) = (cap.desktop.left, cap.desktop.right);
                    }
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
                let screen = cap.screen.clone();
                let frame = match screen.next(&mut cap.seen, timeout) {
                    Ok(f) => {
                        failures = 0;
                        f
                    }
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
                            screen.refresh();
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
                };

                if let (Some(texture), Some((local, pill))) = (frame.texture.as_ref(), dock_region) {
                    // After a republish the frame still holds the older region: a change in either refreshes it.
                    let watch = cap.dock_read.map_or(local, |read| union(&read, &local));
                    if dock_force || frame.changed(&watch) || (frame.presented() && cap.read_at.elapsed() >= STALE_READ) {
                        match cap.read_region(texture, &local, inner_rect(&local, &pill), 0, &LATEST) {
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
                if let (Some(texture), Some((local, rect))) = (frame.texture.as_ref(), panel_region) {
                    if frame.changed(&local) {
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
                drop(frame);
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
    fn an_extra_docks_still_spans_its_screen_edge() {
        // A monitor left of and above the main one.
        let desktop = RECT { left: -1920, top: -300, right: 0, bottom: 780 };
        let bar = RECT { left: -1400, top: 700, right: -500, bottom: 760 };
        assert_eq!(still_band(&bar, &desktop), RECT { left: -1920, top: 700 - BLUR_MARGIN, right: 0, bottom: 760 + BLUR_MARGIN });
        let side = RECT { left: -1910, top: 0, right: -1850, bottom: 400 };
        assert_eq!(still_band(&side, &desktop), RECT { left: -1910 - BLUR_MARGIN, top: -300, right: -1850 + BLUR_MARGIN, bottom: 780 });
    }

    #[test]
    fn a_shared_monitor_tells_each_capture_what_it_missed() {
        let r = |x: i32| RECT { left: x, top: 0, right: x + 10, bottom: 10 };
        let log = VecDeque::from([(5, Some(vec![r(0)])), (6, Some(vec![])), (7, Some(vec![r(50), r(80)]))]);
        assert_eq!(changes_since(&log, 4), Some(vec![r(0), r(50), r(80)]));
        assert_eq!(changes_since(&log, 6), Some(vec![r(50), r(80)]));
        // Forgotten frames, or one that changed everything: read it all again.
        assert_eq!(changes_since(&log, 3), None);
        assert_eq!(changes_since(&VecDeque::from([(5, Some(vec![r(0)])), (6, None)]), 4), None);
    }

    /// Live: needs a desktop (`cargo test -p lucent-core live_two_captures -- --ignored`).
    #[test]
    #[ignore]
    fn live_two_captures_share_one_monitor() {
        let rect = RECT { left: 100, top: 100, right: 300, bottom: 200 };
        let read = |cap: &mut Capture| {
            let screen = cap.screen.clone();
            let frame = screen.next(&mut cap.seen, 500).expect("frame");
            let out = Mutex::new(FrameBuffer::empty());
            let local = cap.local_rect(&rect).expect("on screen");
            cap.read_region(frame.texture.as_ref().expect("texture"), &local, [0, 0, 200, 100], 0, &out).expect("read");
            out.into_inner().bgra
        };
        let mut a = Capture::create(&rect).expect("first");
        assert_eq!(read(&mut a).len(), 200 * 100 * 4);
        let mut b = Capture::create(&rect).expect("second on the same monitor");
        let (pb, pa) = (read(&mut b), read(&mut a));
        assert_eq!(pa, pb);
        drop(a);
        b.screen.refresh();
        assert_eq!(read(&mut b).len(), 200 * 100 * 4);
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
