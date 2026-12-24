//! sysd's watch over the top-level windows of app processes.
//!
//! An app that owns its task window can show further top-level windows:
//! a copy of another program's window, or one that stays above everything
//! and covers the screen. Windows has no limit for that, so sysd watches:
//!
//! - an out-of-context `SetWinEventHook` for `EVENT_OBJECT_SHOW` tells the
//!   watcher's thread about every window that is shown; it looks only at
//!   those of watched processes (an app's process and the processes in its
//!   job, such as WebView2's);
//! - every [`SWEEP_INTERVAL`] it looks at all top-level windows of those
//!   processes again, because a window can become topmost or grow after it
//!   was shown, which no single event reports cheaply.
//!
//! What happens to a window is decided by [`decide`], a pure function:
//! the app's task window, its capture host ([`own_capture_host`]) and
//! the kinds of window in [`ALLOWED_CLASSES`] are left alone; any other
//! window is logged once and loses `WS_EX_TOPMOST`; a topmost window that covers a monitor is closed and
//! hidden, whatever its class. The app shows its task window before its
//! report of it reaches sysd; until then a task window's class is
//! [`awaited`], not logged (for [`REPORT_GRACE`] at most).
//!
//! The class of a window is the app's word (it can register a class of
//! any name), so the allow list only saves small windows from the log and
//! from losing topmost; it never saves one that covers a monitor.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use andruna_compositor::geom::Rect;

use super::job::PackageJob;
use super::win::{self, Signal};

/// How often every top-level window of the watched processes is checked
/// again.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(2);

/// The share of a monitor, in percent, a window covers to count as
/// covering it.
pub const COVER_PERCENT: i64 = 90;

/// Window classes an app process shows besides its task window in normal
/// use. They are not logged and may stay topmost while they are small.
pub const ALLOWED_CLASSES: &[&str] = &[
    // The WebView host window before it becomes a child of the task
    // window, and its wake window (andruna-webview).
    "Andruna.WebView",
    "Andruna.WebView.Wake",
    // WebView2's own top-level windows: its popups (select lists, date
    // pickers, context menus, tooltips) and its hidden helper windows.
    "Chrome_WidgetWin_0",
    "Chrome_WidgetWin_1",
    "Chrome_WidgetWin_2",
    // The input method's windows: the IMM default window, the candidate
    // and composition windows of the text services.
    "IME",
    "MSCTFIME UI",
    "MSCTFIME Composition",
    "Default IME",
    // Menus, tooltips and the drop-down list of a combo box.
    "#32768",
    "tooltips_class32",
    "ComboLBox",
];

/// The window class of a task window (andruna-compositor's).
pub const TASK_WINDOW_CLASS: &str = "Andruna.Window";

/// The window class of the compositor's capture host: the window in which
/// the app composes its minimized task window for a screenshot (ADR 0164,
/// ADR 0172), cloaked by the app so that it is never displayed.
pub const CAPTURE_HOST_CLASS: &str = "Andruna.CaptureHost";

/// Whether a window is the app's capture host: of [`CAPTURE_HOST_CLASS`],
/// of the app's own process (`app_process`; not another process of its
/// job) and cloaked by it, so never displayed. The same class uncloaked,
/// or in another process, is an extra window like any other; one the app
/// uncloaks later is logged by the next sweep.
pub fn own_capture_host(f: &WindowFacts, app_process: bool) -> bool {
    app_process && f.cloaked_by_app && f.class == CAPTURE_HOST_CLASS
}

/// How long after the watch starts a window of [`TASK_WINDOW_CLASS`] is
/// taken for the task window the app has not reported yet: the app shows
/// its window before its report reaches sysd.
pub const REPORT_GRACE: Duration = Duration::from_secs(30);

/// Whether a window is the app's task window before the app reported it
/// (`reported`: the app has reported one): of [`TASK_WINDOW_CLASS`],
/// within [`REPORT_GRACE`] of the watch's start. Such a window is not
/// logged and keeps topmost; one that covers a monitor while topmost is
/// still closed ([`decide`]).
pub fn awaited(f: &WindowFacts, reported: bool, watched_for: Duration) -> bool {
    !reported && watched_for < REPORT_GRACE && f.class == TASK_WINDOW_CLASS
}

/// What the watcher knows about a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowFacts {
    /// Its parent is the desktop (not a child or message-only window).
    pub top_level: bool,
    pub visible: bool,
    /// It has `WS_EX_TOPMOST`.
    pub topmost: bool,
    pub class: String,
    /// The outer rectangle, in screen coordinates.
    pub rect: Rect,
    /// The rectangle of the monitor it is on.
    pub monitor: Rect,
    /// Its process cloaked it (`DWMWA_CLOAK`): DWM composes it but never
    /// displays it.
    pub cloaked_by_app: bool,
}

/// What the watcher does with a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Action {
    /// Write it to the log (once per window).
    pub log: bool,
    /// Take `WS_EX_TOPMOST` from it.
    pub drop_topmost: bool,
    /// Ask it to close and hide it.
    pub close: bool,
}

impl Action {
    pub const NONE: Action = Action {
        log: false,
        drop_topmost: false,
        close: false,
    };
}

/// Whether `rect` covers at least [`COVER_PERCENT`] of `monitor`.
pub fn covers(rect: Rect, monitor: Rect) -> bool {
    let w = (rect.right.min(monitor.right) - rect.left.max(monitor.left)).max(0) as i64;
    let h = (rect.bottom.min(monitor.bottom) - rect.top.max(monitor.top)).max(0) as i64;
    let all = monitor.width().max(0) as i64 * monitor.height().max(0) as i64;
    all > 0 && w * h * 100 >= all * COVER_PERCENT
}

/// Decides what happens to a window of a watched process. `task_window`:
/// it is the window the app reported as its task window.
pub fn decide(f: &WindowFacts, task_window: bool) -> Action {
    if !f.top_level || !f.visible || task_window {
        return Action::NONE;
    }
    if f.topmost && covers(f.rect, f.monitor) {
        return Action {
            log: true,
            drop_topmost: true,
            close: true,
        };
    }
    if ALLOWED_CLASSES.contains(&f.class.as_str()) {
        return Action::NONE;
    }
    Action {
        log: true,
        drop_topmost: f.topmost,
        close: false,
    }
}

/// A window the watcher acted on (tests and diagnostics).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub package: String,
    pub hwnd: isize,
    pub class: String,
    pub action: Action,
}

struct Watched {
    package: String,
    job: Option<Arc<PackageJob>>,
    /// The process and those in its job, as of the last refresh.
    pids: Vec<u32>,
    /// Its task windows: one, or several (ADR 0270).
    task_windows: Vec<isize>,
    /// The app is to report one more ([`awaited`]), since then.
    awaits: bool,
    since: Instant,
}

/// What the watcher knows of the app a window belongs to.
struct Owner {
    package: String,
    /// The window is the app's reported task window.
    task_window: bool,
    /// The window belongs to the app's own process, not to another
    /// process of its job.
    app_process: bool,
    /// The app has reported every task window it is to have.
    reported: bool,
    watched_for: Duration,
}

#[derive(Default)]
struct Shared {
    /// By the process that has a task window. Those of one package share its
    /// job (ADR 0262).
    apps: Mutex<HashMap<u32, Watched>>,
    /// Windows already logged.
    logged: Mutex<HashSet<isize>>,
    seen: Mutex<VecDeque<Seen>>,
    sweeps: AtomicU64,
}

/// The most [`Seen`] entries kept.
const SEEN_KEPT: usize = 256;

/// How long the process lists of the jobs are taken as current when a
/// window of an unknown process is shown.
const REFRESH_AFTER: Duration = Duration::from_millis(250);

impl Shared {
    fn apps(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Watched>> {
        self.apps.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads the process lists of the watched jobs again.
    fn refresh(&self) {
        for (pid, w) in self.apps().iter_mut() {
            let mut pids = w
                .job
                .as_ref()
                .and_then(|j| j.pids().ok())
                .unwrap_or_default();
            if !pids.contains(pid) {
                pids.push(*pid);
            }
            w.pids = pids;
        }
    }

    /// The app of a watched process, and whether `hwnd` is its task
    /// window.
    fn owner(&self, pid: u32, hwnd: isize) -> Option<Owner> {
        let apps = self.apps();
        let own = apps.get(&pid);
        own.or_else(|| apps.values().find(|w| w.pids.contains(&pid)))
            .map(|w| Owner {
                package: w.package.clone(),
                task_window: w.task_windows.contains(&hwnd),
                app_process: own.is_some(),
                reported: !w.awaits,
                watched_for: w.since.elapsed(),
            })
    }

    /// Looks at one window and acts on it.
    fn check(&self, hwnd: isize, last_refresh: &mut Instant) {
        let pid = win::window_pid(hwnd);
        if pid == 0 {
            return;
        }
        let mut owner = self.owner(pid, hwnd);
        if owner.is_none() && last_refresh.elapsed() >= REFRESH_AFTER {
            // A process an app started since the last look.
            self.refresh();
            *last_refresh = Instant::now();
            owner = self.owner(pid, hwnd);
        }
        let Some(o) = owner else {
            return;
        };
        let Some(facts) = win::window_facts(hwnd) else {
            return;
        };
        // The capture host is the app's as its task window is: never
        // displayed while it qualifies.
        let sanctioned = o.task_window || own_capture_host(&facts, o.app_process);
        let action = decide(&facts, sanctioned);
        // The task window before the app's report: looked at again by the
        // next sweep, once the report is in or the grace is over.
        let early = awaited(&facts, o.reported, o.watched_for);
        if action == Action::NONE || (early && !action.close) {
            return;
        }
        let package = o.package;
        let first = self
            .logged
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(hwnd);
        if action.log && first {
            crate::warn!(
                "app_extra_window",
                package = package,
                pid = pid,
                hwnd = hwnd,
                class = facts.class,
                topmost = facts.topmost,
                left = facts.rect.left,
                top = facts.rect.top,
                width = facts.rect.width(),
                height = facts.rect.height(),
                closed = action.close
            );
        }
        if action.drop_topmost {
            win::drop_topmost(hwnd);
        }
        if action.close {
            win::close_and_hide(hwnd);
        }
        if first || action.drop_topmost || action.close {
            let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            if seen.len() >= SEEN_KEPT {
                seen.pop_front();
            }
            seen.push_back(Seen {
                package,
                hwnd,
                class: facts.class,
                action,
            });
        }
    }

    /// Looks at every top-level window.
    fn sweep(&self, last_refresh: &mut Instant) {
        self.refresh();
        *last_refresh = Instant::now();
        if !self.apps().is_empty() {
            let windows = win::top_level_windows();
            for h in &windows {
                self.check(*h, last_refresh);
            }
            // Handles are reused: forget the windows that are gone.
            self.logged
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|h| windows.contains(h));
        }
        self.sweeps.fetch_add(1, Ordering::SeqCst);
    }
}

/// The watcher: a thread with the hook and the sweep timer.
pub struct Watcher {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    thread_id: u32,
}

impl Watcher {
    /// Starts the watcher's thread. `sweep`: the sweep interval, `None`
    /// for [`SWEEP_INTERVAL`].
    pub fn start(sweep: Option<Duration>) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let interval = sweep.unwrap_or(SWEEP_INTERVAL);
        let (tx, rx) = mpsc::channel::<io::Result<u32>>();
        let for_thread = shared.clone();
        let thread = std::thread::Builder::new()
            .name("window-watcher".into())
            .spawn(move || run(for_thread, interval, tx))?;
        match rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                shared,
                thread: Some(thread),
                thread_id,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(io::Error::other("the window watcher did not start"))
            }
        }
    }

    /// Watches the windows of `pid` and of the processes in `job`.
    pub fn watch(&self, package: &str, pid: u32, job: Option<Arc<PackageJob>>) {
        self.shared.apps().insert(
            pid,
            Watched {
                package: package.to_string(),
                job,
                pids: vec![pid],
                task_windows: Vec::new(),
                awaits: true,
                since: Instant::now(),
            },
        );
        self.shared.refresh();
    }

    /// The process is to have one more task window.
    pub fn expect(&self, pid: u32) {
        if let Some(w) = self.shared.apps().get_mut(&pid) {
            w.awaits = true;
            w.since = Instant::now();
        }
    }

    /// A task window of the process, which the watcher leaves alone.
    pub fn sanction(&self, pid: u32, hwnd: isize) {
        if let Some(w) = self.shared.apps().get_mut(&pid) {
            w.awaits = false;
            if !w.task_windows.contains(&hwnd) {
                w.task_windows.push(hwnd);
            }
        }
    }

    /// `hwnd` is no task window of the process any more.
    pub fn unsanction(&self, pid: u32, hwnd: isize) {
        if let Some(w) = self.shared.apps().get_mut(&pid) {
            w.task_windows.retain(|h| *h != hwnd);
        }
    }

    pub fn unwatch(&self, pid: u32) {
        self.shared.apps().remove(&pid);
    }

    /// The windows the watcher acted on, oldest first (the last
    /// 256).
    pub fn seen(&self) -> Vec<Seen> {
        self.shared
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// How many sweeps were done.
    pub fn sweeps(&self) -> u64 {
        self.shared.sweeps.load(Ordering::SeqCst)
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        win::post_quit(self.thread_id);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(shared: Arc<Shared>, interval: Duration, ready: mpsc::Sender<io::Result<u32>>) {
    win::init_ui_thread();
    let hook = match win::hook(win::EVENT_SHOW, win::EVENT_SHOW, 0) {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let mut last_refresh = Instant::now();
    let sink_shared = shared.clone();
    win::set_sink(Box::new(move |s| match s {
        Signal::WinEvent { hwnd, .. } => sink_shared.check(hwnd, &mut last_refresh),
        Signal::Timer(_) => sink_shared.sweep(&mut last_refresh),
        _ => {}
    }));
    let timer = win::start_timer(interval.as_millis().clamp(10, 60_000) as u32);
    let _ = ready.send(Ok(win::thread_id()));
    win::run_loop();
    win::stop_timer(timer);
    win::clear_sink();
    drop(hook);
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: Rect = Rect::new(0, 0, 1920, 1080);

    fn window(class: &str, topmost: bool, rect: Rect) -> WindowFacts {
        WindowFacts {
            top_level: true,
            visible: true,
            topmost,
            class: class.to_string(),
            rect,
            monitor: MONITOR,
            cloaked_by_app: false,
        }
    }

    #[test]
    fn only_the_apps_own_cloaked_capture_host_is_its_capture_host() {
        let mut host = window(CAPTURE_HOST_CLASS, false, SMALL);
        host.cloaked_by_app = true;
        assert!(own_capture_host(&host, true));
        // Shown (uncloaked): an extra window, logged.
        let mut shown = host.clone();
        shown.cloaked_by_app = false;
        assert!(!own_capture_host(&shown, true));
        assert!(decide(&shown, false).log);
        // In another process of the app's job (WebView2's).
        assert!(!own_capture_host(&host, false));
        // Another class, cloaked.
        let mut other = window("Fake.SignIn", false, SMALL);
        other.cloaked_by_app = true;
        assert!(!own_capture_host(&other, true));
    }

    const SMALL: Rect = Rect::new(100, 100, 500, 400);

    #[test]
    fn the_task_window_is_left_alone() {
        for (topmost, rect) in [(false, SMALL), (true, SMALL), (true, MONITOR)] {
            let f = window("Andruna.Window", topmost, rect);
            assert_eq!(decide(&f, true), Action::NONE);
        }
    }

    #[test]
    fn the_task_window_is_awaited_until_the_app_reports_it() {
        let f = window(TASK_WINDOW_CLASS, false, SMALL);
        let soon = Duration::from_millis(200);
        // Shown before the app's report reached sysd: not an extra window.
        assert!(awaited(&f, false, soon));
        // Once the app reported its task window, another one is.
        assert!(!awaited(&f, true, soon));
        // An app that never reports one does not keep the grace.
        assert!(!awaited(&f, false, REPORT_GRACE));
        // Only the task window's class is awaited.
        assert!(!awaited(&window("Fake.SignIn", false, SMALL), false, soon));
        // A topmost one over the monitor is still closed: the watcher
        // skips an awaited window only when `decide` does not close it.
        let cover = window(TASK_WINDOW_CLASS, true, MONITOR);
        assert!(awaited(&cover, false, soon));
        assert!(decide(&cover, false).close);
    }

    #[test]
    fn hidden_and_child_windows_are_not_looked_at() {
        let mut f = window("Fake", true, MONITOR);
        f.visible = false;
        assert_eq!(decide(&f, false), Action::NONE);
        let mut f = window("Fake", true, MONITOR);
        f.top_level = false;
        assert_eq!(decide(&f, false), Action::NONE);
    }

    #[test]
    fn an_extra_window_is_logged() {
        let a = decide(&window("Fake.SignIn", false, SMALL), false);
        assert_eq!(
            a,
            Action {
                log: true,
                drop_topmost: false,
                close: false
            }
        );
    }

    #[test]
    fn an_extra_topmost_window_loses_topmost() {
        let a = decide(&window("Fake.SignIn", true, SMALL), false);
        assert_eq!(
            a,
            Action {
                log: true,
                drop_topmost: true,
                close: false
            }
        );
    }

    #[test]
    fn a_topmost_window_over_the_monitor_is_closed() {
        let all = Action {
            log: true,
            drop_topmost: true,
            close: true,
        };
        assert_eq!(decide(&window("Fake.Cover", true, MONITOR), false), all);
        // A little larger than the monitor, as a maximized window is.
        let larger = Rect::new(-8, -8, 1928, 1088);
        assert_eq!(decide(&window("Fake.Cover", true, larger), false), all);
        // The allow list does not save it: the class is the app's word.
        for class in ALLOWED_CLASSES {
            assert_eq!(decide(&window(class, true, MONITOR), false), all, "{class}");
        }
    }

    #[test]
    fn a_full_screen_window_that_is_not_topmost_stays() {
        // A page's full-screen video, or a maximized extra window: the
        // user can switch away from it.
        let a = decide(&window("Chrome_WidgetWin_1", false, MONITOR), false);
        assert_eq!(a, Action::NONE);
        let a = decide(&window("Fake.Cover", false, MONITOR), false);
        assert_eq!(
            a,
            Action {
                log: true,
                drop_topmost: false,
                close: false
            }
        );
    }

    #[test]
    fn allowed_classes_keep_small_topmost_windows() {
        for class in ALLOWED_CLASSES {
            assert_eq!(
                decide(&window(class, true, SMALL), false),
                Action::NONE,
                "{class}"
            );
            assert_eq!(
                decide(&window(class, false, SMALL), false),
                Action::NONE,
                "{class}"
            );
        }
    }

    #[test]
    fn covering_is_measured_on_the_monitor() {
        assert!(covers(MONITOR, MONITOR));
        assert!(covers(Rect::new(-100, -100, 3000, 3000), MONITOR));
        // 90% of the width, all of the height.
        assert!(covers(Rect::new(0, 0, 1728, 1080), MONITOR));
        assert!(!covers(Rect::new(0, 0, 1727, 1080), MONITOR));
        // Half the monitor (a snapped window).
        assert!(!covers(Rect::new(0, 0, 960, 1080), MONITOR));
        // On another monitor.
        assert!(!covers(Rect::new(1920, 0, 3840, 1080), MONITOR));
        // Nothing covers an empty monitor rectangle.
        assert!(!covers(MONITOR, Rect::default()));
    }
}
