# Spike S9 results: the app's window owned by the app process

The plan is `docs/plan/spike-app-owned-window.md`. Each part writes its own
heading.

## Part D: which Windows features a top-level window inside an AppContainer keeps

Branch `spike/aow-windows-features`. The probe is
`crates/andruna-compositor/examples/aow_probe/`, its test
`crates/andruna-compositor/tests/aow_probe.rs`. The launcher (medium
integrity, in sysd's place) installs a throwaway package, starts a copy of
itself in the package's AppContainer with `andruna_sysd::appcontainer::launch`,
and checks the window from outside; the copy creates a window as the
compositor does (`win::create_window`: DirectComposition content,
`WS_EX_NOREDIRECTIONBITMAP`, the caption in the client area, per-monitor DPI
v2) and checks from inside.

### Runs (2026-12-04, main PC)

Windows 11 Pro 10.0.26300, one monitor at 150% (dpi 144), Hebrew and
English keyboards installed. Toolchain `x86_64-pc-windows-gnullvm` with
llvm-mingw. No real input was sent: `--inject` and the `manual` modes were
not run, and nothing called `SendInput` or `SetCursorPos`.

```
cargo run -p andruna-compositor --target x86_64-pc-windows-gnullvm --example aow_probe -- auto
cargo run -p andruna-compositor --target x86_64-pc-windows-gnullvm --example aow_probe -- auto --lpac
cargo test -p andruna-compositor --target x86_64-pc-windows-gnullvm --test aow_probe
```

All three finished with exit code 0 (`R 0 probe_exit_code ok Some(0)`); the
test passed (`1 passed`, both runs `finished=true`). The launcher ran at
medium integrity (`R 0 launcher_integrity_level info 0x2000`), the probe at
low integrity in an AppContainer (`R 0 integrity_level info 0x1000`,
`R 0 app_container_sid ok S-1-15-2-...`).

The launcher was started from a shell in the background, not from the
foreground window, which matters for item 2.

### Fixes needed to build and run

- `sys.rs`: import `IObjectArray` from `Win32::UI::Shell::Common`, and the
  `Win32_UI_Shell_Common` feature in the crate's `windows` dev-dependency.
- The launcher was not DPI aware, so the caption button coordinates it read
  and sent were scaled and `WM_NCHITTEST` answered `HTNOWHERE` (0). It now
  calls `win::init_thread()` like the probe.
- The probe aborted at exit (`0xC0000409`, "threads should not terminate
  unexpectedly"): the toast presenter is held by the window handler in a
  thread local, dropped after Windows has ended the toast thread. The probe
  now drops the presenter before it returns.
- `cargo fmt`.

### Results

"AppContainer" is the default run (the package's AppContainer, as sysd
starts apps today); "LPAC" is `--lpac` (less privileged AppContainer,
ADR 0114). Both runs gave the same results except item 8.

| # | Item | AppContainer | LPAC | Evidence |
| --- | --- | --- | --- | --- |
| 1 | Painting and Mica | ok | ok | `dcomp_d3d11_swap_chain_present ok warp=false`; `dwm_dark_mode ok read back true`; `dwm_caption_color ok`; `dwm_mica_backdrop ok`; `content_pixel_seen_by_launcher ok Some((51, 153, 102))` |
| 2 | Activation | needs the manual step | needs the manual step | `allow_set_foreground_window FAIL Access is denied. (0x80070005)`; `foreground_at_show FAIL`; `set_foreground_from_inside_auto FAIL SetForegroundWindow=false` |
| 3 | Taskbar | ok | ok | `app_user_model_id_seen_by_launcher ok Some("Andruna.Spike.AppOwnedWindow")`; `window_icons ok`; `jump_list_begin ok slots=10`; `taskbar_button_eligible ok ex_style=0x240100`; `desktop.bmp` shows the button with the probe's icon |
| 4 | Input from Windows | ok for posted messages; real input not run | same | `posted_key_becomes_char ok Some("E char U+05E9")`; `touch_pointer`, `mouse_pointer`, `wheel`, `keyboard`: `info not exercised: run with --inject` |
| 5 | Text input | needs the manual step | needs the manual step | `imm_context ok`; `tsf_thread_manager ok client=32`; `hebrew_layout_activated ok hkl=0x40d040d`; `hebrew_layout_translates_key ok Some("E char U+05E9")` |
| 6 | Drag and drop | needs the manual step | needs the manual step | `register_drop_target ok` |
| 7 | Clipboard | ok | ok | `launcher_reads_container_text ok matches=true`; `launcher_reads_container_image ok matches=true`; `read_launcher_text ok matches=true`; `read_launcher_image ok matches=true` |
| 8 | Snap layouts and maximize | ok; snap flyout needs the manual step | fails: no caption buttons | AppContainer: `max_button_hit_test ok WM_NCHITTEST at 1659,717 = 9`; `maximized_seen_by_launcher ok`; `max_button_hit_test_maximized ok ... = 9`; `restored_seen_by_launcher ok`; `snap_flyout info not exercised`. LPAC: `caption_button_bounds ok Some(Rect { left: 0, top: 0, right: 0, bottom: 0 })`; `max_button_hit_test FAIL ... = 2 want 9` |
| 9 | Messages from sysd | with broker | with broker | `launcher_sends_to_window ok reply=8`; `launcher_posts_to_window ok`; `window_cannot_reach_launcher_by_default ok received=0 of 2` (`Access is denied`); `change_window_message_filter ok`; `window_reaches_launcher_when_allowed ok received=2 of 2` |
| 10 | Accessibility | ok (UI Automation; Narrator not run) | same | `uia_client_finds_button ok FoundButton { name: "Back", ... }`; `uia_invoke_reaches_window ok invoke=true` |
| 11 | Notifications and shell | ok | ok | `tooltip ok`; `find_own_window_by_app_user_model_id ok`; `toast_bubble ok BubbleWindow { visible: true, ... }`; `theme_and_accent info apps_use_dark_theme=false accent=None` |

### Notes per item

1. Every DWM attribute call succeeded and the launcher read the probe's
   content color from the screen. Whether Mica is visible behind the
   caption was not judged (the caption is dark in `window.bmp`).
2. `AllowSetForegroundWindow` fails when the caller does not itself have
   the right to the foreground. In this run the launcher was a background
   process, so this says nothing about sysd started from the user's click.
   `manual activation` decides it.
4. Real pointer, touch, wheel and keyboard input go through `auto
   --inject`, which was not run on this PC (it moves the real cursor).
8. In the package's AppContainer DWM draws the caption buttons, the title
   and the icon (`window.bmp`) and answers `HTMAXBUTTON`; maximize and
   restore work. In the LPAC DWM draws none of them:
   `DWMWA_CAPTION_BUTTON_BOUNDS` is empty, the caption strip is blank in
   `window.bmp`, and the extended frame bounds equal the window rect. A
   window in an LPAC would have to draw its own caption buttons (and most
   likely does without the snap layouts flyout, which DWM attaches to its
   own maximize button; not tested), or the window stays in a normal
   AppContainer. Maximize and restore themselves
   still work in the LPAC.
9. Messages from sysd to the window work as they are. The window reaches
   sysd only for messages sysd allows with `ChangeWindowMessageFilterEx` on
   its own window; this is the broker's part.
11. `accent=None` in both runs. Not compared with a medium-integrity
   process, so it is not known whether the AppContainer is the cause.

### Manual steps still to run

Each opens the probe's window for 120 seconds (`--seconds N` changes it),
prints the steps, and writes the lines it receives to
`out/aow-probe/results.txt`. Add `--lpac` to repeat in the LPAC.

```
cargo run -p andruna-compositor --target x86_64-pc-windows-gnullvm --example aow_probe -- manual activation
cargo run -p andruna-compositor --target x86_64-pc-windows-gnullvm --example aow_probe -- manual ime
cargo run -p andruna-compositor --target x86_64-pc-windows-gnullvm --example aow_probe -- manual dragdrop
cargo run -p andruna-compositor --target x86_64-pc-windows-gnullvm --example aow_probe -- manual snap
```

Real input, only when nobody uses the PC:

```
cargo run -p andruna-compositor --target x86_64-pc-windows-gnullvm --example aow_probe -- auto --inject
```
