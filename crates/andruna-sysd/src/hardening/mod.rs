//! Hardening of app processes that own their task window (ADR 0172, task
//! T10 of `docs/plan/app-owned-window.md`).
//!
//! - [`job`]: every app process is in a job of its package, nested in the
//!   supervisor's kill-on-close job, with UI limits, while
//!   `window_owner = "app"`: [`crate::apps::start_host`] then starts it
//!   through [`job::launch`].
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
    apps: Mutex<HashMap<String, App>>,
}

struct App {
    pid: u32,
    look: Look,
    indicator: Option<Indicator>,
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

    fn apps(&self) -> std::sync::MutexGuard<'_, HashMap<String, App>> {
        self.apps.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The app's process exists: its windows (and those of the processes
    /// in its job) are watched from now on.
    pub fn app_started(&self, package: &str, pid: u32, job: Option<Arc<PackageJob>>, look: Look) {
        self.watcher.watch(package, pid, job);
        self.apps().insert(
            package.to_string(),
            App {
                pid,
                look,
                indicator: None,
            },
        );
    }

    /// The app reported its task window (`FromApp::Created`). Refused when
    /// the window is not a top-level window of the app's process: the
    /// handle comes from the app.
    pub fn window_created(&self, package: &str, hwnd: isize) -> io::Result<()> {
        let mut apps = self.apps();
        let app = apps
            .get_mut(package)
            .ok_or_else(|| io::Error::other("the app is not running"))?;
        let facts = win::window_facts(hwnd);
        if win::window_pid(hwnd) != app.pid || !facts.is_some_and(|f| f.top_level) {
            return Err(io::Error::other(
                "not a top-level window of the app's process",
            ));
        }
        self.watcher.sanction(package, hwnd);
        let click = self.on_location_click.clone();
        let name = package.to_string();
        app.indicator = Some(Indicator::start(
            package,
            app.pid,
            hwnd,
            app.look.clone(),
            Arc::new(move || click(&name)),
        )?);
        Ok(())
    }

    /// The location broker's report of a use by `package`.
    pub fn location_used(&self, package: &str, u: LocationUse) {
        if let Some(i) = self.apps().get(package).and_then(|a| a.indicator.as_ref()) {
            i.location_used(u);
        }
    }

    /// The bottom bar setting, the language or the indicator's name
    /// changed.
    pub fn set_look(&self, package: &str, look: Look) {
        if let Some(a) = self.apps().get_mut(package) {
            a.look = look.clone();
            if let Some(i) = &a.indicator {
                i.set_look(look);
            }
        }
    }

    /// The app's task window is gone (`FromApp::Destroyed`).
    pub fn window_destroyed(&self, package: &str) {
        let indicator = self
            .apps()
            .get_mut(package)
            .and_then(|a| a.indicator.take());
        // Joined outside the lock: the indicator's thread may be in the
        // click handler.
        drop(indicator);
        self.watcher.unsanction(package);
    }

    /// The app's process ended.
    pub fn app_exited(&self, package: &str) {
        let app = self.apps().remove(package);
        drop(app);
        self.watcher.unwatch(package);
    }

    /// The watcher (tests).
    pub fn watcher(&self) -> &Watcher {
        &self.watcher
    }

    /// What the package's indicator shows now (tests).
    pub fn indicator(&self, package: &str) -> Option<indicator::Snapshot> {
        self.apps()
            .get(package)
            .and_then(|a| a.indicator.as_ref())
            .map(Indicator::snapshot)
    }
}
