//! The hardening of app-owned windows ([`crate::hardening`], task T10 of
//! ADR 0172) on the window manager's `window_owner=app` path:
//!
//! - the app process is known to the window watcher as soon as it exists
//!   ([`OpenedTask::hardened`], called by `apps::start_host` before the
//!   window channel starts), with its package's job;
//! - the window the app reports (`FromApp::Created`), once the broker
//!   checked it, becomes the task window the watcher leaves alone, and
//!   gets sysd's own location indicator;
//! - sysd's location broker drives that indicator
//!   ([`WindowManager::location_used`]); a click on it opens the location
//!   choice, as `FromApp::LocationIndicator` does;
//! - the window's end and the process's end let go of both.
//!
//! The watcher and the indicators start with the first app-owned window's
//! process; nothing of this runs on the default `window_owner=sysd` path.

use std::sync::Arc;

use andruna_compositor::chrome::LocationUse;

use super::broker::Win32;
use super::{OpenedTask, WindowId, WindowManager, WindowOwner};
use crate::hardening::indicator::{Look, Snapshot};
use crate::hardening::job::PackageJob;
use crate::hardening::{Hardening, LocationClick};
use crate::task_windows::FIRST_WINDOW;
use crate::{info, warn};

impl OpenedTask {
    /// The app process `pid` of an app-owned window was created, in `job`
    /// (its package's, with package jobs on): sysd watches its windows
    /// from now on. Called before [`OpenedTask::app_started`], so the
    /// process is known before it can report its window. Nothing for a
    /// window of sysd's.
    pub fn hardened(&self, pid: u32, job: Option<Arc<PackageJob>>) {
        if self.app_pipes.is_none() {
            return;
        }
        if let Some(wm) = self.wm.upgrade() {
            wm.harden_app(self.window, pid, job);
        }
    }
}

impl WindowManager {
    /// Whether app processes start in a job of their package
    /// ([`crate::hardening::job`]): with `window_owner=app` (the settings
    /// file or `ANDRUNA_WINDOW_OWNER`), the one switch of app-owned
    /// windows.
    pub fn package_jobs(&self) -> bool {
        self.window_owner() == WindowOwner::App
    }

    /// The watcher and indicators, if they run.
    fn running_hardening(&self) -> Option<Arc<Hardening>> {
        self.hardening.get().cloned().flatten()
    }

    /// The watcher and indicators, started on first use; `None` when they
    /// could not start (logged once; the window still works).
    fn start_hardening(self: &Arc<Self>) -> Option<Arc<Hardening>> {
        self.hardening
            .get_or_init(|| {
                let me = Arc::downgrade(self);
                let click: LocationClick = Arc::new(move |package: &str| {
                    if let Some(wm) = me.upgrade() {
                        wm.indicator_clicked(package);
                    }
                });
                match Hardening::start(click) {
                    Ok(h) => Some(Arc::new(h)),
                    Err(e) => {
                        warn!("app_window_hardening_failed", error = e);
                        None
                    }
                }
            })
            .clone()
    }

    /// The indicator's look for an app labeled `label`: the chrome's
    /// choices (the bottom bar is always on, ADR 0145).
    fn indicator_look(label: &str) -> Look {
        let t = Self::chrome_text(label);
        Look {
            bottom_bar: true,
            rtl: t.rtl,
            name: t.location,
        }
    }

    fn harden_app(self: &Arc<Self>, window: WindowId, pid: u32, job: Option<Arc<PackageJob>>) {
        let Some((package, title)) = self
            .state()
            .tasks
            .get(&window)
            .map(|t| (t.package.clone(), t.title.clone()))
        else {
            return;
        };
        let Some(h) = self.start_hardening() else {
            return;
        };
        h.app_started(&package, pid, job, Self::indicator_look(&title));
        info!("app_window_watched", package = package, pid = pid);
        // The window may be known already.
        self.hardening_window_created(window);
    }

    /// The broker accepted the window the app reported for `window`.
    pub(super) fn hardening_window_created(&self, window: WindowId) {
        let Some(h) = self.running_hardening() else {
            return;
        };
        let task = {
            let g = self.state();
            g.tasks
                .get(&window)
                .map(|t| (t.package.clone(), g.broker.pid(window), t.number))
        };
        let Some((package, Some(pid), number)) = task else {
            return;
        };
        // Checked again: still a window of the app's process.
        let Some(hwnd) = self.state().broker.hwnd(window, &Win32) else {
            return;
        };
        if let Err(e) = h.window_created(pid, window.0, hwnd) {
            warn!("app_window_not_hardened", package = package, error = e);
        } else if number > FIRST_WINDOW
            && let Some(u) = self.location_now(&package)
        {
            h.location_used(&package, u);
        }
    }

    /// sysd's location broker reported a use by `package`.
    pub(super) fn hardening_location_used(&self, package: &str, u: LocationUse) {
        if let Some(h) = self.running_hardening() {
            h.location_used(package, u);
        }
    }

    /// The app-owned task window `window` of the process `pid` is gone.
    pub(super) fn hardening_window_gone(&self, window: WindowId, pid: u32) {
        if let Some(h) = self.running_hardening() {
            h.window_destroyed(pid, window.0);
        }
    }

    /// The app process `pid` ended: its windows are no longer watched.
    pub fn app_exited(&self, pid: u32) {
        if let Some(h) = self.running_hardening() {
            h.app_exited(pid);
        }
    }

    /// What sysd's location indicator of `package` shows (tests and
    /// diagnostics); `None` without one.
    pub fn location_indicator(&self, package: &str) -> Option<Snapshot> {
        self.running_hardening()?.indicator(package)
    }

    /// The user clicked sysd's location indicator over `package`'s
    /// window: the location choice opens, as for
    /// `FromApp::LocationIndicator`.
    fn indicator_clicked(&self, package: &str) {
        let Some(title) = self
            .window_of(package)
            .and_then(|w| self.state().tasks.get(&w).map(|t| t.title.clone()))
        else {
            return;
        };
        info!(
            "location_choice_requested",
            package = package,
            from = "sysd_indicator"
        );
        let h = self
            .on_location_choice
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(h) = h {
            let package = package.to_string();
            let _ = std::thread::Builder::new()
                .name("location-choice".into())
                .spawn(move || h(&package, &title));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use andruna_ipc::window::{self as proto, FromApp, ToApp};

    use super::super::{TaskSpec, WindowSettings};
    use super::*;

    fn settings(name: &str, text: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("andruna-wm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("window-settings.txt"), text).unwrap();
        dir
    }

    /// One switch: `window_owner=app` in the settings file (and the
    /// default) turns package jobs on, `sysd` leaves them off.
    #[test]
    fn package_jobs_follow_the_window_owner_setting() {
        if WindowOwner::from_env().is_some() {
            return;
        }
        let wm = WindowManager::new();
        assert!(wm.package_jobs());
        let dir = settings("jobs", "window_owner=app\n");
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        assert!(wm.package_jobs());
        std::fs::write(dir.join("window-settings.txt"), "window_owner=sysd\n").unwrap();
        assert!(!wm.package_jobs());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn wait_for<T>(mut f: impl FnMut() -> Option<T>) -> Option<T> {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if let Some(v) = f() {
                return Some(v);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    /// The app-owned path as `start_host` drives it: the process is
    /// watched, the window it reports gets sysd's location indicator,
    /// which sysd's location broker turns on, and which goes with the
    /// window.
    #[test]
    fn an_app_owned_window_gets_sysd_location_indicator() {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let dir = settings("hardened", "window_owner=app\n");
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        let package = "org.example.hardened";
        let mut opened = wm
            .open_task(&TaskSpec {
                package: package.into(),
                title: "Hardened".into(),
                ..Default::default()
            })
            .unwrap();
        let w = opened.window;
        let me = std::process::id();
        opened.hardened(me, None);
        assert!(wm.running_hardening().is_some());
        let (mut from_sysd, mut to_sysd) = opened.app_pipes.take().unwrap();
        wm.serve_app(w, me);
        match proto::recv_to_app(&mut from_sysd).unwrap() {
            Some(ToApp::Spec(s)) => assert_eq!(s.title, "Hardened"),
            m => panic!("{m:?}"),
        }
        // No indicator before the app reports its window.
        assert_eq!(wm.location_indicator(package), None);
        let own = crate::sys::TestWindow::new().unwrap();
        let send = |w: &mut std::io::PipeWriter, m: FromApp| proto::send(w, &m.encode()).unwrap();
        send(&mut to_sysd, FromApp::Created { hwnd: own.0 as u64 });
        let snap = wait_for(|| wm.location_indicator(package)).expect("sysd's indicator");
        assert!(!snap.on);
        assert_eq!(snap.shown, None);

        // sysd's location broker, not the app, turns it on.
        wm.location_used(
            package,
            LocationUse::Position {
                hold: Duration::from_secs(5),
            },
        );
        assert!(wm.location_indicator(package).unwrap().on);
        wm.location_used(package, LocationUse::Stopped);
        assert!(!wm.location_indicator(package).unwrap().on);
        // An app that only polls its last known position (what the
        // supervisor reports for it): on as well.
        let last = LocationUse::Position {
            hold: Duration::ZERO,
        };
        wm.location_used(package, last);
        assert!(wm.location_indicator(package).unwrap().on);
        wm.location_used(package, last);
        assert!(wm.location_indicator(package).unwrap().on);
        wm.location_used(package, LocationUse::Stopped);
        assert!(!wm.location_indicator(package).unwrap().on);

        send(&mut to_sysd, FromApp::Destroyed);
        assert!(wm.wait_closed(w, Duration::from_secs(5)));
        assert_eq!(wm.location_indicator(package), None);
        wm.app_exited(me);
        drop(own);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
