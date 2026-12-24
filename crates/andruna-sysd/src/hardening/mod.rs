//! Hardening of app processes that own their task window (ADR 0172, task
//! T10 of `docs/plan/app-owned-window.md`).
//!
//! - [`job`]: every app process is in a job of its package, nested in the
//!   supervisor's kill-on-close job, with UI limits, while
//!   `window_owner = "app"`: [`crate::apps::start_host`] then starts it
//!   through [`job::launch`].
//! - [`browser`]: which of the job's processes are WebView2's.
//! - [`watcher`]: sysd watches the top-level windows an app shows besides
//!   its task window, takes `WS_EX_TOPMOST` from them and hides the ones
//!   that cover a monitor.
//! - [`indicator`]: the location indicator of an app-owned window is a
//!   small window of sysd over the app's window, driven by sysd's location
//!   broker, so an app cannot leave it out.
//! - [`Hardening`]: the watcher and the indicators behind the calls the
//!   window manager makes for an app-owned window (`crate::wm`'s
//!   `hardened` module); the window procedure's part (it ignores posted
//!   input) is `andruna_compositor::sys::input_guard`.
//!
//! All `unsafe` code of the module is in `win`.

pub mod browser;
pub mod indicator;
pub mod job;
pub mod watcher;
pub(crate) mod win;

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use andruna_compositor::chrome::LocationUse;

use indicator::{Indicator, Look};
use job::PackageJob;
use watcher::Watcher;

/// Called with the package whose location indicator the user clicked.
pub type LocationClick = Arc<dyn Fn(&str) + Send + Sync>;

/// The watcher and the location indicators of the apps that own their
/// window. The window broker calls, per app:
///
/// 1. [`Hardening::app_started`] when the process exists;
/// 2. [`Hardening::window_created`] for `FromApp::Created`;
/// 3. [`Hardening::location_used`] where the location broker reports a use
///    (beside `ToApp::LocationUsed`), [`Hardening::set_look`] when the
///    bottom bar setting or the language changes;
/// 4. [`Hardening::window_destroyed`] for `FromApp::Destroyed` and
///    [`Hardening::app_exited`] when the process ended.
pub struct Hardening {
    watcher: Watcher,
    on_location_click: LocationClick,
    /// By the process that has the window: a package can have several (ADR
    /// 0262).
    apps: Mutex<HashMap<u32, App>>,
}

struct App {
    package: String,
    look: Look,
    /// Of each of its task windows, by the window manager's number: the
    /// window and its indicator.
    windows: HashMap<u64, (isize, Indicator)>,
}

impl Hardening {
    /// Starts the watcher. `on_location_click` runs on an indicator's
    /// thread: it must not block.
    pub fn start(on_location_click: LocationClick) -> io::Result<Self> {
        Ok(Self {
            watcher: Watcher::start(None)?,
            on_location_click,
            apps: Mutex::new(HashMap::new()),
        })
    }

    fn apps(&self) -> std::sync::MutexGuard<'_, HashMap<u32, App>> {
        self.apps.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The app's process exists: its windows (and those of the processes
    /// in its job) are watched from now on.
    pub fn app_started(&self, package: &str, pid: u32, job: Option<Arc<PackageJob>>, look: Look) {
        let mut apps = self.apps();
        if apps.contains_key(&pid) {
            // It gets a further window (ADR 0270).
            self.watcher.expect(pid);
            return;
        }
        self.watcher.watch(package, pid, job);
        apps.insert(
            pid,
            App {
                package: package.to_string(),
                look,
                windows: HashMap::new(),
            },
        );
    }

    /// The app reported its task window `window` (`FromApp::Created`). Refused when
    /// the window is not a top-level window of the app's process: the
    /// handle comes from the app.
    pub fn window_created(&self, pid: u32, window: u64, hwnd: isize) -> io::Result<()> {
        let mut apps = self.apps();
        let app = apps
            .get_mut(&pid)
            .ok_or_else(|| io::Error::other("the app is not running"))?;
        let facts = win::window_facts(hwnd);
        if win::window_pid(hwnd) != pid || !facts.is_some_and(|f| f.top_level) {
            return Err(io::Error::other(
                "not a top-level window of the app's process",
            ));
        }
        self.watcher.sanction(pid, hwnd);
        let click = self.on_location_click.clone();
        let name = app.package.clone();
        let indicator = Indicator::start(
            &app.package,
            pid,
            hwnd,
            app.look.clone(),
            Arc::new(move || click(&name)),
        )?;
        app.windows.insert(window, (hwnd, indicator));
        Ok(())
    }

    /// The location broker's report of a use by `package`.
    pub fn location_used(&self, package: &str, u: LocationUse) {
        for a in self.apps().values().filter(|a| a.package == package) {
            for (_, i) in a.windows.values() {
                i.location_used(u);
            }
        }
    }

    /// The bottom bar setting, the language or the indicator's name
    /// changed.
    pub fn set_look(&self, package: &str, look: Look) {
        for a in self.apps().values_mut().filter(|a| a.package == package) {
            a.look = look.clone();
            for (_, i) in a.windows.values() {
                i.set_look(look.clone());
            }
        }
    }

    /// The task window `window` of the process `pid` is gone
    /// (`FromApp::Destroyed`).
    pub fn window_destroyed(&self, pid: u32, window: u64) {
        let gone = self
            .apps()
            .get_mut(&pid)
            .and_then(|a| a.windows.remove(&window));
        let Some((hwnd, indicator)) = gone else {
            return;
        };
        // Joined outside the lock: the indicator's thread may be in the
        // click handler.
        drop(indicator);
        self.watcher.unsanction(pid, hwnd);
    }

    /// The app's process `pid` ended.
    pub fn app_exited(&self, pid: u32) {
        let app = self.apps().remove(&pid);
        drop(app);
        self.watcher.unwatch(pid);
    }

    /// The watcher (tests).
    pub fn watcher(&self) -> &Watcher {
        &self.watcher
    }

    /// What the package's indicator shows now (tests).
    pub fn indicator(&self, package: &str) -> Option<indicator::Snapshot> {
        self.apps()
            .values()
            .filter(|a| a.package == package)
            .find_map(|a| a.windows.values().next())
            .map(|(_, i)| i.snapshot())
    }
}
