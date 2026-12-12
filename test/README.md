# test/ — generated checks for this patch

Everything created for the Lucent Obsidian work of 2026-12-12 (performance + the six requested
changes) lives here, next to the app's own unit tests (those stay inside the modules they test,
per the project's convention).

| File | What it does |
| --- | --- |
| `genie-perf.ps1` | Measures the minimize / restore ("genie") animation: restarts the release build (found in `target\release`, else the `.cargo/config.toml` `target-dir`; `-Exe` overrides) with `LUCENT_PERF=1`, opens Paint, clicks its title-bar minimize button (the app's low-level mouse hook turns it into the genie), then summarises the frame gaps and the GPU calls of one run. `-Mode measure` runs it, `-Mode summary` only re-reads the log. `-Latency`/`-Vsync`/`-AppArgs` pass the A/B knobs (`LUCENT_GENIE_LATENCY`, `LUCENT_GENIE_VSYNC`, `--cpu-genie`). |
| `dock-behavior.ps1` | Checks the dock rule of item 3: with a normal window in front the bar stays, with a maximized one it leaves, back again when restored. Expected: `VISIBLE, VISIBLE, HIDDEN, VISIBLE`. |
| `dock-state.ps1` | Lists the app's top-level windows (class, rect, visibility) and prints which one is the dock. |
| `dock-thumbnail.ps1` | Shows a window through a DWM thumbnail (the dock presents with DirectComposition, which GDI screen captures miss — this tool exists to prove that, screenshots of the app's own UI are not reliable). |
| `PERFORMANCE.md` | The measurements, the diagnosis and the fix. |
| `*.png` | Captures taken while checking the items (not kept in the repository: run a script to take one). |

## The perf log

`LUCENT_PERF=1` makes the app append to `%APPDATA%\lucent-obsidian\perf.log`:

```
dock dock on NVIDIA GeForce RTX 5070 (DiscreteGpu) choice=Auto scanout=Some((4318, 12036))
genie renderer installed on NVIDIA GeForce RTX 5070 (DiscreteGpu, Dx12)
genie minimize style=Genie ms=920 win=(255,143)-(2303,1295)
genie funnel GPU ready in 12.2 ms (2034x1145)
genie gpu acquire=0.15ms submit=0.32ms present=0.65ms wait=false
genie frame 012 p=0.216 gap=16.5ms draw=0.74ms
genie run done asked_ms=920 frames=56 slow=0 worst_gap=17.3ms total=933ms
bar widgets=search,apps,media,hidden-tray,volume,clock
bar dock shown=true visible=true auto_hidden=false full=false peek=false frame=32x16 ... slide=0.00
dock dock render 16.3ms genie=true
```

Nothing is written unless the variable is set, and nothing is sent anywhere. `LUCENT_GENIE_LATENCY`
(1..3, the overlay's frames in flight) and `LUCENT_GENIE_VSYNC` (vsynced presents) exist for A/B runs.
