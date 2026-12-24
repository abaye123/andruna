//! Windows' touch keyboard at the task windows (ADR 0271).
//!
//! The system server says that an app wants it or lets go of it; the
//! compositor of the task window, sysd's own or the app process's
//! ([`ToApp::Keyboard`], ADR 0172), asks Windows. What it says of the
//! keyboard goes to the system server, which makes Android's `ime()`
//! insets of it. An app says only how much of its own window is covered.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use andruna_compositor::compositor::WindowId;
use andruna_compositor::touch_keyboard::Cover;
use andruna_ipc::window::ToApp;

use super::{WindowManager, WindowNotice};
use crate::task_windows::WindowRun;
use crate::{info, warn};

/// A window's last request: the process and its number.
type Last = Arc<Mutex<(u32, u32)>>;

/// The last request of each window.
#[derive(Default)]
pub(super) struct Asked(Mutex<HashMap<WindowId, Last>>);

impl Asked {
    fn lock(&self) -> MutexGuard<'_, HashMap<WindowId, Last>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn forget(&self, window: WindowId) {
        self.lock().remove(&window);
    }
}

impl WindowManager {
    /// The app asks for the touch keyboard at its task window `run` or lets
    /// go of it. Requests come on threads of their own:
    /// one that a later one (`asked`) overtook is dropped.
    pub fn keyboard(&self, run: &WindowRun, asked: u32, show: bool) {
        let Some(window) = self.window_of_run(run) else {
            return;
        };
        let last = self.keyboards.lock().entry(window).or_default().clone();
        // Held while it is sent, so the window gets them in order. Only
        // this window's: an app that does not read keeps no other waiting.
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        if last.0 == run.pid && last.1 >= asked {
            return;
        }
        *last = (run.pid, asked);
        let sent = if self.brokered(window) {
            self.send(window, ToApp::Keyboard { asked, show })
        } else {
            self.running()
                .is_some_and(|c| c.show_touch_keyboard(window, asked, show).is_ok())
        };
        drop(last);
        if !sent {
            warn!("touch_keyboard_not_asked", window = window.0);
            self.keyboard_changed(window, asked, Cover::default());
        }
    }

    /// What the window's compositor says of the keyboard.
    pub(super) fn keyboard_changed(&self, window: WindowId, asked: u32, cover: Cover) {
        let task = self
            .state()
            .tasks
            .get(&window)
            .filter(|t| t.pid.is_some())
            .map(super::Task::run);
        // Without a process nobody listens yet; it hears of a keyboard that
        // is open with its first request.
        if let Some(run) = task {
            info!(
                "touch_keyboard",
                package = run.package(),
                process = run.key.process,
                window = window.0,
                asked = asked,
                visible = cover.visible,
                bottom = cover.bottom
            );
            self.notify(WindowNotice::Keyboard { run, asked, cover });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processes::Run;
    use crate::task_windows::FIRST_WINDOW;
    use crate::wm::broker::AppLink;
    use crate::wm::{TaskSpec, WindowOwner, WindowSettings};
    use andruna_ipc::window::FromApp;
    use std::io;
    use std::sync::mpsc;
    use std::time::Duration;

    const APP: &str = "org.example.typing";
    const PID: u32 = 4242;

    fn run(package: &str, pid: u32) -> WindowRun {
        window(package, pid, FIRST_WINDOW)
    }

    fn window(package: &str, pid: u32, number: u32) -> WindowRun {
        WindowRun {
            run: Run::new(package, package, pid),
            number,
        }
    }

    /// Keeps the requests the app gets.
    struct Link(Mutex<Vec<(u32, bool)>>);

    impl AppLink for Link {
        fn send(&self, m: &ToApp) -> io::Result<()> {
            if let ToApp::Keyboard { asked, show } = *m {
                self.0.lock().unwrap().push((asked, show));
            }
            Ok(())
        }
    }

    /// An app-owned window: requests go over its channel in their order,
    /// what the app says of its keyboard names its own process, and a lie
    /// cuts the window off.
    #[test]
    fn the_keyboard_of_an_app_owned_window_goes_over_its_channel() {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("andruna-wm-keyboard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("window-settings.txt"), "window_owner=app\n").unwrap();
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        let (tx, notices) = mpsc::channel();
        let tx = Mutex::new(tx);
        wm.set_listener(Some(Box::new(move |n| {
            if let WindowNotice::Keyboard { run, asked, cover } = n {
                let _ = tx.lock().unwrap().send((run, asked, cover));
            }
        })));
        let told = |asked, visible, bottom| {
            assert_eq!(
                notices.recv_timeout(Duration::from_secs(5)).unwrap(),
                (run(APP, PID), asked, Cover { visible, bottom })
            );
        };
        // It has no window: nothing to ask.
        wm.keyboard(&run(APP, PID), 1, true);
        let w = wm
            .open_task(&TaskSpec {
                package: APP.into(),
                ..Default::default()
            })
            .unwrap()
            .window;
        wm.state().tasks.get_mut(&w).unwrap().pid = Some(PID);
        // It is not connected: no keyboard.
        wm.keyboard(&run(APP, PID), 2, true);
        told(2, false, 0);
        let link = Arc::new(Link(Mutex::default()));
        wm.connect(w, link.clone()).unwrap();
        let own = crate::sys::TestWindow::new().unwrap();
        assert!(wm.app_message(w, FromApp::Created { hwnd: own.0 as u64 }));

        // 4 overtook 3; another process has no window here.
        wm.keyboard(&run(APP, PID), 4, false);
        wm.keyboard(&run(APP, PID), 3, true);
        wm.keyboard(&run(APP, PID + 1), 9, true);
        wm.keyboard(&run(APP, PID), 5, true);
        assert_eq!(*link.0.lock().unwrap(), [(4, false), (5, true)]);

        let says = |visible, bottom| {
            wm.app_message(
                w,
                FromApp::Keyboard {
                    asked: 5,
                    visible,
                    bottom,
                },
            )
        };
        assert!(says(true, 300));
        told(5, true, 300);
        assert!(says(false, 0));
        told(5, false, 0);

        // Its second window has a keyboard, and requests, of its own.
        let second = window(APP, PID, 2);
        wm.reserve(&second).unwrap();
        let w2 = wm
            .open_task(&TaskSpec {
                package: APP.into(),
                further: Some((PID, 2)),
                ..Default::default()
            })
            .unwrap()
            .window;
        let link2 = Arc::new(Link(Mutex::default()));
        wm.connect(w2, link2.clone()).unwrap();
        let own2 = crate::sys::TestWindow::new().unwrap();
        assert!(wm.app_message(
            w2,
            FromApp::Created {
                hwnd: own2.0 as u64
            }
        ));
        wm.keyboard(&second, 6, true);
        wm.keyboard(&run(APP, PID), 7, false);
        assert_eq!(*link2.0.lock().unwrap(), [(6, true)]);
        assert_eq!(link.0.lock().unwrap().last(), Some(&(7, false)));
        let shown = FromApp::Keyboard {
            asked: 6,
            visible: true,
            bottom: 200,
        };
        assert!(wm.app_message(w2, shown));
        let (visible, bottom) = (true, 200);
        assert_eq!(
            notices.recv_timeout(Duration::from_secs(5)).unwrap(),
            (second, 6, Cover { visible, bottom })
        );

        assert!(!says(false, 7), "a hidden keyboard that covers something");
        assert!(notices.try_recv().is_err());
        wm.close_package(APP, None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
