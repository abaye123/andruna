# Plan: the app's window owned by the app process

Status: active, started 2026-12-04. The maintainer chose this design after
spike S9 (`docs/plan/spike-app-owned-window.md`; results on the spike
branches and pull requests #5 to #8 and #10). The decision record is ADR
0172 (task T0).

## Why

A WebView2 host adopted as a child of sysd's task window loses every real
mouse press, because the task window runs at medium integrity and the
WebView at low integrity in the app's AppContainer (spike S9 part A: a real
mouse click reaches the page only when the top-level window is owned by a
process in the same AppContainer; `EnableMouseInPointer` does not help).
Letting the app process own its top-level window also keeps every part of
the app inside its container. Part B measured the cost: about 0.2 to 2 MiB
more per app process, and one inter-process hop less on input. Part D found
no blocker in a regular AppContainer (apps are not LPAC by default; under
LPAC DWM draws no caption buttons).

## Tasks

The task list is section 4 of Part C ("Work breakdown") on branch
`spike/aow-design`. Owners and branches:

| Task | What | PC | Branch | Starts after |
| --- | --- | --- | --- | --- |
| T0 | ADR 0172, amendments to ADRs 0055, 0086, 0116, 0164, 0165 and the spec 04 threat table | main | `aow/t2-protocol` | now |
| T1 | Security probe results (pull request #10): build, run, fill in | main | `spike/aow-security-probe` | now |
| T2 | Window channel protocol in `andruna-ipc`: messages, validation, golden, fuzz target | main | `aow/t2-protocol` | now |
| T3 | Window host in `andruna-app`: `Compositor` in process from `Spec` | main | `aow/t3-app-host` | now, on T2's types as they land |
| T4 | sysd broker: `wm::WindowManager` per app from channel events | main | `aow/t4-sysd-broker` | now, on T2's types as they land |
| T5 | InputChannels created in the app | main | `aow/t5-input-channels` | T3, T4 |
| T6 | IME events and keyboard layouts through sysd, with the focus and uid checks | second | `aow/t6-ime` | T2 |
| T7 | Starting window hand-over and foreground | main | `aow/t7-start-focus` | T3, T4 |
| T8 | Background driver and screenshots over the channel | main | `aow/t8-driver` | T3, T4 |
| T9 | WebView as a child of the app's window, no cross-process adoption | main | `aow/t9-webview` | T3 |
| T10 | Hardening: per-package job with the UI limits T1 allows, posted input ignored, location indicator owned by sysd, sysd window watcher | second | `aow/t10-hardening` | T1 results for the limits; the rest now |
| T11 | Tests and the app sweep on the new path; latency and memory against Part B | main | `aow/t11-tests` | T5 to T9 |
| T12 | Spec and component docs, quality-debt entries | second | `aow/t12-docs` | T11 |

T11 is done (2026-12-07, branch `aow/t11-default`): the tests and the
app sweep's window stage pass on the new path, which is now the default;
the numbers are in ADR 0172's amendment of that date.

## Rules

- The new path is behind a sysd setting (`window_owner = "app" | "sysd"`).
  The default was `"sysd"` until T11 passed; it is `"app"` since
  2026-12-07 (ADR 0172 amendment), and `"sysd"` stays working as the
  fallback.
- T2 is the contract. T2 pushes its message types early; T3, T4 and T6
  merge `aow/t2-protocol` into their branches as it moves, and nobody else
  edits the protocol module: ask the T2 owner.
- Each task merges to `main` on its own after its tests pass. Work on the
  second PC opens a draft pull request; the main PC runs what needs a
  desktop and merges.
- AGENTS.md applies in full.
