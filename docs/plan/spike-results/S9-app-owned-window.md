# S9 results: the app's window owned by the app process

Plan: [spike-app-owned-window.md](../spike-app-owned-window.md). Each
part adds its own section; parts A, B and D are on their own branches.

## Part C: what moves, what sysd brokers, and the size of the work

**Status:** design and sizing, 2026-12-04. Read from `main` at 93e18da4;
nothing was built or measured for this part. Statements marked
*(verify)* are reasoning that a probe has to confirm; the probes are
listed in the work breakdown (T1) or belong to part D.

### Summary

- **The compositor is already a library that runs outside sysd.**
  `andruna-launch` runs a `Compositor` in its own process for the starting
  window (ADR 0165), and `andruna-app` already links `andruna-compositor`
  (the producer side). Moving the task window into the app process is
  mostly running the same `Compositor` there for one window and turning
  sysd's `wm::WindowManager` from the owner of the windows into a broker
  that gives each app its window's spec and takes back a small set of
  events.
- **What moves to the app:** the Windows window, its DirectComposition
  tree, the chrome (title bar, caption buttons, bottom bar), hit testing,
  resize, Snap, letterbox, all Windows input and its translation, IME
  composition, UI Automation, child surfaces, dialogs and popups, and the
  WebView windows (no more cross-process `SetParent`).
- **What stays in sysd:** settings and saved placements (files the
  container cannot read), toasts, clipboard, the crash dialog route, the
  driver's pipe, screenshots, the location broker, the system server's
  `window` lines, and the input services (andruna_inputd).
- **Broker calls needed:** about a dozen messages on the existing window
  channel, all small: window spec in, placement, close request, first
  frame, IME text and layout changes out, InputChannel handles brokered by
  `DuplicateHandle` from the app's process.
- **Security delta is smaller than it looks.** A compromised app can
  already create, show and place its own top-level windows today (every
  app process runs its own native code on the user's desktop, in a job
  with no UI limits; WebView hosts are such windows). What it gains is
  control over the chrome that is trusted today because sysd draws it,
  most importantly the **location indicator** (ADR 0145). What the design
  loses is today's cross-process parent and child between sysd's
  compositor thread and every app's WebView thread, which attaches their
  input queues *(verify)* and couples all apps' windows to one thread; that
  is a robustness and isolation gain.
- **Size:** about 25 agent-days in 13 tasks; with four agents in
  parallel, about 7 to 8 working days end to end.
- **Recommendation:** go, if parts A and D come back green, with two
  conditions: a per-package nested job with UI limits chosen by probe, and
  the location indicator kept outside the app's control.

### 1. Inventory

"Today" names the code that does it; "AOW" is the app-owned window.
"Moves" means the code runs in `andruna-app` (the same compositor code,
one window per process); "stays" means sysd keeps it; "broker" names the
message on the window channel (sysd and the app already share one per task
window, `andruna_compositor::channel` and `producer`).

| Feature | Today | AOW | Broker call and risk |
| --- | --- | --- | --- |
| Title bar and caption buttons | `compositor.rs` draws the caption with Direct2D in the window's tree (`gfx.rs` `caption` layer); DWM's caption buttons through `win::dwm_def_window_proc`, `caption_button_at`; title from `WindowSpec::title`, `set_title` | Moves | sysd sends `Spec` (title in the UI language, `ChromeText`) at window creation, `SetTitle` later. Risk: the app decides what its title bar says; it could show another name. Low, since it can already show any window it likes. |
| Mica and dark mode | `win::style_frame` (`DWMWA_SYSTEMBACKDROP_TYPE`, `DWMWA_USE_IMMERSIVE_DARK_MODE`), theme from `apps_use_dark_theme`, change on `WM_SETTINGCHANGE` | Moves | None. Part D item 1 checks that DWM attributes work from the container. |
| App color title bar (ADR 0166) | System server `@andruna caption` to sysd, `WindowManager::set_app_color`, `Compositor::set_caption_color`; setting `titlebar=` polled by sysd every 500 ms | Moves (drawing); stays (setting, the system server's report) | sysd forwards `SetCaptionColor` and the setting. The app could compute the color itself, but the report comes from the activity task service in the system server and the setting from a file the container cannot read, so forwarding is simpler. No risk. |
| Resize, Snap, size presets (ADR 0109, 0110) | `config.rs` (pure), `WM_NCHITTEST`, `WM_GETMINMAXINFO`, `WM_DPICHANGED` in `compositor.rs`; presets from `wm::settings` | Moves; presets and placement stay | sysd resolves preset or remembered placement into `Spec.size_preset` and `Spec.placement`, as it builds `WindowSpec` today. Snap flyout over a low-integrity window: part D item 8. |
| Letterbox and size compatibility | `content` visual offset and scale (`gfx.rs`), `config::compute` | Moves | None. |
| Input: pointer, touch, pen, keys | `sys::pointer`, `input::pointer`, `KeyTracker`, `child_input` routing (ADR 0108), published on the window's InputChannel (`input_channel.rs`, seqpacket, ADR 0053) | Moves | The InputChannel pair is created in the app; its consumer end still reaches ViewRootImpl through the system server's `addToDisplay` (`@andruna input-channel`), so sysd duplicates the end *from* the app's process (it holds the process handle) into the system server. Risk: the app names a handle value in its own process; sysd can only get the app's own objects. Removes one process hop per event (part B measures). |
| IME | `sys::ime` (IMM messages from TSF) on the compositor thread; `Event::ImeCommit` and `Event::Input(Ime)` to sysd, which writes them to andruna_inputd (`sysd/src/input.rs`), which calls the focused editor's `IRemoteInputConnection`; the ack comes back as `ime_committed` | Moves (composition); stays (andruna_inputd) | `ImeEvent` and `ImeCommit` app to sysd, `ImeCommitted` back. **Risk, medium:** an app could send text for an editor of another app. sysd forwards only while the sender's window is the focused task window, and andruna_inputd delivers only to an editor of the sender's uid. Long term, committing in process is possible but leaves Android's IME model. |
| Keyboard layout | `WM_INPUTLANGCHANGE` on sysd's compositor thread, `Event::KeyboardLayout` (KCM overlay text), written to `/data/system/input/layout.kcm` for all apps | Moves (detection); stays (KCM file) | `KeyboardLayout { hkl }` app to sysd. **Risk:** the overlay is global, so a lying app changes every app's key map. sysd accepts only an HKL from `GetKeyboardLayoutList` and builds the KCM itself. Also: with "different input method per app window" on, the layout is per thread. |
| UI Automation | `sys::uia` root provider on `WM_GETOBJECT`, chrome buttons as fragments, WebViews as child windows | Moves | None. The provider is per window and in-process anyway; WebView2's UIA tree becomes a same-process child. Part D item 10 checks Narrator. |
| Starting window hand-over (ADR 0165) | Launcher's window (its own compositor) passed with `StartWithWindow`; sysd's window opens hidden at its rectangle and `show_above` it at the first frame, then `Shown`; `WaitTaskWindow` | Moves (the replacing side) | sysd passes `StartingWindow { hwnd, pid }` in `Spec`; the app reports `Shown`. **Risk, medium:** activation. The app must take the foreground from the launcher: the launcher calls `AllowSetForegroundWindow(app pid)` after sysd answers `StartWithWindow` with the pid. Also: sysd's own splash (window opened before the process, ADR 0055) goes away, so the launcher shows the starting window also when sysd runs, or the app opens its window first thing in `main` (part B measures which is sooner). |
| Background driver (ADR 0164) | `Compositor::drive`, `input_idle` on sysd's compositor thread; pipe `Andruna.drive.*` in sysd | Moves (applying steps); stays (pipe, its DACL, peer checks) | `Drive(step)` and `InputIdle` sysd to app over the window channel. The direction is sysd to app, so no new trust. Driving the app means trusting the app to apply the step, which is fine for a development tool. |
| Screenshots | `Compositor::screenshot`: `PrintWindow` with full content; minimized: the tree shown in a cloaked capture host | Stays (normal); moves (minimized) | `PrintWindow` from medium to a low-integrity window is allowed by UIPI. The minimized path needs the tree, so sysd asks the app (`CaptureMinimized`) and the app answers with a section handle. Risk: an app can lie about its own picture; only tests use it. |
| Child surfaces (ADR 0120) | `surfaces.rs` in the app asks over the channel; sysd's compositor creates the visual and `DCompositionCreateSurfaceHandle`, duplicates it into the app | Moves | None. The handle stays in process; no duplication. Removes a round trip per child surface. |
| Dialogs and popups (ADR 0108) | Visuals in the task window's tree plus `child_input` channels bound by the window service (`@andruna child-input`) | Moves | Same handle brokering as the main InputChannel. |
| Multiple windows per app | Not supported: one task window per package (`TaskWindows`, `WindowManager::window_of`) | Moves (when built) | The app creates windows; sysd keeps a list of each app's HWNDs (for focus, toasts, the driver). Easier than today. |
| WebView windows (ADR 0116) | Host window created by the app, adopted with `AdoptChild` and `win::adopt_child` (`SetParent` into sysd's window); occluders sent by the compositor | Moves | `AdoptChild` disappears: the host is a child of the app's own window, created as such. Occluders are computed in process. This is the purpose of the spike (part A). |
| Drag and drop | Not implemented | Moves (drop target) and broker (file contents) | An `IDropTarget` of the app's window gets paths the container cannot open. sysd must open the files and give the app content URIs or handles, the same broker the documents service uses. Risk: a drop names files; sysd must grant only what was dropped, once. Part D item 6 checks that a drop from Explorer reaches a low-integrity window. |
| Clipboard | Brokered by sysd (`sysd/src/clipboard`, a monitor window, formats converted there) | Stays | None for the design. **Risk:** with a focused window of its own, an app may read the Windows clipboard directly *(verify; part D item 7)*, bypassing sysd's rules. Android lets the focused app read the clipboard, so the policy matches, but the broker is then optional. A job with `UILIMIT_READCLIPBOARD` and `UILIMIT_WRITECLIPBOARD` keeps it mandatory, at a cost (see 2.6). |
| Toasts (ADR 0096) | `toast.rs` queue and `sys::toast` window on a sysd thread; placement at the app's window | Stays | sysd needs the app's window rectangle: `GetWindowRect` on the HWND the app reported. No risk. The chrome's tooltips (`sys::toast::Tooltip`) move with the window. |
| Taskbar and AUMID | `sys::shell`: `SHGetPropertyStoreForWindow` sets `Andruna.App.<package>`, `WM_SETICON` from the package's `.ico` | Moves | sysd sends the AUMID and the icon bytes in `Spec` (the container cannot read sysd's `app\<package>` directory). **Risk, low:** an app may set another app's AUMID and group under its taskbar button. Part D item 3 checks the property store from the container. |
| Window placement memory (ADR 0109) | `Event::Placement` to sysd, saved in `system\window-sizes\<package>.txt` | Moves (detection); stays (file) | `Placement` app to sysd. The app can only change its own saved placement; sysd clamps it to the work areas when it reads it. No risk. |
| Close and lifetime | `Event::CloseRequested`, `Destroyed`; supervisor closes the window when the app ends | Moves | `CloseRequested` app to sysd (the activity manager decides, as today). The window ends with the process; a crashed app's window is gone at once instead of being closed by the supervisor. A hung compositor thread gets Windows' own "Not responding" ghost window. |
| Crash dialog (ADR 0070) | Supervisor publishes `AppCrashed`; the manager shows the dialog | Stays | None. |
| Location indicator (ADR 0145) | Drawn by sysd's compositor from sysd's location broker | Moves (drawing) | `LocationUsed` sysd to app, `LocationIndicator` (click) app to sysd. **Risk, high:** it is a privacy indicator, and a compromised app can hide it. See 2.5. |
| Window focus and bring forward | `shell::bring_forward`, `Compositor::focus` from sysd (launcher's "focus window") | Moves (window); broker (rights) | sysd posts `Focus` to the app, after `AllowSetForegroundWindow(app pid)` while sysd holds the foreground right from the launcher's request. Same activation question as the hand-over. |

Not moved: the system server's view of task windows (`window` lines,
`TaskWindows`, `WindowSession`) stays as it is; sysd still writes the
lines, now from the app's `Configuration` reports instead of its own
compositor's events.

### 2. Security analysis

#### 2.1 What exists already

The threat model (spec 04) assumes a malicious app running its own native
code in its process. Read against the code:

- App processes run in an AppContainer (`appcontainer::launch`), not LPAC
  by default (`DEFAULT_LESS_PRIVILEGED = false`), all in **one** job
  (`Supervisor::job`) whose only limit is `KILL_ON_JOB_CLOSE`. There are no
  `JOB_OBJECT_UILIMIT_*` limits and no separate desktop.
- So today a compromised app can already call `CreateWindowEx` for a
  visible top-level window, make it topmost and full screen, give it any
  title, icon and AUMID, and use every user32 call allowed at low
  integrity. The WebView hosts are such windows (hidden popups until
  adopted).
- Keyboard observation that needs no visible window (a hidden window for
  raw input, `GetAsyncKeyState` polling, hooks) is as available today as
  with AOW; whether Windows refuses each one to a container process is
  unverified *(verify; T1)*.

AOW therefore adds few new Windows capabilities. What changes is **which
pixels are trusted**: today the title bar, the back buttons, the bottom
bar and the location indicator are drawn by sysd in a window the app
cannot touch (UIPI blocks low-to-medium messages). With AOW they are
drawn by the app's process.

#### 2.2 Threats

| Threat | Today | With AOW | Mitigation and cost |
| --- | --- | --- | --- |
| Spoofing another window (a fake sign-in prompt, another app's frame, the manager) | Possible with an extra window | Same, plus the real task window's chrome is the app's | None at the Windows level for a visible desktop app. A sysd watcher (`SetWinEventHook` out of context, `EVENT_OBJECT_SHOW`, filtered to app pids) can log or close top-level windows an app shows besides its sanctioned ones (task windows, WebView hosts before they become children, IME windows). Cost: one hook in sysd, about 1 agent-day; false positives on IME and menu windows need a list. |
| Covering the screen (topmost full-screen window) | Possible | Same | The same watcher can drop `WS_EX_TOPMOST` from app windows and close full-screen topmost ones; the user also has Task Manager and the manager's stop button. Cost: part of the watcher. |
| Keylogging other apps | Possible through attached input queues *(verify)*: the adopted WebView window is a child of sysd's task window, and Windows attaches the input queues of a cross-thread parent and child, so the WebView thread shares the input state of sysd's one compositor thread, which handles the keys of **every** app's task window | Removed: each app's window and WebView are in its own process; no app thread shares a queue with sysd's thread or with another app | None needed; this is a gain. Global hooks and raw input sinks are the same in both designs *(verify; T1)*. |
| Messages to other apps' windows | Possible to WebView host windows of other apps (low integrity) | Possible to every app's task window: `PostMessage` of `WM_KEYDOWN`, `WM_CHAR`, `WM_CLOSE`, `SetWindowPos`, `WM_GETTEXT` | UIPI compares integrity levels only, and both are low. The AppContainer object namespace (`AppContainerNamedObjects\<SID>`) and LPAC isolate named kernel objects, not HWNDs, which live in the desktop's handle table; no documented check separates two containers' windows *(verify; T1)*. **`JOB_OBJECT_UILIMIT_HANDLES` does**: a process in such a job cannot use USER handles owned by processes outside the job, so a job per package stops `FindWindow`, `PostMessage` and `SendMessage` to other packages' windows. Also, the window procedure must treat posted input messages as untrusted: key and pointer messages are only taken from the real input path (`WM_POINTER*`, keys with `GetMessageExtraInfo` and `InSendMessageEx` checks), so a posted `WM_CHAR` is ignored. |
| Clipboard theft | Brokered; direct access unverified | Direct read possible while focused *(verify)* | `UILIMIT_READCLIPBOARD`/`WRITECLIPBOARD` in the package's job, keeping sysd's broker mandatory. Cost: WebView2's browser processes are children of the app and in its job, so copy and paste inside a page breaks unless it is routed through the broker. |
| Foreground stealing | Not possible (sysd owns the foreground window) | Once focused, an app can keep or hand on the foreground (`SetForegroundWindow`, `AllowSetForegroundWindow`) within Windows' rules | `UILIMIT_HANDLES` limits it to the job's windows. Windows' foreground lock applies as for any desktop app. Accepted. |
| Hiding the location indicator | Not possible | Possible | See 2.5. |
| AUMID spoofing (grouping under another app's taskbar button, its jump list) | Possible with an extra window | Same | Cosmetic; accepted. |

#### 2.3 Per-package desktop or window station

Not usable: only one desktop of one window station is shown and gets
input, so an app on another desktop has no visible window. A per-package
window station would also cut the app off from the clipboard and global
atoms of the user's desktop. Rejected for windows that the user sees.

#### 2.4 Job objects with UI limits

Proposal: each package gets its own job, nested in the supervisor's
kill-on-close job, with the UI limits a probe shows to be safe. Expected
effects *(verify; T1)*:

| Limit | Effect | Cost |
| --- | --- | --- |
| `UILIMIT_HANDLES` | Stops use of other processes' windows | May break OLE drag and drop (the drag loop talks to the source's window), TSF parts in other processes, and shell calls that pass a window of another process. Must be measured with the IME, WebView2 and Explorer drops. |
| `UILIMIT_READCLIPBOARD`, `UILIMIT_WRITECLIPBOARD` | Keeps the clipboard broker mandatory | WebView2 copy and paste |
| `UILIMIT_GLOBALATOMS` | Own atom table | Registered window messages and clipboard formats by name may differ; low |
| `UILIMIT_SYSTEMPARAMETERS`, `UILIMIT_DISPLAYSETTINGS`, `UILIMIT_EXITWINDOWS`, `UILIMIT_DESKTOP` | No system-wide changes | None expected |

Two prerequisites: UI limits must be settable on a nested job, and
WebView2 must run with them (its processes inherit the job). Both go into
the probe.

#### 2.5 The location indicator

The indicator exists so that a user sees when an app uses the location.
An app that draws its own chrome can skip it. Options:

1. sysd draws it in a small owned, non-activating, layered window over the
   app's title bar or bottom bar (like a tooltip), following the app's
   window with `EVENT_OBJECT_LOCATIONCHANGE`. The app cannot cover it if
   sysd keeps it above the app's window; cost about 1 agent-day, and some
   lag during a drag.
2. Rely on Windows' own location indicator: sysd brokers the location, so
   Windows shows its icon for sysd. It does not say which app.

Recommended: 1, with 2 as the fallback while the watcher is not built.

#### 2.6 What gets better

- No `SetParent` across integrity levels and processes; the input queues
  of sysd's compositor thread are no longer attached to app threads, so a
  stuck or hostile app thread cannot stall other apps' windows or share
  their input state.
- sysd no longer parses surface geometry and child surface requests for
  every app on one thread; a malformed request can only harm the app's own
  window.

### 3. Memory and process count (qualitative; part B measures)

- **Process count:** unchanged. The window lives in the existing
  `andruna-app` process; no broker process is added (the WebView broker
  alternative adds one per app with a WebView).
- **Per app:** a DirectComposition device, a Direct2D device and
  DirectWrite factory for the chrome, the compositor thread and its
  message queue, and the chrome's bitmaps. The app already has a D3D11
  device (ANGLE), so the new cost is mostly DComp, D2D and DWrite state and
  their DLL pages: expected a few MB private per app, shared code pages
  across apps.
- **sysd:** loses the per-window trees, but keeps its own D3D/DComp set
  while the toast and capture paths need them; the saving in sysd is
  smaller than the sum added in the apps.
- **Latency:** Windows input reaches the thread that publishes it on the
  InputChannel in the same process, one process hop fewer than today.
  Presents are unchanged (already straight to DWM through the composition
  surface handle).
- **Startup:** the splash before the process exists (ADR 0055) is lost
  unless the launcher's starting window always shows or `andruna-app`
  opens its window before the runtime starts.

### 4. Work breakdown

Agent-days are for one agent including tests; "after" gives the order
constraints.

| Task | Content | Days | After |
| --- | --- | --- | --- |
| T0 ADR | The decision, amendments to ADR 0055, 0086, 0116, 0164, 0165, spec 04 threat table | 1 | parts A, B, D |
| T1 Security probe | Standalone test: two container processes (and LPAC) with windows; `FindWindow`, `PostMessage`, `SendMessage`, `SetWindowPos`, `GetWindowText` across them; hooks, raw input, `GetAsyncKeyState`; clipboard while focused; the same under a nested job with each UI limit, with the IME, WebView2 and a drop from Explorer; and today's adopted-WebView queue sharing | 2 | none (start now) |
| T2 Channel protocol | Window channel messages: `Spec`, `SetTitle`, `SetCaptionColor`, `Settings`, `LocationUsed`, `Focus`, `Drive`, `InputIdle`, `CaptureMinimized`, `Close` (sysd to app); `Created { hwnd }`, `Configuration`, `Placement`, `CloseRequested`, `LocationIndicator`, `FirstFrame`, `Shown`, `ImeEvent`, `ImeCommit`, `KeyboardLayout`, `Destroyed` (app to sysd); validation of everything from the app; fuzz target | 2 | T0 draft |
| T3 Window host in andruna-app | Run `Compositor` in `andruna-app` for its task window from `Spec`; surfaces and child surfaces created in process (no handle duplication); icon from bytes | 3 | T2 |
| T4 sysd broker | `wm::WindowManager` becomes the broker: per app its HWNDs and state, events from the channel, `window` lines to the system server from the app's configuration, settings watch forwarded | 3 | T2 |
| T5 InputChannels | Main and child InputChannels created in the app; sysd duplicates the consumer ends from the app's process for `@andruna input-channel` and `child-input` | 2 | T3, T4 |
| T6 IME and layouts | IME events and commits through sysd to andruna_inputd with the focus and uid checks; KCM built in sysd from a validated HKL | 2 | T3, T4 |
| T7 Starting window and focus | App window replaces the launcher's; `AllowSetForegroundWindow` chain from launcher and sysd; window opened early in `andruna-app` or starting window always | 2 | T3, T4 |
| T8 Driver and screenshots | Drive steps and idle over the channel; `PrintWindow` from sysd; minimized capture in the app; `drive.rs` and `drive_security.rs` tests kept green | 1.5 | T3, T4 |
| T9 WebView | Host created as a child of the app's window, no `AdoptChild`; occluders in process; part A's real click as a test | 1.5 | T3 |
| T10 Hardening | Per-package nested job with the limits T1 allows; sysd window watcher; location indicator owned by sysd (2.5); posted input messages ignored | 3 | T1, T4 |
| T11 Tests and sweep | sysd window, lifecycle and starting window tests, window and app-sweep runs on the new path; latency and memory against part B's baseline | 2 | T5 to T9 |
| T12 Docs and debt | Spec 02, 03, 04, component docs, quality-debt entries | 0.5 | T11 |
| **Total** | | **25.5** | |

Order: T1 and the T0 draft start at once; T2 is the contract that
unblocks T3 and T4 in parallel; T5 to T9 run in parallel once T3 and T4
have a window on screen; T10 waits for T1's results; T11 and T12 close.
Critical path: T2 (2) + T3 (3) + T5 or T6 or T7 (2) + T11 (2) + T12 (0.5)
plus T0 at the start: about 7 to 8 working days with four agents.

No guest stage changes: the system server's `WindowSession` and
`TaskWindows` keep their control lines, so no farm run is needed unless
T5 later chooses to hand InputChannels to the app without the system
server.

### 5. Recommendation

**Move the window into the app process**, provided part A shows a real
click on a WebView2 child of a top-level window in the same container and
part D shows that Mica, Snap, the taskbar button, TSF and Narrator work
there. Do it with:

1. a per-package job with the UI limits T1 shows to be safe, at least
   `UILIMIT_HANDLES` if the IME and WebView2 work under it;
2. the location indicator drawn by sysd (2.5);
3. the window procedure ignoring posted input messages.

Why: it fixes the WebView click at its cause (one integrity level for the
window, the app and its WebView), adds no process, takes one hop out of
the input path, and removes today's attached input queues between sysd and
every app. Most of the code already runs outside sysd.

Risks:

- **Activation and the starting window.** A container process taking the
  foreground depends on `AllowSetForegroundWindow` from the launcher and
  sysd; if Windows refuses it, windows open behind others (part D item 2).
- **UI limits may cost features.** If `UILIMIT_HANDLES` breaks the IME,
  drag and drop or WebView2, cross-app window isolation rests on UIPI
  alone, which does not separate two containers; then the protection is
  only the watcher and input-message filtering.
- **Trusted chrome.** Title, icon and AUMID become the app's to choose;
  only the location indicator is worth keeping out of its hands.
- **Memory per app** grows by the DComp, D2D and DWrite state; if part B
  finds it large, the chrome can be drawn without D2D (prebuilt bitmaps).
- **Startup** loses sysd's splash before the process exists; the
  launcher's starting window covers Start menu launches, not launches from
  inside Andruna (an app starting another).
- **Scope.** About 25 agent-days touching sysd, the compositor, the app
  host, the launcher and tests at once; it should land behind a sysd
  switch (old path kept until T11 passes) to keep `main` releasable.
