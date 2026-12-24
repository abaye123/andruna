//! The background driver (ADR 0164) for task windows the app process owns
//! (ADR 0172, task T8 of `docs/plan/app-owned-window.md`).
//!
//! The driver's commands still come only through sysd's driver pipe
//! (`crate::drive`), which is off unless sysd was started with it, allows
//! the user alone and refuses every AppContainer. What changes is where a
//! step lands: for a window the app owns, sysd sends each step of a gesture
//! on the app's window channel as [`ToApp::Drive`] and waits for the app's
//! [`FromApp::Driven`] before the next, so the gesture keeps its timing; the
//! app applies the step in its own compositor, through the same input path
//! as sysd's windows ([`andruna_compositor::drive`]). Whether the input is
//! all handled is [`ToApp::InputIdle`] and [`FromApp::Idle`].
//!
//! Only sysd writes to an app's window channel: its pipes are created by
//! sysd and inherited by that one app process, and nothing on the channel
//! comes from another app or from the driver's clients directly. An app
//! cannot drive another app's window, and it cannot drive its own through
//! sysd: the app sends answers only, and an answer to a request sysd did
//! not make is a protocol violation that cuts the window off
//! (`andruna_ipc::window::Session`).
//!
//! Screenshots: while the window is shown, sysd takes it itself with
//! `PrintWindow` (allowed from sysd to a window of lower integrity), after
//! checking again that the handle is still a window of the app's process.
//! A minimized window has no picture to print; sysd asks the app
//! ([`ToApp::CaptureMinimized`]), whose compositor shows the window's
//! content for a moment in a cloaked capture host, and takes the section
//! the app names in [`FromApp::Captured`] out of the app's process
//! ([`picture`]). An app can lie about its own picture; only the driver
//! uses it.

use std::collections::HashMap;
use std::io;
use std::os::windows::io::AsHandle;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

use andruna_compositor::compositor::WindowId;
use andruna_compositor::drive::{self, Gesture, Space, Step};
use andruna_compositor::sys::gfx::Image;
use andruna_compositor::sys::{capture, win};
use andruna_ipc::window::{self as proto, FromApp, ToApp};

use super::WindowManager;
use crate::warn;

pub mod picture;

/// How long sysd waits for the app's answer to one request.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the app in front may take to pass the foreground on.
const FOREGROUND_TIMEOUT: Duration = Duration::from_millis(500);

/// How often a waiting request checks that the app's channel still runs.
const POLL: Duration = Duration::from_millis(100);

/// The driver's requests to app-owned windows that wait for an answer, and
/// those to start a drag ([`super::app_drag`]).
#[derive(Default)]
pub struct Requests(Mutex<Waiting>);

#[derive(Default)]
struct Waiting {
    next: u32,
    answers: HashMap<(WindowId, u32), SyncSender<FromApp>>,
}

impl Requests {
    fn open(&self, window: WindowId) -> (u32, Receiver<FromApp>) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.next = g.next.wrapping_add(1);
        let id = g.next;
        let (tx, rx) = mpsc::sync_channel(1);
        g.answers.insert((window, id), tx);
        (id, rx)
    }

    fn close(&self, window: WindowId, id: u32) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.answers.remove(&(window, id));
    }

    /// Passes an answer of `window`'s app to the request that waits for
    /// it; returns the message when it is not such an answer.
    fn answer(&self, window: WindowId, m: FromApp) -> Option<FromApp> {
        let id = match &m {
            FromApp::Driven { id, .. }
            | FromApp::Idle { id, .. }
            | FromApp::Captured { id, .. }
            | FromApp::DragStarted { id, .. } => *id,
            _ => return Some(m),
        };
        let tx = {
            let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
            g.answers.remove(&(window, id))
        };
        match tx {
            Some(tx) => {
                let _ = tx.try_send(m);
                None
            }
            None => Some(m),
        }
    }
}

/// The protocol's form of a driver step.
fn wire_step(s: Step) -> proto::Step {
    let point = |p: drive::Point| proto::Point {
        x: p.x,
        y: p.y,
        space: match p.space {
            Space::Client => proto::Space::Client,
            Space::App => proto::Space::App,
            Space::Dp => proto::Space::Dp,
        },
    };
    match s {
        Step::Touch(cs) => proto::Step::Touch(
            cs.into_iter()
                .take(proto::MAX_CONTACTS)
                .map(|c| proto::Contact {
                    id: c.id,
                    at: point(c.at),
                    down: c.down,
                })
                .collect(),
        ),
        Step::Mouse {
            at,
            buttons,
            in_range,
        } => proto::Step::Mouse {
            at: point(at),
            buttons,
            in_range,
        },
        Step::Scroll {
            at,
            vertical,
            horizontal,
        } => proto::Step::Scroll {
            at: point(at),
            vertical,
            horizontal,
        },
        Step::Key { code, down } => proto::Step::Key { code, down },
        Step::Text(t) => proto::Step::Text(t),
        Step::Focus(f) => proto::Step::Focus(f),
    }
}

fn unexpected(m: &FromApp) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("unexpected answer from the app: {m:?}"),
    )
}

impl WindowManager {
    /// Whether sysd still sends to `window`'s app.
    fn app_connected(&self, window: WindowId) -> bool {
        self.slots().get(&window).is_some_and(|s| s.link.is_some())
    }

    /// Sends the request `make` builds with a new id to `window`'s app and
    /// waits for its answer, at most `timeout`.
    pub(super) fn ask(
        &self,
        window: WindowId,
        timeout: Duration,
        make: impl FnOnce(u32) -> ToApp,
    ) -> io::Result<FromApp> {
        let (id, rx) = self.requests.open(window);
        let r = self.ask_with(window, timeout, make(id), &rx);
        self.requests.close(window, id);
        r
    }

    fn ask_with(
        &self,
        window: WindowId,
        timeout: Duration,
        m: ToApp,
        rx: &Receiver<FromApp>,
    ) -> io::Result<FromApp> {
        if !self.send(window, m) {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the app's window channel does not take requests",
            ));
        }
        let end = Instant::now() + timeout;
        loop {
            match rx.recv_timeout(POLL) {
                Ok(m) => return Ok(m),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if !self.app_connected(window) {
                break;
            }
            if Instant::now() >= end {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the app did not answer",
                ));
            }
        }
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "the app's window channel ended",
        ))
    }

    /// An answer of `window`'s app to the driver: passed to its request.
    /// Returns the message when it is not one. A picture nobody waits for
    /// any longer is taken out of the app and dropped, so the app's handle
    /// does not stay open.
    pub(super) fn driver_answer(&self, window: WindowId, m: FromApp) -> Option<FromApp> {
        let m = self.requests.answer(window, m)?;
        if let FromApp::Captured {
            capture: Some(c), ..
        } = &m
        {
            let _ = self.app_picture(window, c);
            return None;
        }
        Some(m)
    }

    /// [`WindowManager::drive`] for a window the app owns: each step goes
    /// to the app, which applies it in its own window.
    pub(super) fn app_drive(&self, window: WindowId, g: &Gesture) -> io::Result<()> {
        drive::perform_with(g, |s| self.app_step(window, s))
    }

    fn app_step(&self, window: WindowId, s: Step) -> io::Result<()> {
        let step = wire_step(s);
        match self.ask(window, ANSWER_TIMEOUT, |id| ToApp::Drive { id, step })? {
            FromApp::Driven { error: None, .. } => Ok(()),
            FromApp::Driven { error: Some(e), .. } => Err(io::Error::other(e)),
            m => Err(unexpected(&m)),
        }
    }

    /// Whether the input of a window the app owns is all handled.
    pub(super) fn app_input_idle(&self, window: WindowId) -> io::Result<bool> {
        match self.ask(window, ANSWER_TIMEOUT, |id| ToApp::InputIdle { id })? {
            FromApp::Idle { idle, .. } => Ok(idle),
            m => Err(unexpected(&m)),
        }
    }

    /// An app opens another app's screen: when the window in front is one
    /// its app owns, that process gives sysd the right to the foreground,
    /// as the launcher does before a start. The answer to the request after
    /// it says that it is done. A window of sysd needs nothing.
    pub fn take_foreground(&self) {
        let Some((hwnd, pid)) = crate::sys::foreground_window() else {
            return;
        };
        let window = self.state().broker.window_of_hwnd(hwnd);
        if pid != std::process::id()
            && let Some(w) = window
            && self.native_window(w) == Some(hwnd)
        {
            self.pass_foreground(w);
        }
    }

    fn pass_foreground(&self, window: WindowId) {
        let pid = std::process::id();
        if self.send(window, ToApp::PassForeground { pid })
            && let Err(e) = self.ask(window, FOREGROUND_TIMEOUT, |id| ToApp::InputIdle { id })
        {
            crate::warn!("pass_foreground_failed", window = window.0, error = e);
        }
    }

    /// [`WindowManager::screenshot`] for a window the app owns.
    pub(super) fn app_screenshot(&self, window: WindowId) -> io::Result<Image> {
        // Checked again: still a window of the app's process.
        let h = self.native_window(window).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "the app has not reported its window",
            )
        })?;
        if win::is_minimized(win::Hwnd(h)) {
            self.app_capture_minimized(window)
        } else {
            capture::client(win::Hwnd(h))
        }
    }

    /// The picture of a minimized window the app owns, from the app.
    pub(super) fn app_capture_minimized(&self, window: WindowId) -> io::Result<Image> {
        match self.ask(window, ANSWER_TIMEOUT, |id| ToApp::CaptureMinimized { id })? {
            FromApp::Captured {
                capture: Some(c), ..
            } => self.app_picture(window, &c),
            FromApp::Captured { capture: None, .. } => Err(io::Error::other(
                "the app has no picture of its minimized window",
            )),
            m => Err(unexpected(&m)),
        }
    }

    /// Takes the section of `c` out of `window`'s app process.
    fn app_picture(&self, window: WindowId, c: &proto::Capture) -> io::Result<Image> {
        let pid = self
            .state()
            .broker
            .pid(window)
            .ok_or_else(|| io::Error::other("the app's process is not known"))?;
        let app = crate::documents::open_process_for_handles(pid)?;
        picture::take_picture(app.as_handle(), c).inspect_err(|e| {
            warn!("app_window_picture_refused", window = window.0, error = e);
        })
    }

    /// [`WindowManager::wait_idle`] for a window the app owns.
    pub(super) fn app_wait_idle(
        &self,
        window: WindowId,
        quiet: Duration,
        timeout: Duration,
    ) -> io::Result<bool> {
        let end = Instant::now() + timeout;
        let mut last: Option<Image> = None;
        loop {
            let idle = self.app_input_idle(window)?;
            let shot = self.app_screenshot(window)?;
            let same = last.as_ref().is_some_and(|l| {
                (l.width, l.height) == (shot.width, shot.height) && l.bgra == shot.bgra
            });
            if idle && same {
                return Ok(true);
            }
            last = Some(shot);
            if Instant::now() + quiet > end {
                return Ok(false);
            }
            std::thread::sleep(quiet);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wm::broker::AppLink;
    use crate::wm::{TaskSpec, WindowOwner, WindowSettings};
    use andruna_compositor::drive::Point;
    use andruna_compositor::sys::shm::Section;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Weak};

    /// The pixels the scripted app's picture has.
    const PICTURE: [u8; 8] = [1, 2, 3, 255, 4, 5, 6, 255];

    /// An app that answers the driver's requests on a thread of its own,
    /// as the window host does: a key code of 9999 fails, the text "lie"
    /// is answered with an id sysd never sent, and the minimized picture is
    /// a section of this process.
    struct ScriptedApp {
        wm: Weak<WindowManager>,
        window: WindowId,
        steps: Mutex<Vec<proto::Step>>,
        passed_to: Mutex<Option<u32>>,
    }

    fn picture() -> proto::Capture {
        let s = Section::create(PICTURE.len()).unwrap();
        for (d, b) in s.bytes().iter().zip(PICTURE) {
            d.store(b, Ordering::Relaxed);
        }
        proto::Capture {
            section: s.handle().duplicate_into(None).unwrap() as u64,
            width: 2,
            height: 1,
        }
    }

    impl AppLink for ScriptedApp {
        fn send(&self, m: &ToApp) -> io::Result<()> {
            let answer = match m {
                ToApp::Drive { id, step } => {
                    self.steps.lock().unwrap().push(step.clone());
                    match step {
                        proto::Step::Key { code: 9999, .. } => FromApp::Driven {
                            id: *id,
                            error: Some("unknown key code 9999".into()),
                        },
                        proto::Step::Text(t) if t == "lie" => FromApp::Driven {
                            id: id.wrapping_add(1000),
                            error: None,
                        },
                        _ => FromApp::Driven {
                            id: *id,
                            error: None,
                        },
                    }
                }
                ToApp::PassForeground { pid } => {
                    *self.passed_to.lock().unwrap() = Some(*pid);
                    return Ok(());
                }
                ToApp::InputIdle { id } => FromApp::Idle {
                    id: *id,
                    idle: true,
                },
                ToApp::CaptureMinimized { id } => FromApp::Captured {
                    id: *id,
                    capture: Some(picture()),
                },
                _ => return Ok(()),
            };
            let (wm, window) = (self.wm.clone(), self.window);
            std::thread::spawn(move || {
                if let Some(wm) = wm.upgrade() {
                    wm.app_message(window, answer);
                }
            });
            Ok(())
        }
    }

    /// The driver on an app-owned window, with a scripted app: steps go
    /// to the app in order and wait for its answers, its errors come back,
    /// idle and the minimized picture come from it, and an app that
    /// answers what sysd did not ask is cut off and ends the request.
    #[test]
    fn the_driver_runs_over_the_window_channel() {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("andruna-wm-drive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("window-settings.txt"), "window_owner=app\n").unwrap();
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        let w = wm
            .open_task(&TaskSpec {
                package: "org.example.driven".into(),
                ..Default::default()
            })
            .unwrap()
            .window;
        // Before the app reported its window there is nothing to take.
        assert_eq!(
            wm.screenshot(w).unwrap_err().kind(),
            io::ErrorKind::NotConnected
        );
        // Nor anything to drive.
        let tap = Gesture::Tap {
            at: Point::dp(10.0, 20.0),
            hold: Duration::from_millis(1),
        };
        assert!(wm.drive(w, &tap).is_err());

        let app = Arc::new(ScriptedApp {
            wm: Arc::downgrade(&wm),
            window: w,
            steps: Mutex::new(Vec::new()),
            passed_to: Mutex::new(None),
        });
        wm.connect(w, app.clone()).unwrap();
        let own = crate::sys::TestWindow::new().unwrap();
        let me = std::process::id();
        assert!(wm.app_message(w, FromApp::Created { hwnd: own.0 as u64 }));
        wm.attach_app_process(w, me).unwrap();

        // A tap: down and up, in that order, each applied by the app.
        wm.drive(w, &tap).unwrap();
        let at = proto::Point {
            x: 10.0,
            y: 20.0,
            space: proto::Space::Dp,
        };
        let touch = |down| proto::Step::Touch(vec![proto::Contact { id: 0, at, down }]);
        assert_eq!(
            std::mem::take(&mut *app.steps.lock().unwrap()),
            vec![touch(true), touch(false)]
        );
        // The app's error ends the gesture and comes back.
        let e = wm
            .drive(
                w,
                &Gesture::Key {
                    code: 9999,
                    modifiers: Vec::new(),
                },
            )
            .unwrap_err();
        assert!(e.to_string().contains("9999"), "{e}");
        assert_eq!(app.steps.lock().unwrap().len(), 1);

        assert!(wm.app_input_idle(w).unwrap());
        wm.pass_foreground(w);
        assert_eq!(*app.passed_to.lock().unwrap(), Some(me));
        let img = wm.app_capture_minimized(w).unwrap();
        assert_eq!((img.width, img.height), (2, 1));
        assert_eq!(img.bgra, PICTURE);

        // An answer to a request sysd did not make cuts the window off; the
        // request ends without waiting for its timeout.
        let t = Instant::now();
        let e = wm.drive(w, &Gesture::Text("lie".into())).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::BrokenPipe, "{e}");
        assert!(t.elapsed() < ANSWER_TIMEOUT);
        assert_eq!(
            wm.drive(w, &tap).unwrap_err().kind(),
            io::ErrorKind::NotConnected
        );
        wm.close_package("org.example.driven", None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn answers_go_to_their_request_only() {
        let r = Requests::default();
        let (a, b) = (WindowId(1 << 48), WindowId((1 << 48) + 1));
        let (id, rx) = r.open(a);
        // Another window's answer with the same id is not this request's.
        let m = FromApp::Idle { id, idle: true };
        assert_eq!(r.answer(b, m.clone()), Some(m.clone()));
        assert!(rx.try_recv().is_err());
        assert_eq!(r.answer(a, m.clone()), None);
        assert_eq!(rx.try_recv().unwrap(), m);
        // Answered once; a second is not delivered.
        assert_eq!(r.answer(a, m.clone()), Some(m));
        // Other messages pass.
        assert_eq!(r.answer(a, FromApp::Shown), Some(FromApp::Shown));
        r.close(a, id);
    }
}
