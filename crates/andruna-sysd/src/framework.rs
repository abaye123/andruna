//! The framework side of sysd: the system server process and its control
//! channel ([ADR 0051](../../../docs/decisions/0051-system-server-process.md)).
//!
//! The framework's Java services (`activity`, `activity_task`, `package`,
//! `window`, ...) run in the **system server**, a host process of package
//! `android` with uid 1000 that the supervisor starts before the first app
//! with the framework entry (`org.andruna.server.SystemServer`, java/services).
//! sysd talks to it over its standard input, a pipe only sysd holds, in
//! UTF-8 lines. They are queued and written by a thread of sysd's own, so
//! that a caller never waits for the system server to read them (the pipe
//! holds a few KiB; the callers may hold locks the system server's progress
//! needs):
//!
//! ```text
//! andruna-system 5                                    first line, protocol version
//! display <width> <height> <dpi> <refresh Hz>         the PC's primary monitor
//! network <n> <network>...        (the networks apps have, crate::network::line)
//! network-others <n> <network>... (the PC's other ones, ADR 0250)
//! package-network <name> <network id|auto|none> <windows|none|own> <host|-> <port>
//!                                                     the user's choices for the package (ADR 0250)
//! locales <tag,...>                                   the user's languages changed (ADR 0139)
//! power <ac|battery|unknown> <percent|-> <saver|normal>   the PC's power state (ADR 0123)
//! wifi <absent|disconnected|connected> <ipv4|->     the PC's Wi-Fi adapter (ADR 0124)
//! bluetooth <absent|off|on> <le|-> <classic|->       the PC's Bluetooth radio (ADR 0135)
//! features <name,...>                                 the PC's hardware features (ADR 0138)
//! package <name> <uid> <permission,...|->             a package and its granted permissions
//! installer-list <hex of installer-allowlist.json|->  Andruna's curated installer list (ADR 0174)
//! package-signers <name> <sha256,...|->               a package's signing certificate digests
//! package-links <name> <on|off> <installed, ms> <host,...|->
//!                                                     the hosts whose sites confirmed the package (ADR 0249)
//! launch <seq> <package> <process> <uid> <stops> <activity|-> [background]
//!                                                     before the app's process starts; `stops`: the
//!                                                     last stop when this start began
//! broker <handle>                                     the broker channel's end (ADR 0073, ADR 0089)
//! window <run> <surface> <left> <top> <width> <height> <density>
//!                                                     the app's task window: its surface and frame
//! window-closed <run>                                 the task window is gone
//! keyboard <run> <asked> <hidden|shown> <bottom>      Windows' touch keyboard at the task window, after
//!                                                     the request `asked` (0: none), and how many pixels
//!                                                     of the window it covers from the bottom (ADR 0271)
//! input-channel <token> <handle|->                    the answer to an input-channel request
//! surface <token> <surface|->                         the answer to a surface request (ADR 0108)
//! child-input <token> <id> <handle> | <token> -       the answer to a child-input request (ADR 0108)
//! task-display <run> <width> <height> <dpi> <Hz>      the monitor of the task window
//! task-config <run> <changes> <configuration...>      its window's configuration (ADR 0088)
//! window-state <run> <focused|visible|minimized>
//!                                                     how Windows shows the task window (ADR 0187)
//! window-input <run>                                  the background driver gives the task window input
//! close-request <run> <keep|end>                      the user closed the task window (ADR 0187);
//!                                                     `end`: an app without another one ends once
//!                                                     nobody needs it (ADR 0291)
//! start-activity <package> <activity|-> user <asked>  the user opened the running package (its start
//!                                                     screen, or that activity; ADR 0187), after
//!                                                     the stop number `asked`
//! notification-click <package> <id> <tag hex|->       the user clicked that notification (ADR 0187)
//! notification-action <package> <id> <tag hex|-> <index> <key> <locked|unlocked> <text hex|->
//! shortcut-open <package> <id hex>               the user chose that shortcut of the app (ADR 0251)
//!                                                     the user pressed that button of it, with the
//!                                                     text they typed (ADR 0207)
//! process-exit <run> <seq> <code> <cause> <text|->
//!                                                     an app process ended, and why (ADR 0187)
//! window-opened <run> <activity|->                    a running process got its window: launch
//!                                                     the activity there (ADR 0187)
//! task-windows <package> <one|several>                whether the package's tasks get windows of
//!                                                     their own (ADR 0270), before its launch
//! window-refused <run> <reason>                       an `open-window` was refused (ADR 0270)
//! start-failed <package> <process> <asked> <reason...>
//!                                                     the `start-process` or `start` with that
//!                                                     `asked` was refused (ADR 0187)
//! package-stopped <package|-> <number> <cause|->      sysd stops the package, before a process of it
//!                                                     ends; `-`: the count at the server's start
//!                                                     (ADR 0262)
//! process-windows own|main                            whether each process has a window for its
//!                                                     activities, or the main one for all (ADR 0262)
//! process-limits <cached> <cached per app> <cached memory, bytes>
//!                                                     how many processes nobody needs are kept
//!                                                     (ADR 0262, [`crate::process_limits`])
//! process-memory <run> <bytes>                        the private memory of a process that became
//!                                                     cached (ADR 0262)
//! open-link <seq> <package,...> <uri>                 a link from Windows for one of these packages (ADR 0199)
//! ```
//!
//! `<run>` is one run of an app process: `<package> <process> <pid>`, the
//! package, the resolved name of the process in its manifest and its process
//! id ([`Run`], ADR 0262). The id is 0 in the lines of a task window whose
//! process is not there yet. Lines without it are about the package.
//!
//! In a line about a window, `<run>` ends in `<pid>/<number>` for a further
//! window of the process (ADR 0270, [`WindowRun`]); without a number it is
//! the first one, which sysd gave the process. These are the lines `window`,
//! `window-closed`, `window-opened`, `window-refused`, `window-state`,
//! `close-request`, `task-config` and `task-display`, and of the system
//! server's `input-channel`, `child-input`, `surface` and the like,
//! `activity`, `caption`, `focus`, `task-to-back`, `task-empty`,
//! `open-window` and `task-title`. Surface ids carry the window too
//! ([`WindowRun::surface_id`]).
//!
//! The `window` lines (ADR 0085) are sent when the app's process got its
//! task window's main surface and again after each configuration change of
//! the window: `surface` is the compositor's surface id (the window service
//! puts it in the app's `SurfaceControl`), the frame is the window's
//! bounds in display pixels (the client area below the title bar: the
//! app's window has no insets, ADR 0163) and `density` the configuration's
//! `densityDpi`.
//! A package without a `window` line has no task window: its windows stay
//! headless.
//!
//! `dpi` is the monitor's effective DPI (96 at 100%); the system server
//! derives `densityDpi` from it (ADR 0031). `task-config` carries, after
//! the `ActivityInfo.CONFIG_*` bits that changed (0 for the first one),
//! the compositor's configuration: `densityDpi screenWidthDp
//! screenHeightDp smallestScreenWidthDp orientation screenLayout uiMode
//! touchscreen keyboard keyboardHidden hardKeyboardHidden navigation
//! navigationHidden fontScale bounds appBounds maxBounds windowingMode`,
//! rectangles as `left,top,right,bottom` in pixels; `task-config <run>
//! none` when the package has no task window.
//!
//! The system server answers with lines on its standard output that start
//! with `@andruna ` (everything else it writes is logged as usual):
//!
//! ```text
//! @andruna ready                                      services registered
//! @andruna attached <run> <seq>                       attachApplication matched a launch
//! @andruna created <run> <seq>                        Application.onCreate returned (finishAttachApplication)
//! @andruna resumed <run> <component>                  the activity reported it resumed
//! @andruna failed <package> <process> <seq> <reason...>
//!                                                     the launch `seq` could not be done
//! @andruna missing <package> <name> <calls>           unimplemented service methods called
//! @andruna drawn <run>                                a window of the process finished drawing
//! @andruna secure <run> <0|1>                         whether a window of the process has FLAG_SECURE
//!                                                     (ADR 0261): with its first window, then changes
//! @andruna awake <none|system|display>              the strongest wake lock apps hold (ADR 0123)
//! @andruna microphone <muted|open>                    an app muted the microphone, for every app,
//!                                                     or turned it on again (ADR 0273)
//! @andruna alarms <ms|-> <ms|->                       when the first alarms that start Andruna are due
//!                                                     (ADR 0234)
//! @andruna input-channel <token> <run>                the process's window wants its InputChannel
//! @andruna input-focus <run> <token|->                which of them has the focus and gets the keys (-: they wait)
//! @andruna touch-mode <0|1>                           whether windows are in touch mode now, for the open ones
//! @andruna activity <run> <resizeable> <minW|-> <minH|-> <orientation> <sdk> <minAspect|-> <maxAspect|-> <hold>
//!                                                     the launched activity's window attributes
//! @andruna configured <run> <component> <relaunch|configuration-changed> <changes hex>
//!                                                     a window configuration reached an activity
//! @andruna broker connected | failed <reason...>      the broker channel was opened (or not)
//! @andruna surface <token> <run> <z> <opaque|translucent> <left> <top> <width> <height>
//!                                                     a surface for another window of the package
//! @andruna surface-layout <run> <surface> <left> <top> <width> <height>
//!                                                     that window's new frame
//! @andruna surface-remove <run> <surface>             that window is gone or hidden
//! @andruna surface-dim <run> <surface> <per mille>
//!                                                     that window dims what is below it
//!                                                     (FLAG_DIM_BEHIND, dimAmount x 1000; 0: no dim)
//! @andruna child-input <token> <run>                  an InputChannel for another window of the package
//! @andruna child-input-bind <run> <id> <surface> <left> <top> <width> <height> <flags hex>
//!                                                     that window's frame, surface and input flags
//! @andruna child-input-remove <run> <id>              that window is gone
//! @andruna start <package> <process> <activity> <asked>
//!                                                     an activity was started in a package without a
//!                                                     window: start its process (ADR 0104, ADR 0187)
//! @andruna start-process <package> <process> <asked> <broadcast|service|job|provider> [isolated]
//!                                                     background work needs that process, which
//!                                                     does not run: start it without a window
//! @andruna kill-process <run> <idle|memory|package-changed>
//!                                                     end that process (ADR 0187): nobody needs it,
//!                                                     the PC is short of memory, or its enabled
//!                                                     state changed
//! @andruna process-state <run> <used|cached> <state>
//!                                                     how important the process is now: cached when
//!                                                     nobody needs it, with Android's PROCESS_STATE_*
//! @andruna while-in-use <run> <uses|->      what the process may use now of `location`,
//!                                                     `camera` and `microphone`, joined by commas
//!                                                     (ADR 0248)
//! @andruna focus <run>                                an activity was started in a package whose window
//!                                                     is open: bring it forward (ADR 0187)
//! @andruna task-to-back <run>                         minimize the package's task window (ADR 0187)
//! @andruna task-empty <run>                           the window has no activity left: close it,
//!                                                     keep the process (ADR 0187)
//! @andruna open-window <run>                          a task gets a further window with this number
//!                                                     (ADR 0270)
//! @andruna task-title <run> <label hex|-> <icon|->    what the window's task says of itself: its
//!                                                     label, and its icon as base64 of a PNG
//! @andruna caption <run> <RRGGBB|->                   the title bar color of the process's resumed
//!                                                     activity, or none (ADR 0166)
//! @andruna keyboard <run> <asked> <show|hide>         a window of the process asks for the touch
//!                                                     keyboard or lets go of it (ADR 0271)
//! @andruna link <seq> delivered <package> | start <package> <activity> | choose <package,...> | none
//!                                                     what became of an open-link (ADR 0199)
//! @andruna shortcuts <package> [<id hex>:<label hex>:<icon>]...
//!                                                     the app's own shortcuts, for its jump list
//!                                                     (ADR 0251, [`crate::shortcuts`])
//! @andruna components-changed <package>               the package's enabled states changed (ADR 0199)
//! ```
//!
//! `open-link`: the URI is checked and percent-encoded ([`crate::links`]),
//! so it has no spaces; it may carry a sign-in code and is logged by
//! neither side. After `start` the system server holds the intent until the
//! package's process attaches with that activity.
//!
//! `surface` (ADR 0108): a dialog, popup or other window of a package
//! beyond the one drawing into the task window's main surface gets a
//! surface of its own in the same task window, at z order `z` above the
//! main surface (0), its frame relative to the task window's frame in
//! pixels. sysd hands it to the app's process on the window channel, as
//! the main surface, and answers its id (`surface <token> <id>`, or `-`).
//!
//! `child-input` (ADR 0108): such a window gets an InputChannel of its own
//! from the compositor, which sends it the gestures that start in its frame
//! (all of them for a touch-modal window), `ACTION_OUTSIDE` when it watches
//! outside touches, and keys and focus when it is the topmost focusable
//! window. The flags are `1` touch-modal, `2` focusable, `4` watches
//! outside touches; the frame is relative to the task window's frame.
//!
//! `process-exit` is sent once for each framework app process, before sysd
//! counts it as ended: it is ahead of the lines of the package's next start
//! and of its `package-reset`. `seq` is the process's `launch`; the codes and
//! causes are in [`crate::exits`]. The reason behind a `kill-process` stays
//! with the system server, which keeps the exit records.
//!
//! `window-state` is sent when the window opens and on every change; the
//! activities follow it (resumed, paused, stopped). After `close-request`
//! the system server has the activities destroyed and answers with
//! `task-empty` (after 2 s at the latest); sysd, which hid the window,
//! then closes it. The process goes on for what it runs, or is cached.
//!
//! Every start of an activity is decided by the system server (ADR 0187):
//! sysd passes on what the user opened and what was clicked, and starts a
//! process or brings a window forward when it is told to. Only a package
//! without a process is started by sysd at once; its `launch` line then
//! names the activity.
//!
//! After the `task-empty` of its last window that no `close-request` asked
//! for, the process counts as one started for background work: the system
//! server has it stopped when it is idle, and a start of the package
//! replaces it.
//!
//! `open-window` is answered with the window's `window` line and
//! `window-opened`, or with `window-refused`. The system server chooses the
//! number, one the run never had. A window that sysd closed itself (its app
//! did not answer a `close-request`) is told with `window-closed`: what the
//! system server has there is over.
//!
//! `input-channel` (ADR 0086): sysd creates the task window's
//! `InputChannel` (`WindowManager::input_channel`), duplicates the app's
//! end of the pipe into the system server and answers
//! `input-channel <token> <handle>` (or `-` when it cannot); the system
//! server opens it as `/dev/andruna-handle/<handle>` (ADR 0089) and returns
//! it from `addToDisplay` through Binder.
//!
//! A line about a run that is over does nothing (it was on its way when the
//! process ended), also when the process runs again meanwhile.
//!
//! Every component runs in the process its manifest names, each process
//! once, and one with activities has a window of its own (ADR 0262). When
//! sysd owns the windows a package has one window, so its activities all
//! run in the main process (`process-windows main`).
//!
//! A stop is final for what was asked for before it. sysd numbers the stops
//! of all packages (`package-stopped`), and the system server gives a
//! `start-process` or `start` the number of the last one it knew of when the
//! work came up (`asked`), not when the line is written. One from before the
//! last stop of its package is answered with `start-failed`, however late it
//! comes; one from after it waits for the stopped processes to end.
//!
//! sysd answers `activity` with the task window's `task-config` once the
//! compositor applied the attributes (a non-resizable activity's fixed
//! size), so the activity is launched with its window's configuration.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use andruna_compositor::config::{
    ActivitySpec, HeldSize, Hold, RequestedOrientation, WindowLayout,
};
use andruna_compositor::geom::Size;

use crate::apps::in_use::Uses;
use crate::exits::StopCause;
use crate::processes::{Asked, ProcessKey, Run};
use crate::task_windows::{WindowRun, parse_pid};
use crate::wm::{TaskChange, TaskDisplay};

/// The system server's package name (the framework's own, as on Android).
pub const SYSTEM_PACKAGE: &str = "android";
/// The name of its process, as `ApplicationInfo.processName` of that package.
pub const SYSTEM_PROCESS: &str = "system";
/// Its uid (`AID_SYSTEM`).
pub const SYSTEM_UID: u32 = crate::binder::AID_SYSTEM;
/// Version of the control protocol.
pub const CONTROL_VERSION: u32 = 5;
/// Prefix of the system server's replies.
pub const REPLY_PREFIX: &str = "@andruna ";
/// How long the system server may take from `Running` to `ready`.
pub const READY_TIMEOUT: Duration = Duration::from_secs(120);

/// A reply line of the system server.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Ready,
    Attached {
        run: Run,
        seq: u64,
    },
    /// The app's `finishAttachApplication`, which ActivityThread calls
    /// after `Application.onCreate` returned.
    Created {
        run: Run,
        seq: u64,
    },
    Resumed {
        run: Run,
        component: String,
    },
    /// The launch `seq` of the process was refused.
    Failed {
        key: ProcessKey,
        seq: u64,
        reason: String,
    },
    Missing {
        package: String,
        name: String,
        calls: u64,
    },
    Drawn {
        run: Run,
    },
    /// The strongest wake lock apps hold (ADR 0123).
    Awake(crate::power::Wake),
    /// An app muted the microphone, or turned it on again.
    MicrophoneMuted(bool),
    /// When the first alarms that start Andruna are due (ADR 0234).
    Alarms(crate::alarms::Next),
    /// A request about another window's surface (ADR 0108).
    Window(Request),
    InputChannel {
        token: u64,
        run: WindowRun,
    },
    Activity {
        run: WindowRun,
        spec: ActivitySpec,
    },
    Configured {
        run: Run,
        component: String,
        relaunch: bool,
        changes: u32,
    },
    /// The broker channel: opened, or the reason it was not.
    Broker(Result<(), String>),
    /// An app posted or updated a notification (ADR 0096).
    Notify(Box<crate::notifications::Posted>),
    /// The shortcuts an app shows now (ADR 0251).
    Shortcuts(Box<crate::shortcuts::Shown>),
    /// An app cancelled a notification.
    Unnotify {
        package: String,
        id: i32,
        tag: String,
    },
    /// An app showed a text toast.
    Toast {
        package: String,
        text: String,
        duration_ms: u32,
    },
    /// The text toast of `package` goes before its time (the app cancelled
    /// it, or its process ended).
    ToastCancel {
        package: String,
    },
    /// One part of a view hierarchy dump (base64; none for a package
    /// without windows): `views <seq> <index> <count> <base64|->`.
    Views {
        seq: u64,
        index: u32,
        count: u32,
        data: Option<Vec<u8>>,
    },
    /// A pending intent starts `activity` (a full class name) in the process
    /// `key`, which is not running (ADR 0104).
    Start {
        key: ProcessKey,
        activity: String,
        asked: Asked,
    },
    /// Background work (`reason`: a broadcast to a manifest receiver, a
    /// service, a job) needs the process `key`, which is not running:
    /// `start-process <package> <process> <asked> <reason>`. The process
    /// starts without a task window.
    StartProcess {
        key: ProcessKey,
        asked: Asked,
        reason: String,
        isolated: bool,
    },
    /// End a process ([`KILL_REASONS`]): `kill-process <run> <reason>`.
    KillProcess {
        run: Run,
        reason: String,
    },
    /// `process-state <run> <used|cached> <state>`.
    ProcessState {
        run: Run,
        cached: bool,
        state: i32,
    },
    /// `while-in-use <run> <uses>` (ADR 0248).
    WhileInUse {
        run: Run,
        uses: Uses,
    },
    /// What a package's media session shows in Windows' media controls
    /// (ADR 0133).
    Media(MediaUpdate),
    /// The services forgot `package` (`package-reset`): what each kind
    /// held, as `kind=count` words.
    PackageReset {
        package: String,
        dropped: String,
    },
    /// `link <seq> ...`: what became of an `open-link` (ADR 0199).
    Link {
        seq: u64,
        answer: crate::links::LinkAnswer,
    },
}

fn parse_link<'a>(w: &mut impl Iterator<Item = &'a str>) -> Option<crate::links::LinkAnswer> {
    use crate::links::LinkAnswer;
    let package = |s: &str| andruna_ipc::is_valid_package_name(s).then(|| s.to_string());
    Some(match w.next()? {
        "delivered" => LinkAnswer::Delivered {
            package: package(w.next()?)?,
        },
        "start" => LinkAnswer::Start {
            package: package(w.next()?)?,
            activity: w
                .next()
                .filter(|a| andruna_ipc::is_valid_activity_name(a))?
                .to_string(),
        },
        "choose" => LinkAnswer::Choose(w.next()?.split(',').map(package).collect::<Option<_>>()?),
        "none" => LinkAnswer::Nobody,
        _ => return None,
    })
}

/// Standard base64 (with padding) as bytes.
pub(crate) fn unbase64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let b = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(b.len() * 3 / 4);
    for chunk in b.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= val(c)? << (18 - 6 * i);
        }
        let bytes = n.to_be_bytes();
        match chunk.len() {
            4 => out.extend_from_slice(&bytes[1..4]),
            3 => out.extend_from_slice(&bytes[1..3]),
            2 => out.push(bytes[1]),
            _ => return None,
        }
    }
    Some(out)
}

/// Bytes of a hex word (lower or upper case); `-` is empty.
fn unhex(w: &str) -> Option<Vec<u8>> {
    if w == "-" {
        return Some(Vec::new());
    }
    if w.is_empty() || !w.len().is_multiple_of(2) {
        return None;
    }
    (0..w.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(w.get(i..i + 2)?, 16).ok())
        .collect()
}

/// A UTF-8 string of a hex word.
pub(crate) fn unhex_str(w: &str) -> Option<String> {
    String::from_utf8(unhex(w)?).ok()
}

/// What the system server asks sysd for (handled outside its reader).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// The services' files are without `package` after one `package-reset`
    /// (ADR 0204).
    PackageKept { package: String },
    /// The task window's `InputChannel` of `run`, answered with
    /// [`SystemServer::input_channel_reply`].
    InputChannel { token: u64, run: WindowRun },
    /// A surface for another window of `run` (ADR 0108), answered with
    /// [`SystemServer::surface_reply`]: `z` above the main surface, `rect`
    /// relative to the task window's frame.
    Surface {
        token: u64,
        run: WindowRun,
        z: i32,
        /// The window's content has alpha to show (PixelFormat with alpha).
        translucent: bool,
        rect: andruna_compositor::geom::Rect,
    },
    /// Moves or resizes such a surface.
    SurfaceLayout {
        run: WindowRun,
        surface: u64,
        rect: andruna_compositor::geom::Rect,
    },
    /// Removes such a surface.
    SurfaceRemove { run: WindowRun, surface: u64 },
    /// Such a surface's window dims what is below it (`FLAG_DIM_BEHIND`),
    /// by `per_mille` / 1000 (`dimAmount`); 0: it does not.
    SurfaceDim {
        run: WindowRun,
        surface: u64,
        per_mille: u16,
    },
    /// An InputChannel for another window of `run` (ADR 0108),
    /// answered with [`SystemServer::child_input_reply`].
    ChildInput { token: u64, run: WindowRun },
    /// Places such a channel: the window's frame relative to the task
    /// window, its surface and its flags.
    ChildInputBind {
        run: WindowRun,
        id: u64,
        surface: u64,
        rect: andruna_compositor::geom::Rect,
        flags: andruna_compositor::child_input::ChildFlags,
    },
    /// Removes such a channel.
    ChildInputRemove { run: WindowRun, id: u64 },
    /// Takes such a channel out of input while its window is hidden.
    ChildInputHide { run: WindowRun, id: u64 },
    /// Which of the window's own channels (the token of its
    /// [`Request::InputChannel`]) has the focus and gets the keys; `None`:
    /// they wait.
    InputFocus {
        run: WindowRun,
        channel: Option<u64>,
    },
    /// Whether windows are in touch mode now, for every open window.
    TouchMode { on: bool },
    /// The PAC answer for `url` (ADR 0148), answered with
    /// [`SystemServer::proxy_reply`].
    ProxyResolve { token: u64, url: String },
    /// The PC's traffic counters (ADR 0155), answered with
    /// [`SystemServer::netstats_reply`].
    NetStats { token: u64 },
    /// The title bar color of `run`'s resumed activity, 0xRRGGBB, or
    /// none (ADR 0166); the system server coalesces these.
    Caption { run: WindowRun, color: Option<u32> },
    /// Whether a window of `run` has `FLAG_SECURE` (ADR 0261).
    Secure { run: Run, secure: bool },
    /// A window of `run` asks for the touch keyboard or lets go of it (ADR
    /// 0271), answered with [`SystemServer::keyboard`].
    Keyboard {
        run: WindowRun,
        asked: u32,
        show: bool,
    },
    /// An activity was started in `run`, whose window is open: it comes
    /// forward (ADR 0187).
    Focus { run: WindowRun },
    /// `run`'s task moves to the back: its window is minimized (ADR 0187).
    TaskToBack { run: WindowRun },
    /// `run` has no activity left: the window closes and the process goes on
    /// without it (ADR 0187).
    TaskEmpty { run: WindowRun },
    /// A task gets the further window `run` (ADR 0270): answered with
    /// [`SystemServer::window_opened`] or [`SystemServer::window_refused`].
    OpenWindow { run: WindowRun },
    /// What the task in the window `run` says of itself: its label, and its
    /// icon as a PNG.
    TaskTitle {
        run: WindowRun,
        label: Option<String>,
        icon: Option<Vec<u8>>,
    },
    /// `components-changed <package>`: an app changed the enabled state of
    /// its components or package (the links it takes may differ, ADR 0199).
    ComponentsChanged { package: String },
}

impl Request {
    /// The run of an app process that a request about its window names.
    pub fn run(&self) -> Option<&Run> {
        match self {
            Request::InputChannel { run, .. }
            | Request::Surface { run, .. }
            | Request::SurfaceLayout { run, .. }
            | Request::SurfaceRemove { run, .. }
            | Request::SurfaceDim { run, .. }
            | Request::ChildInput { run, .. }
            | Request::ChildInputBind { run, .. }
            | Request::ChildInputRemove { run, .. }
            | Request::ChildInputHide { run, .. }
            | Request::InputFocus { run, .. }
            | Request::Caption { run, .. }
            | Request::Keyboard { run, .. }
            | Request::Focus { run }
            | Request::TaskToBack { run }
            | Request::TaskEmpty { run }
            | Request::OpenWindow { run }
            | Request::TaskTitle { run, .. } => Some(run),
            Request::Secure { run, .. } => Some(run),
            Request::PackageKept { .. }
            | Request::TouchMode { .. }
            | Request::ProxyResolve { .. }
            | Request::NetStats { .. }
            | Request::ComponentsChanged { .. } => None,
        }
    }
}

/// Handles [`Request`]s; called on the system server's output thread, so
/// it must not wait for the system server.
pub type RequestHandler = std::sync::Arc<dyn Fn(Request) + Send + Sync>;

/// A task window as the window service sees it (ADR 0085).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    /// The compositor's id of the main surface handed to the app.
    pub surface: u64,
    /// The window's bounds in pixels (left, top, width, height): at 0, 0,
    /// the app's screen is its window (ADR 0279).
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    /// `Configuration.densityDpi`.
    pub density: u32,
}

impl WindowInfo {
    /// The window of a compositor layout (ADR 0031, ADR 0163): Android's
    /// window is the window's bounds, below the title bar, without insets.
    pub fn from_layout(surface: u64, l: &andruna_compositor::config::WindowLayout) -> Self {
        let b = l.config.window.bounds;
        Self {
            surface,
            left: b.left,
            top: b.top,
            width: b.width().max(1),
            height: b.height().max(1),
            density: l.config.density_dpi,
        }
    }
}

fn opt<T: std::str::FromStr>(w: &str) -> Option<Option<T>> {
    if w == "-" {
        Some(None)
    } else {
        w.parse().ok().map(Some)
    }
}

fn parse_activity<'a>(w: &mut impl Iterator<Item = &'a str>) -> Option<ActivitySpec> {
    let resizeable = match w.next()? {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    let min_width_dp = opt(w.next()?)?;
    let min_height_dp = opt(w.next()?)?;
    let orientation = match w.next()? {
        "unspecified" => RequestedOrientation::Unspecified,
        "portrait" => RequestedOrientation::Portrait,
        "landscape" => RequestedOrientation::Landscape,
        _ => return None,
    };
    let target_sdk = w.next()?.parse().ok()?;
    let min_aspect_ratio = opt(w.next()?)?;
    let max_aspect_ratio = opt(w.next()?)?;
    let hold = parse_hold(w.next()?)?;
    Some(ActivitySpec {
        resizeable,
        min_width_dp,
        min_height_dp,
        orientation,
        min_aspect_ratio,
        max_aspect_ratio,
        target_sdk,
        hold,
    })
}

/// Whether the activity keeps its size while it is open (ADR 0293): `-`,
/// `<id>`, or `<id>:<width>x<height>@<density>` for one that had a size.
fn parse_hold(w: &str) -> Option<Option<Hold>> {
    if w == "-" {
        return Some(None);
    }
    let Some((id, size)) = w.split_once(':') else {
        let id = w.parse().ok()?;
        return Some(Some(Hold { id, size: None }));
    };
    let (size, density) = size.split_once('@')?;
    let (width, height) = size.split_once('x')?;
    let size = Size::new(width.parse().ok()?, height.parse().ok()?);
    let density_dpi = density.parse().ok()?;
    if size.width <= 0 || size.height <= 0 || density_dpi == 0 {
        return None;
    }
    Some(Some(Hold {
        id: id.parse().ok()?,
        size: Some(HeldSize { size, density_dpi }),
    }))
}

/// The replies that hold nothing the user wrote, sees or plays: they are
/// logged as they are.
const LOGGED_WHOLE: &[&str] = &[
    "activity",
    "alarms",
    "attached",
    "awake",
    "broker",
    "caption",
    "child-input",
    "child-input-bind",
    "child-input-hide",
    "child-input-remove",
    "components-changed",
    "configured",
    "created",
    "drawn",
    "failed",
    "focus",
    "input-channel",
    "input-focus",
    "installer-source",
    "keyboard",
    "kill-process",
    "link",
    "media-session-end",
    "microphone",
    "missing",
    "netstats-total",
    "open-window",
    "package-kept",
    "package-reset",
    "process-state",
    "ready",
    "resumed",
    "secure",
    "start",
    "start-process",
    "surface",
    "surface-dim",
    "surface-layout",
    "surface-remove",
    "task-empty",
    "task-to-back",
    "toast-cancel",
    "touch-mode",
    "while-in-use",
];

/// The replies that are not logged at all: view dumps of the test
/// automation are data, what notifications and toasts say is logged as an
/// event of its own without the text, and the addresses apps connect to are
/// private.
const NOT_LOGGED: &[&str] = &["notify", "proxy-resolve", "toast", "unnotify", "views"];

/// What the log may have of an output line of the system server; `None`:
/// nothing. The log goes into problem reports, where the redaction does not
/// see through base64 and hex, so of a reply that can hold what the user
/// wrote, sees or plays (a track, a contact's shortcut, a document's title)
/// only the kind, the package or process and sizes are left. A kind this
/// does not know counts as one of those.
pub fn logged_line(line: &str) -> Option<std::borrow::Cow<'_, str>> {
    let Some(rest) = line.strip_prefix(REPLY_PREFIX) else {
        return Some(line.into());
    };
    let words: Vec<&str> = rest.split(' ').collect();
    let kind = words[0];
    if LOGGED_WHOLE.contains(&kind) {
        return Some(line.into());
    }
    if NOT_LOGGED.contains(&kind) {
        return None;
    }
    let len = |i: usize| words.get(i).filter(|w| **w != "-").map_or(0, |w| w.len());
    let valid = |i: usize| {
        words
            .get(i)
            .copied()
            .filter(|p| andruna_ipc::is_valid_package_name(p))
            .unwrap_or("?")
    };
    let number = |i: usize| {
        words
            .get(i)
            .and_then(|w| w.parse::<i64>().ok())
            .unwrap_or(-1)
    };
    Some(
        match kind {
            "media-session" => format!(
                "{REPLY_PREFIX}{kind} {} state={} title={} artist={} album={} (sizes)",
                valid(1),
                number(2),
                len(7),
                len(8),
                len(9)
            ),
            "media-art" => format!("{REPLY_PREFIX}{kind} {} art={} (size)", valid(1), len(2)),
            "shortcuts" => format!(
                "{REPLY_PREFIX}{kind} {} shortcuts={} (count)",
                valid(1),
                words.len().saturating_sub(2)
            ),
            "task-title" => {
                let mut w = words[1..].iter().copied();
                match parse_window(&mut w) {
                    Some(run) => {
                        let n = |w: Option<&str>| w.filter(|w| *w != "-").map_or(0, str::len);
                        let (label, icon) = (n(w.next()), n(w.next()));
                        format!(
                            "{REPLY_PREFIX}{kind} {} label={label} icon={icon} (sizes)",
                            run.words()
                        )
                    }
                    None => format!("{REPLY_PREFIX}{kind} ({} bytes)", rest.len()),
                }
            }
            _ => format!("{REPLY_PREFIX}? ({} bytes)", rest.len()),
        }
        .into(),
    )
}

/// Parses one output line; `None` for ordinary output and malformed replies.
/// A package's media session for Windows' media transport controls (ADR
/// 0133), from the system server's `media-session`, `media-art` and
/// `media-session-end` lines.
#[derive(Clone, Debug, PartialEq)]
pub enum MediaUpdate {
    Session {
        package: String,
        /// PlaybackState's state (`STATE_PLAYING` is 3).
        state: i32,
        position_ms: u64,
        speed: f32,
        duration_ms: u64,
        /// PlaybackState's action bits.
        actions: u64,
        title: String,
        artist: String,
        album: String,
    },
    /// The session's artwork as a PNG, or none.
    Art {
        package: String,
        png: Option<Vec<u8>>,
    },
    End {
        package: String,
    },
}

fn media_text(w: &str) -> Option<String> {
    if w == "-" {
        return Some(String::new());
    }
    String::from_utf8(unbase64(w)?).ok()
}

/// `<package> <process>`: a name that is not one of the package's processes
/// is refused with its line. The system's own process is named by the
/// `failed` of a process no launch was for.
fn parse_key<'a>(w: &mut impl Iterator<Item = &'a str>) -> Option<ProcessKey> {
    let (package, process) = (w.next()?, w.next()?);
    let known = (package, process) == (SYSTEM_PACKAGE, SYSTEM_PROCESS)
        || (andruna_ipc::is_valid_package_name(package)
            && (andruna_pkg::process::is_valid_process_name(package, process)
                || andruna_pkg::process::is_valid_isolated_name(package, process)));
    known.then(|| ProcessKey::new(package, process))
}

/// `<package> <process> <pid>` of an app process.
fn parse_run<'a>(w: &mut impl Iterator<Item = &'a str>) -> Option<Run> {
    let key = parse_key(w).filter(|k| k.package != SYSTEM_PACKAGE)?;
    let pid = w.next()?.parse().ok().filter(|pid| *pid != 0)?;
    Some(Run { key, pid })
}

/// The same of one of its windows: `<package> <process> <pid>[/<number>]`.
fn parse_window<'a>(w: &mut impl Iterator<Item = &'a str>) -> Option<WindowRun> {
    let key = parse_key(w).filter(|k| k.package != SYSTEM_PACKAGE)?;
    let (pid, number) = parse_pid(w.next()?)?;
    Some(WindowRun {
        run: Run { key, pid },
        number,
    })
}

/// The surface of the window `run` that the next word names.
fn parse_surface<'a>(run: &WindowRun, w: &mut impl Iterator<Item = &'a str>) -> Option<u64> {
    run.local_surface(w.next()?.parse().ok()?)
}

pub fn parse_reply(line: &str) -> Option<Reply> {
    let rest = line.strip_prefix(REPLY_PREFIX)?;
    let mut w = rest.split(' ');
    let kind = w.next()?;
    let r = match kind {
        "ready" => Reply::Ready,
        "attached" => Reply::Attached {
            run: parse_run(&mut w)?,
            seq: w.next()?.parse().ok()?,
        },
        "created" => Reply::Created {
            run: parse_run(&mut w)?,
            seq: w.next()?.parse().ok()?,
        },
        "resumed" => Reply::Resumed {
            run: parse_run(&mut w)?,
            component: w.next()?.to_string(),
        },
        "failed" => {
            let key = parse_key(&mut w)?;
            let seq = w.next()?.parse().ok()?;
            let reason = w.collect::<Vec<_>>().join(" ");
            return Some(Reply::Failed { key, seq, reason });
        }
        "broker" => {
            return match w.next()? {
                "connected" => w.next().is_none().then_some(Reply::Broker(Ok(()))),
                "failed" => Some(Reply::Broker(Err(w.collect::<Vec<_>>().join(" ")))),
                _ => None,
            };
        }
        "missing" => Reply::Missing {
            package: w.next()?.to_string(),
            name: w.next()?.to_string(),
            calls: w.next()?.parse().ok()?,
        },
        "drawn" => Reply::Drawn {
            run: parse_run(&mut w)?,
        },
        "alarms" => {
            let rest: Vec<&str> = w.collect();
            return crate::alarms::Next::parse(&rest.join(" ")).map(Reply::Alarms);
        }
        "awake" => Reply::Awake(crate::power::Wake::parse(w.next()?)?),
        "microphone" => Reply::MicrophoneMuted(match w.next()? {
            "muted" => true,
            "open" => false,
            _ => return None,
        }),
        "package-reset" => {
            let package = w.next()?.to_string();
            let dropped = w.collect::<Vec<_>>().join(" ");
            return Some(Reply::PackageReset { package, dropped });
        }
        "package-kept" => Reply::Window(Request::PackageKept {
            package: w.next()?.to_string(),
        }),
        "surface" => {
            let token = w.next()?.parse().ok()?;
            let run = parse_window(&mut w)?;
            let z: i32 = w.next()?.parse().ok()?;
            let translucent = match w.next()? {
                "opaque" => false,
                "translucent" => true,
                _ => return None,
            };
            let rect = parse_frame(&mut w)?;
            (z > 0).then_some(())?;
            Reply::Window(Request::Surface {
                token,
                run,
                z,
                translucent,
                rect,
            })
        }
        "netstats-total" => Reply::Window(Request::NetStats {
            token: w.next()?.parse().ok()?,
        }),
        "proxy-resolve" => Reply::Window(Request::ProxyResolve {
            token: w.next()?.parse().ok()?,
            url: w.next()?.to_string(),
        }),
        "surface-layout" => {
            let run = parse_window(&mut w)?;
            Reply::Window(Request::SurfaceLayout {
                surface: parse_surface(&run, &mut w)?,
                run,
                rect: parse_frame(&mut w)?,
            })
        }
        "caption" => {
            let run = parse_window(&mut w)?;
            let color = match w.next()? {
                "-" => None,
                c if c.len() == 6 => Some(u32::from_str_radix(c, 16).ok()?),
                _ => return None,
            };
            Reply::Window(Request::Caption { run, color })
        }
        "secure" => Reply::Window(Request::Secure {
            run: parse_run(&mut w)?,
            secure: match w.next()? {
                "0" => false,
                "1" => true,
                _ => return None,
            },
        }),
        "keyboard" => Reply::Window(Request::Keyboard {
            run: parse_window(&mut w)?,
            asked: w.next()?.parse().ok()?,
            show: match w.next()? {
                "show" => true,
                "hide" => false,
                _ => return None,
            },
        }),
        "surface-dim" => {
            let run = parse_window(&mut w)?;
            Reply::Window(Request::SurfaceDim {
                surface: parse_surface(&run, &mut w)?,
                run,
                per_mille: w.next()?.parse().ok().filter(|v| *v <= 1000)?,
            })
        }
        "surface-remove" => {
            let run = parse_window(&mut w)?;
            Reply::Window(Request::SurfaceRemove {
                surface: parse_surface(&run, &mut w)?,
                run,
            })
        }
        "child-input" => Reply::Window(Request::ChildInput {
            token: w.next()?.parse().ok()?,
            run: parse_window(&mut w)?,
        }),
        "child-input-bind" => {
            let run = parse_window(&mut w)?;
            let id = w.next()?.parse().ok()?;
            let surface = parse_surface(&run, &mut w)?;
            let rect = parse_frame(&mut w)?;
            let bits = u32::from_str_radix(w.next()?, 16).ok()?;
            Reply::Window(Request::ChildInputBind {
                run,
                id,
                surface,
                rect,
                flags: andruna_compositor::child_input::ChildFlags {
                    touch_modal: bits & 1 != 0,
                    focusable: bits & 2 != 0,
                    watch_outside: bits & 4 != 0,
                },
            })
        }
        "child-input-remove" => Reply::Window(Request::ChildInputRemove {
            run: parse_window(&mut w)?,
            id: w.next()?.parse().ok()?,
        }),
        "child-input-hide" => Reply::Window(Request::ChildInputHide {
            run: parse_window(&mut w)?,
            id: w.next()?.parse().ok()?,
        }),
        "touch-mode" => Reply::Window(Request::TouchMode {
            on: match w.next()? {
                "0" => false,
                "1" => true,
                _ => return None,
            },
        }),
        "input-focus" => Reply::Window(Request::InputFocus {
            run: parse_window(&mut w)?,
            channel: match w.next()? {
                "-" => None,
                token => Some(token.parse().ok()?),
            },
        }),
        "views" => {
            let seq = w.next()?.parse().ok()?;
            let index = w.next()?.parse().ok()?;
            let count = w.next()?.parse().ok()?;
            let b64 = w.next()?;
            Reply::Views {
                seq,
                index,
                count,
                data: if b64 == "-" {
                    None
                } else {
                    Some(unbase64(b64)?)
                },
            }
        }
        "input-channel" => Reply::InputChannel {
            token: w.next()?.parse().ok()?,
            run: parse_window(&mut w)?,
        },
        "activity" => Reply::Activity {
            run: parse_window(&mut w)?,
            spec: parse_activity(&mut w)?,
        },
        "notify" => Reply::Notify(Box::new(crate::notifications::parse_posted(&mut w)?)),
        "shortcuts" => Reply::Shortcuts(Box::new(crate::shortcuts::parse(&mut w)?)),
        "media-session" => {
            let package = w.next()?;
            if !andruna_ipc::is_valid_package_name(package) {
                return None;
            }
            Reply::Media(MediaUpdate::Session {
                package: package.to_string(),
                state: w.next()?.parse().ok()?,
                position_ms: w.next()?.parse().ok()?,
                speed: w.next()?.parse().ok()?,
                duration_ms: w.next()?.parse().ok()?,
                actions: w.next()?.parse().ok()?,
                title: media_text(w.next()?)?,
                artist: media_text(w.next()?)?,
                album: media_text(w.next()?)?,
            })
        }
        "media-art" => {
            let package = w.next()?;
            if !andruna_ipc::is_valid_package_name(package) {
                return None;
            }
            let b64 = w.next()?;
            Reply::Media(MediaUpdate::Art {
                package: package.to_string(),
                png: if b64 == "-" {
                    None
                } else {
                    Some(unbase64(b64)?)
                },
            })
        }
        "media-session-end" => {
            let package = w.next()?;
            if !andruna_ipc::is_valid_package_name(package) {
                return None;
            }
            Reply::Media(MediaUpdate::End {
                package: package.to_string(),
            })
        }
        "unnotify" => {
            let package = w.next()?;
            if !andruna_ipc::is_valid_package_name(package) {
                return None;
            }
            Reply::Unnotify {
                package: package.to_string(),
                id: w.next()?.parse().ok()?,
                tag: unhex_str(w.next()?)?,
            }
        }
        "toast-cancel" => {
            let package = w.next()?;
            if !andruna_ipc::is_valid_package_name(package) {
                return None;
            }
            Reply::ToastCancel {
                package: package.to_string(),
            }
        }
        "toast" => {
            let package = w.next()?;
            if !andruna_ipc::is_valid_package_name(package) {
                return None;
            }
            Reply::Toast {
                package: package.to_string(),
                text: unhex_str(w.next()?)?,
                duration_ms: w.next()?.parse().ok()?,
            }
        }
        "start" => {
            let key = parse_key(&mut w)?;
            let activity = w.next()?;
            let asked = Asked(w.next()?.parse().ok()?);
            if !andruna_ipc::is_valid_activity_name(activity) || w.next().is_some() {
                return None;
            }
            Reply::Start {
                key,
                activity: activity.to_string(),
                asked,
            }
        }
        "link" => Reply::Link {
            seq: w.next()?.parse().ok()?,
            answer: parse_link(&mut w)?,
        },
        "components-changed" => Reply::Window(Request::ComponentsChanged {
            package: w.next()?.to_string(),
        }),
        "start-process" => {
            let key = parse_key(&mut w)?;
            let asked = Asked(w.next()?.parse().ok()?);
            let reason = w.next().filter(|r| BACKGROUND_REASONS.contains(r))?;
            let isolated = match w.next() {
                None => false,
                Some("isolated") => true,
                Some(_) => return None,
            };
            Reply::StartProcess {
                key,
                asked,
                reason: reason.to_string(),
                isolated,
            }
        }
        "focus" | "task-to-back" | "task-empty" => {
            let run = parse_window(&mut w)?;
            Reply::Window(match kind {
                "task-empty" => Request::TaskEmpty { run },
                "focus" => Request::Focus { run },
                _ => Request::TaskToBack { run },
            })
        }
        "open-window" => {
            let run = parse_window(&mut w).filter(|r| !r.is_first())?;
            Reply::Window(Request::OpenWindow { run })
        }
        "task-title" => Reply::Window(Request::TaskTitle {
            run: parse_window(&mut w)?,
            label: Some(unhex_str(w.next()?)?).filter(|l| !l.is_empty()),
            icon: match w.next()? {
                "-" => None,
                b64 => Some(unbase64(b64)?),
            },
        }),
        "kill-process" => {
            let run = parse_run(&mut w)?;
            let reason = w.next().filter(|r| KILL_REASONS.contains(r))?;
            Reply::KillProcess {
                run,
                reason: reason.to_string(),
            }
        }
        "while-in-use" => Reply::WhileInUse {
            run: parse_run(&mut w)?,
            uses: Uses::parse(w.next()?)?,
        },
        "process-state" => Reply::ProcessState {
            run: parse_run(&mut w)?,
            cached: match w.next()? {
                "cached" => true,
                "used" => false,
                _ => return None,
            },
            state: w.next()?.parse().ok()?,
        },
        "configured" => Reply::Configured {
            run: parse_run(&mut w)?,
            component: w.next()?.to_string(),
            relaunch: match w.next()? {
                "relaunch" => true,
                "configuration-changed" => false,
                _ => return None,
            },
            changes: u32::from_str_radix(w.next()?, 16).ok()?,
        },
        _ => return None,
    };
    w.next().is_none().then_some(r)
}

/// The first control line.
pub fn hello_line() -> String {
    format!("andruna-system {CONTROL_VERSION}\n")
}

/// The control line describing the display.
pub fn display_line(width: u32, height: u32, dpi: u32, hz: u32) -> String {
    format!("display {width} {height} {dpi} {hz}\n")
}

/// The control line describing the PC's Bluetooth radio (ADR 0135).
pub fn bluetooth_line(a: Option<&andruna_bluetooth::Adapter>) -> String {
    match a {
        None => "bluetooth absent - -\n".to_string(),
        Some(a) => format!(
            "bluetooth {} {} {}\n",
            if a.on { "on" } else { "off" },
            if a.low_energy { "le" } else { "-" },
            if a.classic { "classic" } else { "-" }
        ),
    }
}

/// The control line describing a package: its granted permissions, the
/// runtime permissions the user denied once (an app should show a
/// rationale before asking again, ADR 0134) and the app ops of special
/// app accesses the user allowed (all files access, ADR 0146); the last
/// two are left out when empty (`-` stands for an empty rationale).
pub fn package_line(
    package: &str,
    uid: u32,
    granted: &[String],
    rationale: &[String],
    ops: &[String],
) -> String {
    let list = |v: &[String]| {
        let v: Vec<&str> = v
            .iter()
            .map(String::as_str)
            .filter(|p| !p.is_empty() && !p.contains([' ', ',', '\n']))
            .collect();
        if v.is_empty() {
            "-".to_string()
        } else {
            v.join(",")
        }
    };
    let perms = list(granted);
    if !ops.is_empty() {
        format!(
            "package {package} {uid} {perms} {} {}\n",
            list(rationale),
            list(ops)
        )
    } else if rationale.is_empty() {
        format!("package {package} {uid} {perms}\n")
    } else {
        format!("package {package} {uid} {perms} {}\n", list(rationale))
    }
}

/// The control line telling the services to forget a package whose data
/// was cleared (`cleared`) or which was uninstalled (`removed`).
pub fn package_reset_line(package: &str, removed: bool) -> String {
    let how = if removed { "removed" } else { "cleared" };
    format!("package-reset {package} {how}\n")
}

/// The control line telling the services that `package`'s APKs were
/// installed or replaced: what was read from the old ones is dropped.
pub fn package_changed_line(package: &str) -> String {
    format!("package-changed {package}\n")
}

/// Andruna's curated installer list (ADR 0174), shipped inside each
/// release; the system server reads it from the `installer-list` line.
pub const INSTALLER_ALLOWLIST: &str = include_str!("../../../installer-allowlist.json");

/// The control line carrying the curated installer list: the JSON text in
/// lowercase hex, so that it fits on one line whatever it holds.
pub fn installer_list_line(json: &str) -> String {
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(json.len() * 2);
    for b in json.as_bytes() {
        let _ = write!(hex, "{b:02x}");
    }
    if hex.is_empty() {
        hex.push('-');
    }
    format!("installer-list {hex}\n")
}

/// The control line with the SHA-256 digests of a package's signing
/// certificates, which the curated list's entries are bound to.
pub fn package_signers_line(package: &str, signers: &[String]) -> String {
    let list = if signers.is_empty() {
        "-".to_owned()
    } else {
        signers.join(",")
    };
    format!("package-signers {package} {list}\n")
}
/// The control line with a package's installer of record (ADR 0211): the
/// app that installed it, `-` for an install by the user.
pub fn package_installer_line(package: &str, installer: Option<&str>) -> String {
    format!("package-installer {package} {}\n", installer.unwrap_or("-"))
}

/// The `package-links` line: which links of the web open `package`.
pub fn package_links_line(package: &str, links: &crate::site_links::Verified) -> String {
    let hosts = if links.hosts.is_empty() {
        "-".to_string()
    } else {
        links.hosts.join(",")
    };
    let on = if links.on { "on" } else { "off" };
    format!(
        "package-links {package} {on} {} {hosts}\n",
        links.installed_ms
    )
}

/// Why the system server may start a process without a window
/// (`start-process`).
pub const BACKGROUND_REASONS: [&str; 4] = ["broadcast", "service", "job", "provider"];

/// Why the system server may end a process (`kill-process`): nobody needs
/// it and it is one too many or was not used for long, the user closed its
/// app and wants closed apps ended (ADR 0291), the PC is short of memory, or its package was enabled or disabled, in whole or in part,
/// without `DONT_KILL_APP`.
pub const KILL_REASONS: [&str; 4] = ["idle", "closed", "memory", "package-changed"];

/// Those of [`KILL_REASONS`] that say nobody needs the process: not true any
/// more of one that sysd gave a window meanwhile.
pub const UNUSED_REASONS: [&str; 2] = ["idle", "closed"];

/// The control line announcing a launch. A background launch (a process
/// for a broadcast, a service, a job or a content provider) has no activity
/// and no window.
pub fn launch_line(
    seq: u64,
    key: &ProcessKey,
    uid: u32,
    activity: Option<&str>,
    background: bool,
    begun: Asked,
) -> String {
    let (package, process) = (&key.package, &key.process);
    let stops = begun.0;
    if background {
        format!("launch {seq} {package} {process} {uid} {stops} - background\n")
    } else {
        let activity = activity.unwrap_or("-");
        format!("launch {seq} {package} {process} {uid} {stops} {activity}\n")
    }
}

/// The control line saying that the running process of `run` has a task
/// window now, for `activity` (`None`: the launcher activity). The
/// window's `window` line comes before it.
pub fn window_opened_line(run: &WindowRun, activity: Option<&str>) -> String {
    format!(
        "window-opened {} {}\n",
        run.words(),
        activity.unwrap_or("-")
    )
}

/// The control line saying that the PC is short of memory (`memory low`)
/// or has enough again (`memory normal`).
pub fn memory_line(low: bool) -> String {
    format!("memory {}\n", if low { "low" } else { "normal" })
}

/// The control line with the system server's part of the limits of app
/// processes.
pub fn process_limits_line(l: &crate::process_limits::ProcessLimits) -> String {
    format!(
        "process-limits {} {} {}\n",
        l.cached, l.cached_per_app, l.cached_memory
    )
}

/// The control line saying whether activities of another process than the
/// main one run in it, in its own window, or in the main one.
pub fn process_windows_line(own: bool) -> String {
    format!("process-windows {}\n", if own { "own" } else { "main" })
}

/// The control line with the private memory of a process that became
/// cached.
pub fn process_memory_line(run: &Run, bytes: u64) -> String {
    format!("process-memory {} {bytes}\n", run.words())
}

/// The control line answering a `start-process` or `start` that sysd
/// refused: the process `key`, which was `asked` for then, does not come.
pub fn start_failed_line(key: &ProcessKey, asked: Asked, reason: &str) -> String {
    let words: Vec<&str> = reason.split_whitespace().collect();
    let reason = if words.is_empty() {
        "-".to_string()
    } else {
        words.join(" ")
    };
    format!(
        "start-failed {} {} {} {reason}\n",
        key.package, key.process, asked.0
    )
}

/// The control line saying that `package` is stopped now, for `cause`, and
/// the number of that stop.
pub fn package_stopped_line(package: &str, number: u64, cause: StopCause) -> String {
    format!("package-stopped {package} {number} {}\n", cause.word())
}

/// The control line with the number of the last stop before the system
/// server started.
pub fn stops_known_line(number: u64) -> String {
    format!("package-stopped - {number} -\n")
}

/// The control line passing the broker channel: the value of the pipe end
/// sysd duplicated into the system server, which opens it as
/// `/dev/andruna-handle/<handle>` (ADR 0089).
pub fn broker_line(handle: u64) -> String {
    format!("broker {handle}\n")
}

/// The control line describing a package's task window.
pub fn window_line(run: &WindowRun, w: &WindowInfo) -> String {
    format!(
        "window {} {} {} {} {} {} {}\n",
        run.words(),
        // 0: no surface.
        run.surface_id(w.surface).unwrap_or(0),
        w.left,
        w.top,
        w.width,
        w.height,
        w.density
    )
}

/// The control line saying a package's task window is gone.
pub fn window_closed_line(run: &WindowRun) -> String {
    format!("window-closed {}\n", run.words())
}

/// The control line saying what the touch keyboard covers of a process's
/// task window.
pub fn keyboard_line(
    run: &WindowRun,
    asked: u32,
    cover: andruna_compositor::touch_keyboard::Cover,
) -> String {
    let state = if cover.visible { "shown" } else { "hidden" };
    format!(
        "keyboard {} {asked} {state} {}\n",
        run.words(),
        cover.bottom
    )
}

/// The control line saying how Windows shows a package's task window.
pub fn window_state_line(run: &WindowRun, state: crate::wm::TaskWindowState) -> String {
    format!("window-state {} {}\n", run.words(), state.word())
}

/// The control line refusing an `open-window`; `reason` is one word.
pub fn window_refused_line(run: &WindowRun, reason: &str) -> String {
    format!("window-refused {} {reason}\n", run.words())
}

/// The control line saying whether the tasks of `package` get windows of
/// their own (ADR 0270).
pub fn task_windows_line(package: &str, several: bool) -> String {
    let how = if several { "several" } else { "one" };
    format!("task-windows {package} {how}\n")
}

/// The control line saying the user closed the task window `run`; `ends`:
/// closed apps end (ADR 0291).
pub fn close_request_line(run: &WindowRun, ends: bool) -> String {
    let then = if ends { "end" } else { "keep" };
    format!("close-request {} {then}\n", run.words())
}

/// The control line saying the user opened `package` while it runs: its
/// start screen, or `activity`.
pub fn start_activity_line(package: &str, activity: Option<&str>, asked: Asked) -> String {
    format!(
        "start-activity {package} {} user {}\n",
        activity.unwrap_or("-"),
        asked.0
    )
}

/// The control line saying the user clicked a notification of `package`;
/// the tag is encoded as in the `notify` line.
pub fn notification_click_line(package: &str, id: i32, tag: &str) -> String {
    format!("notification-click {package} {id} {}\n", hex_word(tag))
}

/// The control line saying the user chose the shortcut `id` of `package`.
pub fn shortcut_open_line(package: &str, id: &str) -> String {
    format!("shortcut-open {package} {}\n", hex_word(id))
}

/// A free-text word of a line: its bytes in hex, `-` when empty.
fn hex_word(s: &str) -> String {
    if s.is_empty() {
        "-".to_string()
    } else {
        crate::cacerts::hex(s.as_bytes())
    }
}

/// A button of a notification the user pressed (ADR 0207).
#[derive(Clone, Copy)]
pub struct ActionPress<'a> {
    pub id: i32,
    pub tag: &'a str,
    /// The action, as [`andruna_ipc::NotificationAction`] names it.
    pub index: u8,
    pub key: u32,
    /// What the user typed for it, or empty. Never logged.
    pub text: &'a str,
}

/// The control line saying the user pressed a button of a notification of
/// `package`; `locked` when the Windows session is.
pub fn notification_action_line(package: &str, p: &ActionPress<'_>, locked: bool) -> String {
    format!(
        "notification-action {package} {} {} {} {:08x} {} {}\n",
        p.id,
        hex_word(p.tag),
        p.index,
        p.key,
        if locked { "locked" } else { "unlocked" },
        hex_word(p.text)
    )
}

/// `left top width height`, a non-empty frame.
fn parse_frame<'a>(
    w: &mut impl Iterator<Item = &'a str>,
) -> Option<andruna_compositor::geom::Rect> {
    let left: i32 = w.next()?.parse().ok()?;
    let top: i32 = w.next()?.parse().ok()?;
    let width: i32 = w.next()?.parse().ok()?;
    let height: i32 = w.next()?.parse().ok()?;
    if width <= 0 || height <= 0 || width > 65536 || height > 65536 {
        return None;
    }
    Some(andruna_compositor::geom::Rect::new(
        left,
        top,
        left.checked_add(width)?,
        top.checked_add(height)?,
    ))
}

/// The answer to a child-input request: the channel's id and the handle
/// value of its app end in the system server, or `-`.
pub fn child_input_line(token: u64, channel: Option<(u64, u64)>) -> String {
    match channel {
        Some((id, h)) => format!("child-input {token} {id} {h}\n"),
        None => format!("child-input {token} -\n"),
    }
}

/// The answer to a traffic counter request (ADR 0155): received bytes and
/// packets, sent bytes and packets, or `-`.
pub fn netstats_line(token: u64, totals: Option<[u64; 4]>) -> String {
    match totals {
        Some([rb, rp, tb, tp]) => format!("netstats-answer {token} {rb} {rp} {tb} {tp}\n"),
        None => format!("netstats-answer {token} -\n"),
    }
}

/// The answer to a surface request: the surface's id, or `-`.
pub fn surface_line(token: u64, surface: Option<u64>) -> String {
    match surface {
        Some(id) => format!("surface {token} {id}\n"),
        None => format!("surface {token} -\n"),
    }
}

/// The answer to an input-channel request: the handle value in the system
/// server.
pub fn input_channel_line(token: u64, handle: Option<u64>) -> String {
    match handle {
        Some(h) => format!("input-channel {token} {h}\n"),
        None => format!("input-channel {token} -\n"),
    }
}

/// The control line describing the monitor a package's task window is on.
pub fn task_display_line(run: &WindowRun, d: &TaskDisplay) -> String {
    format!(
        "task-display {} {} {} {} {:.2}\n",
        run.words(),
        d.width,
        d.height,
        d.dpi,
        d.refresh_hz
    )
}

fn rect(r: &andruna_compositor::geom::Rect) -> String {
    format!("{},{},{},{}", r.left, r.top, r.right, r.bottom)
}

/// The control line carrying a package's task window configuration.
pub fn task_config_line(run: &WindowRun, layout: &WindowLayout, changes: u32) -> String {
    let c = &layout.config;
    format!(
        "task-config {} {changes} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}\n",
        run.words(),
        c.density_dpi,
        c.screen_width_dp,
        c.screen_height_dp,
        c.smallest_screen_width_dp,
        c.orientation,
        c.screen_layout,
        c.ui_mode,
        c.touchscreen,
        c.keyboard,
        c.keyboard_hidden,
        c.hard_keyboard_hidden,
        c.navigation,
        c.navigation_hidden,
        c.font_scale,
        rect(&c.window.bounds),
        rect(&c.window.app_bounds),
        rect(&c.window.max_bounds),
        c.window.windowing_mode,
    )
}

/// What an activity's window attributes did to its task window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ActivityApplied {
    /// The window's configuration with them.
    Now(WindowLayout),
    /// The app process that owns the window applies them; the window's next
    /// configuration is the answer, which the app always sends.
    Later,
    /// The package has no task window.
    NoWindow,
}

/// Applies an activity's window attributes to its process's task window.
pub type ActivityHandler = Box<dyn Fn(&WindowRun, ActivitySpec) -> ActivityApplied + Send + Sync>;

/// Receives the system server's notification events (ADR 0096): sysd
/// publishes them to its event stream, which the manager shows.
pub type NotificationHandler = Box<dyn Fn(crate::notifications::Change) + Send + Sync>;
/// Takes the shortcuts an app shows (ADR 0251).
pub type ShortcutsHandler = Box<dyn Fn(crate::shortcuts::Shown) + Send + Sync>;
/// Takes what the packages' media sessions show (ADR 0133).
pub type MediaHandler = Box<dyn Fn(MediaUpdate) + Send + Sync>;

/// Receives when the first alarms that start Andruna are due (ADR 0234).
pub type AlarmsHandler = Box<dyn Fn(crate::alarms::Next) + Send + Sync>;

/// Receives the system server's text toasts (package, text, duration in
/// ms): shown as Android's toast bubble over the app's window (ADR 0096).
/// Without a text, the package's toast goes at once.
pub type ToastHandler = Box<dyn Fn(&str, Option<String>, u32) + Send + Sync>;

/// Starts an activity (its process, full class name) for the system server:
/// a pending intent of a package whose process is not running (ADR 0104).
pub type StartHandler = Box<dyn Fn(&ProcessKey, &str, Asked) + Send + Sync>;

/// A process the system server wants started for background work
/// (broadcasts, services, jobs), or ended ([`KILL_REASONS`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessRequest {
    Start {
        key: ProcessKey,
        asked: Asked,
        reason: String,
        /// For an isolated service ([`crate::apps::isolated`]).
        isolated: bool,
    },
    Kill {
        run: Run,
        /// Nobody needs it ([`UNUSED_REASONS`]).
        unused: bool,
    },
    /// Nobody needs the process now (`cached`), or somebody does.
    State { run: Run, cached: bool },
    /// What the process may use now of the camera, the microphone and the
    /// location (ADR 0248).
    Uses { run: Run, uses: Uses },
    /// The launch `seq` was refused (`failed`). `attached`: its process
    /// serves the system server already and goes on; else it has nothing to
    /// do.
    Refused {
        key: ProcessKey,
        seq: u64,
        attached: bool,
        reason: String,
    },
}

/// What became of a launch's process ([`SystemServer::wait_attached`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attach {
    /// It attached.
    Attached,
    /// It was refused, it ended, or a newer launch took its place: who saw
    /// that has dealt with it.
    Over,
    /// The system server ended first.
    ServerEnded,
    /// Nothing happened in the time it had.
    TimedOut,
}

/// Starts processes for background work and ends processes (the supervisor).
pub type ProcessHandler = Box<dyn Fn(ProcessRequest) + Send + Sync>;

/// A resumed activity, as the system server reported it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resumed {
    pub component: String,
    pub pid: u32,
    /// When sysd read the reply.
    pub at: Instant,
}

#[derive(Default)]
struct State {
    ready: bool,
    closed: bool,
    /// The sequence number of each process's last launch.
    launched: HashMap<ProcessKey, u64>,
    /// The process of each package that got a window last.
    shown: HashMap<String, ProcessKey>,
    /// The launch of each process's last run that attached, and its id.
    attached: HashMap<ProcessKey, (u64, u32)>,
    resumed: HashMap<ProcessKey, Resumed>,
    failed: HashMap<ProcessKey, String>,
    /// When a window of each process first finished drawing (since its
    /// last launch).
    drawn: HashMap<ProcessKey, Instant>,
    /// Configuration deliveries per process: (relaunch, changes).
    configured: HashMap<ProcessKey, Vec<(bool, u32)>>,
    /// View dumps being received, by request: the parts so far.
    views: HashMap<u64, Vec<Option<Vec<u8>>>>,
    /// The last `package-reset` answer per package.
    reset: HashMap<String, String>,
    /// The packages whose answer to `package-reset` is still to come: calls
    /// counted for them until then are of before it.
    resetting: std::collections::HashSet<String>,
    /// The granted permissions last sent per package.
    granted: HashMap<String, Vec<String>>,
    /// The links asked for: the answer, once it came.
    links: HashMap<u64, Option<crate::links::LinkAnswer>>,
}

impl State {
    /// Whether `run` is the process of its last launch: what an earlier one
    /// still says is not about that launch.
    fn is_last(&self, run: &Run) -> bool {
        let last = self.launched.get(&run.key).map(|seq| (*seq, run.pid));
        let last = last.is_some_and(|l| self.attached.get(&run.key) == Some(&l));
        if !last {
            crate::info!("late_line", process = run.key, pid = run.pid);
        }
        last
    }
}

/// What `package`'s process has in `m`: the main one's first, which has the
/// package's activities.
fn of_package<'a, V>(m: &'a HashMap<ProcessKey, V>, package: &str) -> Option<&'a V> {
    m.iter()
        .filter(|(k, _)| k.package == package)
        .min_by_key(|(k, _)| (k.process.contains(':'), *k))
        .map(|(_, v)| v)
}

/// What `m` has of the process of `package` that got a window last: how a
/// process beside it fared says nothing about that window. With none known
/// so far, as [`of_package`].
fn of_shown<'a, V>(
    shown: &HashMap<String, ProcessKey>,
    m: &'a HashMap<ProcessKey, V>,
    package: &str,
) -> Option<&'a V> {
    match shown.get(package) {
        Some(key) => m.get(key),
        None => of_package(m, package),
    }
}

/// At most this many bytes of control lines wait for the system server
/// to read them; past it, sends fail as with a system server that ended.
const MAX_QUEUED: usize = 16 << 20;

/// sysd's end of the control channel. Lines are queued and written into
/// the pipe by a thread of its own, so that no caller waits for the system
/// server to read: a caller may hold a lock that the system server's
/// progress needs (the supervisor's `starting` while the process is not
/// started yet, or the output thread, whose replies the system server's
/// reader may be writing).
struct Control {
    queue: mpsc::Sender<String>,
    /// Bytes queued and not yet written.
    queued: Arc<AtomicUsize>,
    /// The writer met an error (the system server ended).
    failed: Arc<AtomicBool>,
}

impl Control {
    fn start(mut pipe: File) -> io::Result<Self> {
        let (queue, lines) = mpsc::channel::<String>();
        let queued = Arc::new(AtomicUsize::new(0));
        let failed = Arc::new(AtomicBool::new(false));
        let (q, f) = (queued.clone(), failed.clone());
        std::thread::Builder::new()
            .name("system-server-control".into())
            .spawn(move || {
                // Ends when the queue's sender is gone (the system server
                // ended or this end was dropped) or a write fails.
                for line in lines {
                    let t = Instant::now();
                    let r = pipe.write_all(line.as_bytes()).and_then(|_| pipe.flush());
                    q.fetch_sub(line.len(), Ordering::SeqCst);
                    if t.elapsed() > Duration::from_millis(100) {
                        // The system server reads its control channel
                        // slowly: its reader is busy or blocked.
                        crate::warn!(
                            "control_write_slow",
                            kind = line.split(' ').next().unwrap_or("").trim_end(),
                            ms = t.elapsed().as_millis() as u64
                        );
                    }
                    if r.is_err() {
                        f.store(true, Ordering::SeqCst);
                        return;
                    }
                }
            })?;
        Ok(Self {
            queue,
            queued,
            failed,
        })
    }

    /// Queues `line`; never waits for the system server.
    fn send(&self, line: &str) -> io::Result<()> {
        let ended = || io::Error::new(io::ErrorKind::BrokenPipe, "the system server ended");
        if self.failed.load(Ordering::SeqCst) {
            return Err(ended());
        }
        if self.queued.fetch_add(line.len(), Ordering::SeqCst) + line.len() > MAX_QUEUED {
            self.queued.fetch_sub(line.len(), Ordering::SeqCst);
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "the system server does not read its control channel",
            ));
        }
        self.queue.send(line.to_owned()).map_err(|_| ended())
    }
}

/// sysd's end of one system server process.
pub struct SystemServer {
    control: Mutex<Option<Control>>,
    /// The hardware and the Vulkan features of the last `features` line.
    hardware: crate::features::Hardware,
    vulkan: Mutex<Vec<String>>,
    state: Mutex<State>,
    changed: Condvar,
    /// Missing-function reports go here (package, entries).
    on_missing: crate::apps::MissingSink,
    requests: Mutex<Option<RequestHandler>>,
    /// Activity window attributes go here (the task windows).
    on_activity: Mutex<Option<ActivityHandler>>,
    /// Notifications go here (the event stream).
    on_notification: Mutex<Option<NotificationHandler>>,
    on_shortcuts: Mutex<Option<ShortcutsHandler>>,
    on_media: Mutex<Option<MediaHandler>>,
    on_alarms: Mutex<Option<AlarmsHandler>>,
    /// Text toasts go here (the window manager's toast bubble).
    on_toast: Mutex<Option<ToastHandler>>,
    /// Activity starts go here (the supervisor).
    on_start: Mutex<Option<StartHandler>>,
    /// Background process starts and stops go here (the supervisor).
    on_process: Mutex<Option<ProcessHandler>>,
    /// Keeps the PC awake for the apps' wake locks (ADR 0123).
    awake: crate::power::Awake,
    /// The apps' captures deliver silence while it is set (ADR 0273).
    microphone_muted: Arc<AtomicBool>,
    gate: Arc<LineGate>,
}

/// Holds up the system server's lines, for tests: what comes between a line
/// and its answer is then certain, not a matter of time.
#[derive(Default)]
struct LineGate {
    /// The words of the lines that wait, and whether one does.
    held: Mutex<(Option<String>, bool)>,
    changed: Condvar,
}

impl LineGate {
    fn lock(&self) -> std::sync::MutexGuard<'_, (Option<String>, bool)> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pass(&self, line: &str) {
        let mut g = self.lock();
        while g.0.as_ref().is_some_and(|w| line.contains(w.as_str())) {
            g.1 = true;
            self.changed.notify_all();
            g = self.changed.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Lets the lines go on when it is dropped ([`SystemServer::hold_line`]).
#[doc(hidden)]
pub struct HeldLine(Arc<LineGate>);

impl HeldLine {
    /// Whether a line waits, after `timeout` at most.
    pub fn wait(&self, timeout: Duration) -> bool {
        let g = self.0.lock();
        let waits = self.0.changed.wait_timeout_while(g, timeout, |g| !g.1);
        waits.unwrap_or_else(|e| e.into_inner()).0.1
    }
}

impl Drop for HeldLine {
    fn drop(&mut self) {
        *self.0.lock() = (None, false);
        self.0.changed.notify_all();
    }
}

impl SystemServer {
    /// For tests: the system server's next line with `words` waits, and
    /// what follows it, until the answer is dropped.
    #[doc(hidden)]
    pub fn hold_line(&self, words: &str) -> HeldLine {
        *self.gate.lock() = (Some(words.to_string()), false);
        HeldLine(self.gate.clone())
    }

    pub fn new(control: File, on_missing: crate::apps::MissingSink) -> io::Result<Self> {
        Self::with_image_camera(
            control,
            on_missing,
            None,
            false,
            &*andruna_nfc::system_readers(),
            &*crate::bluetooth::default_radio(),
            &[],
        )
    }

    /// As [`Self::new`]; `system`: sysd's data folder, where it keeps which
    /// cameras focus (ADR 0253); `image_camera`: the user allows an image in place
    /// of a camera (ADR 0175), so the camera features are declared even
    /// without a PC camera; `nfc`: the card readers, one of which declares
    /// NFC (ADR 0230); `bluetooth`: the radio (ADR 0268); `vulkan`: the
    /// features of the graphics driver (ADR 0265).
    pub fn with_image_camera(
        control: File,
        on_missing: crate::apps::MissingSink,
        system: Option<&std::path::Path>,
        image_camera: bool,
        nfc: &dyn andruna_nfc::pcsc::Readers,
        bluetooth: &dyn andruna_bluetooth::classic::Classic,
        vulkan: &[String],
    ) -> io::Result<Self> {
        let hw = crate::features::detect_with(system, image_camera, nfc);
        let s = Self {
            control: Mutex::new(Some(Control::start(control)?)),
            hardware: hw,
            vulkan: Mutex::new(vulkan.to_vec()),
            state: Mutex::default(),
            changed: Condvar::new(),
            on_missing,
            requests: Mutex::new(None),
            on_activity: Mutex::new(None),
            on_notification: Mutex::new(None),
            on_shortcuts: Mutex::new(None),
            on_media: Mutex::new(None),
            on_alarms: Mutex::new(None),
            on_toast: Mutex::new(None),
            on_start: Mutex::new(None),
            on_process: Mutex::new(None),
            awake: crate::power::Awake::start(),
            microphone_muted: Arc::default(),
            gate: Arc::default(),
        };
        s.send(&hello_line())?;
        let (w, h, dpi, hz) = crate::sys::primary_display().unwrap_or((1920, 1080, 96, 60));
        crate::info!("display", width = w, height = h, dpi = dpi, hz = hz);
        s.send(&display_line(w, h, dpi, hz))?;
        let p = crate::power::state();
        crate::info!(
            "power",
            ac = format!("{:?}", p.ac),
            battery = format!("{:?}", p.battery),
            saver = p.saver
        );
        s.send(&crate::power::line(&p))?;
        s.send(&crate::proxy::line(&crate::proxy::current()))?;
        let bt = bluetooth.adapter().ok().flatten();
        crate::info!("bluetooth", state = bluetooth_line(bt.as_ref()).trim_end());
        s.send(&bluetooth_line(bt.as_ref()))?;
        crate::info!(
            "features",
            list = crate::features::line(&hw, vulkan).trim_end()
        );
        s.send(&crate::features::line(&hw, vulkan))?;
        Ok(s)
    }

    /// The Vulkan features of the apps that start from now on (the user's
    /// choice, [`crate::vulkan::for_apps`]); sent when they changed.
    pub fn vulkan_now(&self, vulkan: &[String]) {
        let mut last = self.vulkan.lock().unwrap_or_else(|e| e.into_inner());
        if *last == vulkan {
            return;
        }
        crate::info!("vulkan_for_apps", features = vulkan.join(","));
        if self
            .send(&crate::features::line(&self.hardware, vulkan))
            .is_ok()
        {
            *last = vulkan.to_vec();
        }
    }

    /// Whether an app muted the microphone, now and later.
    pub fn microphone_muted(&self) -> Arc<AtomicBool> {
        self.microphone_muted.clone()
    }

    /// Queues a control line (see [`Control`]): never waits for the system
    /// server to read it.
    fn send(&self, line: &str) -> io::Result<()> {
        let mut g = self.control.lock().unwrap_or_else(|e| e.into_inner());
        let c = g
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "the system server ended"))?;
        let r = c.send(line);
        if r.as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
        {
            *g = None;
        }
        r
    }

    /// The view hierarchy of `package`'s windows (ViewDebug's DUMP), for
    /// the app sweep's scripts of a test instance.
    pub fn dump_views(&self, package: &str, timeout: Duration) -> Result<Vec<u8>, String> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.send(&format!("dump-views {seq} {package}\n"))
            .map_err(|e| e.to_string())?;
        let end = Instant::now() + timeout;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(parts) = s.views.get(&seq)
                && !parts.is_empty()
                && parts.iter().all(Option::is_some)
            {
                let parts = s.views.remove(&seq).unwrap_or_default();
                let all: Vec<u8> = parts.into_iter().flatten().flatten().collect();
                if all.is_empty() {
                    return Err(format!("{package} has no window"));
                }
                return Ok(all);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                s.views.remove(&seq);
                return Err("the system server did not answer".into());
            }
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Gives a checked link ([`crate::links::check_uri`]) to the activity
    /// of one of `packages` that takes it, and says what became of it.
    pub fn open_link(
        &self,
        packages: &[String],
        uri: &str,
        timeout: Duration,
    ) -> Result<crate::links::LinkAnswer, String> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let lock = || self.state.lock().unwrap_or_else(|e| e.into_inner());
        lock().links.insert(seq, None);
        let sent = self.send(&format!("open-link {seq} {} {uri}\n", packages.join(",")));
        let end = Instant::now() + timeout;
        let mut s = lock();
        if let Err(e) = sent {
            s.links.remove(&seq);
            return Err(e.to_string());
        }
        loop {
            if s.links.get(&seq).is_some_and(Option::is_some)
                && let Some(Some(answer)) = s.links.remove(&seq)
            {
                return Ok(answer);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || s.closed {
                s.links.remove(&seq);
                return Err("the system server did not answer".into());
            }
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Who handles the system server's requests (without one, they are
    /// answered as failed).
    pub fn set_request_handler(&self, h: Option<RequestHandler>) {
        *self.requests.lock().unwrap_or_else(|e| e.into_inner()) = h;
    }

    /// Handles one line of the system server's standard output.
    pub fn on_line(&self, line: &str) {
        self.gate.pass(line);
        let Some(r) = parse_reply(line) else {
            return;
        };
        if let Reply::Window(Request::NetStats { token }) = r {
            // A quick read of Windows' counters: answered here.
            let _ = self.netstats_reply(token, crate::sys::network_totals());
            return;
        }
        if let Reply::Window(req) = r {
            let h = self
                .requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            match (h, req) {
                (Some(h), req) => h(req),
                (None, Request::Surface { token, .. }) => {
                    let _ = self.surface_reply(token, None);
                }
                (None, Request::ChildInput { token, .. }) => {
                    let _ = self.child_input_reply(token, None);
                }
                (None, Request::ProxyResolve { token, .. }) => {
                    let _ = self.proxy_reply(token, "DIRECT");
                }
                (None, _) => {}
            }
            return;
        }
        if let Reply::InputChannel { token, run } = r {
            let h = self
                .requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            match h {
                Some(h) => h(Request::InputChannel { token, run }),
                None => {
                    let _ = self.input_channel_reply(token, None);
                }
            }
            return;
        }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match r {
            Reply::InputChannel { .. } | Reply::Window(_) => unreachable!("handled above"),
            Reply::Awake(w) => self.awake.set(w),
            Reply::MicrophoneMuted(muted) => {
                crate::info!("microphone_muted", muted = muted);
                self.microphone_muted.store(muted, Ordering::SeqCst);
            }
            Reply::Alarms(next) => {
                drop(s);
                if let Some(h) = self
                    .on_alarms
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                {
                    h(next);
                }
            }
            Reply::Views {
                seq,
                index,
                count,
                data,
            } => {
                let parts = s.views.entry(seq).or_default();
                if parts.len() < count as usize {
                    parts.resize(count as usize, None);
                }
                if let Some(p) = parts.get_mut(index as usize) {
                    *p = Some(data.unwrap_or_default());
                }
            }
            Reply::Link { seq, answer } => {
                // Without an entry nobody waits any more: it came too late.
                if let Some(a) = s.links.get_mut(&seq) {
                    *a = Some(answer);
                }
            }
            Reply::Drawn { run } => {
                if s.is_last(&run)
                    && let std::collections::hash_map::Entry::Vacant(e) = s.drawn.entry(run.key)
                {
                    crate::info!("window_drawn", package = e.key().package);
                    e.insert(Instant::now());
                }
            }
            Reply::Ready => {
                crate::info!("system_server_ready");
                s.ready = true;
            }
            Reply::Attached { run, seq } => {
                crate::info!(
                    "app_attached",
                    package = run.key.package,
                    pid = run.pid,
                    seq = seq
                );
                if s.launched.get(&run.key) == Some(&seq) {
                    s.attached.insert(run.key, (seq, run.pid));
                }
            }
            Reply::Created { run, seq } => {
                crate::info!(
                    "application_created",
                    package = run.key.package,
                    pid = run.pid,
                    seq = seq
                );
            }
            Reply::Resumed { run, component } => {
                crate::info!(
                    "activity_resumed",
                    package = run.key.package,
                    component = component,
                    pid = run.pid
                );
                if s.is_last(&run) {
                    s.failed.remove(&run.key);
                    let resumed = Resumed {
                        component,
                        pid: run.pid,
                        at: Instant::now(),
                    };
                    s.resumed.insert(run.key, resumed);
                }
            }
            Reply::Failed { key, seq, reason } => {
                crate::warn!(
                    "launch_failed",
                    package = key.package,
                    reason = reason,
                    seq = seq
                );
                // Not for a process no launch was for (`failed android`),
                // and not for a launch that a newer one followed.
                if s.launched.get(&key) == Some(&seq) {
                    let attached = s.attached.get(&key).is_some_and(|a| a.0 == seq);
                    s.failed.insert(key.clone(), reason.clone());
                    drop(s);
                    self.changed.notify_all();
                    self.process_request(ProcessRequest::Refused {
                        key,
                        seq,
                        attached,
                        reason,
                    });
                    return;
                }
            }
            Reply::Media(m) => {
                drop(s);
                if let Some(h) = self
                    .on_media
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                {
                    h(m);
                }
            }
            Reply::Notify(n) => {
                drop(s);
                self.notification(crate::notifications::Change::Posted(n));
                return;
            }
            Reply::Shortcuts(shown) => {
                drop(s);
                if let Some(h) = self
                    .on_shortcuts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                {
                    h(*shown);
                }
                return;
            }
            Reply::Unnotify { package, id, tag } => {
                drop(s);
                self.notification(crate::notifications::Change::Removed { package, id, tag });
                return;
            }
            Reply::Toast {
                package,
                text,
                duration_ms,
            } => {
                drop(s);
                crate::info!("toast", package = package, duration_ms = duration_ms);
                self.toast(&package, Some(text), duration_ms);
                return;
            }
            Reply::ToastCancel { package } => {
                drop(s);
                crate::info!("toast_cancelled", package = package);
                self.toast(&package, None, 0);
                return;
            }
            Reply::Start {
                key,
                activity,
                asked,
            } => {
                drop(s);
                crate::info!(
                    "pending_intent_start",
                    package = key.package,
                    activity = activity
                );
                if let Some(h) = self
                    .on_start
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                {
                    h(&key, &activity, asked);
                }
                return;
            }
            Reply::StartProcess {
                key,
                asked,
                reason,
                isolated,
            } => {
                drop(s);
                crate::info!(
                    "background_start",
                    package = key.package,
                    reason = reason,
                    process = key
                );
                self.process_request(ProcessRequest::Start {
                    key,
                    asked,
                    reason,
                    isolated,
                });
                return;
            }
            Reply::KillProcess { run, reason } => {
                drop(s);
                crate::info!(
                    "kill_process",
                    package = run.key.package,
                    pid = run.pid,
                    reason = reason
                );
                self.process_request(ProcessRequest::Kill {
                    unused: UNUSED_REASONS.contains(&reason.as_str()),
                    run,
                });
                return;
            }
            Reply::ProcessState { run, cached, state } => {
                drop(s);
                crate::info!(
                    "process_state",
                    package = run.key.package,
                    pid = run.pid,
                    cached = cached,
                    state = state
                );
                self.process_request(ProcessRequest::State { run, cached });
                return;
            }
            Reply::WhileInUse { run, uses } => {
                drop(s);
                crate::info!(
                    "while_in_use",
                    package = run.key.package,
                    pid = run.pid,
                    location = uses.location,
                    camera = uses.camera,
                    microphone = uses.microphone
                );
                self.process_request(ProcessRequest::Uses { run, uses });
                return;
            }
            Reply::PackageReset { package, dropped } => {
                crate::info!("package_reset", package = package, dropped = dropped);
                s.resetting.remove(&package);
                s.reset.insert(package, dropped);
            }
            Reply::Broker(Ok(())) => crate::info!("broker_connected"),
            Reply::Broker(Err(reason)) => crate::warn!("broker_failed", reason = reason),
            Reply::Missing {
                package,
                name,
                calls,
            } => {
                // With the lock held: what is taken here is counted before
                // `reset_package` returns, and is deleted with the rest.
                if !s.resetting.contains(&package) {
                    (self.on_missing)(&package, &[(name, calls)]);
                }
                return;
            }
            Reply::Configured {
                run,
                component,
                relaunch,
                changes,
            } => {
                crate::info!(
                    "activity_configured",
                    package = run.key.package,
                    component = component,
                    relaunch = relaunch,
                    changes = format!("{changes:#x}")
                );
                if s.is_last(&run) {
                    let seen = s.configured.entry(run.key).or_default();
                    seen.push((relaunch, changes));
                }
            }
            Reply::Activity { run, spec } => {
                drop(s);
                crate::info!(
                    "activity_window",
                    package = run.key.package,
                    resizeable = spec.resizeable,
                    target_sdk = spec.target_sdk
                );
                let applied = self
                    .on_activity
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map_or(ActivityApplied::NoWindow, |h| h(&run, spec));
                // Always answered, so the system server does not wait for
                // a configuration that will not come; without a task window
                // it launches with the display's configuration.
                let line = match applied {
                    ActivityApplied::Now(l) => task_config_line(&run, &l, 0),
                    ActivityApplied::Later => return,
                    ActivityApplied::NoWindow => format!("task-config {} none\n", run.words()),
                };
                let _ = self.send(&line);
                return;
            }
        }
        self.changed.notify_all();
    }

    /// Tells the system server how an app's process ended, for its exit
    /// record.
    pub fn process_exit(&self, r: &crate::apps::ExitReport) -> io::Result<()> {
        self.send(&crate::exits::process_exit_line(r))
    }

    /// Tells the system server that the process `key` it `asked` for then
    /// does not come.
    pub fn start_failed(&self, key: &ProcessKey, asked: Asked, reason: &str) -> io::Result<()> {
        self.send(&start_failed_line(key, asked, reason))
    }

    /// Tells the system server that `package` is stopped now.
    pub fn package_stopped(&self, package: &str, number: u64, cause: StopCause) -> io::Result<()> {
        self.send(&package_stopped_line(package, number, cause))
    }

    /// Tells the system server the number of the last stop before it.
    pub fn stops_known(&self, number: u64) -> io::Result<()> {
        self.send(&stops_known_line(number))
    }

    /// The app process of launch `seq` ended. If that launch still waits
    /// for its activity it fails with `reason` instead of waiting for a
    /// resume that cannot come. The end of an earlier process says nothing
    /// about a launch made since.
    pub fn app_ended(&self, key: &ProcessKey, seq: u64, reason: &str) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.launched.get(key) == Some(&seq)
            && !s.resumed.contains_key(key)
            && !s.failed.contains_key(key)
        {
            let reason = format!("the app's process ended: {reason}");
            s.failed.insert(key.clone(), reason);
        }
        drop(s);
        self.changed.notify_all();
    }

    /// Waits until the process of `key`'s launch `seq` attached or cannot
    /// any more, at most `limit`. Time the PC sleeps does not count.
    pub fn wait_attached(&self, key: &ProcessKey, seq: u64, limit: Duration) -> Attach {
        const SLICE: Duration = Duration::from_secs(1);
        let mut left = limit;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if s.attached.get(key).is_some_and(|a| a.0 == seq) {
                return Attach::Attached;
            }
            if s.launched.get(key) != Some(&seq) || s.failed.contains_key(key) {
                return Attach::Over;
            }
            if s.closed {
                return Attach::ServerEnded;
            }
            if left.is_zero() {
                return Attach::TimedOut;
            }
            let slice = left.min(SLICE);
            let t = Instant::now();
            s = self
                .changed
                .wait_timeout(s, slice)
                .unwrap_or_else(|e| e.into_inner())
                .0;
            left -= t.elapsed().min(slice);
        }
    }

    /// The process ended: nothing more will arrive.
    pub fn closed(&self) {
        *self.control.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        self.changed.notify_all();
    }

    pub fn is_ready(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).ready
    }

    /// Waits for `ready`; false on timeout or when the process ended.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !s.ready && !s.closed {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        s.ready
    }

    /// Where activity window attributes go (the task windows).
    pub fn set_activity_handler(&self, h: ActivityHandler) {
        *self.on_activity.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }

    /// Where the system server's activity starts go.
    pub fn set_start_handler(&self, h: StartHandler) {
        *self.on_start.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }

    /// Where the system server's background process starts and stops go.
    pub fn set_process_handler(&self, h: ProcessHandler) {
        *self.on_process.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }

    fn process_request(&self, r: ProcessRequest) {
        if let Some(h) = self
            .on_process
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            h(r);
        }
    }

    /// Where the system server's text toasts go.
    pub fn set_toast_handler(&self, h: ToastHandler) {
        *self.on_toast.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }

    /// Where the packages' media sessions go (Windows' media controls).
    pub fn set_alarms_handler(&self, h: AlarmsHandler) {
        *self.on_alarms.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }

    /// Where the shortcuts of apps go (their jump lists).
    pub fn set_shortcuts_handler(&self, h: ShortcutsHandler) {
        *self.on_shortcuts.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }

    pub fn set_media_handler(&self, h: MediaHandler) {
        *self.on_media.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }

    /// A Windows media button for `package`'s shown session, as the
    /// Android key code (`KEYCODE_MEDIA_PLAY` and the like).
    pub fn media_button(&self, package: &str, key_code: i32) -> io::Result<()> {
        if !andruna_ipc::is_valid_package_name(package) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "package name"));
        }
        self.send(&format!("media-button {package} {key_code}\n"))
    }

    /// Where the system server's notifications go.
    pub fn set_notification_handler(&self, h: NotificationHandler) {
        *self
            .on_notification
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(h);
    }

    fn toast(&self, package: &str, text: Option<String>, duration_ms: u32) {
        if let Some(h) = self
            .on_toast
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            h(package, text, duration_ms);
        }
    }

    /// Shows or removes a notification through the system server's
    /// presenter: the app's own, and those sysd shows for it (its
    /// downloads, ADR 0220).
    pub(crate) fn notification(&self, change: crate::notifications::Change) {
        if let Some(h) = self
            .on_notification
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            h(change);
        }
    }

    /// Tells the system server about a change of a package's task window.
    pub fn task_changed(&self, run: &WindowRun, change: &TaskChange) -> io::Result<()> {
        match change {
            TaskChange::Configuration { layout, changes } => {
                self.send(&task_config_line(run, layout, *changes))
            }
            TaskChange::Display(d) => self.send(&task_display_line(run, d)),
            TaskChange::State(s) => self.send(&window_state_line(run, *s)),
            TaskChange::Input => self.send(&format!("window-input {}\n", run.words())),
        }
    }

    /// The user closed the task window of `run`: its activities are to be
    /// destroyed; answered with `task-empty`. `ends`: when it was the app's
    /// last one, the app ends once nobody needs it (ADR 0291).
    pub fn close_request(&self, run: &WindowRun, ends: bool) -> io::Result<()> {
        self.send(&close_request_line(run, ends))
    }

    /// The user opened `package`, which runs: its start screen, or
    /// `activity`. When it has no window any more, the system server asks
    /// for one, unless the package was stopped since they `asked`.
    pub fn open_activity(
        &self,
        package: &str,
        activity: Option<&str>,
        asked: Asked,
    ) -> io::Result<()> {
        self.send(&start_activity_line(package, activity, asked))
    }

    /// The user clicked the notification `id` with `tag` of `package`.
    pub fn notification_clicked(&self, package: &str, id: i32, tag: &str) -> io::Result<()> {
        self.send(&notification_click_line(package, id, tag))
    }

    /// The user chose the shortcut `id` of `package` in its jump list.
    pub fn open_shortcut(&self, package: &str, id: &str) -> io::Result<()> {
        self.send(&shortcut_open_line(package, id))
    }

    /// The user pressed a button of a notification of `package`.
    pub fn notification_action(
        &self,
        package: &str,
        press: &ActionPress<'_>,
        locked: bool,
    ) -> io::Result<()> {
        self.send(&notification_action_line(package, press, locked))
    }

    /// Describes a package (its uid, granted permissions, the permissions
    /// to show a rationale for and the special app accesses allowed).
    pub fn announce(
        &self,
        package: &str,
        uid: u32,
        granted: &[String],
        rationale: &[String],
        ops: &[String],
    ) -> io::Result<()> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .granted
            .insert(package.to_string(), granted.to_vec());
        self.send(&package_line(package, uid, granted, rationale, ops))
    }

    /// Whether the system server was told other granted permissions of
    /// `package` than `granted`; false for a package it does not know.
    pub fn grants_changed(&self, package: &str, granted: &[String]) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .granted
            .get(package)
            .is_some_and(|told| told != granted)
    }

    /// Sends the curated installer list (ADR 0174).
    pub fn send_installer_list(&self) -> io::Result<()> {
        self.send(&installer_list_line(INSTALLER_ALLOWLIST))
    }

    /// Gives the system server the user's installer choice (ADR 0174).
    pub fn set_installer_source(&self, package: &str, choice: u8) -> io::Result<()> {
        let line = crate::installer_source::installer_source_line(package, choice);
        self.send(&line)
    }

    /// Tells the system server the digests of `package`'s signing
    /// certificates (ADR 0174).
    pub fn announce_signers(&self, package: &str, signers: &[String]) -> io::Result<()> {
        self.send(&package_signers_line(package, signers))
    }
    /// Tells the system server who installed `package` (ADR 0211).
    pub fn announce_installer(&self, package: &str, installer: Option<&str>) -> io::Result<()> {
        self.send(&package_installer_line(package, installer))
    }

    /// Tells the system server which links of the web open `package`.
    pub fn announce_links(
        &self,
        package: &str,
        links: &crate::site_links::Verified,
    ) -> io::Result<()> {
        self.send(&package_links_line(package, links))
    }

    /// Tells the system server which network and proxy `package` has.
    pub fn announce_network(
        &self,
        package: &str,
        network: crate::app_network::Network,
        proxy: crate::app_network::Shown,
    ) -> io::Result<()> {
        self.send(&crate::app_network::line(package, network, proxy))
    }

    /// Tells the services to forget `package`: its data was cleared, or it
    /// was removed (`removed`).
    pub fn reset_package(&self, package: &str, removed: bool) -> io::Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.reset.remove(package);
        s.resetting.insert(package.to_string());
        if removed {
            s.granted.remove(package);
        }
        drop(s);
        self.send(&package_reset_line(package, removed))
    }

    /// Every installed package was announced: the services take up what
    /// they kept for the packages that are still there.
    pub fn packages_known(&self) -> io::Result<()> {
        self.send("packages-known\n")
    }

    /// Tells the services that `package` was installed or updated.
    pub fn package_changed(&self, package: &str) -> io::Result<()> {
        self.send(&package_changed_line(package))
    }

    /// Waits for the system server's answer to [`Self::reset_package`]:
    /// what it dropped, as `kind=count` words.
    pub fn wait_package_reset(&self, package: &str, timeout: Duration) -> Option<String> {
        let end = Instant::now() + timeout;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(d) = s.reset.get(package) {
                return Some(d.clone());
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || s.closed {
                return None;
            }
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Names the broker channel's end in the system server's process.
    pub fn give_broker(&self, handle: u64) -> io::Result<()> {
        self.send(&broker_line(handle))
    }

    /// Announces a launch; the app's process starts after this. A
    /// background launch starts no activity.
    pub fn launch(
        &self,
        seq: u64,
        key: &ProcessKey,
        uid: u32,
        activity: Option<&str>,
        background: bool,
        begun: Asked,
    ) -> io::Result<()> {
        self.begin_launch(key, Some(seq), !background);
        self.send(&launch_line(seq, key, uid, activity, background, begun))
    }

    /// What the last launch of `key` came to is of no use any more.
    /// `seq` is the new process's launch; without one the process of the
    /// last launch goes on, and its end still fails what waits for it
    /// ([`Self::app_ended`]).
    fn begin_launch(&self, key: &ProcessKey, seq: Option<u64>, window: bool) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if window {
            s.shown.insert(key.package.clone(), key.clone());
        }
        if let Some(seq) = seq {
            s.launched.insert(key.clone(), seq);
        }
        s.resumed.remove(key);
        s.failed.remove(key);
        s.drawn.remove(key);
    }

    /// Has `activity` launched in the running process of `run`, which has a window now ([`window_opened_line`]).
    pub fn window_opened(&self, run: &WindowRun, activity: Option<&str>) -> io::Result<()> {
        if run.is_first() {
            self.begin_launch(&run.key, None, true);
        }
        self.send(&window_opened_line(run, activity))
    }

    /// The further window `run` does not come (`open-window`).
    pub fn window_refused(&self, run: &WindowRun, reason: &str) -> io::Result<()> {
        self.send(&window_refused_line(run, reason))
    }

    /// Whether `package`'s tasks get windows of their own.
    pub fn task_windows(&self, package: &str, several: bool) -> io::Result<()> {
        self.send(&task_windows_line(package, several))
    }

    /// Tells the activity manager whether the PC is short of memory.
    pub fn memory(&self, low: bool) -> io::Result<()> {
        self.send(&memory_line(low))
    }

    /// Tells the activity manager whether every process shows its activities
    /// in a window of its own (ADR 0262).
    pub fn process_windows(&self, own: bool) -> io::Result<()> {
        self.send(&process_windows_line(own))
    }

    /// Tells the activity manager how many processes may be kept.
    pub fn process_limits(&self, l: &crate::process_limits::ProcessLimits) -> io::Result<()> {
        self.send(&process_limits_line(l))
    }

    /// Tells the activity manager what memory a cached process has.
    pub fn process_memory(&self, run: &Run, bytes: u64) -> io::Result<()> {
        self.send(&process_memory_line(run, bytes))
    }

    /// Tells the window service about the package's task window (after
    /// its surface was handed to the app, and after each change).
    pub fn window(&self, run: &WindowRun, w: &WindowInfo) -> io::Result<()> {
        self.send(&window_line(run, w))
    }

    /// Tells the window service that the package's task window is gone.
    pub fn window_closed(&self, run: &WindowRun) -> io::Result<()> {
        self.send(&window_closed_line(run))
    }

    /// Tells the window service of the touch keyboard at a process's task
    /// window (ADR 0271).
    pub fn keyboard(
        &self,
        run: &WindowRun,
        asked: u32,
        cover: andruna_compositor::touch_keyboard::Cover,
    ) -> io::Result<()> {
        self.send(&keyboard_line(run, asked, cover))
    }

    /// Answers a child-input request (ADR 0108).
    pub fn child_input_reply(&self, token: u64, channel: Option<(u64, u64)>) -> io::Result<()> {
        self.send(&child_input_line(token, channel))
    }

    /// Answers a traffic counter request (ADR 0155):
    /// `netstats-answer <token> <rx bytes> <rx packets> <tx bytes> <tx packets>`,
    /// or `netstats-answer <token> -` without counters.
    pub fn netstats_reply(&self, token: u64, totals: Option<[u64; 4]>) -> io::Result<()> {
        self.send(&netstats_line(token, totals))
    }

    /// Answers a PAC request (ADR 0148): `proxy-answer <token> <answer>`.
    pub fn proxy_reply(&self, token: u64, answer: &str) -> io::Result<()> {
        self.send(&format!(
            "proxy-answer {token} {}\n",
            answer.replace('\n', " ")
        ))
    }

    /// Tells the system server what changed in the PC's network (ADR 0188).
    pub fn network_changed(&self, change: crate::network::Change) -> io::Result<()> {
        use crate::network::Change;
        match change {
            Change::Wifi(wifi) => {
                crate::info!("wifi", link = format!("{:?}", wifi.link).to_lowercase());
                self.send(&crate::wifi::line(wifi))
            }
            Change::Networks(networks) => self.send(&crate::network::line(networks)),
            Change::Others(networks) => self.send(&crate::network::others_line(networks)),
            Change::App(app) => self.send(&crate::network::app_line(app)),
            Change::Settled(_) => Ok(()),
        }
    }

    /// Tells the system server the Wi-Fi adapter's state and the networks
    /// as they are now.
    pub fn network_now(
        &self,
        wifi: &crate::wifi::WifiState,
        networks: &[crate::network::Network],
        others: &[crate::network::Network],
    ) -> io::Result<()> {
        use crate::network::Change;
        self.network_changed(Change::Wifi(wifi))?;
        self.network_changed(Change::Others(others))?;
        self.network_changed(Change::Networks(networks))
    }

    /// Tells the system server the user's languages (ADR 0139): the same
    /// list again changes nothing.
    pub fn locales_changed(&self, tags: &[String]) -> io::Result<()> {
        self.send(&crate::locales::line(tags))
    }

    /// Tells the system server whether Windows' clock has 24 hours (ADR 0139).
    pub fn clock_changed(&self, clock: Option<bool>) -> io::Result<()> {
        self.send(&crate::locales::clock_line(clock))
    }

    /// Tells the system server whether Windows sets its clock and time zone
    /// by itself (ADR 0203).
    pub fn auto_time_changed(&self, a: crate::auto_time::AutoTime) -> io::Result<()> {
        self.send(&crate::auto_time::line(a))
    }

    /// Tells the system server Windows' proxy settings changed (ADR 0148).
    pub fn proxy_changed(&self, s: &crate::proxy::Settings) -> io::Result<()> {
        self.send(&crate::proxy::line(s))
    }

    /// Answers a surface request (ADR 0108).
    pub fn surface_reply(&self, token: u64, surface: Option<u64>) -> io::Result<()> {
        self.send(&surface_line(token, surface))
    }

    /// Answers an input-channel request.
    pub fn input_channel_reply(&self, token: u64, handle: Option<u64>) -> io::Result<()> {
        self.send(&input_channel_line(token, handle))
    }

    /// Waits until a window of `package` finished drawing since its last
    /// launch; `None` on timeout or when the system server ended.
    pub fn wait_drawn(&self, package: &str, timeout: Duration) -> Option<Instant> {
        let end = Instant::now() + timeout;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(t) = of_shown(&s.shown, &s.drawn, package) {
                return Some(*t);
            }
            if s.closed {
                return None;
            }
            let left = end.checked_duration_since(Instant::now())?;
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Waits until the system server delivered more than `seen` window
    /// configurations to activities of `package`; returns them all
    /// (relaunch, changes), oldest first.
    pub fn wait_configured(
        &self,
        package: &str,
        seen: usize,
        timeout: Duration,
    ) -> Result<Vec<(bool, u32)>, String> {
        let end = Instant::now() + timeout;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(v) = of_shown(&s.shown, &s.configured, package)
                && v.len() > seen
            {
                return Ok(v.clone());
            }
            if s.closed {
                return Err("the system server ended".into());
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("no configuration reached {package} in {timeout:?}"));
            }
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Waits until an activity of `package` resumed (since its last
    /// launch), the launch failed, or `timeout`.
    pub fn wait_resumed(&self, package: &str, timeout: Duration) -> Result<Resumed, String> {
        let end = Instant::now() + timeout;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(r) = of_shown(&s.shown, &s.resumed, package) {
                return Ok(r.clone());
            }
            if let Some(f) = of_shown(&s.shown, &s.failed, package) {
                return Err(format!("the launch of {package} failed: {f}"));
            }
            if s.closed {
                return Err("the system server ended".into());
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("no activity of {package} resumed in {timeout:?}"));
            }
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines the system server gets at its start: andruna-system,
    /// display, power, proxy, bluetooth, features.
    const START_LINES: usize = 6;
    use std::sync::Arc;

    /// The main process of `package`, which has its name.
    fn key(package: &str) -> ProcessKey {
        ProcessKey::new(package, package)
    }

    /// The first window of [`run`].
    fn win(package: &str, pid: u32) -> WindowRun {
        WindowRun::first(run(package, pid))
    }

    fn run(package: &str, pid: u32) -> Run {
        Run::new(package, package, pid)
    }

    /// Nothing the user plays, writes or sees gets into the log, in plain
    /// text or as the reply encodes it.
    #[test]
    fn the_log_has_nothing_of_what_a_reply_shows() {
        let p = "com.example.app";
        let (title, artist, album) = ("VGhlIFNvbmc=", "VGhlIEJhbmQ=", "VGhlIEFsYnVt");
        let (id, label) = ("6368617432", "44616e61");
        let png = "iVBORw0KGgo=";
        let lines = [
            (
                format!("media-session {p} 3 1500 1.0 61000 823 {title} {artist} {album}"),
                Some(format!(
                    "media-session {p} state=3 title=12 artist=12 album=12 (sizes)"
                )),
            ),
            (
                format!("media-session {p} 2 0 0.0 0 4 - - -"),
                Some(format!(
                    "media-session {p} state=2 title=0 artist=0 album=0 (sizes)"
                )),
            ),
            (
                format!("media-art {p} {png}"),
                Some(format!("media-art {p} art=12 (size)")),
            ),
            (
                format!("media-art {p} -"),
                Some(format!("media-art {p} art=0 (size)")),
            ),
            (
                format!("shortcuts {p} {id}:{label}:- {id}:{label}:{png}"),
                Some(format!("shortcuts {p} shortcuts=2 (count)")),
            ),
            (
                format!("shortcuts {p}"),
                Some(format!("shortcuts {p} shortcuts=0 (count)")),
            ),
            (
                format!("task-title {p} {p} 42 {label} {png}"),
                Some(format!("task-title {p} {p} 42 label=8 icon=12 (sizes)")),
            ),
            // Not as it should be, and of a kind this does not know.
            (
                format!("task-title {label} {png}"),
                Some("task-title (32 bytes)".into()),
            ),
            (
                format!("media-art {label}"),
                Some("media-art ? art=0 (size)".into()),
            ),
            (format!("{label} {png}"), Some("? (21 bytes)".into())),
            (format!("toast {p} {label} 2000"), None),
            (format!("notify {p} {label}"), None),
            (format!("unnotify {p} 1 {label}"), None),
            (format!("proxy-resolve 1 {label}"), None),
            (format!("views 1 0 1 {png}"), None),
        ];
        for (reply, want) in lines {
            let got = logged_line(&format!("{REPLY_PREFIX}{reply}")).map(|l| l.into_owned());
            assert_eq!(got, want.map(|w| format!("{REPLY_PREFIX}{w}")), "{reply}");
            for secret in [title, artist, album, id, label, png] {
                assert!(!got.as_deref().unwrap_or("").contains(secret), "{got:?}");
            }
        }
        for whole in ["@andruna ready", "I/Zygote: a line of the server's log", ""] {
            assert_eq!(logged_line(whole).as_deref(), Some(whole));
        }
    }

    /// A reply added to the protocol says what the log may have of it.
    #[test]
    fn every_documented_reply_has_a_form_for_the_log() {
        let kinds: std::collections::BTreeSet<&str> = include_str!("framework.rs")
            .lines()
            .filter_map(|l| l.strip_prefix("//! @andruna "))
            .filter_map(|l| l.split(' ').next())
            .collect();
        assert!(kinds.len() > 30, "{kinds:?}");
        for k in kinds {
            let l =
                logged_line(&format!("{REPLY_PREFIX}{k} com.example.app")).map(|l| l.into_owned());
            assert!(!l.is_some_and(|l| l.starts_with("@andruna ? ")), "{k}");
        }
    }

    #[test]
    fn netstats_requests_and_answers() {
        assert!(matches!(
            parse_reply("@andruna netstats-total 9"),
            Some(Reply::Window(Request::NetStats { token: 9 }))
        ));
        assert!(parse_reply("@andruna netstats-total x").is_none());
        assert_eq!(
            netstats_line(9, Some([1, 2, 3, 4])),
            "netstats-answer 9 1 2 3 4\n"
        );
        assert_eq!(netstats_line(9, None), "netstats-answer 9 -\n");
    }

    #[test]
    fn surface_requests() {
        use andruna_compositor::geom::Rect;
        assert_eq!(
            parse_reply(
                "@andruna surface 3 com.example.app com.example.app 42 2 translucent 10 20 300 200"
            ),
            Some(Reply::Window(Request::Surface {
                token: 3,
                run: win("com.example.app", 42),
                z: 2,
                translucent: true,
                rect: Rect::new(10, 20, 310, 220),
            }))
        );
        assert_eq!(
            parse_reply("@andruna surface-layout com.example.app com.example.app 42 7 -5 0 40 30"),
            Some(Reply::Window(Request::SurfaceLayout {
                run: win("com.example.app", 42),
                surface: 7,
                rect: Rect::new(-5, 0, 35, 30),
            }))
        );
        assert_eq!(
            parse_reply("@andruna surface-remove com.example.app com.example.app 42 7"),
            Some(Reply::Window(Request::SurfaceRemove {
                run: win("com.example.app", 42),
                surface: 7,
            }))
        );
        assert_eq!(
            parse_reply("@andruna surface-dim com.example.app com.example.app 42 7 600"),
            Some(Reply::Window(Request::SurfaceDim {
                run: win("com.example.app", 42),
                surface: 7,
                per_mille: 600,
            }))
        );
        for bad in [
            // More than full dim, and no amount.
            "@andruna surface-dim com.example.app com.example.app 42 7 1001",
            "@andruna surface-dim com.example.app com.example.app 42 7",
            // At or below the main surface.
            "@andruna surface 3 com.example.app com.example.app 42 0 opaque 0 0 10 10",
            // No opacity.
            "@andruna surface 3 com.example.app com.example.app 42 1 0 0 10 10",
            // An empty frame.
            "@andruna surface 3 com.example.app com.example.app 42 1 opaque 0 0 0 10",
            "@andruna surface-layout com.example.app com.example.app 42 7 0 0 10",
        ] {
            assert_eq!(parse_reply(bad), None, "{bad}");
        }
        assert_eq!(
            parse_reply("@andruna child-input 5 com.example.app com.example.app 42"),
            Some(Reply::Window(Request::ChildInput {
                token: 5,
                run: win("com.example.app", 42),
            }))
        );
        assert_eq!(
            parse_reply(
                "@andruna child-input-bind com.example.app com.example.app 42 2 7 10 20 300 200 3"
            ),
            Some(Reply::Window(Request::ChildInputBind {
                run: win("com.example.app", 42),
                id: 2,
                surface: 7,
                rect: Rect::new(10, 20, 310, 220),
                flags: andruna_compositor::child_input::ChildFlags {
                    touch_modal: true,
                    focusable: true,
                    watch_outside: false,
                },
            }))
        );
        assert_eq!(
            parse_reply("@andruna child-input-remove com.example.app com.example.app 42 2"),
            Some(Reply::Window(Request::ChildInputRemove {
                run: win("com.example.app", 42),
                id: 2,
            }))
        );
        assert_eq!(
            parse_reply("@andruna child-input-hide com.example.app com.example.app 42 2"),
            Some(Reply::Window(Request::ChildInputHide {
                run: win("com.example.app", 42),
                id: 2,
            }))
        );
        for (word, channel) in [("7", Some(7)), ("-", None)] {
            assert_eq!(
                parse_reply(&format!(
                    "@andruna input-focus com.example.app com.example.app 42 {word}"
                )),
                Some(Reply::Window(Request::InputFocus {
                    run: win("com.example.app", 42),
                    channel,
                }))
            );
        }
        assert_eq!(
            parse_reply("@andruna input-focus com.example.app com.example.app 42 x"),
            None
        );
        for (word, on) in [("0", Some(false)), ("1", Some(true)), ("2", None)] {
            assert_eq!(
                parse_reply(&format!("@andruna touch-mode {word}")),
                on.map(|on| Reply::Window(Request::TouchMode { on }))
            );
        }
        assert_eq!(child_input_line(5, Some((2, 44))), "child-input 5 2 44\n");
        assert_eq!(child_input_line(5, None), "child-input 5 -\n");
        assert_eq!(surface_line(4, Some(9)), "surface 4 9\n");
        assert_eq!(surface_line(4, None), "surface 4 -\n");
    }

    #[test]
    fn start_replies() {
        assert_eq!(
            parse_reply("@andruna start org.example.app org.example.app org.example.app.Main 7"),
            Some(Reply::Start {
                key: key("org.example.app"),
                activity: "org.example.app.Main".into(),
                asked: Asked(7),
            })
        );
        assert_eq!(
            parse_reply("@andruna start org.example.app org.example.app"),
            None
        );
        assert_eq!(parse_reply("@andruna start ..\\x org.example.Main"), None);
        assert_eq!(parse_reply("@andruna start a.b a.b a.b.Main"), None);
        assert_eq!(parse_reply("@andruna start a.b a.b a.b.Main extra"), None);
        assert_eq!(parse_reply("@andruna start a.b a.b a.b.Main 7 extra"), None);
    }

    #[test]
    fn opening_lines() {
        assert_eq!(
            start_activity_line("org.example.app", None, Asked(0)),
            "start-activity org.example.app - user 0\n"
        );
        assert_eq!(
            start_activity_line("org.example.app", Some("org.example.app.Second"), Asked(4)),
            "start-activity org.example.app org.example.app.Second user 4\n"
        );
        assert_eq!(
            notification_click_line("org.example.app", -5, "t 1"),
            "notification-click org.example.app -5 742031\n"
        );
        assert_eq!(
            notification_click_line("org.example.app", 7, ""),
            "notification-click org.example.app 7 -\n"
        );
        let press = ActionPress {
            id: -5,
            tag: "t 1",
            index: 2,
            key: 0xab,
            text: "a\nb",
        };
        assert_eq!(
            notification_action_line("org.example.app", &press, false),
            "notification-action org.example.app -5 742031 2 000000ab unlocked 610A62\n"
        );
        let press = ActionPress {
            tag: "",
            text: "",
            ..press
        };
        assert_eq!(
            notification_action_line("org.example.app", &press, true),
            "notification-action org.example.app -5 - 2 000000ab locked -\n"
        );
    }

    #[test]
    fn link_replies() {
        use crate::links::LinkAnswer;
        let answer = |line: &str| match parse_reply(line) {
            Some(Reply::Link { seq: 7, answer }) => Some(answer),
            None => None,
            r => panic!("{r:?}"),
        };
        assert_eq!(
            answer("@andruna link 7 delivered a.b"),
            Some(LinkAnswer::Delivered {
                package: "a.b".into()
            })
        );
        assert_eq!(
            answer("@andruna link 7 start a.b a.b.Main"),
            Some(LinkAnswer::Start {
                package: "a.b".into(),
                activity: "a.b.Main".into()
            })
        );
        assert_eq!(
            answer("@andruna link 7 choose a.b,c.d"),
            Some(LinkAnswer::Choose(vec!["a.b".into(), "c.d".into()]))
        );
        assert_eq!(answer("@andruna link 7 none"), Some(LinkAnswer::Nobody));
        assert_eq!(answer("@andruna link 7 start a.b ..\\x"), None);
        assert_eq!(answer("@andruna link 7 choose a.b,"), None);
        assert_eq!(answer("@andruna link 7 delivered a.b more"), None);
        assert_eq!(
            parse_reply("@andruna components-changed a.b"),
            Some(Reply::Window(Request::ComponentsChanged {
                package: "a.b".into()
            }))
        );
    }

    #[test]
    fn task_replies() {
        assert_eq!(
            parse_reply("@andruna focus org.example.app org.example.app 42"),
            Some(Reply::Window(Request::Focus {
                run: win("org.example.app", 42),
            }))
        );
        assert_eq!(
            parse_reply("@andruna task-to-back org.example.app org.example.app 42"),
            Some(Reply::Window(Request::TaskToBack {
                run: win("org.example.app", 42),
            }))
        );
        assert_eq!(
            parse_reply("@andruna task-empty org.example.app org.example.app 4242"),
            Some(Reply::Window(Request::TaskEmpty {
                run: win("org.example.app", 4242),
            }))
        );
        for bad in [
            "@andruna focus org.example.app org.example.app",
            "@andruna focus org.example.app org.example.app 42 1",
            "@andruna focus org.example.app org.example.app 42/1",
            "@andruna focus ..\\x 1",
            "@andruna task-to-back org.example.app 42",
            "@andruna task-to-back org.example.app org.example.app 42 2",
            "@andruna task-to-back ..\\x 1",
            "@andruna task-empty org.example.app 1",
            "@andruna task-empty org.example.app org.example.app -1",
            "@andruna task-empty org.example.app org.example.app 0/2",
            "@andruna task-empty a.b a.b 7 extra",
        ] {
            assert_eq!(parse_reply(bad), None, "{bad}");
        }
    }

    /// What names a further window of a process (ADR 0270): the window's
    /// number after the process id, and its surfaces' ids.
    #[test]
    fn further_window_replies() {
        let w = |number| WindowRun {
            number,
            ..win("a.b", 42)
        };
        let id = w(3).surface_id(5).unwrap();
        for (line, want) in [
            (
                "focus a.b a.b 42/3".to_string(),
                Request::Focus { run: w(3) },
            ),
            (
                "open-window a.b a.b 42/3".into(),
                Request::OpenWindow { run: w(3) },
            ),
            (
                format!("surface-remove a.b a.b 42/3 {id}"),
                Request::SurfaceRemove {
                    run: w(3),
                    surface: 5,
                },
            ),
            (
                "task-title a.b a.b 42/3 d7a9 iVBORw==".into(),
                Request::TaskTitle {
                    run: w(3),
                    label: Some("\u{5e9}".into()),
                    icon: Some(b"\x89PNG".to_vec()),
                },
            ),
            (
                "task-title a.b a.b 42 - -".into(),
                Request::TaskTitle {
                    run: w(1),
                    label: None,
                    icon: None,
                },
            ),
        ] {
            let reply = parse_reply(&format!("@andruna {line}"));
            assert_eq!(reply, Some(Reply::Window(want)), "{line}");
        }
        for bad in [
            // The first window is sysd's to give.
            "open-window a.b a.b 42".to_string(),
            "open-window a.b a.b 42/2048".into(),
            // Another window's surface.
            format!("surface-remove a.b a.b 42 {id}"),
            format!("surface-remove a.b a.b 42/2 {id}"),
            // Said of the process, not of a window.
            "drawn a.b a.b 42/3".into(),
            "secure a.b a.b 42/3 1".into(),
            "task-title a.b a.b 42/3 d7 -".into(),
        ] {
            assert_eq!(parse_reply(&format!("@andruna {bad}")), None, "{bad}");
        }
        assert_eq!(
            window_refused_line(&w(3), "too-many"),
            "window-refused a.b a.b 42/3 too-many\n"
        );
        assert_eq!(task_windows_line("a.b", true), "task-windows a.b several\n");
        assert_eq!(task_windows_line("a.b", false), "task-windows a.b one\n");
        let info = WindowInfo {
            surface: 1,
            left: 0,
            top: 0,
            width: 2,
            height: 3,
            density: 160,
        };
        assert_eq!(
            window_line(&w(3), &info),
            format!(
                "window a.b a.b 42/3 {} 0 0 2 3 160\n",
                w(3).surface_id(1).unwrap()
            )
        );
    }

    #[test]
    fn background_process_replies() {
        for reason in BACKGROUND_REASONS {
            assert_eq!(
                parse_reply(&format!(
                    "@andruna start-process org.example.app org.example.app 3 {reason}"
                )),
                Some(Reply::StartProcess {
                    key: key("org.example.app"),
                    asked: Asked(3),
                    reason: reason.into(),
                    isolated: false,
                })
            );
        }
        assert_eq!(
            parse_reply(
                "@andruna start-process org.example.app org.example.app:org.example.S$I:1 0 service isolated"
            ),
            Some(Reply::StartProcess {
                key: ProcessKey::new("org.example.app", "org.example.app:org.example.S$I:1"),
                asked: Asked(0),
                reason: "service".into(),
                isolated: true,
            })
        );
        assert_eq!(
            parse_reply("@andruna start-process a.b a.b 0 service else"),
            None
        );
        assert_eq!(
            parse_reply("@andruna kill-process org.example.app org.example.app 4242 idle"),
            Some(Reply::KillProcess {
                run: run("org.example.app", 4242),
                reason: "idle".into(),
            })
        );
        assert!(parse_reply("@andruna kill-process a.b a.b 7 package-changed").is_some());
        assert!(parse_reply("@andruna kill-process a.b a.b 7 memory").is_some());
        assert!(parse_reply("@andruna kill-process a.b a.b 7 closed").is_some());
        assert_eq!(
            parse_reply(
                "@andruna while-in-use org.example.app org.example.app 7 camera,microphone"
            ),
            Some(Reply::WhileInUse {
                run: run("org.example.app", 7),
                uses: Uses {
                    location: false,
                    camera: true,
                    microphone: true
                }
            })
        );
        assert_eq!(
            parse_reply("@andruna process-state org.example.app org.example.app 7 cached 19"),
            Some(Reply::ProcessState {
                run: run("org.example.app", 7),
                cached: true,
                state: 19,
            })
        );
        assert_eq!(memory_line(true), "memory low\n");
        assert_eq!(memory_line(false), "memory normal\n");
        for bad in [
            "@andruna start-process org.example.app org.example.app",
            "@andruna start-process org.example.app org.example.app 0 activity",
            "@andruna start-process org.example.app org.example.app service",
            "@andruna start-process org.example.app org.example.app -1 service",
            "@andruna start-process ..\\x 0 broadcast",
            "@andruna start-process a.b a.b 0 broadcast extra",
            "@andruna kill-process org.example.app",
            "@andruna kill-process org.example.app org.example.app 7",
            "@andruna kill-process org.example.app org.example.app -1 idle",
            "@andruna kill-process org.example.app org.example.app 7 because",
            "@andruna kill-process ..\\x 7 idle",
            "@andruna kill-process a.b a.b 7 idle extra",
            "@andruna stop-process org.example.app 7",
            "@andruna process-state org.example.app org.example.app 7 idle 19",
            "@andruna while-in-use org.example.app org.example.app 7",
            "@andruna while-in-use org.example.app org.example.app 7 everything",
            "@andruna while-in-use org.example.app org.example.app x camera",
            "@andruna while-in-use ..\\x 7 camera",
            "@andruna process-state ..\\x 7 used 2",
        ] {
            assert_eq!(parse_reply(bad), None, "{bad}");
        }
    }

    #[test]
    fn replies() {
        assert_eq!(broker_line(420), "broker 420\n");
        assert_eq!(
            parse_reply("@andruna broker connected"),
            Some(Reply::Broker(Ok(())))
        );
        assert_eq!(
            parse_reply("@andruna broker failed no such handle"),
            Some(Reply::Broker(Err("no such handle".into())))
        );
        assert_eq!(parse_reply("@andruna broker later"), None);
        assert_eq!(parse_reply("@andruna ready"), Some(Reply::Ready));
        assert_eq!(
            parse_reply(
                "@andruna resumed com.example.app com.example.app 42 com.example.app/.Main"
            ),
            Some(Reply::Resumed {
                run: run("com.example.app", 42),
                component: "com.example.app/.Main".into(),
            })
        );
        assert_eq!(
            parse_reply("@andruna attached com.example.app com.example.app 42 7"),
            Some(Reply::Attached {
                run: run("com.example.app", 42),
                seq: 7
            })
        );
        assert_eq!(
            parse_reply("@andruna created com.example.app com.example.app 42 7"),
            Some(Reply::Created {
                run: run("com.example.app", 42),
                seq: 7
            })
        );
        assert_eq!(
            parse_reply("@andruna failed com.example.app com.example.app 7 no activity named .X"),
            Some(Reply::Failed {
                key: key("com.example.app"),
                seq: 7,
                reason: "no activity named .X".into()
            })
        );
        assert_eq!(
            parse_reply("@andruna missing com.example.app activity.getTasks 3"),
            Some(Reply::Missing {
                package: "com.example.app".into(),
                name: "activity.getTasks".into(),
                calls: 3
            })
        );
        assert_eq!(
            parse_reply("@andruna caption com.example.app com.example.app 42 6200EE"),
            Some(Reply::Window(Request::Caption {
                run: win("com.example.app", 42),
                color: Some(0x62_00EE)
            }))
        );
        assert_eq!(
            parse_reply("@andruna caption com.example.app com.example.app 42 -"),
            Some(Reply::Window(Request::Caption {
                run: win("com.example.app", 42),
                color: None
            }))
        );
        assert_eq!(
            parse_reply("@andruna caption com.example.app com.example.app 42 red"),
            None
        );
        for (word, show) in [("show", true), ("hide", false)] {
            assert_eq!(
                parse_reply(&format!(
                    "@andruna keyboard com.example.app com.example.app 42 7 {word}"
                )),
                Some(Reply::Window(Request::Keyboard {
                    run: win("com.example.app", 42),
                    asked: 7,
                    show
                }))
            );
        }
        assert_eq!(
            parse_reply("@andruna keyboard com.example.app com.example.app 42 7 open"),
            None
        );
        let cover = |visible, bottom| {
            let c = andruna_compositor::touch_keyboard::Cover { visible, bottom };
            keyboard_line(&win("com.example.app", 42), 7, c)
        };
        assert_eq!(
            cover(true, 300),
            "keyboard com.example.app com.example.app 42 7 shown 300\n"
        );
        assert_eq!(
            cover(false, 0),
            "keyboard com.example.app com.example.app 42 7 hidden 0\n"
        );
        for (flag, secure) in [("0", false), ("1", true)] {
            assert_eq!(
                parse_reply(&format!(
                    "@andruna secure com.example.app com.example.app 42 {flag}"
                )),
                Some(Reply::Window(Request::Secure {
                    run: run("com.example.app", 42),
                    secure
                }))
            );
        }
        assert_eq!(
            parse_reply("@andruna microphone muted"),
            Some(Reply::MicrophoneMuted(true))
        );
        assert_eq!(
            parse_reply("@andruna microphone open"),
            Some(Reply::MicrophoneMuted(false))
        );
        assert_eq!(parse_reply("@andruna microphone off"), None);
        assert_eq!(
            parse_reply("@andruna secure com.example.app com.example.app 42 no"),
            None
        );
        assert_eq!(
            parse_reply("@andruna secure com.example.app com.example.app 42"),
            None
        );
        assert_eq!(
            parse_reply("@andruna drawn com.example.app com.example.app 42"),
            Some(Reply::Drawn {
                run: run("com.example.app", 42)
            })
        );
        assert_eq!(
            parse_reply("@andruna input-channel 7 com.example.app com.example.app 42"),
            Some(Reply::InputChannel {
                token: 7,
                run: win("com.example.app", 42)
            })
        );
        for bad in [
            "@andruna drawn",
            "@andruna drawn a.b a.b 7 more",
            "@andruna input-channel x com.example.app",
            "@andruna input-channel 7",
            "ready",
            "@andruna",
            "@andruna bogus",
            "@andruna ready extra",
            "@andruna resumed a.b a.b notapid a.b/.Main",
            "I/ActivityThread: @andruna ready",
        ] {
            assert_eq!(parse_reply(bad), None, "{bad}");
        }
        assert_eq!(hello_line(), "andruna-system 5\n");
        assert_eq!(
            launch_line(3, &key("com.example.app"), 10_001, None, false, Asked(8)),
            "launch 3 com.example.app com.example.app 10001 8 -\n"
        );
        assert_eq!(
            launch_line(4, &key("com.example.app"), 10_001, None, true, Asked(0)),
            "launch 4 com.example.app com.example.app 10001 0 - background\n"
        );
        assert_eq!(
            start_failed_line(
                &ProcessKey::new("com.example.app", "com.example.app:push"),
                Asked(12),
                "32 app processes\nare  already running"
            ),
            "start-failed com.example.app com.example.app:push 12 32 app processes are already running\n"
        );
        assert_eq!(
            start_failed_line(&key("a.b"), Asked(0), " "),
            "start-failed a.b a.b 0 -\n"
        );
        assert_eq!(
            package_stopped_line("a.b", 4, StopCause::DataCleared),
            "package-stopped a.b 4 data-cleared\n"
        );
        assert_eq!(stops_known_line(4), "package-stopped - 4 -\n");
        assert_eq!(
            window_opened_line(&win("a.b", 42), Some("a.b.Main")),
            "window-opened a.b a.b 42 a.b.Main\n"
        );
        assert_eq!(
            window_opened_line(&win("a.b", 42), None),
            "window-opened a.b a.b 42 -\n"
        );
        assert_eq!(
            display_line(2560, 1600, 144, 120),
            "display 2560 1600 144 120\n"
        );
        assert_eq!(
            package_line(
                "com.example.app",
                10_001,
                &["android.permission.INTERNET".into(), "bad name".into()],
                &[],
                &[]
            ),
            "package com.example.app 10001 android.permission.INTERNET\n"
        );
        assert_eq!(package_line("a.b", 1, &[], &[], &[]), "package a.b 1 -\n");
        assert_eq!(
            package_installer_line("a.b", Some("org.example.store")),
            "package-installer a.b org.example.store\n"
        );
        assert_eq!(
            package_installer_line("a.b", None),
            "package-installer a.b -\n"
        );
        let mut links = crate::site_links::Verified {
            on: true,
            installed_ms: 5,
            hosts: vec!["a.example".into(), "*.b.example".into()],
        };
        assert_eq!(
            package_links_line("a.b", &links),
            "package-links a.b on 5 a.example,*.b.example\n"
        );
        links.hosts.clear();
        links.on = false;
        assert_eq!(
            package_links_line("a.b", &links),
            "package-links a.b off 5 -\n"
        );
        assert_eq!(bluetooth_line(None), "bluetooth absent - -\n");
        let a = andruna_bluetooth::Adapter {
            on: true,
            radio_name: "Bluetooth".into(),
            address: 1,
            low_energy: true,
            classic: false,
            central: true,
            peripheral: false,
            max_advertisement_len: 31,
        };
        assert_eq!(bluetooth_line(Some(&a)), "bluetooth on le -\n");
        assert_eq!(
            package_line(
                "a.b",
                1,
                &[],
                &["android.permission.RECORD_AUDIO".into()],
                &[]
            ),
            "package a.b 1 - android.permission.RECORD_AUDIO\n"
        );
        assert_eq!(
            package_line(
                "a.b",
                1,
                &[],
                &[],
                &["android:manage_external_storage".into()]
            ),
            "package a.b 1 - - android:manage_external_storage\n"
        );
        // The installer lines (ADR 0174).
        assert_eq!(installer_list_line("{}"), "installer-list 7b7d\n");
        assert_eq!(installer_list_line(""), "installer-list -\n");
        let list = installer_list_line(INSTALLER_ALLOWLIST);
        assert!(list.starts_with("installer-list 7b"));
        assert_eq!(
            package_signers_line("a.b", &["ab".repeat(32), "cd".repeat(32)]),
            format!(
                "package-signers a.b {},{}\n",
                "ab".repeat(32),
                "cd".repeat(32)
            )
        );
        assert_eq!(package_signers_line("a.b", &[]), "package-signers a.b -\n");
        assert_eq!(
            package_reset_line("a.b", false),
            "package-reset a.b cleared\n"
        );
        assert_eq!(
            package_reset_line("a.b", true),
            "package-reset a.b removed\n"
        );
        assert_eq!(package_changed_line("a.b"), "package-changed a.b\n");
        assert_eq!(
            parse_reply("@andruna package-reset a.b alarms=1 notifications=2"),
            Some(Reply::PackageReset {
                package: "a.b".into(),
                dropped: "alarms=1 notifications=2".into()
            })
        );
        assert_eq!(
            parse_reply("@andruna package-reset a.b"),
            Some(Reply::PackageReset {
                package: "a.b".into(),
                dropped: String::new()
            })
        );
        assert_eq!(
            parse_reply("@andruna package-kept a.b"),
            Some(Reply::Window(Request::PackageKept {
                package: "a.b".into()
            }))
        );
        let w = WindowInfo {
            surface: 5,
            left: 0,
            top: 0,
            width: 1600,
            height: 1000,
            density: 240,
        };
        assert_eq!(
            window_line(&win("com.example.app", 42), &w),
            "window com.example.app com.example.app 42 5 0 0 1600 1000 240\n"
        );
        assert_eq!(
            window_state_line(
                &win("com.example.app", 0),
                crate::wm::TaskWindowState::Minimized
            ),
            "window-state com.example.app com.example.app 0 minimized\n"
        );
        assert_eq!(
            close_request_line(&win("com.example.app", 42), false),
            "close-request com.example.app com.example.app 42 keep\n"
        );
        assert_eq!(
            close_request_line(&win("com.example.app", 42), true),
            "close-request com.example.app com.example.app 42 end\n"
        );
        assert_eq!(
            window_closed_line(&win("com.example.app", 42)),
            "window-closed com.example.app com.example.app 42\n"
        );
        assert_eq!(input_channel_line(3, Some(41)), "input-channel 3 41\n");
        assert_eq!(input_channel_line(3, None), "input-channel 3 -\n");
    }

    #[test]
    fn window_info_from_a_layout() {
        use andruna_compositor::config::{ActivitySpec, DeviceTraits, WindowMetrics, compute};
        let m = WindowMetrics {
            client: Size::new(1600, 1000),
            dpi: 144,
            caption_px: 48,
            bottom_bar_px: 0,
        };
        let l = compute(&m, &ActivitySpec::default(), None, &DeviceTraits::default());
        let w = WindowInfo::from_layout(9, &l);
        // The app's window is below the 48 px title bar (ADR 0163).
        assert_eq!(
            w,
            WindowInfo {
                surface: 9,
                left: 0,
                top: 0,
                width: 1600,
                height: 952,
                density: 240,
            }
        );
    }

    #[test]
    fn requests_and_drawn() {
        let (r, w) = io::pipe().unwrap();
        let s = Arc::new(
            SystemServer::new(
                File::from(std::os::windows::io::OwnedHandle::from(w)),
                Arc::new(|_: &str, _: &[(String, u64)]| {}),
            )
            .unwrap(),
        );
        let mut reader = io::BufReader::new(r);
        let next = |reader: &mut io::BufReader<io::PipeReader>| {
            let mut line = String::new();
            io::BufRead::read_line(reader, &mut line).unwrap();
            line
        };
        for _ in 0..START_LINES {
            next(&mut reader);
        }
        // Without a handler a request is answered as failed.
        s.on_line("@andruna input-channel 4 com.example.app com.example.app 42");
        assert_eq!(next(&mut reader), "input-channel 4 -\n");
        let seen: Arc<Mutex<Vec<Request>>> = Arc::default();
        let v = seen.clone();
        s.set_request_handler(Some(Arc::new(move |r| v.lock().unwrap().push(r))));
        s.on_line("@andruna input-channel 5 com.example.app com.example.app 42");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![Request::InputChannel {
                token: 5,
                run: win("com.example.app", 42)
            }]
        );
        s.input_channel_reply(5, Some(33)).unwrap();
        assert_eq!(next(&mut reader), "input-channel 5 33\n");
        let w = WindowInfo {
            surface: 2,
            left: 1,
            top: 2,
            width: 3,
            height: 4,
            density: 160,
        };
        s.window(&win("com.example.app", 8), &w).unwrap();
        assert_eq!(
            next(&mut reader),
            "window com.example.app com.example.app 8 2 1 2 3 4 160\n"
        );
        s.window_closed(&win("com.example.app", 8)).unwrap();
        assert_eq!(
            next(&mut reader),
            "window-closed com.example.app com.example.app 8\n"
        );
        assert!(
            s.wait_drawn("com.example.app", Duration::from_millis(10))
                .is_none()
        );
        // One of a process that is not the last launch's says nothing.
        s.on_line("@andruna drawn com.example.app com.example.app 42");
        s.launch(1, &key("com.example.app"), 10_001, None, false, Asked(0))
            .unwrap();
        s.on_line("@andruna attached com.example.app com.example.app 42 1");
        s.on_line("@andruna drawn com.example.app com.example.app 41");
        assert!(
            s.wait_drawn("com.example.app", Duration::from_millis(10))
                .is_none()
        );
        s.on_line("@andruna drawn com.example.app com.example.app 42");
        let first = s
            .wait_drawn("com.example.app", Duration::from_secs(1))
            .unwrap();
        s.on_line("@andruna drawn com.example.app com.example.app 42");
        assert_eq!(
            s.wait_drawn("com.example.app", Duration::from_secs(1)),
            Some(first)
        );
        // A new launch waits for a new first draw.
        s.launch(2, &key("com.example.app"), 10_001, None, false, Asked(0))
            .unwrap();
        assert!(
            s.wait_drawn("com.example.app", Duration::from_millis(10))
                .is_none()
        );
    }

    #[test]
    fn activity_replies_and_task_lines() {
        assert_eq!(
            parse_reply(
                "@andruna activity com.example.app com.example.app 42 0 320 - portrait 34 - 2.5 -"
            ),
            Some(Reply::Activity {
                run: win("com.example.app", 42),
                spec: ActivitySpec {
                    resizeable: false,
                    min_width_dp: Some(320),
                    min_height_dp: None,
                    orientation: RequestedOrientation::Portrait,
                    min_aspect_ratio: None,
                    max_aspect_ratio: Some(2.5),
                    target_sdk: 34,
                    hold: None,
                },
            })
        );
        let hold = |word: &str| {
            let line = format!("@andruna activity a.b a.b 42 1 - - portrait 34 - - {word}");
            match parse_reply(&line) {
                Some(Reply::Activity { spec, .. }) => Some(spec.hold),
                _ => None,
            }
        };
        assert_eq!(hold("7"), Some(Some(Hold { id: 7, size: None })));
        assert_eq!(
            hold("7:540x864@240"),
            Some(Some(Hold {
                id: 7,
                size: Some(HeldSize {
                    size: Size::new(540, 864),
                    density_dpi: 240
                })
            }))
        );
        for bad in [
            "x",
            "7:",
            "7:540x864",
            "7:0x864@240",
            "7:540x864@0",
            "7:540@240",
        ] {
            assert_eq!(hold(bad), None, "{bad}");
        }
        assert_eq!(
            parse_reply("@andruna configured a.b a.b 42 a.b/.Main relaunch 480"),
            Some(Reply::Configured {
                run: run("a.b", 42),
                component: "a.b/.Main".into(),
                relaunch: true,
                changes: 0x480
            })
        );
        assert_eq!(
            parse_reply("@andruna configured a.b a.b 42 a.b/.Main maybe 480"),
            None
        );
        for bad in [
            "@andruna activity a.b a.b 42 2 - - portrait 34 - - -",
            "@andruna activity a.b a.b 42 1 - - sideways 34 - - -",
            "@andruna activity a.b a.b 42 1 - - portrait x - - -",
            "@andruna activity a.b a.b 42 1 - - portrait 34 - -",
            "@andruna activity a.b a.b 42 1 - - portrait 34 - - - extra",
        ] {
            assert_eq!(parse_reply(bad), None, "{bad}");
        }
        let d = TaskDisplay {
            width: 2880,
            height: 1800,
            dpi: 144,
            refresh_hz: 120.0,
        };
        assert_eq!(
            task_display_line(&win("com.example.app", 42), &d),
            "task-display com.example.app com.example.app 42 2880 1800 144 120.00\n"
        );
        use andruna_compositor::config::{self, DeviceTraits, WindowMetrics};
        let m = WindowMetrics {
            client: Size::new(1200, 900),
            dpi: 144,
            caption_px: 48,
            bottom_bar_px: 0,
        };
        let traits = DeviceTraits {
            touchscreen: false,
            keyboard: true,
            night: false,
            rtl: false,
            font_scale: 1.0,
        };
        let l = config::compute(&m, &ActivitySpec::default(), None, &traits);
        let line = task_config_line(&win("com.example.app", 42), &l, 0x480);
        let w: Vec<&str> = line.trim_end().split(' ').collect();
        assert_eq!(w.len(), 23, "{line}");
        assert_eq!(
            w[..4],
            ["task-config", "com.example.app", "com.example.app", "42"]
        );
        let w = &w[2..];
        assert_eq!(w[2..4], ["1152", "240"]);
        // 1200 x 900 px at 240 dpi, less the 48 px title bar: 800 x 568
        // dp, landscape.
        assert_eq!(&w[4..8], ["800", "568", "568", "2"]);
        assert_eq!(w[16], "1");
        // Bounds, app bounds and maximum bounds are the window below its
        // title bar, at 0, 0 (ADR 0279).
        assert_eq!(w[17..20], ["0,0,1200,852"; 3]);
        assert_eq!(w[20], "5");
    }

    /// What the services counted for a package before they forgot it does
    /// not come after its data was cleared; others' counts are taken.
    #[test]
    fn counts_of_before_a_reset_are_not_taken() {
        let (_r, w) = io::pipe().unwrap();
        let taken: Arc<Mutex<Vec<String>>> = Arc::default();
        let v = taken.clone();
        let s = SystemServer::new(
            File::from(std::os::windows::io::OwnedHandle::from(w)),
            Arc::new(move |p: &str, e: &[(String, u64)]| {
                v.lock().unwrap().push(format!("{p} {}", e[0].0));
            }),
        )
        .unwrap();
        s.on_line("@andruna missing a.b before 1");
        s.reset_package("a.b", false).unwrap();
        s.reset_package("e.f", true).unwrap();
        s.on_line("@andruna missing a.b late 1");
        s.on_line("@andruna missing c.d other 1");
        s.on_line("@andruna package-reset a.b alarms=1");
        s.on_line("@andruna missing a.b after 1");
        s.on_line("@andruna missing e.f late 1");
        assert_eq!(
            *taken.lock().unwrap(),
            ["a.b before", "c.d other", "a.b after"]
        );
    }

    #[test]
    fn an_activity_reply_is_answered_with_the_task_configuration() {
        let (r, w) = io::pipe().unwrap();
        let s = SystemServer::new(
            File::from(std::os::windows::io::OwnedHandle::from(w)),
            Arc::new(|_: &str, _: &[(String, u64)]| {}),
        )
        .unwrap();
        let mut reader = io::BufReader::new(r);
        let mut line = String::new();
        for _ in 0..START_LINES {
            line.clear();
            io::BufRead::read_line(&mut reader, &mut line).unwrap();
        }
        // No handler, or no task window: "none", so the launch goes on.
        s.on_line(
            "@andruna activity com.example.app com.example.app 42 1 - - unspecified 36 - - -",
        );
        line.clear();
        io::BufRead::read_line(&mut reader, &mut line).unwrap();
        assert_eq!(
            line,
            "task-config com.example.app com.example.app 42 none\n"
        );
        let seen: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
        let v = seen.clone();
        s.set_activity_handler(Box::new(move |p, spec| {
            v.lock()
                .unwrap()
                .push((p.package().to_string(), spec.resizeable));
            if p.package() == "com.example.app" {
                return ActivityApplied::Later;
            }
            ActivityApplied::NoWindow
        }));
        // The app that owns the window answers with its next configuration.
        s.on_line("@andruna activity com.example.app com.example.app 42 1 - - landscape 36 - - -");
        s.on_line("@andruna activity com.example.b com.example.b 42 0 - - landscape 30 - - -");
        line.clear();
        io::BufRead::read_line(&mut reader, &mut line).unwrap();
        assert_eq!(line, "task-config com.example.b com.example.b 42 none\n");
        assert_eq!(
            *seen.lock().unwrap(),
            [
                ("com.example.app".to_string(), true),
                ("com.example.b".to_string(), false)
            ]
        );
    }

    /// The system server's control lines never block the caller, also when
    /// nobody reads the pipe yet (the process is not started, or its reader
    /// is busy): the supervisor sends them with its start lock held. They
    /// arrive in order once the pipe is read.
    #[test]
    fn control_lines_do_not_wait_for_the_reader() {
        let (r, w) = io::pipe().unwrap();
        let s = Arc::new(
            SystemServer::new(
                File::from(std::os::windows::io::OwnedHandle::from(w)),
                Arc::new(|_: &str, _: &[(String, u64)]| {}),
            )
            .unwrap(),
        );
        // Far more than the pipe's buffer (a few KiB), as with many
        // installed packages; on a thread so that a send that blocks fails
        // the test instead of hanging it.
        const PACKAGES: usize = 2000;
        let (tx, rx) = mpsc::channel();
        let s2 = s.clone();
        std::thread::spawn(move || {
            let perms = ["android.permission.INTERNET".to_string()];
            for i in 0..PACKAGES {
                let name = format!("com.example.p{i:04}");
                s2.announce(&name, 10_000 + i as u32, &perms, &[], &[])
                    .unwrap();
                s2.announce_signers(&name, &["ab".repeat(32)]).unwrap();
            }
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(20))
            .expect("the sends returned without a reader");
        let mut reader = io::BufReader::new(r);
        let mut line = String::new();
        for _ in 0..START_LINES {
            line.clear();
            io::BufRead::read_line(&mut reader, &mut line).unwrap();
        }
        for i in 0..PACKAGES {
            line.clear();
            io::BufRead::read_line(&mut reader, &mut line).unwrap();
            assert_eq!(
                line,
                format!(
                    "package com.example.p{i:04} {} android.permission.INTERNET\n",
                    10_000 + i
                )
            );
            line.clear();
            io::BufRead::read_line(&mut reader, &mut line).unwrap();
            assert!(
                line.starts_with(&format!("package-signers com.example.p{i:04} ")),
                "{line}"
            );
        }
        // The reader is gone: the writer fails, and later sends report it.
        drop(reader);
        let t = Instant::now();
        while s
            .launch(1, &key("com.example.p0000"), 10_000, None, false, Asked(0))
            .is_ok()
        {
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "sends kept succeeding"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn control_and_waits() {
        let (r, w) = io::pipe().unwrap();
        let missing: Arc<Mutex<Vec<(String, String, u64)>>> = Arc::default();
        let m = missing.clone();
        let s = Arc::new(
            SystemServer::new(
                File::from(std::os::windows::io::OwnedHandle::from(w)),
                Arc::new(move |p: &str, e: &[(String, u64)]| {
                    m.lock().unwrap().push((p.into(), e[0].0.clone(), e[0].1));
                }),
            )
            .unwrap(),
        );
        s.network_now(&Default::default(), &[], &[]).unwrap();
        s.launch(
            1,
            &key("com.example.app"),
            10_001,
            Some(".Main"),
            false,
            Asked(0),
        )
        .unwrap();
        let mut text = String::new();
        let mut reader = io::BufReader::new(r);
        for _ in 0..START_LINES + 4 {
            io::BufRead::read_line(&mut reader, &mut text).unwrap();
        }
        assert!(text.starts_with("andruna-system 5\ndisplay "), "{text}");
        assert!(
            text.contains("\nwifi absent -\nnetwork-others 0\nnetwork 0\n"),
            "{text}"
        );
        assert!(
            text.ends_with("\nlaunch 1 com.example.app com.example.app 10001 0 .Main\n"),
            "{text}"
        );
        assert!(!s.wait_ready(Duration::from_millis(10)));
        let s2 = s.clone();
        let t = std::thread::spawn(move || {
            s2.on_line("@andruna ready");
            s2.on_line("@andruna missing com.example.app window.getTasks 2");
            s2.on_line("@andruna attached com.example.app com.example.app 9 1");
            s2.on_line("@andruna resumed com.example.app com.example.app 9 com.example.app/.Main");
        });
        assert!(s.wait_ready(Duration::from_secs(5)));
        let r = s
            .wait_resumed("com.example.app", Duration::from_secs(5))
            .unwrap();
        assert_eq!((r.component.as_str(), r.pid), ("com.example.app/.Main", 9));
        t.join().unwrap();
        assert_eq!(missing.lock().unwrap().len(), 1);
        s.launch(6, &key("com.example.b"), 10_003, None, false, Asked(0))
            .unwrap();
        s.on_line("@andruna failed com.example.b com.example.b 6 no launcher activity");
        assert!(
            s.wait_resumed("com.example.b", Duration::from_secs(1))
                .is_err()
        );
        // An app process that ends before its activity resumed fails the
        // wait; one that resumed keeps its report.
        s.launch(2, &key("com.example.d"), 10_002, None, false, Asked(0))
            .unwrap();
        s.app_ended(&key("com.example.d"), 2, "UncaughtException");
        let e = s
            .wait_resumed("com.example.d", Duration::from_secs(1))
            .unwrap_err();
        assert!(e.contains("UncaughtException"), "{e}");
        // The end of the process before it, told after the new launch.
        s.launch(3, &key("com.example.d"), 10_002, None, false, Asked(0))
            .unwrap();
        s.app_ended(&key("com.example.d"), 2, "stopped");
        let e = s
            .wait_resumed("com.example.d", Duration::from_millis(10))
            .unwrap_err();
        assert!(e.contains("no activity"), "{e}");
        s.app_ended(&key("com.example.app"), 1, "stopped");
        assert!(
            s.wait_resumed("com.example.app", Duration::from_secs(1))
                .is_ok()
        );
        s.launch(4, &key("com.example.d"), 10_002, None, false, Asked(0))
            .unwrap();
        s.closed();
        assert_eq!(
            s.wait_attached(&key("com.example.d"), 4, Duration::from_secs(60)),
            Attach::ServerEnded
        );
        assert!(
            s.wait_resumed("com.example.c", Duration::from_secs(5))
                .is_err()
        );
        assert!(
            s.launch(5, &key("com.example.c"), 1, None, false, Asked(0))
                .is_err()
        );
    }

    /// What becomes of a launch's process, and the refusals passed on:
    /// with whether its process attached before, and none without a launch.
    #[test]
    fn refused_launches_are_passed_on() {
        let (_r, w) = io::pipe().unwrap();
        let s = SystemServer::new(
            File::from(std::os::windows::io::OwnedHandle::from(w)),
            Arc::new(|_: &str, _: &[(String, u64)]| {}),
        )
        .unwrap();
        let refused = Arc::new(Mutex::new(Vec::new()));
        let sink = refused.clone();
        s.set_process_handler(Box::new(move |r| sink.lock().unwrap().push(r)));
        let app = &key("com.example.app");
        let soon = Duration::from_millis(10);
        s.launch(1, app, 10_001, None, false, Asked(0)).unwrap();
        assert_eq!(s.wait_attached(app, 1, soon), Attach::TimedOut);
        s.on_line("@andruna failed com.example.app com.example.app 1 the package cannot be read");
        assert_eq!(s.wait_attached(app, 1, soon), Attach::Over);
        // The next one, for background work; it gets a window later.
        s.launch(2, app, 10_001, None, true, Asked(0)).unwrap();
        assert_eq!(s.wait_attached(app, 1, soon), Attach::Over);
        assert_eq!(s.wait_attached(app, 2, soon), Attach::TimedOut);
        s.on_line("@andruna attached com.example.app com.example.app 9 2");
        assert_eq!(s.wait_attached(app, 2, soon), Attach::Attached);
        s.window_opened(&win("com.example.app", 9), None).unwrap();
        s.on_line("@andruna failed com.example.app com.example.app 2 it has no launcher activity");
        s.on_line("@andruna failed android system 0 attach without a matching launch (seq 9)");
        // Told of the launch before it, which is over; of another process.
        s.on_line("@andruna failed com.example.app com.example.app 1 too late");
        s.on_line("@andruna failed com.example.app com.example.app:push 2 not launched");
        // One that ended has been dealt with.
        s.launch(3, app, 10_001, None, false, Asked(0)).unwrap();
        s.app_ended(app, 3, "killed");
        assert_eq!(s.wait_attached(app, 3, soon), Attach::Over);
        let refusal = |seq, attached, reason: &str| ProcessRequest::Refused {
            key: app.clone(),
            seq,
            attached,
            reason: reason.into(),
        };
        assert_eq!(
            *refused.lock().unwrap(),
            [
                refusal(1, false, "the package cannot be read"),
                refusal(2, true, "it has no launcher activity"),
            ]
        );
    }
    #[test]
    fn the_lines_of_the_process_limits() {
        assert_eq!(process_windows_line(true), "process-windows own\n");
        assert_eq!(process_windows_line(false), "process-windows main\n");
        assert_eq!(
            process_limits_line(&crate::process_limits::ProcessLimits::DEFAULT),
            "process-limits 4 2 536870912\n"
        );
        assert_eq!(
            process_memory_line(&Run::new("a.b", "a.b:push", 7), 1024),
            "process-memory a.b a.b:push 7 1024\n"
        );
    }

    /// A line names a process of its package, or it is none.
    #[test]
    fn a_line_names_a_process_of_its_package() {
        let ok = |line: &str| parse_reply(line).is_some();
        assert!(ok("@andruna start-process a.b a.b:push 0 service"));
        assert!(ok("@andruna start-process a.b a.b.shared 0 service"));
        assert!(ok("@andruna kill-process a.b a.b:push 7 idle"));
        for bad in [
            // Another package's private process, and names that are none.
            "@andruna start-process a.b c.d:push 0 service",
            "@andruna start-process a.b a.b: 0 service",
            "@andruna start-process a.b push 0 service",
            "@andruna kill-process a.b c.d:push 7 idle",
            "@andruna attached a.b c.d:push 7 1",
            "@andruna surface 3 a.b c.d:push 7 1 opaque 0 0 10 10",
            // The system server's own process, and no process.
            "@andruna kill-process android system 7 idle",
            "@andruna kill-process a.b a.b 0 idle",
            // The lines of version 2.
            "@andruna kill-process a.b 7 idle",
            "@andruna attached a.b 7 1",
        ] {
            assert!(!ok(bad), "{bad}");
        }
    }

    /// Two processes of one package, and a late line of a run that ended.
    #[test]
    fn a_line_is_about_one_run_of_one_process() {
        let (_r, w) = io::pipe().unwrap();
        let s = SystemServer::new(
            File::from(std::os::windows::io::OwnedHandle::from(w)),
            Arc::new(|_: &str, _: &[(String, u64)]| {}),
        )
        .unwrap();
        let soon = Duration::from_millis(10);
        let (main, push) = (&key("a.b"), &ProcessKey::new("a.b", "a.b:push"));
        s.launch(1, main, 10_001, None, false, Asked(0)).unwrap();
        s.launch(2, push, 10_001, None, true, Asked(0)).unwrap();
        s.on_line("@andruna attached a.b a.b:push 72 2");
        assert_eq!(s.wait_attached(main, 1, soon), Attach::TimedOut);
        assert_eq!(s.wait_attached(push, 2, soon), Attach::Attached);
        // The end of the other process does not fail the main one's start.
        s.on_line("@andruna attached a.b a.b 71 1");
        s.app_ended(push, 2, "killed");
        assert_eq!(s.wait_attached(main, 1, soon), Attach::Attached);
        s.on_line("@andruna resumed a.b a.b 71 a.b/.Main");
        assert_eq!(s.wait_resumed("a.b", soon).unwrap().pid, 71);
        // The main one starts again: what its last run still says is not
        // about the new one.
        s.launch(3, main, 10_001, None, false, Asked(0)).unwrap();
        s.on_line("@andruna resumed a.b a.b 71 a.b/.Late");
        s.on_line("@andruna attached a.b a.b 71 1");
        s.on_line("@andruna drawn a.b a.b 71");
        assert_eq!(s.wait_attached(main, 3, soon), Attach::TimedOut);
        assert!(s.wait_drawn("a.b", soon).is_none());
        s.on_line("@andruna attached a.b a.b 73 3");
        s.on_line("@andruna resumed a.b a.b 71 a.b/.Late");
        s.on_line("@andruna resumed a.b a.b 73 a.b/.Main");
        assert_eq!(s.wait_resumed("a.b", soon).unwrap().pid, 73);
        // Both end and the app opens again: the end of the one beside it is
        // not the new launch's.
        s.launch(4, push, 10_001, None, true, Asked(0)).unwrap();
        s.app_ended(push, 4, "stopped");
        s.app_ended(main, 3, "stopped");
        s.launch(5, main, 10_001, None, false, Asked(0)).unwrap();
        let e = s.wait_resumed("a.b", soon).unwrap_err();
        assert!(e.starts_with("no activity"), "{e}");
    }
}
