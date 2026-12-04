# Spike S9 results: the app's window owned by the app process

The plan is `docs/plan/spike-app-owned-window.md`. Each part writes its own
heading.

## Part A: WebView click in an app-owned window

Branch `spike/aow-webview-click`, based on `p6-ogenplay-dialog-2`
(commit 77273030).

Question: does a WebView2 child of a top-level window created inside the
same AppContainer take a real click (pointerdown, mousedown and click all
reach the page)?

### What was built

- `andruna-webview-probe` has two new modes. `click-owned`: the probe,
  started inside a package's AppContainer, creates a plain top-level
  window (redirection bitmap, system background) on a thread of its own and
  adopts the WebView host window into it with `SetParent`, in the same
  process. `click-owned-dcomp`: the same window styled like the
  compositor's task window: `WS_EX_NOREDIRECTIONBITMAP`, per-monitor DPI
  v2, and its client area filled by a DirectComposition surface (D3D11
  device, `CreateTargetForHwnd(topmost = false)` as `gfx.rs` does, color
  `#205090`) beneath the child windows. Everything (window, WebView host,
  WebView2 browser processes) runs in the one AppContainer; the test
  process (medium integrity) only watches.
- `crates/andruna-webview/tests/appcontainer.rs`:
  `a_click_reaches_a_contained_view_in_a_window_of_its_own_container`
  (variant `owned-appcontainer`) and
  `a_click_reaches_a_contained_view_in_a_dcomp_window_of_its_own_container`
  (variant `owned-appcontainer-dcomp`).
- `tests/webview-activity/real-click.ps1 -Manual` runs both new variants
  after `adopted-appcontainer`, with `--test-threads=1`, and takes
  `-TaskTree <dir>` to run the `task` variant in a checkout whose guest is
  staged.

### Verified without real input (2026-12-04, main PC)

No `SendInput` was used. Both variants passed in two runs (the second
with the whole `appcontainer` test file, 6 of 6).

| Check | owned-appcontainer | owned-appcontainer-dcomp |
| --- | --- | --- |
| Integrity of the test process | 0x2000 (medium), no AppContainer | same |
| Integrity of the probe (window owner) | 0x1000 (low), AppContainer | same |
| Hit chain at the button (`ChildWindowFromPointEx`, z-order independent) | 5 windows, all low, all AppContainer, ends in the probe's window | same |
| Window on screen at the button (`WindowFromPoint`) | the page's `Chrome_RenderWidgetHostHWND`, root the probe's window | same |
| Posted click (`PostMessage` WM_LBUTTONDOWN/UP to the render widget) | pointerdown, mousedown, pointerup, mouseup, click | same |
| Capture (`capture::window`, `PrintWindow` full content) | the page's panel `(44, 49, 60)` shows in the window | the panel shows, and the DComp content `(32, 80, 144)` shows beside the view |

The hit chain, as logged (dcomp variant; the plain one has the same shape):

```text
0 Chrome_RenderWidgetHostHWND  pid 34212 (WebView2 browser)  integrity 0x1000 appcontainer true
1 Chrome_WidgetWin_1           pid 34212                     integrity 0x1000 appcontainer true
2 Chrome_WidgetWin_0           pid 43180 (probe)             integrity 0x1000 appcontainer true
3 Andruna.WebView              pid 43180                     integrity 0x1000 appcontainer true
4 AndrunaOwnedWindow           pid 43180                     integrity 0x1000 appcontainer true
```

So in the owned layout, unlike today's task window (medium, in sysd), every
window from the top-level down to the render widget has one integrity
level. This is the condition under which the adopted control variants take
a real click.

The captures are written to `target/tmp/owned-appcontainer.bmp` and
`target/tmp/owned-appcontainer-dcomp.bmp` by each run.

Note: the test thread must be per-monitor DPI aware (as the probe's windows
are); otherwise the positions of the probe's windows are scaled for the test
and the posted click lands outside the button. The test sets it.

### Manual run of 2026-12-04 15:08

The maintainer ran `real-click.ps1 -Manual`. In the task and owned windows
the press was a touch on the touch screen, not a mouse click (the script
did not yet ask for the mouse or log the pointer type), so this run gives
no mouse result for them.

| Variant | Input | down | click |
| --- | --- | --- | --- |
| plain | mouse | yes | yes |
| adopted | mouse | yes | yes |
| adopted-appcontainer | none | the view was not created (white window) | |
| owned-appcontainer-dcomp | touch | yes | yes |
| owned-appcontainer | touch | yes | yes |
| task | mouse | no | no |
| task | touch | yes | yes |

The adopted-appcontainer window stayed white: the probe's
`CreateCoreWebView2Controller` completed with E_ABORT (0x80004004), the
probe exited, and the test waited 60 s for a page that would not come.
It did not reproduce in 11 automated runs afterwards (alone, and after the
control test as in the script), and no browser process or package folder
of an earlier run was left at that time, so the cause is an intermittent
abort of the controller request in this cross-process, cross-integrity
layout, not left-over state. The script and tests now handle it:

- the tests detect a view that was not created and start the probe again
  (up to 3 attempts, each logged as `retry ...` in red);
- the probe writes why it exits;
- the script refuses to start while a click test of an earlier run still
  runs, stops WebView2 processes of earlier test packages and removes their
  folders, prints `NO RESULT for: ...` for a variant without a result line
  and exits with 1;
- the page reports `pointerType` with each press, every result line ends
  with `pointerType=mouse|touch|pen`, and the prompt asks for the mouse.

### Not verified yet: the real click

Whether a real mouse press reaches the page needs one manual mouse click
per variant. Before handing the run over, all seven windows were checked
with posted clicks only (no real input): plain, adopted,
adopted-appcontainer and both owned variants (`click_control`, and the
`appcontainer` file 6 of 6), and task and task-mip (the task test in the
`p6-ogenplay-dialog` worktree at commit 521984b6, with and without
`ANDRUNA_MOUSE_IN_POINTER=1`); each window showed its page and the posted
click reached it. Command (from this checkout, everything prebuilt; the
task variants run in that worktree, whose guest is staged):

```powershell
cd C:\dev\andruna\.claude\worktrees\agent-af8ded71370f1beee
powershell -ExecutionPolicy Bypass -File tests\webview-activity\real-click.ps1 -Manual -TaskTree C:\dev\andruna\.claude\worktrees\agent-adbbc8bbc2dabf9d9
```

Order of windows: plain, adopted, adopted-appcontainer, task, task-mip
(the WebView host calls EnableMouseInPointer), owned-appcontainer,
owned-appcontainer-dcomp. Each waits up to 30 s for a mouse click. The
script ends with one `manual-result <variant>: ... pointerType=...` line
per variant; logs in `out\real-click`.

| Variant | pointerType | down | click |
| --- | --- | --- | --- |
| plain | pending | pending | pending |
| adopted | pending | pending | pending |
| adopted-appcontainer | pending | pending | pending |
| task | pending | pending | pending |
| task-mip | pending | pending | pending |
| owned-appcontainer | pending | pending | pending |
| owned-appcontainer-dcomp | pending | pending | pending |

Expected, if the integrity difference is the whole cause of the lost mouse
press: `adopted` and both `owned` variants yes/yes; `adopted-appcontainer`
and `task` no press.
