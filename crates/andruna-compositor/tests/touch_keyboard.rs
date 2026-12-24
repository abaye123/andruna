//! The touch keyboard of a task window (ADR 0271) in the compositor, with a
//! stand-in for Windows' keyboard: it opens after a tap with a finger, not
//! after a click; what it covers follows the keyboard and the window; a
//! refusal, a keyboard that never comes and one the user closes are told.
//!
//! `the_real_keyboard` opens Windows' own for a moment, in front of the
//! user, so it runs only when asked for:
//! `cargo test -p andruna-compositor --test touch_keyboard -- --ignored --nocapture`

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_compositor::android::motion;
use andruna_compositor::compositor::{Compositor, Event, WindowId, WindowSpec};
use andruna_compositor::drive::{Contact, Point, Step};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::sys::win;
use andruna_compositor::touch_keyboard::{Cover, Keyboard, Pane};

#[derive(Default)]
struct Said {
    keyboard: Keyboard,
    /// What Windows answers to TryShow.
    agrees: bool,
    /// How often it was asked to show and to hide.
    shows: u32,
    hides: u32,
}

#[derive(Clone, Default)]
struct StandIn(Arc<Mutex<Said>>);

impl Pane for StandIn {
    fn try_show(&mut self) -> bool {
        let mut g = self.0.lock().unwrap();
        g.shows += 1;
        g.agrees
    }
    fn try_hide(&mut self) -> bool {
        self.0.lock().unwrap().hides += 1;
        true
    }
    fn keyboard(&self) -> Keyboard {
        self.0.lock().unwrap().keyboard
    }
}

struct Fixture {
    c: Compositor,
    rx: Receiver<Event>,
    w: WindowId,
    said: StandIn,
}

impl Fixture {
    fn new() -> Self {
        win::init_thread();
        let (c, rx) = Compositor::start().expect("compositor");
        let w = c
            .create_window(WindowSpec {
                title: "Andruna touch keyboard test".into(),
                client_size: Some(Size::new(400, 300)),
                no_activate: true,
                ..Default::default()
            })
            .expect("window");
        let end = Instant::now() + Duration::from_secs(5);
        while c.layout(w).unwrap().is_none() {
            assert!(Instant::now() < end, "no layout");
            std::thread::sleep(Duration::from_millis(20));
        }
        let said = StandIn::default();
        said.0.lock().unwrap().agrees = true;
        c.set_touch_keyboard(w, Box::new(said.clone())).unwrap();
        Self { c, rx, w, said }
    }

    fn tap(&self) {
        for down in [true, false] {
            let c = Contact {
                id: 0,
                at: Point::app(20.0, 20.0),
                down,
            };
            self.c.drive(self.w, Step::Touch(vec![c])).unwrap();
        }
    }

    fn click(&self) {
        for buttons in [motion::BUTTON_PRIMARY, 0] {
            let step = Step::Mouse {
                at: Point::app(20.0, 20.0),
                buttons,
                in_range: true,
            };
            self.c.drive(self.w, step).unwrap();
        }
    }

    fn windows_says(&self, visible: bool, docked: Option<Rect>) {
        self.said.0.lock().unwrap().keyboard = Keyboard {
            visible,
            place: docked,
        };
        self.c.touch_keyboard_changed(self.w).unwrap();
    }

    fn counts(&self) -> (u32, u32) {
        let g = self.said.0.lock().unwrap();
        (g.shows, g.hides)
    }

    fn next(&self, wait: Duration) -> Option<(u32, Cover)> {
        let end = Instant::now() + wait;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.rx.recv_timeout(left) {
                Ok(Event::TouchKeyboard { asked, cover, .. }) => return Some((asked, cover)),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        None
    }

    #[track_caller]
    fn told(&self, asked: u32, visible: bool, bottom: i32) {
        let got = self.next(Duration::from_secs(5));
        assert_eq!(got, Some((asked, Cover { visible, bottom })));
    }

    #[track_caller]
    fn quiet(&self) {
        assert_eq!(self.next(Duration::from_millis(300)), None);
    }

    /// The app's area on the screen.
    fn app(&self) -> Rect {
        let l = self.c.layout(self.w).unwrap().unwrap();
        let h = win::Hwnd(self.c.native_window(self.w).unwrap().unwrap());
        win::client_to_screen(h, l.content)
    }
}

/// A keyboard over the whole monitor of `app`, from `top` down.
fn docked(app: Rect, top: i32) -> Option<Rect> {
    let m = win::monitor_at(app.left, app.top).rect;
    Some(Rect::new(m.left, top, m.right, m.bottom))
}

#[test]
fn it_opens_after_a_tap_and_says_what_it_covers() {
    let f = Fixture::new();
    let app = f.app();
    // Nothing pressed yet, then a click: Windows is not even asked.
    f.c.show_touch_keyboard(f.w, 1, true).unwrap();
    f.told(1, false, 0);
    f.click();
    f.c.show_touch_keyboard(f.w, 2, true).unwrap();
    f.told(2, false, 0);
    assert_eq!(f.counts(), (0, 0));

    f.tap();
    f.c.show_touch_keyboard(f.w, 3, true).unwrap();
    f.quiet();
    assert_eq!(f.counts(), (1, 0));
    f.windows_says(true, docked(app, app.bottom - 100));
    f.told(3, true, 100);
    // Asked again while it shows: only the answer.
    f.c.show_touch_keyboard(f.w, 4, true).unwrap();
    f.told(4, true, 100);
    assert_eq!(f.counts(), (1, 0));

    // It grows, floats and is docked again.
    f.windows_says(true, docked(app, app.bottom - 130));
    f.told(4, true, 130);
    f.windows_says(true, None);
    f.told(4, true, 0);
    f.windows_says(true, docked(app, app.bottom - 100));
    f.told(4, true, 100);

    // The window moves up by 40 pixels, with the keyboard where it is.
    let h = win::Hwnd(f.c.native_window(f.w).unwrap().unwrap());
    let r = win::window_rect(h);
    win::set_window_rect(h, r.offset(0, -40));
    f.told(4, true, 60);

    // The app closes it: told when Windows did.
    f.c.show_touch_keyboard(f.w, 5, false).unwrap();
    f.quiet();
    assert_eq!(f.counts(), (1, 1));
    f.windows_says(false, None);
    f.told(5, false, 0);
    // It is closed already.
    f.c.show_touch_keyboard(f.w, 6, false).unwrap();
    f.told(6, false, 0);
    assert_eq!(f.counts(), (1, 1));
}

#[test]
fn a_refusal_and_the_users_own_way_are_told() {
    let f = Fixture::new();
    let app = f.app();
    f.tap();
    f.said.0.lock().unwrap().agrees = false;
    f.c.show_touch_keyboard(f.w, 1, true).unwrap();
    f.told(1, false, 0);
    // Windows agrees, but no keyboard comes (a hardware one is there).
    f.said.0.lock().unwrap().agrees = true;
    f.c.show_touch_keyboard(f.w, 2, true).unwrap();
    f.quiet();
    f.told(2, false, 0);
    // The app changes its mind before it comes: Windows hears that.
    f.c.show_touch_keyboard(f.w, 3, true).unwrap();
    f.c.show_touch_keyboard(f.w, 4, false).unwrap();
    f.told(4, false, 0);
    assert_eq!(f.counts(), (3, 1));
    // Until then one that comes is the late one.
    std::thread::sleep(Duration::from_millis(1700));

    // The user opens and closes it.
    f.windows_says(true, docked(app, app.bottom - 50));
    f.told(4, true, 50);
    f.windows_says(false, None);
    f.told(4, false, 0);
}

#[test]
fn a_request_before_windows_did_the_last_one_counts() {
    let f = Fixture::new();
    let app = f.app();
    let open = docked(app, app.bottom - 100);
    f.tap();
    f.c.show_touch_keyboard(f.w, 1, true).unwrap();
    f.quiet();
    f.windows_says(true, open);
    f.told(1, true, 100);

    // Closed for one window and asked for by the next, before it is gone:
    // nothing is said of the old one, and it opens again.
    f.c.show_touch_keyboard(f.w, 2, false).unwrap();
    f.windows_says(true, docked(app, app.bottom - 90));
    f.c.show_touch_keyboard(f.w, 3, true).unwrap();
    f.windows_says(true, docked(app, app.bottom - 80));
    f.quiet();
    assert_eq!(f.counts(), (1, 1));
    f.windows_says(false, None);
    f.quiet();
    assert_eq!(f.counts(), (2, 1));
    f.windows_says(true, open);
    f.told(3, true, 100);

    // Closed, and Windows keeps it: that is said in the end.
    f.c.show_touch_keyboard(f.w, 4, false).unwrap();
    f.quiet();
    f.told(4, true, 100);
    f.c.show_touch_keyboard(f.w, 5, false).unwrap();
    f.windows_says(false, None);
    f.told(5, false, 0);

    // Closed before it came: it comes late, is closed again, and the app
    // does not take it for one the user opened.
    f.c.show_touch_keyboard(f.w, 6, true).unwrap();
    f.c.show_touch_keyboard(f.w, 7, false).unwrap();
    f.told(7, false, 0);
    let (_, hides) = f.counts();
    f.windows_says(true, open);
    f.quiet();
    assert_eq!(f.counts().1, hides + 1);
    f.windows_says(false, None);
    f.told(7, false, 0);
}

/// What Windows does on this PC. Nothing is asserted about the keyboard:
/// with a hardware keyboard or "Never" it does not open.
#[test]
#[ignore = "opens Windows' touch keyboard in front of the user"]
fn the_real_keyboard() {
    win::init_thread();
    let (c, rx) = Compositor::start().unwrap();
    let w = c
        .create_window(WindowSpec {
            title: "Andruna touch keyboard".into(),
            client_size: Some(Size::new(500, 900)),
            ..Default::default()
        })
        .unwrap();
    let h = win::Hwnd(c.native_window(w).unwrap().unwrap());
    std::thread::sleep(Duration::from_secs(1));
    let at = Contact {
        id: 0,
        at: Point::app(20.0, 20.0),
        down: true,
    };
    c.drive(w, Step::Touch(vec![at])).unwrap();
    c.drive(w, Step::Touch(vec![Contact { down: false, ..at }]))
        .unwrap();
    println!("foreground: {}", win::is_foreground(h));
    println!("dpi {}, window {:?}", win::dpi(h), win::window_rect(h));
    println!("monitor {:?}", win::monitor_of(h));
    c.show_touch_keyboard(w, 1, true).unwrap();
    std::thread::sleep(Duration::from_secs(3));
    c.show_touch_keyboard(w, 2, false).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    for e in rx.try_iter() {
        if let Event::TouchKeyboard { asked, cover, .. } = e {
            println!("{asked}: {cover:?}");
        }
    }
}
