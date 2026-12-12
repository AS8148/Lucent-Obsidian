# Window animation and bar defaults — analysis and measurements

Base: Lucent Obsidian 3.0.10. Measured on a desktop with an Intel i5-12400F (6C/12T), 32 GB of RAM and an
NVIDIA GeForce RTX 5070, Windows 11 build 26300, one 2560×1440 screen at 100 %.

## 1. The minimize / restore animation stuttered — why

`LUCENT_PERF=1` logs the adapters the docks pick:

```
dock dock on NVIDIA GeForce RTX 5070 (DiscreteGpu) choice=Auto scanout=Some((4318, 12036))
genie renderer installed on NVIDIA GeForce RTX 5070 (DiscreteGpu, Dx12)
```

So the GPU was used all along (a desktop has no iGPU here): this is not a case of software rendering.

The bar and the genie funnel share one wgpu device (one per scan-out GPU, by design). While a window poured
into or out of the bar, the bar kept redrawing at 60 fps for the foreground / app-list changes; its 16–49 ms
frames then blocked the funnel's `submit`/`present` on that device. Per-frame probes:

| frames | gap | draw | GPU acquire | GPU submit | GPU present |
| --- | --- | --- | --- | --- | --- |
| 1–20 (first 330 ms) | 16.7 ms | 0.8–1.5 ms | 0.15 ms | 0.3 ms | 0.3 ms |
| **21–28 (330–660 ms)** | **33–67 ms** | **15–38 ms** | 0.12 ms | **10–38 ms** | **15–39 ms** |
| 29–45 (after) | 16.7 ms | 0.7–0.9 ms | 0.14 ms | 0.3 ms | 0.3 ms |

`acquire` stays flat (so it is not a buffer-starvation problem), while `submit` and `present` explode in the
middle of the animation — the same eight frames line up one-for-one with bar redraws of 16–49 ms:

```
genie frame 020 ... gap=16.8ms draw=24.52ms
dock dock render 18.5ms genie=true
genie frame 021 ... gap=33.4ms draw=21.76ms
dock dock render 49.0ms genie=true
genie frame 022 ... gap=33.5ms draw=37.98ms
```

Since the animation is time-based, the missed vblanks make the time samples jump (p 0.38 → 0.47 → 0.51…),
which is exactly what the stutter looks like.

Ruled out:

* 1 / 2 / 3 frames in flight (`LUCENT_GENIE_LATENCY`): 8–9 slow frames every time.
* vsynced presents (`LUCENT_GENIE_VSYNC=1`): same eight slow frames.
* the system compositor: with `--cpu-genie` (the CPU layered-window funnel, no GPU presents at all) the same
  animation is smooth — 55 frames, 16.62 ms mean gap, 0 frames over 20 ms.

## 2. The fix

While a genie runs (`lucent_core::win32::genie::busy()`), the bar holds its last frame and presents the
deferred scene as soon as the animation ends (the bar is behind the funnel's icon for that second, so nothing
visible is lost). First trying a 180 ms throttle still lost one frame (a 33.5 ms gap right at a bar redraw);
holding every bar frame leaves no contention at all.

| | frames | mean gap | worst gap | frames > 20 ms | draw avg |
| --- | --- | --- | --- | --- | --- |
| before | 44 | 21.3 ms | 50–67 ms | **8** | 5.6–6.9 ms |
| 180 ms throttle | 54 | 17.0 ms | 33.5 ms | 1 | 1.4 ms |
| **holding every frame** | **55** | **16.66 ms** | **17.3 ms** | **0** | **0.81 ms** |

Reproduce: `test/genie-perf.ps1 -Mode measure` (with `LUCENT_PERF=1`); `test/README.md` documents the log.

## 3. A desktop PC no longer shows a power tile

The battery tile read « plugged in » forever on a machine with no battery. `power::has_battery()`
(`GetSystemPowerStatus`, `BATTERY_FLAG_NO_BATTERY`) now drives the widget, the starter recipes and the
settings migration (revision 11).

## 4. Network speed is off by default

Revision 11 turns the « Réseau » module off for existing installs, a fresh install starts with it off, and
the « Win 11 strip » recipe no longer includes it. Settings › Modules adds it back.

## 5. The dock leaves the screen only for a maximized window

« Seulement sur le bureau » used to hide the bar as soon as any app window had focus. It now hides only while
the window in front is maximized or covers the screen; auto-hide, fullscreen and game mode keep their own
rules. `test/dock-behavior.ps1` checks the four states:

```
baseline (desktop/other):  VISIBLE
normal window in front:    VISIBLE   (was HIDDEN before)
maximized window in front: HIDDEN
restored window in front:  VISIBLE
```

## 6. Settings › System › Advanced › GPU: automatic / integrated / discrete

A forced `wgpu::DeviceType` is tried first; the scan-out match, the other adapters and Windows' software
renderer stay behind it as fallbacks, so a driver that refuses the chosen card still gives a bar. The docks and
the genie overlay rebuild on the chosen adapter at once, and the row shows the adapter really in use. Strings in
the 14 languages. On the test machine (no iGPU) forcing « integrated » falls back to the RTX 5070 without
failing, and « discrete » uses it.

## Not included

The music card's « launch game » corner that errored is already addressed upstream (3.0.4 replaced the action
with « show the player » and shows the button on hover only), so nothing was changed for it here.

## Notes

* The app's whole UI presents through DirectComposition, so GDI screenshots and DWM thumbnails of its own
  windows come back empty; the checks above read the app's own state (`perf.log`) and window visibility
  instead. `test/dock-thumbnail.ps1` demonstrates the capture limitation.
* `cargo test --workspace` passes.
