//! What an app drags itself (`View.startDragAndDrop`, ADR 0274), in the
//! compositor of its task window.
//!
//! The system server asks for the drag ([`crate::drag::Windows`]); sysd
//! starts it in the window's compositor: its own, or the app process's
//! ([`ToApp::StartDrag`], ADR 0172). From then on the compositor says what
//! the pointer does ([`FromApp::Drag`]), and that goes on as the drag's
//! steps. sysd names the drag and the process on them: an app says only
//! where its own pointer is.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use andruna_compositor::app_drag::DragMotion;
use andruna_compositor::compositor::{DragSpec, SurfaceId, WindowId};
use andruna_ipc::broker::{Clip, DragStep};
use andruna_ipc::window::{self as proto, FromApp, ToApp};

use super::WindowManager;
use crate::drag::{OwnDrag, Windows};
use crate::task_windows::WindowKey;
use crate::{info, warn};

/// How long the start may take: the app's thread waits for it.
const START_TIMEOUT: Duration = Duration::from_secs(2);

/// Hears a drag's steps: its number and the window it is in.
pub type DragHandler = dyn Fn(u64, &WindowKey, DragStep) + Send + Sync;

/// The drags under way.
#[derive(Default)]
pub(super) struct AppDrags {
    /// By window, the drag and its place.
    current: Mutex<HashMap<WindowId, (u64, WindowKey)>>,
    handler: Mutex<Option<Arc<DragHandler>>>,
}

impl AppDrags {
    fn current(&self) -> MutexGuard<'_, HashMap<WindowId, (u64, WindowKey)>> {
        self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tell(&self, drag: u64, process: &WindowKey, step: DragStep) {
        let h = self
            .handler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(h) = h {
            h(drag, process, step);
        }
    }

    fn take(&self, window: WindowId, drag: u64) -> bool {
        let mut g = self.current();
        let mine = g.get(&window).is_some_and(|(d, _)| *d == drag);
        if mine {
            g.remove(&window);
        }
        mine
    }
}

/// The step sysd's own compositor reports.
pub(super) fn step_of(m: DragMotion) -> DragStep {
    match m {
        DragMotion::Move { x, y } => DragStep::Move { x, y },
        DragMotion::Leave => DragStep::Leave,
        DragMotion::Drop { x, y } => drop_at(x, y),
        DragMotion::Cancel => DragStep::End,
    }
}

/// The step an app's compositor reports.
pub(super) fn step_of_app(m: proto::DragMotion) -> DragStep {
    match m {
        proto::DragMotion::Move { x, y } => DragStep::Move { x, y },
        proto::DragMotion::Leave => DragStep::Leave,
        proto::DragMotion::Drop { x, y } => drop_at(x, y),
        proto::DragMotion::Cancel => DragStep::End,
    }
}

/// The system server has what is dragged.
fn drop_at(x: i32, y: i32) -> DragStep {
    DragStep::Drop {
        x,
        y,
        clip: Clip::default(),
    }
}

impl WindowManager {
    /// Who hears the steps of apps' own drags.
    pub fn set_drag_handler(&self, h: Arc<DragHandler>) {
        *self.drags.handler.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }

    /// The drag in `window` did `step`.
    pub(super) fn app_dragged(&self, window: WindowId, step: DragStep) {
        let of = self.drags.current().get(&window).cloned();
        if let Some((drag, process)) = of {
            self.drags.tell(drag, &process, step);
        }
    }

    /// `window` is gone, or its app is not heard any more: so is its drag.
    pub(super) fn drag_window_gone(&self, window: WindowId) {
        let of = self.drags.current().remove(&window);
        if let Some((drag, process)) = of {
            self.drags.tell(drag, &process, DragStep::End);
        }
    }

    fn start_drag_in(&self, window: WindowId, d: &OwnDrag) -> Option<(i32, i32)> {
        if !self.brokered(window) {
            let spec = DragSpec {
                device: d.device,
                pointer: d.pointer,
                shadow: (d.shadow != 0).then_some(SurfaceId(d.shadow)),
                hot: d.hot,
                opacity: f32::from(d.per_mille) / 1000.0,
            };
            return self.running()?.start_drag(window, spec).ok()?;
        }
        let answer = self.ask(window, START_TIMEOUT, |id| ToApp::StartDrag {
            id,
            device: d.device,
            pointer: d.pointer,
            shadow: d.shadow,
            hot: d.hot,
            per_mille: d.per_mille,
        });
        match answer {
            Ok(FromApp::DragStarted { at, .. }) => at,
            Ok(_) => None,
            Err(e) => {
                warn!("app_drag_not_started", window = window.0, error = e);
                // It may still start.
                self.send(window, ToApp::EndDrag);
                None
            }
        }
    }

    fn end_drag_in(&self, window: WindowId) {
        if self.brokered(window) {
            self.send(window, ToApp::EndDrag);
        } else if let Some(c) = self.running() {
            let _ = c.end_drag(window);
        }
    }
}

impl Windows for WindowManager {
    fn start_drag(&self, process: &WindowKey, drag: u64, d: &OwnDrag) -> Option<(i32, i32)> {
        // The picture's surface is in the window the drag starts in.
        let d = &OwnDrag {
            shadow: process.local_surface(d.shadow)?,
            ..*d
        };
        let window = self
            .windows_of(&process.package)
            .into_iter()
            .find(|w| self.key_of(*w).as_ref() == Some(process))?;
        {
            // Before the compositor hears of it: its first steps may come
            // before its answer.
            let mut g = self.drags.current();
            if g.contains_key(&window) {
                return None;
            }
            g.insert(window, (drag, process.clone()));
        }
        let at = self.start_drag_in(window, d);
        if at.is_none() {
            self.drags.take(window, drag);
        } else {
            info!("app_drag_started", process = process, window = window.0);
        }
        at
    }

    fn end_drag(&self, drag: u64) {
        let window = self
            .drags
            .current()
            .iter()
            .find(|(_, (d, _))| *d == drag)
            .map(|(w, _)| *w);
        if let Some(w) = window
            && self.drags.take(w, drag)
        {
            self.end_drag_in(w);
        }
    }

    fn end_drags(&self) {
        let all: Vec<WindowId> = self.drags.current().drain().map(|(w, _)| w).collect();
        for w in all {
            self.end_drag_in(w);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processes::ProcessKey;
    use crate::wm::broker::AppLink;
    use crate::wm::{TaskSpec, WindowOwner, WindowSettings};
    use std::io;
    use std::sync::{Weak, mpsc};

    const APP: &str = "org.example.dragging";

    /// An app that starts every drag but those with the pointer 9, and
    /// reports a move before it says so.
    struct ScriptedApp {
        wm: Weak<WindowManager>,
        window: WindowId,
        ended: Mutex<u32>,
    }

    impl AppLink for ScriptedApp {
        fn send(&self, m: &ToApp) -> io::Result<()> {
            let answers = match *m {
                ToApp::StartDrag { id, pointer: 9, .. } => {
                    vec![FromApp::DragStarted { id, at: None }]
                }
                ToApp::StartDrag { id, hot, .. } => vec![
                    FromApp::Drag(proto::DragMotion::Move { x: 1, y: 2 }),
                    FromApp::DragStarted { id, at: Some(hot) },
                ],
                ToApp::EndDrag => {
                    *self.ended.lock().unwrap() += 1;
                    return Ok(());
                }
                _ => return Ok(()),
            };
            let (wm, window) = (self.wm.clone(), self.window);
            std::thread::spawn(move || {
                if let Some(wm) = wm.upgrade() {
                    for a in answers {
                        wm.app_message(window, a);
                    }
                }
            });
            Ok(())
        }
    }

    /// A drag in a window its app owns: the steps carry the drag's number
    /// and the package, one runs at a time, and it is over when the system
    /// server says so or when the window is cut off.
    #[test]
    fn an_apps_drag_goes_over_its_window_channel() {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("andruna-wm-drag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("window-settings.txt"), "window_owner=app\n").unwrap();
        // A window of a process that is not the app's main one (ADR 0262).
        let app_key = WindowKey::first(ProcessKey::new(APP, &format!("{APP}:page")));
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        let (tx, steps) = mpsc::channel();
        let tx = Mutex::new(tx);
        wm.set_drag_handler(Arc::new(move |drag, process, step| {
            let _ = tx.lock().unwrap().send((drag, process.clone(), step));
        }));
        let step = || {
            let (drag, process, step) = steps.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(process, app_key);
            (drag, step)
        };
        let d = OwnDrag {
            device: 2,
            pointer: 0,
            shadow: 0,
            hot: (30, 40),
            per_mille: 707,
        };
        assert_eq!(wm.start_drag(&app_key, 1, &d), None, "it has no window");
        let w = wm
            .open_task(&TaskSpec {
                package: APP.into(),
                process: Some(app_key.process.clone()),
                ..Default::default()
            })
            .unwrap()
            .window;
        assert_eq!(wm.start_drag(&app_key, 1, &d), None, "it is not connected");
        let app = Arc::new(ScriptedApp {
            wm: Arc::downgrade(&wm),
            window: w,
            ended: Mutex::new(0),
        });
        let ended = || std::mem::take(&mut *app.ended.lock().unwrap());
        wm.connect(w, app.clone()).unwrap();
        let own = crate::sys::TestWindow::new().unwrap();
        assert!(wm.app_message(w, FromApp::Created { hwnd: own.0 as u64 }));
        ended();

        assert_eq!(
            wm.start_drag(&app_key, 7, &OwnDrag { pointer: 9, ..d }),
            None
        );
        let main = WindowKey::first(ProcessKey::new(APP, APP));
        assert_eq!(wm.start_drag(&main, 8, &d), None, "it has no window");
        let further = WindowKey {
            number: 2,
            ..app_key.clone()
        };
        assert_eq!(
            wm.start_drag(&further, 8, &d),
            None,
            "it has no such window"
        );
        assert_eq!(wm.start_drag(&app_key, 8, &d), Some((30, 40)));
        assert_eq!(step(), (8, DragStep::Move { x: 1, y: 2 }));
        assert_eq!(wm.start_drag(&app_key, 9, &d), None, "one at a time");
        let drop = proto::DragMotion::Drop { x: 5, y: 6 };
        assert!(wm.app_message(w, FromApp::Drag(drop)));
        assert_eq!(step(), (8, drop_at(5, 6)));
        // Another drag's end is not this one's.
        wm.end_drag(7);
        assert_eq!(ended(), 0);
        wm.end_drag(8);
        wm.end_drag(8);
        assert_eq!(ended(), 1);

        // The system server is gone.
        assert_eq!(wm.start_drag(&app_key, 10, &d), Some((30, 40)));
        assert_eq!(step(), (10, DragStep::Move { x: 1, y: 2 }));
        assert!(wm.app_message(w, FromApp::Drag(proto::DragMotion::Cancel)));
        assert_eq!(step(), (10, DragStep::End));
        wm.end_drags();
        assert_eq!(ended(), 1);

        // A step of a drag that nobody started cuts the window off, and
        // ends the drag it has.
        assert_eq!(wm.start_drag(&app_key, 11, &d), Some((30, 40)));
        assert_eq!(step(), (11, DragStep::Move { x: 1, y: 2 }));
        assert!(wm.app_message(w, FromApp::Drag(proto::DragMotion::Cancel)));
        assert_eq!(step(), (11, DragStep::End));
        assert!(!wm.app_message(w, FromApp::Drag(proto::DragMotion::Leave)));
        assert_eq!(step(), (11, DragStep::End));
        assert_eq!(wm.start_drag(&app_key, 12, &d), None);
        wm.close_package(APP, None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
