//! Focus and keys for an app's task window, whoever owns it (ADR 0172).
//!
//! By default they come from the background driver (ADR 0164), which works
//! for sysd's window and for the app's own and never touches the desktop.
//! A key posted to the window (`inject::post`) is no substitute: the
//! app's own window drops posted keys by design (the input guard,
//! `andruna_compositor::sys::input_guard`).
//!
//! With `ANDRUNA_TEST_DESKTOP_INPUT=1` they are real input instead, through
//! Windows' input stack, the window's focus and the input guard: a mouse
//! click gives the focus and `SendInput` types. Only for a desktop no one
//! uses (CI): it moves the cursor and takes the foreground.

use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::compositor::{Compositor, WindowId, WindowSpec};
use andruna_compositor::drive::{Gesture, scan_code_of};
use andruna_compositor::geom::Size;
use andruna_compositor::sys::{inject, win};
use andruna_sysd::Supervisor;

const WAIT: Duration = Duration::from_secs(20);

pub struct Keyboard {
    supervisor: Arc<Supervisor>,
    window: WindowId,
    real: bool,
    /// The compositor of a window of the test that took the focus (real
    /// input only); the window goes with it.
    other: Option<Compositor>,
}

impl Keyboard {
    pub fn new(supervisor: &Arc<Supervisor>, window: WindowId) -> Keyboard {
        let real = std::env::var("ANDRUNA_TEST_DESKTOP_INPUT").as_deref() == Ok("1");
        if real {
            // Clicks are in physical pixels.
            win::init_thread();
        }
        println!(
            "keyboard: {}",
            if real {
                "real input (SendInput)"
            } else {
                "the background driver"
            }
        );
        Keyboard {
            supervisor: supervisor.clone(),
            window,
            real,
            other: None,
        }
    }

    /// The task window, once the process that owns it has made it.
    pub fn hwnd(&self) -> win::Hwnd {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(h) = self.supervisor.windows().native_window(self.window) {
                return win::Hwnd(h);
            }
            assert!(Instant::now() < end, "no task window");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether this is real input (`ANDRUNA_TEST_DESKTOP_INPUT=1`).
    pub fn is_real(&self) -> bool {
        self.real
    }

    /// Gives the window the focus, once: a driver step, or (real input) a
    /// click near its bottom unless Windows gives it the foreground by
    /// itself, as it does when the app's window replaces its splash.
    pub fn focus(&mut self) {
        let h = self.hwnd();
        if !self.real {
            return self.drive(Gesture::Focus(true));
        }
        self.other = None;
        let end = Instant::now() + Duration::from_secs(10);
        while !win::is_foreground(h) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        if win::is_foreground(h) {
            println!("keyboard: Windows gave the task window the foreground");
        } else {
            println!("keyboard: a click gives the task window the foreground");
            win::set_topmost(h, true);
            click(h);
        }
        eventually("the task window is in the foreground", || {
            win::is_foreground(h)
        });
    }

    /// Takes the focus away: a driver step, or (real input) a click on
    /// another window.
    pub fn unfocus(&mut self) {
        if !self.real {
            return self.drive(Gesture::Focus(false));
        }
        let (compositor, _events) = Compositor::start().expect("a compositor");
        let w = compositor
            .create_window(WindowSpec {
                title: "Andruna key test: another window".into(),
                client_size: Some(Size::new(300, 300)),
                ..Default::default()
            })
            .expect("another window");
        let h = win::Hwnd(
            compositor
                .native_window(w)
                .expect("the window")
                .expect("its handle"),
        );
        win::set_topmost(h, true);
        if !win::is_foreground(h) {
            click(h);
        }
        eventually("the other window is in the foreground", || {
            win::is_foreground(h)
        });
        self.other = Some(compositor);
    }

    /// Presses and releases the key of the Android key code `code`.
    pub fn press(&self, code: i32) {
        if !self.real {
            return self.drive(Gesture::Key {
                code,
                modifiers: vec![],
            });
        }
        // SendInput types into the foreground window, whichever it is.
        assert!(
            win::is_foreground(self.hwnd()),
            "the task window lost the foreground: nothing typed"
        );
        let scan = scan_code_of(code).expect("a key of the keyboard");
        inject::key(scan, true).expect("SendInput");
        std::thread::sleep(Duration::from_millis(30));
        inject::key(scan, false).expect("SendInput");
    }

    /// The app's window channel takes steps once its process runs it.
    fn drive(&self, g: Gesture) {
        let end = Instant::now() + WAIT;
        while let Err(e) = self.supervisor.windows().drive(self.window, &g) {
            assert!(Instant::now() < end, "the driver's input: {e}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// A real click on a window, near the bottom of its client area; only
/// once the window is what is on the screen there.
fn click(h: win::Hwnd) {
    let point = || {
        let (x, y) = win::client_origin(h);
        let s = win::client_size(h);
        (x + s.width / 2, y + s.height * 4 / 5)
    };
    eventually("the window is on the screen", || {
        let (x, y) = point();
        win::window_at(x, y) == Some(h.0)
    });
    let (x, y) = point();
    inject::mouse_click(x, y).expect("SendInput");
}

fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !f() {
        assert!(Instant::now() < end, "not within {WAIT:?}: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}
