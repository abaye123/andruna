//! Windows' touch keyboard for an app's text fields (ADR 0271): the app
//! asks for it in every way Android has, its window makes room for what the
//! keyboard covers, and it hears when the user closed or opened it.
//!
//! The keyboard is a stand-in in place of Windows' `InputPane`, the lowest
//! layer, so none opens in front of the user: with sysd as the owner of the
//! task window (ADR 0172), whose compositor the test can reach. With the
//! app as the owner, a click with the mouse asks for the keyboard: refused
//! in the app's process, before Windows is asked.
//!
//! Needs what `tests/window.rs` needs; missing pieces skip the test unless
//! `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_compositor::compositor::{Compositor, WindowId};
use andruna_compositor::drive::{Gesture, Point};
use andruna_compositor::geom::Rect;
use andruna_compositor::sys::win;
use andruna_compositor::touch_keyboard::{Keyboard, Pane};

#[allow(dead_code)]
#[path = "common/apps.rs"]
mod apps;
mod common;

use apps::{Env, STEP};

const APP: &str = "org.andruna.typing";

fn apk() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\keyboard-app\typing.apk")
}

#[derive(Default)]
struct Said {
    keyboard: Keyboard,
    /// "show" and "hide", as Windows was asked.
    asked: Vec<&'static str>,
    refuses: bool,
    /// Where it docks when it is asked for.
    place: Option<Rect>,
}

/// Windows' keyboard: comes and goes at once when it is asked.
#[derive(Clone)]
struct StandIn {
    said: Arc<Mutex<Said>>,
    changed: Arc<dyn Fn() + Send + Sync>,
}

impl StandIn {
    fn set(&self, keyboard: Keyboard) {
        self.said.lock().unwrap().keyboard = keyboard;
        (self.changed)();
    }
}

impl Pane for StandIn {
    fn try_show(&mut self) -> bool {
        let place = {
            let mut g = self.said.lock().unwrap();
            g.asked.push("show");
            if g.refuses {
                return false;
            }
            g.place
        };
        self.set(Keyboard {
            visible: true,
            place,
        });
        true
    }

    fn try_hide(&mut self) -> bool {
        self.said.lock().unwrap().asked.push("hide");
        self.set(Keyboard::default());
        true
    }

    fn keyboard(&self) -> Keyboard {
        self.said.lock().unwrap().keyboard
    }
}

struct App<'a> {
    env: &'a Env,
    window: WindowId,
    /// The middle of the parts of the main activity.
    parts: HashMap<String, Point>,
}

impl<'a> App<'a> {
    fn open(env: &'a Env) -> Self {
        let (window, _) = env.open(APP);
        env.wait_for(0, "main place field ", STEP);
        let parts = env
            .reports()
            .iter()
            .filter_map(|l| {
                let w: Vec<&str> = l.strip_prefix("main place ")?.split(' ').collect();
                let n: Vec<f32> = w[1..].iter().map(|n| n.parse().unwrap()).collect();
                let at = Point::app(n[0] + n[2] / 2.0, n[1] + n[3] / 2.0);
                Some((w[0].to_string(), at))
            })
            .collect();
        Self { env, window, parts }
    }

    fn drive(&self, g: &Gesture) {
        self.env.supervisor.windows().drive(self.window, g).unwrap();
    }

    fn tap_at(&self, at: Point) {
        self.drive(&Gesture::Tap {
            at,
            hold: Duration::from_millis(40),
        });
    }

    /// Taps a word of the main activity and waits until it did what it says.
    fn tap(&self, part: &str) -> usize {
        if part == "field" {
            // Longer than a double tap, which selects a word.
            std::thread::sleep(Duration::from_millis(500));
        }
        let start = self.now();
        self.tap_at(self.parts[part]);
        if part != "field" {
            self.env.wait_for(start, &format!("main did {part}"), STEP);
        }
        start
    }

    fn click(&self, part: &str) -> usize {
        let start = self.now();
        self.drive(&Gesture::Click {
            at: self.parts[part],
            secondary: false,
        });
        start
    }

    fn now(&self) -> usize {
        self.env.reports().len()
    }

    #[track_caller]
    fn wait(&self, from: usize, what: &str) {
        self.env.wait_for(from, what, STEP);
    }

    /// The last report that starts with `what`.
    fn last(&self, what: &str) -> String {
        self.env
            .reports()
            .iter()
            .rfind(|l| l.starts_with(what))
            .cloned()
            .unwrap_or_default()
    }

    /// Waits until the last report that starts with `what` is `want`.
    #[track_caller]
    fn settles(&self, what: &str, want: &str) {
        let end = Instant::now() + STEP;
        while self.last(what) != want {
            assert!(
                Instant::now() < end,
                "`{}`, not `{want}`; reports: {:#?}",
                self.last(what),
                self.env.reports()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The app's area of `window` on the screen, and its scale.
fn area(c: &Compositor, window: WindowId) -> (Rect, f32) {
    let l = c.layout(window).unwrap().expect("a layout");
    let h = win::Hwnd(c.native_window(window).unwrap().expect("a window"));
    (win::client_to_screen(h, l.content), l.scale)
}

#[test]
fn a_field_stays_visible_above_the_keyboard() {
    let Some(env) = Env::new("typing", "sysd", &[apk()], "typing: ") else {
        return;
    };
    let app = App::open(&env);
    let c = env.supervisor.windows().compositor().unwrap();
    let (at, scale) = area(&c, app.window);
    let monitor = win::monitor_at(at.left, at.top);
    // Over a third of the app's window, on its whole monitor.
    let covers = at.height() / 3;
    let docked = Rect::new(
        monitor.rect.left,
        at.bottom - covers,
        monitor.rect.right,
        monitor.rect.bottom.max(at.bottom),
    );
    let bottom = (covers as f32 / scale).ceil() as i32;
    let said = Arc::new(Mutex::new(Said {
        place: Some(docked),
        ..Default::default()
    }));
    let keyboard = StandIn {
        said: said.clone(),
        changed: {
            let (c, w) = (Arc::downgrade(&c), app.window);
            Arc::new(move || {
                if let Some(c) = c.upgrade() {
                    let _ = c.touch_keyboard_changed(w);
                }
            })
        },
    };
    c.set_touch_keyboard(app.window, Box::new(keyboard.clone()))
        .unwrap();
    let asked = || std::mem::take(&mut said.lock().unwrap().asked);
    let shown = format!("main insets true {bottom}");
    let hidden = "main insets false 0";

    let full = app.last("main height ");
    let n: Vec<i32> = full.split(' ').filter_map(|w| w.parse().ok()).collect();
    let (height, end) = (n[0], n[1]);
    let above = height - bottom;
    // The field is at the window's end: the keyboard is over it.
    assert!(end > above, "{full}");
    let resized = format!("main height {above} end {above}");

    // A click with the mouse gives the field the focus, no keyboard.
    app.click("field");
    std::thread::sleep(Duration::from_millis(500));
    assert!(asked().is_empty());
    assert_eq!(app.last("main height "), full);

    // A tap opens it, and the window makes room (adjustResize).
    app.tap("field");
    app.settles("main insets ", &shown);
    app.settles("main height ", &resized);
    assert_eq!(asked(), ["show"]);
    // Hebrew goes the way it always went.
    let start = app.now();
    app.drive(&Gesture::Text("\u{5e9}\u{5dc}\u{5d5}\u{5dd}".into()));
    app.wait(start, "main text 5e9 5dc 5d5 5dd");

    // hideSoftInputFromWindow.
    app.tap("immhide");
    app.settles("main insets ", hidden);
    app.settles("main height ", &full);
    assert_eq!(asked(), ["hide"]);

    // WindowInsetsController.
    app.tap("show");
    app.settles("main insets ", &shown);
    app.settles("main height ", &resized);
    app.tap("hide");
    app.settles("main insets ", hidden);
    app.settles("main height ", &full);
    assert_eq!(asked(), ["show", "hide"]);

    // The user closes it; a tap opens it again.
    app.tap("field");
    app.settles("main insets ", &shown);
    keyboard.set(Keyboard::default());
    app.settles("main insets ", hidden);
    app.settles("main height ", &full);
    app.tap("field");
    app.settles("main insets ", &shown);
    assert_eq!(asked(), ["show", "show"]);

    // It floats: visible, and in nobody's way.
    keyboard.set(Keyboard {
        visible: true,
        place: None,
    });
    app.settles("main insets ", "main insets true 0");
    app.settles("main height ", &full);
    app.tap("hide");
    app.settles("main insets ", hidden);
    asked();

    // adjustPan: the content keeps its size and moves up.
    app.tap("pan");
    app.tap("field");
    app.settles("main insets ", &shown);
    app.settles("main height ", &format!("main height {height} end {above}"));
    // The words moved with it: hide it as the user does.
    keyboard.set(Keyboard::default());
    app.settles("main height ", &full);

    // adjustNothing: nothing moves, but the app is told.
    app.tap("nothing");
    app.tap("field");
    app.settles("main insets ", &shown);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(app.last("main height "), full);
    app.tap("hide");
    app.settles("main insets ", hidden);
    app.tap("resize");
    asked();

    // Windows refuses: nothing shows, and the next tap asks again.
    said.lock().unwrap().refuses = true;
    app.tap("field");
    std::thread::sleep(Duration::from_millis(500));
    app.tap("field");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(asked(), ["show", "show"]);
    assert_eq!(app.last("main insets "), hidden);
    said.lock().unwrap().refuses = false;

    // The user opened it: the app sees it, and can close it.
    keyboard.set(Keyboard {
        visible: true,
        place: Some(docked),
    });
    app.settles("main insets ", &shown);
    app.settles("main height ", &resized);
    app.tap("hide");
    app.settles("main insets ", hidden);
    assert_eq!(asked(), ["hide"]);

    // A dialog without a field takes the focus: the keyboard goes.
    app.tap("field");
    app.settles("main insets ", &shown);
    let start = app.tap("dialog");
    app.settles("main insets ", hidden);
    assert_eq!(asked(), ["show", "hide"]);
    // KEYCODE_BACK
    env.key(app.window, 4);
    app.wait(start, "main dialog closed");

    // stateAlwaysVisible and stateHidden, after a tap in the main activity.
    let start = app.tap("write");
    app.wait(start, &format!("writing insets true {bottom}"));
    assert_eq!(asked(), ["show"]);
    env.key(app.window, 4);
    app.wait(start, "writing destroyed");
    // The app's report and the request to Windows come on different ways.
    let end = Instant::now() + STEP;
    while said.lock().unwrap().asked.is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(asked(), ["hide"]);
    let start = app.tap("read");
    app.wait(start, "reading height ");
    std::thread::sleep(Duration::from_secs(1));
    assert!(asked().is_empty());
    assert!(!app.last("reading insets ").contains("true"));

    // Text typed as another activity opens is for its field, though the main
    // activity's still has the input connection then.
    let mut top = "reading";
    for _ in 0..3 {
        let start = app.now();
        env.key(app.window, 4);
        app.wait(start, &format!("{top} destroyed"));
        let start = app.tap("write");
        app.wait(start, "writing place field ");
        app.drive(&Gesture::Text("\u{5d0}\u{5d1}".into()));
        app.wait(start, "writing text 5d0 5d1");
        assert_eq!(app.last("main text "), "main text 5e9 5dc 5d5 5dd");
        top = "writing";
    }
}

#[test]
fn a_window_of_the_app_refuses_a_click() {
    let Some(env) = Env::new("typing", "app", &[apk()], "typing: ") else {
        return;
    };
    let app = App::open(&env);
    let full = app.last("main height ");
    // Each click is asked for anew: the app heard of the refusal before.
    for _ in 0..2 {
        let from = env.log_lines().len();
        app.click("field");
        let end = Instant::now() + STEP;
        while !env.log_lines()[from..]
            .iter()
            .any(|l| l.contains("event=touch_keyboard") && l.contains("visible=false"))
        {
            assert!(Instant::now() < end, "no answer: {:#?}", env.log_lines());
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    assert!(!app.last("main insets ").contains("true"));
    assert_eq!(app.last("main height "), full);
}
