# S9 results: the app's window owned by the app process

Plan: [spike-app-owned-window.md](../spike-app-owned-window.md). Each part
adds its own heading below.

## Part B: input latency and memory

**Status:** measured 2026-12-04 on the main PC (Windows 11 Pro 10.0.26300,
x64, hardware Direct3D 11 device), release builds for
`x86_64-pc-windows-gnullvm`.

**Answer.** Moving the window into the app process removes one process
hop from the input path: about 60 to 115 us at the median and 120 to 200
us at p95, out of a frame of about 8 ms. Drawing and presenting cost the
same on both paths (the same swap chain on a composition surface handle),
and the composition that shows the frame comes at the same time on both.
The app process pays about 0.1 MiB of private memory more for its own
window, composition device, target and visuals, or about 1.9 MiB if it
also draws the title bar with Direct2D and DirectWrite as the compositor
does. sysd saves almost nothing per window (tens of KiB); it saves its
whole compositor (about 21 MiB private working set) only if no window at
all is left in sysd.

### Method

Two programs, neither shipped:

- [`crates/andruna-compositor/examples/aow_latency_probe.rs`](../../../crates/andruna-compositor/examples/aow_latency_probe.rs):
  the app process. Mode `today` has no window: it reads Android
  `InputMessage`s from the task window's `InputChannel`, answers each
  with a finished signal and presents a frame into the compositor's
  surface. Mode `own` creates a top-level window as the compositor does
  (`WS_EX_NOREDIRECTIONBITMAP`, per-monitor DPI v2, `EnableMouseInPointer`),
  its own DirectComposition desktop device, target and visuals, and the
  same swap chain on a composition surface handle (`NativeSurface`, three
  buffers, 800 x 600 RGBA); each key message presents a frame from the
  window procedure.
- [`crates/andruna-sysd/examples/aow_latency_bench.rs`](../../../crates/andruna-sysd/examples/aow_latency_bench.rs):
  plays sysd. It runs the compositor in process, installs a test
  package's AppContainer and starts the probe in it with
  `andruna_sysd::appcontainer::launch` (no capabilities, the default
  container kind), passing the `InputChannel` and the surface handle as
  inherited handles as sysd does.

Input never comes from a person or `SendInput`: keys are posted with
`PostMessageW` (`WM_KEYDOWN` for `A`, then `WM_KEYUP`) to the compositor's
task window (today) or to the probe's window (candidate); touch moves go
in through the background driver (`Compositor::drive`, ADR 0164). One
input at a time: the next is sent after the probe reported the previous
one and a 25 ms pause; 10 warm-up samples are dropped, 300 are kept per
series.

Timestamps are on the uptime clock (`QueryUnbiasedInterruptTimePrecise`,
`andruna_compositor::clock::uptime_ns`), which reads the same in every
process:

- *sent*: in the bench, just before `PostMessageW` or `drive`;
- *app has it*: today, when `recv` on the `InputChannel` returned in the
  app process; candidate, at the entry of the app's window procedure;
- *Present returned*: after clearing the back buffer and `Present(0)`;
- *next compositor tick*: when `DCompositionWaitForCompositorClock`
  returned after the present, the composition that takes the frame.

Memory: `GetProcessMemoryInfo` (`PROCESS_MEMORY_COUNTERS_EX2`) of the
probe between its setup steps (the probe waits on stdin at each step;
300 ms settle), and of the bench process before and after each task
window (500 ms settle). `cargo xtask mem-regions --pid` of the bench with
five task windows open.

Run:

```
cargo build --release --target x86_64-pc-windows-gnullvm \
    -p andruna-compositor --example aow_latency_probe \
    -p andruna-sysd --example aow_latency_bench
target/x86_64-pc-windows-gnullvm/release/examples/aow_latency_bench.exe 300 [hold-seconds]
```

### Latency

Three runs; run 1 on a quiet machine, runs 2 and 3 while other agents
built on the same PC. Microseconds, median / p95, n = 300 each.

| Series | Run 1 | Run 2 | Run 3 |
| --- | ---: | ---: | ---: |
| Today, key: sent to app has it | 117 / 218 | 217 / 386 | 172 / 335 |
| Today, touch move (driver): sent to app has it | 104 / 214 | 199 / 428 | 177 / 371 |
| Candidate, key: sent to app has it | **57 / 96** | **101 / 174** | **109 / 188** |
| Today, key: app has it to Present returned | 88 / 134 | 142 / 288 | 159 / 278 |
| Candidate, key: app has it to Present returned | 89 / 138 | 150 / 251 | 169 / 254 |
| Today, key: sent to Present returned | 205 / 349 | 365 / 660 | 335 / 598 |
| Candidate, key: sent to Present returned | **148 / 231** | **254 / 428** | **278 / 426** |
| Today, key: sent to next compositor tick | 7879 / 8154 | 7598 / 8115 | 7678 / 8050 |
| Candidate, key: sent to next compositor tick | 7841 / 8125 | 7682 / 8053 | 7608 / 8002 |
| Today: compositor publish to the app's finished signal | - | 102 / 332 (n 933) | 78 / 300 (n 933) |

Reading:

- The difference is the hop from sysd's window thread through the
  `InputChannel` to the app: 60 to 115 us at the median, 120 to 200 us
  at p95. In the candidate the message goes from the Windows queue
  straight to the app's window procedure.
- Presenting is the same work on both paths (same swap chain kind, same
  device), and it measures the same.
- The next compositor tick is 7.6 to 7.9 ms after the input on both
  paths: the frame waits for the display's composition, about 8.3 ms
  here, and the input hop is a small part of it. The median sits near
  the end of the period rather than in its middle because the 25 ms
  pacing locks the samples to a phase of the display clock; that phase
  is the same for both paths, so the comparison holds, but this column
  is not an input-to-photon figure.
- The finished signal (publish to the app's reply, the dispatcher's
  responsiveness) is about 80 to 100 us at the median today. With the
  window in the app the dispatcher is in the same process as the window
  procedure, so this round trip leaves the input path.

Limits:

- Pointer messages cannot be posted: `PostMessageW(WM_POINTERUPDATE)`
  fails with `0x800703EA` ("The window cannot act on the sent message")
  for any window, so pointer input was not sampled on either path. Today
  the touch series went in through the background driver, which skips
  Windows' queue and the `WM_POINTER` handling; it matches the key series
  within noise. Pointer latency through Windows' input stack needs real
  or synthetic-device input, which part D's rules allow only on the
  second PC.
- The app side here is a Rust decoder of the `InputMessage`, not
  libinput's `InputConsumer` under the framework, and a clear plus
  `Present` instead of a real frame. Both are the same on the two paths;
  a real app adds its own dispatch and draw time to both.
- Keys posted to a window skip `TranslateMessage` on the sender side and
  the raw input thread; both paths skip them alike.

### Memory

Private working set / private commit, KiB. App process steps are the
probe in its AppContainer (run 3; runs 1 and 2 within 150 KiB).

| App process step | Today | Candidate |
| --- | ---: | ---: |
| Process start | 1 076 / 3 548 | 1 028 / 3 492 |
| Direct3D 11 device | +12 280 / +27 020 | +12 400 / +27 128 |
| DirectComposition desktop device | - | +40 / +160 |
| Top-level window, target, two visuals, commit | - | +92 / +92 |
| Swap chain on a composition surface, first present | +1 160 / +1 456 | +1 188 / +1 388 |
| Total, window without title bar drawing | 14 516 / 32 024 | 14 748 / 32 260 |
| Direct2D device and DirectWrite factory (title bar) | - | +1 780 / +1 596 |
| Total with title bar drawing | 14 516 / 32 024 | 16 528 / 33 856 |

The window itself costs the app process about 0.1 MiB (device, window,
target and visuals: +132 KiB working set, +252 KiB commit). Drawing the
title bar in the app as the compositor does today (Direct2D and
DirectWrite) adds about 1.7 MiB, once per process. The Direct3D device,
which dominates, is there on both paths. GPU memory (swap chain buffers)
is not in these figures; it is charged to the app process on both paths,
as the app creates the swap chain on both.

sysd's side (the bench process plays sysd's compositor; runs 1 to 3):

| sysd step | Private WS | Commit |
| --- | ---: | ---: |
| Compositor thread started (devices, DirectWrite, vsync) | +13.5 to +13.7 MiB | +27.9 to +28.1 MiB |
| First task window, surface and `InputChannel` | +6.7 to +9.6 MiB | +7.2 to +10.4 MiB |
| Each further task window (2 to 5) | -28 to +32 KiB | -84 to +20 KiB |

`mem-regions` of the bench with five task windows (run 2): private
working set 22.6 MiB, of which host private heaps and driver allocations
18.8 MiB, graphics driver DLLs 2.2 MiB, other DLLs 1.4 MiB; the CSV is
`scratch/aow-bench-memregions.csv` (outside the repository).

What sysd would save: per window, nothing measurable here (tens of KiB;
DirectComposition visuals and surfaces live in DWM, not in sysd). The
first window costs 7 to 10 MiB and the compositor about 14 MiB more, so
sysd saves about 21 MiB private (35 MiB commit) only if it has no window
at all; it keeps them while it shows any window of its own (starting
windows, system dialogs, toasts). In the [memory
baseline](../memory-baseline.md) sysd grew from 35 to 49 MiB as task
windows were opened and closed; that growth is not reproduced by windows
without apps and is not explained by this part.

### Net

Per app, the candidate costs +0.1 to +1.9 MiB private in the app process
and saves 60 to 115 us (median) of input latency, out of about 8 ms to
the composition that shows the frame. The latency gain is real but small
against the frame; it is not a reason on its own to move the window, nor
a reason against it. Memory is not a reason against it either.
