//! `andruna-launch.exe <package>[/<activity>]`: what Start menu shortcuts
//! and notification clicks run.
//!
//! `andruna-launch.exe [--instance <name>] [--root <dir>] [--quiet] --view
//! <uri>`: what Windows runs for a link of an app's own URI scheme (ADR
//! 0199, [`view`]). The URI comes from outside: it is the one argument
//! after `--view`, the last option, and whatever it holds is never read as
//! an option, never logged and never part of a message.
//!
//! Shows the app's starting window at once (ADR 0165, [`starting`]), asks
//! andruna-sysd to start the package (or one of its activities), starting
//! sysd first when it is not running, waits until the app's task window
//! replaces the starting window, makes sure the manager's notification
//! bridge runs, then exits
//! ([architecture](../../docs/spec/02-architecture.md#startup-of-an-app)).
//! A windows-subsystem program, so no console window appears. Errors are
//! shown in a task dialog in the user's language and reported by the exit
//! code; `--quiet` (for scripts and tests) skips the dialog and writes the
//! message to stderr only.
//!
//! Exit codes: 0 started or focused, 1 bad command line, 2 sysd could not
//! be reached or started, 3 sysd refused the request.
//!
//! Each run leaves a few lines in `logs\launch.log` ([`log`]): what was
//! asked and how it ended, with the error.

#![windows_subsystem = "windows"]

mod l10n;
mod log;
mod starting;
mod sys;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use andruna_ipc::{
    Client, DEFAULT_INSTANCE, Endpoint, ErrorCode, Request, Response, TaskWindowState,
};

use l10n::Lang;

/// How long the launcher waits for a sysd it started to accept clients.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);

/// sysd's exit code when another instance already runs
/// (`andruna_sysd::EXIT_ALREADY_RUNNING`).
const SYSD_EXIT_ALREADY_RUNNING: u32 = 3;

const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

struct Args {
    package: String,
    /// The activity, from `<package>/<activity>`.
    activity: Option<String>,
    instance: String,
    root: Option<PathBuf>,
    /// `--uninstall`: remove the package (what Windows "Installed apps"
    /// runs, ADR 0027).
    uninstall: bool,
    /// `--keep-data` with `--quiet --uninstall`.
    keep_data: bool,
    quiet: bool,
    /// `--notification <id>[:<tag in hex>]`: the user clicked that
    /// notification of the package (ADR 0187).
    notification: Option<(i32, String)>,
    /// `--action <index>:<key in hex>` with `--notification`: they pressed
    /// the button of that action (ADR 0207).
    action: Option<(u8, u32)>,
    /// `--reply-stdin` with `--action`: the text they typed for it is the
    /// standard input. Not an argument: other programs can read a command
    /// line, and some record them.
    reply: bool,
    /// `--shortcut <id in hex>`: the user chose that shortcut of the app in
    /// its jump list (ADR 0251).
    shortcut: Option<String>,
    /// `--no-starting-window`: start the app without the starting window
    /// (sysd's task window shows its splash itself).
    no_starting_window: bool,
    /// `--view <uri>`: a link for the app that takes it, without a package.
    view: Option<String>,
}

/// A failure, as a resource key with its arguments and an English detail
/// for stderr.
struct Failure {
    key: &'static str,
    args: Vec<(&'static str, String)>,
    exit: i32,
}

impl Failure {
    fn new(key: &'static str, exit: i32) -> Self {
        Self {
            key,
            args: Vec::new(),
            exit,
        }
    }
    fn arg(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.args.push((name, value.into()));
        self
    }
}

/// Parses the command line (without the program name).
fn parse_args(args: impl Iterator<Item = OsString>) -> Result<Args, Failure> {
    let usage = || Failure::new("usage", 1);
    let mut package = None;
    let mut instance = DEFAULT_INSTANCE.to_string();
    let mut root = None;
    let mut uninstall = false;
    let mut keep_data = false;
    let mut quiet = false;
    let mut notification = None;
    let mut action = None;
    let mut reply = false;
    let mut shortcut = None;
    let mut no_starting_window = false;
    let mut view = None;
    // Not `std::env::args`, which panics on invalid Unicode.
    let mut it = args.map(|a| a.into_string());
    while let Some(a) = it.next() {
        let a = a.map_err(|_| usage())?;
        match a.as_str() {
            "--view" => {
                // Exactly one argument follows: a quote in the link that
                // ended the argument early would leave more than one.
                match (it.next(), it.next()) {
                    (Some(Ok(uri)), None) => view = Some(uri),
                    _ => return Err(Failure::new("link_invalid", 1)),
                }
                break;
            }
            "--quiet" => quiet = true,
            "--no-starting-window" => no_starting_window = true,
            "--uninstall" => uninstall = true,
            "--keep-data" => keep_data = true,
            "--notification" => {
                notification = Some(
                    it.next()
                        .and_then(Result::ok)
                        .and_then(|n| parse_notification(&n))
                        .ok_or_else(usage)?,
                )
            }
            "--action" => {
                action = Some(
                    it.next()
                        .and_then(Result::ok)
                        .and_then(|a| parse_action(&a))
                        .ok_or_else(usage)?,
                )
            }
            "--reply-stdin" => reply = true,
            "--shortcut" => {
                shortcut = Some(
                    it.next()
                        .and_then(Result::ok)
                        .and_then(|id| unhex(&id))
                        .filter(|id| !id.is_empty())
                        .ok_or_else(usage)?,
                )
            }
            "--instance" => instance = it.next().and_then(Result::ok).ok_or_else(usage)?,
            "--root" => {
                root = Some(PathBuf::from(
                    it.next().and_then(Result::ok).ok_or_else(usage)?,
                ))
            }
            s if s.starts_with("--") => return Err(usage()),
            _ if package.is_some() => return Err(usage()),
            _ => package = Some(a),
        }
    }
    let (package, activity) = if view.is_some() {
        if package.is_some()
            || uninstall
            || keep_data
            || notification.is_some()
            || shortcut.is_some()
        {
            return Err(usage());
        }
        (String::new(), None)
    } else {
        split_target(&package.ok_or_else(usage)?)
    };
    if (action.is_some() && notification.is_none()) || (reply && action.is_none()) {
        return Err(usage());
    }
    if shortcut.is_some() && (uninstall || activity.is_some() || notification.is_some()) {
        return Err(usage());
    }
    if uninstall && (activity.is_some() || notification.is_some()) {
        return Err(usage());
    }
    Ok(Args {
        package,
        activity,
        instance,
        root,
        uninstall,
        keep_data,
        quiet,
        notification,
        action,
        reply,
        shortcut,
        no_starting_window,
        view,
    })
}

/// Splits `<index>:<key in hex>`.
fn parse_action(s: &str) -> Option<(u8, u32)> {
    let (index, key) = s.split_once(':')?;
    Some((index.parse().ok()?, u32::from_str_radix(key, 16).ok()?))
}

/// The text typed for an action, from the standard input until its end.
fn read_reply() -> Result<String, Failure> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(andruna_ipc::MAX_REPLY as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()
        .filter(|n| *n <= andruna_ipc::MAX_REPLY)
        .and_then(|_| String::from_utf8(bytes).ok())
        .ok_or_else(|| Failure::new("usage", 1))
}

/// Splits `<id>[:<tag in hex>]`.
fn parse_notification(s: &str) -> Option<(i32, String)> {
    let (id, tag) = s.split_once(':').unwrap_or((s, ""));
    Some((id.parse().ok()?, unhex(tag)?))
}

/// The text whose UTF-8 bytes `s` has in hex.
fn unhex(s: &str) -> Option<String> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes).ok()
}

/// Splits `<package>[/<activity>]` (Android's component name form). An
/// activity of the form `.Name` is relative to the package.
fn split_target(target: &str) -> (String, Option<String>) {
    match target.split_once('/') {
        Some((p, a)) => (p.to_string(), Some(a.to_string())),
        None => (target.to_string(), None),
    }
}

/// The manager's file name next to the launcher.
const MANAGER_EXE: &str = "Andruna.Manager.exe";

/// Makes sure the manager runs, in the background when no window is open:
/// it shows the apps' notifications and the crash dialog. The manager holds
/// the mutex `Local\Andruna.Manager.<user SID>` while it runs; when the
/// mutex exists nothing is started. Only for the product instance of sysd,
/// which is the one the manager talks to.
fn ensure_manager(args: &Args, endpoint: &Endpoint) {
    if args.instance != DEFAULT_INSTANCE || args.root.is_some() {
        return;
    }
    let mutex = format!("Local\\Andruna.Manager.{}", endpoint.user().to_string_sid());
    if sys::mutex_exists(&mutex) {
        return;
    }
    let Some(exe) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(MANAGER_EXE)))
        .filter(|p| p.is_file())
    else {
        return;
    };
    use std::os::windows::process::CommandExt;
    let _ = Command::new(exe)
        .arg("--background")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
        .spawn();
}

/// Starts andruna-sysd from the launcher's own directory. It is started
/// outside the launcher's job where the job allows it, so closing whatever
/// started the launcher does not end sysd and its apps.
fn spawn_sysd(args: &Args, event: &sys::InheritableEvent) -> Result<Child, Failure> {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("andruna-sysd.exe")))
        .ok_or_else(|| Failure::new("sysd_missing", 2).arg("file", "andruna-sysd.exe"))?;
    if !exe.is_file() {
        return Err(Failure::new("sysd_missing", 2).arg("file", exe.display().to_string()));
    }
    let make = |flags: u32| {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new(&exe);
        c.arg("--instance")
            .arg(&args.instance)
            .arg("--ready-event")
            .arg(event.value().to_string());
        if let Some(r) = &args.root {
            c.arg("--root").arg(r);
        }
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags);
        c
    };
    make(CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| make(CREATE_NEW_PROCESS_GROUP).spawn())
        .map_err(|e| Failure::new("sysd_start_failed", 2).arg("detail", e.to_string()))
}

/// Connects to the running sysd, or starts one and connects once it is
/// ready.
fn connect(args: &Args, endpoint: &Endpoint) -> Result<Client, Failure> {
    let map = |e: andruna_ipc::Error| match e {
        andruna_ipc::Error::NotRunning => Failure::new("sysd_timeout", 2),
        andruna_ipc::Error::WrongServerUser { .. } => Failure::new("sysd_untrusted", 2),
        e => Failure::new("sysd_start_failed", 2).arg("detail", e.to_string()),
    };
    match Client::connect(endpoint, Duration::ZERO) {
        Ok(c) => return Ok(c),
        Err(andruna_ipc::Error::NotRunning) => {}
        Err(e) => return Err(map(e)),
    }
    let event = sys::InheritableEvent::new()
        .map_err(|e| Failure::new("sysd_start_failed", 2).arg("detail", e.to_string()))?;
    let mut child = spawn_sysd(args, &event)?;
    log::event(
        log::Level::Info,
        "sysd_started",
        &[("pid", &child.id().to_string())],
    );
    let start = Instant::now();
    match sys::wait_event_or_exit(&event, &child, STARTUP_TIMEOUT) {
        sys::Wait::Signaled => {}
        sys::Wait::Exited => {
            let code = child
                .try_wait()
                .ok()
                .flatten()
                .and_then(|s| s.code())
                .unwrap_or(-1) as u32;
            // Another launcher started sysd at the same moment; that one
            // is coming up. Any other exit is a failed start.
            if code != SYSD_EXIT_ALREADY_RUNNING {
                return Err(Failure::new("sysd_start_failed", 2)
                    .arg("detail", format!("andruna-sysd exited with code {code}")));
            }
        }
        sys::Wait::TimedOut => return Err(Failure::new("sysd_timeout", 2)),
    }
    let left = STARTUP_TIMEOUT.saturating_sub(start.elapsed());
    Client::connect(endpoint, left.max(Duration::from_millis(500))).map_err(map)
}

/// The starting window a launch hands to sysd, and whether the user
/// closed it (which cancels the launch).
struct Handoff {
    hwnd: isize,
    cancelled: Arc<AtomicBool>,
}

/// How long one wait for the task window lasts (the launcher waits again
/// while it is pending).
const TASK_WINDOW_WAIT_MS: u32 = 10_000;

fn start_package(args: &Args, handoff: Option<&Handoff>) -> Result<(), Failure> {
    let endpoint =
        Endpoint::for_current_user(&args.instance).map_err(|_| Failure::new("usage", 1))?;
    let cancelled = || handoff.is_some_and(|h| h.cancelled.load(Ordering::SeqCst));
    // One retry covers a sysd that was exiting on idle while we connected.
    let mut attempt = 0;
    let mut with_window = handoff.is_some();
    // With a starting window no sysd ran, so the notification's intent is
    // gone and the app is opened.
    let mut notification = args.notification.as_ref().filter(|_| !with_window);
    let mut shortcut = args.shortcut.as_ref();
    let text = if args.reply {
        read_reply()?
    } else {
        String::new()
    };
    let (resp, mut client) = loop {
        attempt += 1;
        let mut client = connect(args, &endpoint)?;
        if cancelled() {
            // The user closed the starting window while sysd started.
            log::event(
                log::Level::Info,
                "launch_cancelled",
                &[("package", &args.package)],
            );
            return Ok(());
        }
        sys::allow_foreground(client.server_pid());
        let window = handoff.filter(|_| with_window);
        let request = match (notification, &args.activity, window) {
            (Some((id, tag)), _, _) if args.action.is_some() => {
                let (index, key) = args.action.unwrap_or_default();
                Request::PressNotificationAction {
                    package: args.package.clone(),
                    id: *id,
                    tag: tag.clone(),
                    index,
                    key,
                    text: text.clone(),
                }
            }
            (Some((id, tag)), _, _) => Request::ClickNotification {
                package: args.package.clone(),
                id: *id,
                tag: tag.clone(),
            },
            (None, _, _) if shortcut.is_some() => Request::OpenShortcut {
                package: args.package.clone(),
                id: shortcut.cloned().unwrap_or_default(),
            },
            (None, activity, Some(h)) => Request::StartWithWindow {
                package: args.package.clone(),
                activity: activity.clone().unwrap_or_default(),
                starting_window: h.hwnd as u64,
            },
            (None, Some(activity), None) => Request::StartActivity {
                package: args.package.clone(),
                activity: activity.clone(),
            },
            (None, None, None) => Request::StartPackage {
                package: args.package.clone(),
            },
        };
        match client.request(&request) {
            // A sysd older than notification clicks opens the app.
            Ok(Response::Error {
                code: ErrorCode::UnknownRequest,
                ..
            }) if notification.is_some() => {
                notification = None;
                attempt = 0;
            }
            // As above, for a sysd older than shortcuts.
            Ok(Response::Error {
                code: ErrorCode::UnknownRequest,
                ..
            }) if shortcut.is_some() => {
                shortcut = None;
                attempt = 0;
            }
            // A sysd older than the starting window (ADR 0165): its own
            // task window shows the splash.
            Ok(Response::Error {
                code: ErrorCode::UnknownRequest,
                ..
            }) if with_window => {
                with_window = false;
                attempt = 0;
            }
            Ok(r) => break (r, client),
            Err(andruna_ipc::Error::Closed | andruna_ipc::Error::Io(_)) if attempt < 2 => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                return Err(Failure::new("internal", 3)
                    .arg("package", args.package.clone())
                    .arg("detail", e.to_string()));
            }
        }
    };
    match resp {
        Response::Started {
            pid,
            already_running,
        } => {
            log::event(
                log::Level::Info,
                "started",
                &[
                    ("package", &args.package),
                    ("pid", &pid.to_string()),
                    ("already_running", &already_running.to_string()),
                    ("starting_window", &with_window.to_string()),
                ],
            );
            ensure_manager(args, &endpoint);
            if with_window && !already_running {
                wait_task_window(args, &mut client)?;
            }
            Ok(())
        }
        Response::Error { code, message } => {
            let f = match code {
                ErrorCode::NotInstalled => Failure::new("not_installed", 3),
                ErrorCode::InvalidPackageName if args.activity.is_some() => {
                    Failure::new("invalid_activity", 1)
                        .arg("activity", args.activity.clone().unwrap_or_default())
                }
                ErrorCode::InvalidPackageName => Failure::new("invalid_package", 1),
                ErrorCode::UnknownRequest => Failure::new("sysd_outdated", 3),
                ErrorCode::HostStartFailed => Failure::new("host_failed", 3),
                ErrorCode::Busy => Failure::new("busy", 3),
                _ => Failure::new("internal", 3),
            };
            Err(f
                .arg("package", args.package.clone())
                .arg("detail", message))
        }
        other => Err(Failure::new("internal", 3)
            .arg("package", args.package.clone())
            .arg("detail", format!("unexpected answer {other:?}"))),
    }
}

/// Waits until the task window replaced the starting window, or there is
/// none (the app ended, the user cancelled, the package opens no window:
/// sysd tells the user of a start that failed, ADR 0190). A sysd that
/// ended meanwhile can tell nothing: that is a failure of the launch.
fn wait_task_window(args: &Args, client: &mut Client) -> Result<(), Failure> {
    loop {
        let r = client.request(&Request::WaitTaskWindow {
            package: args.package.clone(),
            timeout_ms: TASK_WINDOW_WAIT_MS,
        });
        if let Some(done) = task_window_outcome(&args.package, r) {
            return done;
        }
    }
}

/// What one answer to `WaitTaskWindow` means: `None` to wait again.
fn task_window_outcome(
    package: &str,
    r: Result<Response, andruna_ipc::Error>,
) -> Option<Result<(), Failure>> {
    match r {
        Ok(Response::TaskWindow {
            state: TaskWindowState::Pending,
        }) => None,
        // Shown, gone (sysd told the user why), or a sysd too old to say.
        Ok(_) => Some(Ok(())),
        Err(e) => Some(Err(Failure::new("sysd_lost", 2)
            .arg("package", package.to_string())
            .arg("detail", e.to_string()))),
    }
}

/// Starts the package behind its starting window: the window shows now,
/// the start runs on another thread, and the window closes when sysd's
/// task window has replaced it, when the start failed (the error is then
/// reported as without it), or when the user closed it (which cancels
/// the launch: sysd closes the app's hidden window and stops the app).
fn start_behind(args: Args, shown: starting::Shown) -> Result<(), Failure> {
    enum Msg {
        Event(andruna_compositor::compositor::Event),
        Done(Result<(), Failure>),
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let events = shown.events;
    let etx = tx.clone();
    std::thread::spawn(move || {
        for e in events {
            if etx.send(Msg::Event(e)).is_err() {
                break;
            }
        }
    });
    let handoff = Handoff {
        hwnd: shown.hwnd,
        cancelled: Arc::new(AtomicBool::new(false)),
    };
    let cancelled = handoff.cancelled.clone();
    let package = args.package.clone();
    let worker = std::thread::spawn(move || {
        let r = start_package(&args, Some(&handoff));
        let _ = tx.send(Msg::Done(r));
    });
    let result = loop {
        match rx.recv() {
            Ok(Msg::Event(andruna_compositor::compositor::Event::CloseRequested { window }))
                if window == shown.window =>
            {
                cancelled.store(true, Ordering::SeqCst);
                let _ = shown.compositor.close(window);
            }
            Ok(Msg::Event(_)) => {}
            Ok(Msg::Done(r)) => break r,
            // The start's thread ended without a result: never silently.
            Err(_) => {
                break Err(Failure::new("internal", 3)
                    .arg("package", package.clone())
                    .arg("detail", "the launch stopped unexpectedly"));
            }
        }
    };
    let _ = worker.join();
    // sysd's window is on screen (DWM composed it); hand the foreground
    // to it while this process still may.
    use andruna_compositor::sys::{shell, win};
    let own = win::Hwnd(shown.hwnd);
    if result.is_ok()
        && !cancelled.load(Ordering::SeqCst)
        && win::is_foreground(own)
        && let Some(task) =
            shell::find_window_except(&andruna_pkg::desktop::app_user_model_id(&package), own.0)
    {
        shell::focus(win::Hwnd(task));
    }
    let _ = shown.compositor.close(shown.window);
    result
}

fn report(f: &Failure, quiet: bool) {
    let args: Vec<(&str, &str)> = f.args.iter().map(|(k, v)| (*k, v.as_str())).collect();
    eprintln!(
        "andruna-launch: {}",
        l10n::text(Lang::En, f.key, &args).replace('\n', " ")
    );
    if quiet {
        return;
    }
    let lang = Lang::current();
    let text = l10n::text(lang, f.key, &args);
    let (instruction, content) = text.split_once("\n\n").unwrap_or((&text, ""));
    sys::show_error(
        &l10n::text(lang, "title", &[]),
        instruction,
        content,
        lang.is_rtl(),
    );
}

/// Gives the link `uri` to the app that takes it (ADR 0199): sysd checks
/// the link, finds the app and starts it or brings its window forward. When
/// several apps take it, the user chooses one (with `--quiet` it fails).
fn view(args: &Args, uri: &str) -> Result<(), Failure> {
    let endpoint =
        Endpoint::for_current_user(&args.instance).map_err(|_| Failure::new("usage", 1))?;
    let failed = |detail: String| Failure::new("link_failed", 3).arg("detail", detail);
    let mut package = String::new();
    let mut attempt = 0;
    loop {
        attempt += 1;
        let mut client = connect(args, &endpoint)?;
        sys::allow_foreground(client.server_pid());
        let request = Request::OpenLink {
            package: package.clone(),
            uri: uri.to_string(),
        };
        match client.request(&request) {
            Ok(Response::LinkOpened { package: p, .. }) if !p.is_empty() => {
                log::event(log::Level::Info, "link_opened", &[("package", &p)]);
                ensure_manager(args, &endpoint);
                return Ok(());
            }
            Ok(Response::LinkOpened { apps, .. }) if package.is_empty() && !apps.is_empty() => {
                if args.quiet {
                    return Err(Failure::new("link_several", 3));
                }
                let lang = Lang::current();
                let labels: Vec<&str> = apps.iter().map(|a| a.label.as_str()).collect();
                let chosen = sys::choose(
                    &l10n::text(lang, "title", &[]),
                    &l10n::text(lang, "link_choose", &[]),
                    &labels,
                    lang.is_rtl(),
                );
                let Some(app) = chosen.and_then(|i| apps.get(i)) else {
                    log::event(log::Level::Info, "link_cancelled", &[]);
                    return Ok(());
                };
                package = app.package.clone();
                attempt = 0;
            }
            Ok(Response::Error { code, message }) => {
                return Err(match code {
                    ErrorCode::Malformed => Failure::new("link_invalid", 3),
                    ErrorCode::NotInstalled => Failure::new("link_no_app", 3),
                    _ => failed(message),
                });
            }
            // As for a start: sysd was exiting on idle while we connected.
            Err(andruna_ipc::Error::Closed | andruna_ipc::Error::Io(_)) if attempt < 2 => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(failed(e.to_string())),
            Ok(_) => return Err(failed("unexpected answer".into())),
        }
    }
}

/// Asks for confirmation (unless `--quiet`), then sends `UninstallPackage`.
fn uninstall_package(args: &Args) -> Result<(), Failure> {
    let endpoint =
        Endpoint::for_current_user(&args.instance).map_err(|_| Failure::new("usage", 1))?;
    let mut client = connect(args, &endpoint)?;
    let failed = |detail: String| {
        Failure::new("uninstall_failed", 3)
            .arg("package", args.package.clone())
            .arg("detail", detail)
    };
    let keep_data = if args.quiet {
        args.keep_data
    } else {
        // The app's label in the user's language, for the question.
        let lang = Lang::current();
        let locale = if lang.is_rtl() { "he" } else { "en" };
        let label = match client.request(&Request::ListPackageInfo {
            locale: locale.into(),
        }) {
            Ok(Response::PackageInfos { packages }) => packages
                .into_iter()
                .find(|p| p.package == args.package)
                .map(|p| p.label),
            _ => None,
        }
        .unwrap_or_else(|| args.package.clone());
        let text = l10n::text(lang, "uninstall_confirm", &[("app", &label)]);
        let (instruction, content) = text.split_once("\n\n").unwrap_or((&text, ""));
        let answer = sys::confirm(
            &l10n::text(lang, "title", &[]),
            instruction,
            content,
            &l10n::text(lang, "keep_data", &[]),
            lang.is_rtl(),
        );
        if !answer.yes {
            return Ok(());
        }
        answer.checked
    };
    let resp = client
        .request(&Request::UninstallPackage {
            package: args.package.clone(),
            keep_data,
        })
        .map_err(|e| failed(e.to_string()))?;
    match resp {
        Response::Uninstalled => Ok(()),
        Response::Error { code, message } => {
            let f = match code {
                ErrorCode::NotInstalled => Failure::new("not_installed", 3),
                ErrorCode::InvalidPackageName => Failure::new("invalid_package", 1),
                ErrorCode::Busy => Failure::new("uninstall_running", 3),
                // Also an older sysd without the package manager.
                _ => Failure::new("uninstall_failed", 3),
            };
            Err(f
                .arg("package", args.package.clone())
                .arg("detail", message))
        }
        other => Err(failed(format!("unexpected answer {other:?}"))),
    }
}

fn main() {
    sys::make_std_handles_private();
    let started = Instant::now();
    // What follows `--view` comes from outside and is no option.
    let quiet = std::env::args_os()
        .take_while(|a| a != "--view")
        .any(|a| a == "--quiet");
    let result = parse_args(std::env::args_os().skip(1)).and_then(|args| {
        if let Some(uri) = &args.view {
            if let Some(root) = starting::data_root(args.root.as_deref()) {
                log::init(&root);
            }
            log::event(log::Level::Info, "launch", &[("action", "view")]);
            return view(&args, uri);
        }
        if !andruna_ipc::is_valid_package_name(&args.package) {
            return Err(Failure::new("invalid_package", 1).arg("package", args.package.clone()));
        }
        if let Some(a) = &args.activity
            && !andruna_ipc::is_valid_activity_name(a)
        {
            return Err(Failure::new("invalid_activity", 1)
                .arg("package", args.package.clone())
                .arg("activity", a.clone()));
        }
        if let Some(root) = starting::data_root(args.root.as_deref()) {
            log::init(&root);
        }
        let mut fields = vec![
            ("package", args.package.clone()),
            (
                "action",
                if args.uninstall { "uninstall" } else { "start" }.to_string(),
            ),
        ];
        if let Some(a) = &args.activity {
            fields.push(("activity", a.clone()));
        }
        if let Some((id, _)) = &args.notification {
            fields.push(("notification", id.to_string()));
        }
        if args.shortcut.is_some() {
            // Not which: its id may name a person.
            fields.push(("shortcut", "true".to_string()));
        }
        if let Some((index, _)) = args.action {
            fields.push(("notification_action", index.to_string()));
        }
        if args.instance != DEFAULT_INSTANCE {
            fields.push(("instance", args.instance.clone()));
        }
        let fields: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
        log::event(log::Level::Info, "launch", &fields);
        if args.uninstall {
            return uninstall_package(&args);
        }
        // With sysd running, its task window (with the same splash) is on
        // screen sooner than the launcher's own compositor could start
        // (measured: about 70 ms against 150-220 ms).
        let sysd_running = Endpoint::for_current_user(&args.instance)
            .is_ok_and(|e| Client::connect(&e, Duration::ZERO).is_ok());
        // A shortcut's activity is the system server's to start, in the
        // window sysd opens for it.
        let shown = (!args.no_starting_window && args.shortcut.is_none() && !sysd_running)
            .then(|| starting::data_root(args.root.as_deref()))
            .flatten()
            .and_then(|root| {
                starting::show(
                    &root,
                    &args.package,
                    &sys::preferred_ui_languages(),
                    Lang::current(),
                )
            });
        match shown {
            Some(s) => start_behind(args, s),
            None => start_package(&args, None),
        }
    });
    match &result {
        Ok(()) => log::event(
            log::Level::Info,
            "launch_done",
            &[("ms", &started.elapsed().as_millis().to_string())],
        ),
        Err(f) => {
            let exit = f.exit.to_string();
            let mut fields = vec![("error", f.key), ("exit", exit.as_str())];
            fields.extend(f.args.iter().map(|(k, v)| (*k, v.as_str())));
            log::event(log::Level::Error, "launch_failed", &fields);
        }
    }
    if let Err(f) = result {
        report(&f, quiet);
        std::process::exit(f.exit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, &'static str> {
        parse_args(args.iter().map(OsString::from)).map_err(|f| f.key)
    }

    /// What a jump list's entry runs (`desktop::shortcut_arguments`).
    #[test]
    fn a_shortcut_goes_with_a_package_alone() {
        let line = andruna_pkg::desktop::shortcut_arguments("a.b", "chat \u{5d0}");
        let words: Vec<&str> = line.split(' ').collect();
        let args = parse(&words).expect("arguments");
        assert_eq!(args.package, "a.b");
        assert_eq!(args.shortcut.as_deref(), Some("chat \u{5d0}"));
        for bad in [
            &["--shortcut", "", "a.b"][..],
            &["--shortcut", "6", "a.b"],
            &["--shortcut", "ff", "a.b"],
            &["--shortcut", "61"],
            &["--shortcut", "61", "a.b/.Main"],
            &["--shortcut", "61", "--uninstall", "a.b"],
            &["--shortcut", "61", "--notification", "1", "a.b"],
            &["--shortcut", "61", "--view", "x:y"],
        ] {
            assert_eq!(parse(bad).err(), Some("usage"), "{bad:?}");
        }
    }

    #[test]
    fn a_sysd_lost_while_the_window_is_awaited_is_reported() {
        let lost = task_window_outcome("a.b", Err(andruna_ipc::Error::Closed));
        let f = lost.expect("an outcome").expect_err("a failure");
        assert_eq!((f.key, f.exit), ("sysd_lost", 2));
        assert!(f.args.iter().any(|(k, v)| *k == "package" && v == "a.b"));
        let pending = Ok(Response::TaskWindow {
            state: TaskWindowState::Pending,
        });
        assert!(task_window_outcome("a.b", pending).is_none());
        for state in [TaskWindowState::Shown, TaskWindowState::Gone] {
            let r = task_window_outcome("a.b", Ok(Response::TaskWindow { state }));
            assert!(matches!(r, Some(Ok(()))));
        }
        // Every failure has a message in every language.
        for lang in [l10n::Lang::En, l10n::Lang::He] {
            let t = l10n::text(lang, "sysd_lost", &[("package", "a.b"), ("detail", "x")]);
            assert!(t.contains("a.b") && t != "sysd_lost", "{t}");
        }
    }

    #[test]
    fn what_follows_view_is_never_an_option() {
        let a = parse(&["--instance", "t", "--quiet", "--view", "myapp://x"]).unwrap();
        assert_eq!(a.view.as_deref(), Some("myapp://x"));
        assert!(a.quiet && a.instance == "t" && a.package.is_empty());
        // The link is data, whatever it looks like.
        let a = parse(&["--view", "--uninstall"]).unwrap();
        assert_eq!(a.view.as_deref(), Some("--uninstall"));
        assert!(!a.uninstall);
        // A quote in the link that splits the command line.
        for rest in [
            &["myapp://x", "--uninstall", "com.example.app"][..],
            &["myapp://x", "com.example.app"],
            &[],
        ] {
            let mut line = vec!["--view"];
            line.extend(rest);
            assert_eq!(parse(&line).err(), Some("link_invalid"), "{rest:?}");
        }
        assert_eq!(
            parse(&["--uninstall", "--view", "myapp://x"]).err(),
            Some("usage")
        );
        assert_eq!(
            parse(&["com.example.app", "--view", "myapp://x"]).err(),
            Some("usage")
        );
    }

    #[test]
    fn invalid_unicode_is_refused() {
        use std::os::windows::ffi::OsStringExt;
        let bad = OsString::from_wide(&[0x6d, 0xd800]);
        let r = parse_args([OsString::from("--view"), bad].into_iter());
        assert_eq!(r.err().map(|f| f.key), Some("link_invalid"));
    }
}
