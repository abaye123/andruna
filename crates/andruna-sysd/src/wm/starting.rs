//! The splash sysd shows for a window the app process owns until the
//! app's window replaces it, and the foreground hand-over to that window
//! (ADR 0172, task T7).
//!
//! On sysd's own path the task window opens with the app's splash before
//! the app's process exists (ADR 0055). With `window_owner=app` the window
//! is the app's, created only once its process runs and has the spec. So
//! that a launch without a launcher's starting window (ADR 0165) still
//! shows the app at once (a launch from the manager, a notification, a
//! jump list entry, or the launcher while sysd runs), sysd opens the same
//! window in its own compositor without content: title bar, icon,
//! AppUserModelID, size or saved placement, and the splash. It is the app
//! window's starting window ([`proto::Spec::starting_window`], with
//! sysd's process id), handled as a launcher's is: the app's window opens
//! hidden at its place, shows above it at the app's first frame (active
//! when the splash was the foreground window), and reports `Shown`; sysd
//! then closes the splash. Both windows carry the package's
//! AppUserModelID, so the taskbar groups them under the app's one button;
//! the app's window has none while it is hidden. When a launcher brought
//! its own starting window, sysd opens no splash and passes the
//! launcher's on.
//!
//! The foreground: sysd lets the app's process take it
//! (`AllowSetForegroundWindow`) before it sends the spec, and again before
//! each `Focus` ([`super::WindowManager::focus_package`]); sysd has the
//! right while the request of the launcher or the manager that started
//! the app runs, since they pass theirs on to sysd. When the splash is
//! still the foreground window at `Shown` (Windows refused the app), sysd,
//! as the foreground process, hands the foreground to the app's window
//! itself. A `Focus` that comes while the app's window waits hidden (a
//! second launch during the first) also brings the splash forward.
//!
//! Windows may refuse the foreground to all of them (the user clicked in
//! the manager while the app started). The splash, the app's window and a
//! window a `Focus` names go above the manager's main window all the same
//! ([`super::above_manager`]).
//!
//! The user closing the splash cancels the launch, as closing the task
//! window would; the task ending, or the app being cut off for a protocol
//! violation, closes the splash and ends the launcher's wait
//! ([`super::WindowManager::wait_shown`]).

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use andruna_compositor::chrome::ChromeText;
use andruna_compositor::compositor::{Splash, StartingWindow, WindowId, WindowSpec};
use andruna_compositor::sys::{shell, win};

use super::above_manager;
use super::broker::Win32;
use super::{TaskSpec, WindowManager, WindowOpening};
use crate::{info, warn};

/// sysd's splashes, by the app-owned task window they stand in for.
#[derive(Debug, Default)]
pub(super) struct Splashes(Mutex<HashMap<WindowId, WindowId>>);

impl Splashes {
    fn lock(&self) -> MutexGuard<'_, HashMap<WindowId, WindowId>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn insert(&self, task: WindowId, splash: WindowId) {
        self.lock().insert(task, splash);
    }

    fn of(&self, task: WindowId) -> Option<WindowId> {
        self.lock().get(&task).copied()
    }

    fn take(&self, task: WindowId) -> Option<WindowId> {
        self.lock().remove(&task)
    }

    fn task_of(&self, splash: WindowId) -> Option<WindowId> {
        self.lock()
            .iter()
            .find(|(_, s)| **s == splash)
            .map(|(t, _)| *t)
    }
}

impl WindowManager {
    /// Opens sysd's splash for an app-owned task window that has no
    /// launcher's starting window: the window `spec` would open as on
    /// sysd's path, without content. Returns it and the starting window
    /// the app's window replaces; `None` when it could not open (the app's
    /// window then shows by itself).
    pub(super) fn open_splash(
        self: &Arc<Self>,
        spec: &TaskSpec,
        opening: WindowOpening,
        app_color: Option<u32>,
        label: &str,
    ) -> Option<(WindowId, StartingWindow)> {
        let opened = (|| -> io::Result<(WindowId, isize)> {
            let c = self.compositor()?;
            let splash = Splash::load(
                spec.splash_icon.as_deref().or(spec.icon.as_deref()),
                spec.splash_light,
                spec.splash_dark,
            );
            let window = c.create_window(WindowSpec {
                title: spec.title.clone(),
                bottom_bar: true,
                // The app's window brings the report button.
                chrome_text: ChromeText {
                    report: String::new(),
                    ..Self::chrome_text(label)
                },
                splash: Some(splash),
                client_size: spec.client_size,
                size_preset: opening.preset,
                placement: opening.placement,
                app_user_model_id: Some(andruna_pkg::desktop::app_user_model_id(&spec.package)),
                icon: spec.icon.clone(),
                caption_color: self.shown_color(app_color),
                ..Default::default()
            })?;
            match c.native_window(window) {
                Ok(Some(h)) => {
                    self.raise_above_manager(&spec.package, h);
                    Ok((window, h))
                }
                r => {
                    let _ = c.close(window);
                    Err(r
                        .err()
                        .unwrap_or_else(|| io::Error::other("the splash has no window handle")))
                }
            }
        })();
        match opened {
            Ok((window, hwnd)) => Some((
                window,
                StartingWindow {
                    hwnd,
                    pid: std::process::id(),
                },
            )),
            Err(e) => {
                warn!("splash_failed", package = spec.package, error = e);
                None
            }
        }
    }

    /// Puts `task`'s window above the manager's main window
    /// ([`above_manager`]).
    pub(super) fn keep_above_manager(&self, task: WindowId) {
        let package = self.state().tasks.get(&task).map(|t| t.package.clone());
        if let (Some(package), Some(h)) = (package, self.native_window(task)) {
            self.raise_above_manager(&package, h);
        }
    }

    fn raise_above_manager(&self, package: &str, hwnd: isize) {
        if above_manager::raise(hwnd) {
            info!("raised_above_manager", package = package);
        }
    }

    /// `splash` stands in for the app-owned task window `task`.
    pub(super) fn keep_splash(&self, task: WindowId, splash: WindowId) {
        self.splashes.insert(task, splash);
    }

    /// The splash of `task` while the app's window has not replaced it.
    pub(super) fn splash_of(&self, task: WindowId) -> Option<WindowId> {
        self.splashes.of(task)
    }

    /// Before the app process `pid` gets its window's spec: lets it take
    /// the foreground when its window shows or replaces its starting
    /// window, unless the spec asks for a window that does not activate.
    /// Returns whether it was let.
    pub(super) fn allow_activation(&self, task: WindowId, pid: u32) -> bool {
        let activates = self.slots().get(&task).is_some_and(|s| !s.spec.no_activate);
        if activates {
            crate::sys::allow_foreground(pid);
        }
        activates
    }

    /// Brings `task`'s splash forward (a launch while the app's window
    /// still waits to replace it); false when there is none or Windows
    /// refused.
    pub(super) fn focus_splash(&self, task: WindowId) -> bool {
        let Some(splash) = self.splash_of(task) else {
            return false;
        };
        self.running()
            .is_some_and(|c| c.focus(splash).unwrap_or(false))
    }

    /// The splash of `task` goes: the app's window replaced it
    /// (`replaced`), or the task ended or was cut off. The launcher's wait
    /// for the task window ends either way.
    pub(super) fn end_splash(&self, task: WindowId, replaced: bool) {
        if let Some(splash) = self.splashes.take(task)
            && let Some(c) = self.running()
        {
            let splash_hwnd = c.native_window(splash).ok().flatten();
            let app_hwnd = self.state().broker.hwnd(task, &Win32);
            if replaced
                && let (Some(s), Some(a)) = (splash_hwnd, app_hwnd)
                && win::is_foreground(win::Hwnd(s))
            {
                // Windows refused the app the foreground; sysd, the
                // foreground process, hands it over.
                let focused = shell::focus(win::Hwnd(a));
                info!("splash_focus_handed", window = task.0, focused = focused);
            }
            let _ = c.close(splash);
        }
        if replaced {
            self.keep_above_manager(task);
        }
        if let Some(t) = self.state().tasks.get_mut(&task) {
            t.shown = true;
        }
        self.changed.notify_all();
    }

    /// The user closed `window`: when it is a splash, the launch it stands
    /// for is cancelled as closing the task window would (the close
    /// handler stops the app, the task closes). False when `window` is no
    /// splash.
    pub(super) fn splash_close_requested(&self, window: WindowId) -> bool {
        let Some(task) = self.splashes.task_of(window) else {
            return false;
        };
        let t = self
            .state()
            .tasks
            .get(&task)
            .map(|t| (t.process.clone(), t.pid));
        if let Some((process, pid)) = t {
            info!(
                "task_window_close_requested",
                package = process.package,
                window = task.0,
                splash = window.0
            );
            let h = self
                .on_close
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(h) = h {
                // The handler may wait for the app to end.
                let _ = std::thread::Builder::new()
                    .name("task-close".into())
                    .spawn(move || h(&process, pid));
            }
        }
        self.close(task);
        // Closed with the task; also when the task was gone already.
        self.end_splash(task, false);
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use andruna_compositor::compositor::Event;
    use andruna_ipc::TaskWindowState;
    use andruna_ipc::window::{FromApp, ToApp};

    use super::super::broker::{ScriptedLink, to_proto};
    use super::super::{WindowOwner, WindowSettings};
    use super::*;
    use crate::processes::ProcessKey;

    /// A window manager whose next windows the app owns; `None` when the
    /// environment chooses sysd's windows for the whole run.
    fn app_owned(name: &str) -> Option<(Arc<WindowManager>, std::path::PathBuf)> {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return None;
        }
        let dir =
            std::env::temp_dir().join(format!("andruna-wm-starting-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("window-settings.txt"), "window_owner=app\n").unwrap();
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        Some((wm, dir))
    }

    fn task(package: &str) -> TaskSpec {
        TaskSpec {
            package: package.into(),
            title: "Splash".into(),
            client_size: Some(andruna_compositor::geom::Size::new(320, 480)),
            ..Default::default()
        }
    }

    /// The starting window in the spec the app gets when it connects.
    fn connect(wm: &WindowManager, w: WindowId) -> (Arc<ScriptedLink>, Option<StartingWindow>) {
        let link = Arc::new(ScriptedLink::default());
        wm.connect(w, link.clone()).unwrap();
        match &link.take()[..] {
            [ToApp::Spec(s)] => {
                let sw = s.starting_window.map(|sw| StartingWindow {
                    hwnd: sw.hwnd as i64 as isize,
                    pid: sw.pid,
                });
                (link, sw)
            }
            other => panic!("{other:?}"),
        }
    }

    /// Waits until the compositor no longer has `window`.
    fn gone(c: &andruna_compositor::compositor::Compositor, window: WindowId) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if matches!(c.native_window(window), Ok(None) | Err(_)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// A launch with no launcher's starting window (from the manager, a
    /// notification, a jump list entry, or the launcher while sysd runs):
    /// sysd shows the app's splash at once and names it as the app
    /// window's starting window; a second launch while the app's window
    /// waits brings the splash forward and asks the app for focus; the
    /// app's `Shown` closes the splash and ends the launcher's wait.
    #[test]
    fn sysds_splash_stands_in_until_the_app_window_replaces_it() {
        let Some((wm, dir)) = app_owned("splash") else {
            return;
        };
        let package = "org.example.splash";
        let opened = wm.open_task(&task(package)).unwrap();
        let w = opened.window;
        assert!(wm.brokered(w));
        let splash = wm.splash_of(w).expect("no splash for a launch without one");
        let c = wm.running().expect("the splash needs sysd's compositor");
        let splash_hwnd = c
            .native_window(splash)
            .unwrap()
            .expect("the splash has no window");
        // The splash carries the package's AppUserModelID, as the app's
        // window does: one taskbar button for both.
        assert_eq!(
            shell::app_user_model_id(splash_hwnd).as_deref(),
            Some(andruna_pkg::desktop::app_user_model_id(package).as_str())
        );
        // The launcher waits for the app's window.
        assert_eq!(
            wm.wait_shown(package, Duration::ZERO),
            TaskWindowState::Pending
        );

        // The app gets the splash as the window its window replaces, a
        // window of sysd's process.
        let (link, sw) = connect(&wm, w);
        assert_eq!(
            sw,
            Some(StartingWindow {
                hwnd: splash_hwnd,
                pid: std::process::id()
            })
        );
        assert_eq!(
            to_proto::starting_window(sw.unwrap()).hwnd as i64 as isize,
            splash_hwnd
        );

        // The app process runs and reports its window (here the test's
        // own, as the broker checks the owner).
        let own = crate::sys::TestWindow::new().unwrap();
        let me = std::process::id();
        assert!(wm.app_message(w, FromApp::Created { hwnd: own.0 as u64 }));
        wm.attach_app_process(w, me).unwrap();
        assert!(wm.allow_activation(w, me));

        // A second launch while the app's window waits: the app is asked
        // for the foreground (it takes it once it shows).
        assert_eq!(wm.focus_package(package), Some(true));
        assert_eq!(link.take(), vec![ToApp::Focus]);
        assert_eq!(wm.splash_of(w), Some(splash));

        // The app's window replaced the splash.
        assert!(wm.app_message(w, FromApp::Shown));
        assert_eq!(wm.splash_of(w), None);
        assert!(gone(&c, splash), "the splash stays after Shown");
        assert_eq!(
            wm.wait_shown(package, Duration::ZERO),
            TaskWindowState::Shown
        );

        assert!(wm.app_message(w, FromApp::Destroyed));
        assert_eq!(
            wm.wait_shown(package, Duration::ZERO),
            TaskWindowState::Gone
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A launch from the launcher's starting window (the launcher started
    /// sysd): sysd opens no splash and passes the launcher's window on.
    #[test]
    fn a_launchers_starting_window_is_passed_on() {
        let Some((wm, dir)) = app_owned("launcher") else {
            return;
        };
        let package = "org.example.launched";
        let own = crate::sys::TestWindow::new().unwrap();
        let launcher = StartingWindow {
            hwnd: own.0,
            pid: 4242,
        };
        wm.offer_starting_window(package, Some(launcher));
        let w = wm.open_task(&task(package)).unwrap().window;
        assert_eq!(wm.splash_of(w), None);
        let (_link, sw) = connect(&wm, w);
        assert_eq!(sw, Some(launcher));
        assert_eq!(
            wm.wait_shown(package, Duration::ZERO),
            TaskWindowState::Pending
        );
        let me = std::process::id();
        assert!(wm.app_message(w, FromApp::Created { hwnd: own.0 as u64 }));
        wm.attach_app_process(w, me).unwrap();
        assert!(wm.app_message(w, FromApp::Shown));
        assert_eq!(
            wm.wait_shown(package, Duration::ZERO),
            TaskWindowState::Shown
        );
        wm.close_package(package, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The user clicks in the manager while the app starts, so Windows
    /// refuses the app the foreground: its window shows above the manager
    /// all the same, and so does a window brought forward.
    #[test]
    fn an_app_window_shows_above_the_manager() {
        use above_manager::tests::TestWindow;
        let Some((wm, dir)) = app_owned("above") else {
            return;
        };
        let package = "org.example.above";
        let app = TestWindow::new();
        let manager = TestWindow::new();
        manager.mark(above_manager::MAIN_WINDOW_PROPERTY);
        app.below(&manager);
        let hwnd = app.0.0 as isize;
        // The launcher's starting window, so that no splash opens here.
        wm.offer_starting_window(package, Some(StartingWindow { hwnd, pid: 4242 }));
        let w = wm.open_task(&task(package)).unwrap().window;
        let (link, _) = connect(&wm, w);
        assert!(wm.app_message(w, FromApp::Created { hwnd: hwnd as u64 }));
        wm.attach_app_process(w, std::process::id()).unwrap();
        assert!(manager.is_above(&app));
        assert!(wm.app_message(w, FromApp::Shown));
        assert!(app.is_above(&manager), "the app opened behind the manager");

        app.below(&manager);
        assert_eq!(wm.focus_package(package), Some(true));
        assert_eq!(link.take(), vec![ToApp::Focus]);
        assert!(app.is_above(&manager), "the app stayed behind the manager");
        wm.close_package(package, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The user closes the splash before the app's window shows: the
    /// launch is cancelled (the close handler runs for the package and
    /// the app is asked to close), and the splash goes.
    #[test]
    fn closing_the_splash_cancels_the_launch() {
        let Some((wm, dir)) = app_owned("cancel") else {
            return;
        };
        let package = "org.example.cancelled";
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        wm.set_close_handler(Box::new(move |p: &ProcessKey, pid| {
            let _ = tx.lock().unwrap().send((p.package.clone(), pid));
        }));
        let w = wm.open_task(&task(package)).unwrap().window;
        let splash = wm.splash_of(w).expect("no splash");
        let c = wm.running().unwrap();
        let (link, _) = connect(&wm, w);
        let own = crate::sys::TestWindow::new().unwrap();
        let me = std::process::id();
        assert!(wm.app_message(w, FromApp::Created { hwnd: own.0 as u64 }));
        wm.attach_app_process(w, me).unwrap();

        // What sysd's compositor reports when the user clicks the
        // splash's close button.
        wm.handle(Event::CloseRequested { window: splash });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            (package.to_string(), Some(me))
        );
        assert_eq!(link.take(), vec![ToApp::Close]);
        assert_eq!(wm.window_of(package), None);
        assert_eq!(wm.splash_of(w), None);
        assert!(gone(&c, splash), "the splash stays after the cancel");
        // Another window's close request is not taken for a splash.
        assert!(!wm.splash_close_requested(WindowId(u64::MAX)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An app cut off for a protocol violation never replaces the splash:
    /// it closes, and the launcher stops waiting.
    #[test]
    fn a_cut_off_app_ends_the_splash() {
        let Some((wm, dir)) = app_owned("cutoff") else {
            return;
        };
        let package = "org.example.cutoff";
        let w = wm.open_task(&task(package)).unwrap().window;
        let splash = wm.splash_of(w).expect("no splash");
        let c = wm.running().unwrap();
        let _link = connect(&wm, w);
        // The app claims a window of another process.
        let own = crate::sys::TestWindow::new().unwrap();
        wm.attach_app_process(w, std::process::id() ^ 0x4000_0000)
            .unwrap();
        assert!(!wm.app_message(w, FromApp::Created { hwnd: own.0 as u64 }));
        assert_eq!(wm.splash_of(w), None);
        assert!(gone(&c, splash), "the splash stays for a cut-off app");
        assert_eq!(
            wm.wait_shown(package, Duration::ZERO),
            TaskWindowState::Shown
        );
        wm.close_package(package, None);
        assert_eq!(wm.count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
