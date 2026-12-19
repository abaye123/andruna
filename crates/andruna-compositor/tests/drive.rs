//! The background driver (ADR 0164): input straight into a task window's
//! input path and screenshots of the window as composed, while the window
//! is behind other windows, cloaked (another virtual desktop) or
//! minimized. Nothing it does may change Windows' foreground window or
//! move the cursor; the test checks both.

use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use andruna_compositor::android::{key, keycode, motion, source};
use andruna_compositor::compositor::{Compositor, Event, WindowId, WindowSpec};
use andruna_compositor::drive::{self, Contact, Gesture, Point, Step};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::input::{ImeEvent, InputEvent};
use andruna_compositor::surface::{BufferFormat, NativeSurface, create_device};
use andruna_compositor::sys::gfx::Image;
use andruna_compositor::sys::win;

fn events_until(
    ack: Option<&Compositor>,
    rx: &Receiver<Event>,
    w: WindowId,
    timeout: Duration,
    mut done: impl FnMut(&[InputEvent]) -> bool,
) -> Vec<InputEvent> {
    let end = Instant::now() + timeout;
    let mut got = Vec::new();
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(Event::Input { window, event, .. }) if window == w => {
                got.push(event);
                if done(&got) {
                    break;
                }
            }
            // Committed text goes to the editor's input connection (the
            // input services, which acknowledge it as sysd does).
            Ok(Event::ImeCommit { window, id, text }) if window == w => {
                if let Some(c) = ack {
                    c.ime_committed(id).unwrap();
                }
                got.push(InputEvent::Ime(ImeEvent::Commit { text }));
                if done(&got) {
                    break;
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    got
}

fn motions(events: &[InputEvent]) -> Vec<&andruna_compositor::input::MotionEvent> {
    events
        .iter()
        .filter_map(|e| match e {
            InputEvent::Motion(m) => Some(m),
            _ => None,
        })
        .collect()
}

fn center(img: &Image) -> (u8, u8, u8) {
    let (x, y) = (img.width / 2, img.height / 2);
    let i = ((y * img.width + x) * 4) as usize;
    (img.bgra[i + 2], img.bgra[i + 1], img.bgra[i])
}

fn shows(c: &Compositor, w: WindowId, want: (u8, u8, u8)) -> Image {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let img = c.screenshot(w).expect("screenshot");
        let got = center(&img);
        let close = |a: u8, b: u8| (a as i32 - b as i32).abs() <= 8;
        if close(got.0, want.0) && close(got.1, want.1) && close(got.2, want.2) {
            return img;
        }
        assert!(Instant::now() < end, "center is {got:?}, want {want:?}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn drives_a_background_window_without_touching_the_desktop() {
    win::init_thread();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna driver test".into(),
            client_size: Some(Size::new(400, 300)),
            no_activate: true,
            ..Default::default()
        })
        .expect("window");
    let hwnd = win::Hwnd(c.native_window(w).unwrap().unwrap());
    // Ask Windows to minimize later; first the window's configuration.
    let end = Instant::now() + Duration::from_secs(5);
    let layout = loop {
        if let Some(l) = c.layout(w).unwrap() {
            break l;
        }
        assert!(Instant::now() < end, "no layout");
        std::thread::sleep(Duration::from_millis(20));
    };
    let before = win::foreground_and_cursor();

    // Frames: red, as composed, while another window has the foreground.
    let (_sid, handle) = c.create_surface(w, 0, Rect::new(0, 0, 400, 300)).unwrap();
    let device = create_device().unwrap();
    let s = NativeSurface::open(&device, &handle, BufferFormat::Rgba8888).unwrap();
    s.clear([1.0, 0.0, 0.0, 1.0]).unwrap();
    s.present(0).unwrap();
    c.first_frame(w).unwrap();
    let img = shows(&c, w, (255, 0, 0));
    let client = win::client_size(hwnd);
    assert_eq!(
        (img.width as i32, img.height as i32),
        (client.width, client.height)
    );

    // A tap: touchscreen events at the app's pixels, after the window got
    // Android's focus.
    let at = Point::client(100.0, 120.0);
    drive::perform(
        &c,
        w,
        &Gesture::Tap {
            at,
            hold: Duration::from_millis(40),
        },
    )
    .unwrap();
    let got = events_until(Some(&c), &rx, w, Duration::from_secs(3), |e| {
        motions(e)
            .iter()
            .any(|m| m.action_masked() == motion::ACTION_UP)
    });
    assert!(
        matches!(got.first(), Some(InputEvent::Focus { has_focus: true })),
        "focus first: {got:?}"
    );
    let m = motions(&got);
    assert_eq!(m.len(), 2, "{got:?}");
    let (x, y) = at.to_app(
        layout.content.left,
        layout.content.top,
        layout.scale,
        layout.config.density_dpi,
    );
    for e in &m {
        assert_eq!(e.source, source::TOUCHSCREEN);
        assert_eq!(e.device_id, andruna_compositor::input::device::TOUCHSCREEN);
        assert_eq!((e.current()[0].x(), e.current()[0].y()), (x, y));
    }
    assert_eq!(m[0].action_masked(), motion::ACTION_DOWN);
    let held = m[1].event_time_ns() - m[0].down_time_ns;
    assert!(held >= 30_000_000, "held {held} ns");

    // Two fingers: a pointer down and up between the first finger's.
    drive::perform(
        &c,
        w,
        &Gesture::TwoFingers {
            from: [Point::dp(20.0, 20.0), Point::dp(60.0, 20.0)],
            to: [Point::dp(10.0, 20.0), Point::dp(80.0, 20.0)],
            duration: Duration::from_millis(40),
        },
    )
    .unwrap();
    let got = events_until(Some(&c), &rx, w, Duration::from_secs(3), |e| {
        motions(e)
            .iter()
            .any(|m| m.action_masked() == motion::ACTION_UP)
    });
    let actions: Vec<i32> = motions(&got).iter().map(|m| m.action_masked()).collect();
    assert_eq!(actions.first(), Some(&motion::ACTION_DOWN), "{actions:?}");
    assert!(
        actions.contains(&motion::ACTION_POINTER_DOWN),
        "{actions:?}"
    );
    assert!(actions.contains(&motion::ACTION_POINTER_UP), "{actions:?}");
    assert_eq!(actions.last(), Some(&motion::ACTION_UP), "{actions:?}");

    // A mouse click and the wheel: the mouse device.
    drive::perform(
        &c,
        w,
        &Gesture::Click {
            at: Point::client(50.0, 60.0),
            secondary: false,
        },
    )
    .unwrap();
    c.drive(
        w,
        Step::Scroll {
            at: Point::client(50.0, 60.0),
            vertical: -1.0,
            horizontal: 0.0,
        },
    )
    .unwrap();
    let got = events_until(Some(&c), &rx, w, Duration::from_secs(3), |e| {
        motions(e)
            .iter()
            .any(|m| m.action_masked() == motion::ACTION_SCROLL)
    });
    let m = motions(&got);
    assert!(m.iter().all(|e| e.source == source::MOUSE), "{m:?}");
    let actions: Vec<i32> = m.iter().map(|e| e.action_masked()).collect();
    assert!(actions.contains(&motion::ACTION_DOWN), "{actions:?}");
    assert!(
        actions.contains(&motion::ACTION_BUTTON_PRESS),
        "{actions:?}"
    );
    assert!(actions.contains(&motion::ACTION_UP), "{actions:?}");
    assert_eq!(
        m.last().unwrap().current()[0].get(motion::AXIS_VSCROLL),
        -1.0
    );

    // Keys: a keyboard key with its scan code, Back from the virtual
    // keyboard, and text committed to the editor (Hebrew).
    drive::perform(
        &c,
        w,
        &Gesture::Key {
            code: keycode::ENTER,
            modifiers: vec![],
        },
    )
    .unwrap();
    drive::perform(
        &c,
        w,
        &Gesture::Key {
            code: keycode::BACK,
            modifiers: vec![],
        },
    )
    .unwrap();
    c.drive(w, Step::Text("\u{5e9}\u{5dc}\u{5d5}\u{5dd}".into()))
        .unwrap();
    let got = events_until(Some(&c), &rx, w, Duration::from_secs(3), |e| {
        e.iter().any(|e| matches!(e, InputEvent::Ime(_)))
    });
    let keys: Vec<_> = got
        .iter()
        .filter_map(|e| match e {
            InputEvent::Key(k) => Some((k.action, k.key_code, k.scan_code, k.source)),
            _ => None,
        })
        .collect();
    assert_eq!(
        keys,
        vec![
            (key::ACTION_DOWN, keycode::ENTER, 28, source::KEYBOARD),
            (key::ACTION_UP, keycode::ENTER, 28, source::KEYBOARD),
            (key::ACTION_DOWN, keycode::BACK, 0, source::KEYBOARD),
            (key::ACTION_UP, keycode::BACK, 0, source::KEYBOARD),
        ]
    );
    assert!(got.contains(&InputEvent::Ime(ImeEvent::Commit {
        text: "\u{5e9}\u{5dc}\u{5d5}\u{5dd}".into()
    })));
    assert!(c.input_idle(w).unwrap());

    // Cloaked (as on another virtual desktop): still composed.
    win::set_cloaked(hwnd, true).unwrap();
    s.clear([0.0, 1.0, 0.0, 1.0]).unwrap();
    s.present(0).unwrap();
    shows(&c, w, (0, 255, 0));
    win::set_cloaked(hwnd, false).unwrap();

    // Minimized: composed off screen at the restored size; input still
    // reaches the app.
    minimize(hwnd);
    assert!(win::is_minimized(hwnd));
    s.clear([0.0, 0.0, 1.0, 1.0]).unwrap();
    s.present(0).unwrap();
    let img = shows(&c, w, (0, 0, 255));
    assert_eq!(
        (img.width as i32, img.height as i32),
        (client.width, client.height),
        "a minimized window at its restored size"
    );
    assert!(win::is_minimized(hwnd), "a screenshot restored the window");
    c.drive(
        w,
        Step::Touch(vec![Contact {
            id: 7,
            at: Point::client(10.0, 10.0),
            down: true,
        }]),
    )
    .unwrap();
    c.drive(w, Step::Touch(vec![])).unwrap();
    let got = events_until(Some(&c), &rx, w, Duration::from_secs(3), |e| {
        motions(e)
            .iter()
            .any(|m| m.action_masked() == motion::ACTION_UP)
    });
    assert_eq!(motions(&got).len(), 2, "{got:?}");

    // Nothing of the desktop changed: the task window never took the
    // foreground or Windows' keyboard focus. (The cursor is the user's on
    // a shared desktop and may move meanwhile; the driver has no call that
    // moves it.)
    let after = win::foreground_and_cursor();
    assert_ne!(after.0, hwnd.0, "the task window took the foreground");
    assert_ne!(before.0, hwnd.0, "the task window had the foreground");
    assert_ne!(
        win::thread_focus(hwnd),
        Some(hwnd.0),
        "the task window got Windows' keyboard focus"
    );
    c.close(w).unwrap();
}

fn minimize(h: win::Hwnd) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, ShowWindow};
    // SAFETY: a window of this process; no pointers.
    unsafe {
        let _ = ShowWindow(h.raw(), SW_SHOWMINNOACTIVE);
    }
    let end = Instant::now() + Duration::from_secs(3);
    while !win::is_minimized(h) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The arrow keys as a touch joystick (ADR 0228), through the window's
/// input path as the driver and Windows' input take it: a stick key puts
/// a finger down at the stick's center and drags it by the radius; a
/// mouse click while steering is a second finger of the same gesture
/// (`ACTION_POINTER_DOWN`); the stick keys are no key events; "Set stick
/// position" takes the next click as the new center; off, the arrow keys
/// are keys again.
#[test]
fn the_arrow_keys_are_a_touch_joystick() {
    use andruna_compositor::input::joystick::JoystickConfig;
    win::init_thread();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna joystick test".into(),
            client_size: Some(Size::new(400, 300)),
            no_activate: true,
            joystick: Some(JoystickConfig {
                anchor: (0.5, 0.5),
                radius: 0.25,
                wasd: false,
                menu_text: "Set stick position".into(),
            }),
            ..Default::default()
        })
        .expect("window");
    let end = Instant::now() + Duration::from_secs(5);
    let layout = loop {
        if let Some(l) = c.layout(w).unwrap() {
            break l;
        }
        assert!(Instant::now() < end, "no layout");
        std::thread::sleep(Duration::from_millis(20));
    };
    let size = layout.config.window.bounds.size();
    let (width, height) = (size.width as f32, size.height as f32);
    let r = 0.25 * width.min(height);
    let key = |code, down| c.drive(w, Step::Key { code, down }).unwrap();
    let until_action = |a: i32| {
        events_until(Some(&c), &rx, w, Duration::from_secs(3), move |e| {
            motions(e).iter().any(|m| m.action_masked() == a)
        })
    };
    let xy = |m: &andruna_compositor::input::MotionEvent| -> Vec<(f32, f32)> {
        m.current().iter().map(|p| (p.x(), p.y())).collect()
    };
    let close = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 0.5 && (a.1 - b.1).abs() < 0.5;

    // Right: down at the center, then a move by the radius.
    key(keycode::DPAD_RIGHT, true);
    let got = until_action(motion::ACTION_MOVE);
    assert!(
        !got.iter().any(|e| matches!(e, InputEvent::Key(_))),
        "a stick key reached the app as a key: {got:?}"
    );
    let m = motions(&got);
    assert_eq!(m.len(), 2, "{got:?}");
    assert_eq!(m[0].action, motion::ACTION_DOWN);
    assert_eq!(m[0].source, source::TOUCHSCREEN);
    assert_eq!(m[0].pointers[0].tool_type, motion::TOOL_TYPE_FINGER);
    let center = (width / 2.0, height / 2.0);
    assert!(close(xy(m[0])[0], center), "{:?}", xy(m[0]));
    assert!(
        close(xy(m[1])[0], (center.0 + r, center.1)),
        "{:?}",
        xy(m[1])
    );

    // Up too: a diagonal of the same length.
    key(keycode::DPAD_UP, true);
    let got = until_action(motion::ACTION_MOVE);
    let d = r * std::f32::consts::FRAC_1_SQRT_2;
    let m = motions(&got);
    assert!(
        close(xy(m[0])[0], (center.0 + d, center.1 - d)),
        "{:?}",
        xy(m[0])
    );

    // A click while steering: a second finger of the same gesture.
    drive::perform(
        &c,
        w,
        &Gesture::Click {
            at: Point::app(20.0, 30.0),
            secondary: false,
        },
    )
    .unwrap();
    let got = until_action(motion::ACTION_POINTER_UP);
    let touch: Vec<_> = motions(&got)
        .into_iter()
        .filter(|m| m.source == source::TOUCHSCREEN)
        .collect();
    let actions: Vec<i32> = touch.iter().map(|m| m.action).collect();
    assert_eq!(
        actions,
        vec![
            motion::with_index(motion::ACTION_POINTER_DOWN, 1),
            motion::with_index(motion::ACTION_POINTER_UP, 1),
        ],
        "{got:?}"
    );
    let ids: Vec<i32> = touch[0].pointers.iter().map(|p| p.id).collect();
    assert_eq!(ids, vec![0, 1]);
    assert!(close(xy(touch[0])[1], (20.0, 30.0)), "{:?}", xy(touch[0]));

    // Both keys up: the finger lifts where it was.
    key(keycode::DPAD_UP, false);
    key(keycode::DPAD_RIGHT, false);
    let got = until_action(motion::ACTION_UP);
    let m = motions(&got);
    assert_eq!(m.last().unwrap().action, motion::ACTION_UP);
    assert!(!got.iter().any(|e| matches!(e, InputEvent::Key(_))));

    // "Set stick position": the next click is the new center, not the
    // app's.
    c.pick_joystick_anchor(w).unwrap();
    drive::perform(
        &c,
        w,
        &Gesture::Click {
            at: Point::app(width / 4.0, height * 0.75),
            secondary: false,
        },
    )
    .unwrap();
    let end = Instant::now() + Duration::from_secs(3);
    let anchor = loop {
        let left = end
            .checked_duration_since(Instant::now())
            .expect("no anchor");
        match rx.recv_timeout(left) {
            Ok(Event::JoystickAnchor { window, x, y }) if window == w => break (x, y),
            Ok(Event::Input {
                event: InputEvent::Motion(m),
                ..
            }) if m.source == source::TOUCHSCREEN => panic!("the pick reached the app: {m:?}"),
            Ok(_) => {}
            Err(e) => panic!("no anchor: {e}"),
        }
    };
    assert!(
        close((anchor.0 * 100.0, anchor.1 * 100.0), (25.0, 75.0)),
        "{anchor:?}"
    );
    key(keycode::DPAD_LEFT, true);
    let got = until_action(motion::ACTION_MOVE);
    let m: Vec<_> = motions(&got)
        .into_iter()
        .filter(|m| m.source == source::TOUCHSCREEN)
        .collect();
    assert_eq!(m[0].action, motion::ACTION_DOWN, "{got:?}");
    assert!(
        close(xy(m[0])[0], (width / 4.0, height * 0.75)),
        "{:?}",
        xy(m[0])
    );

    // Off: the finger lifts, and the arrow keys are keys again.
    c.set_joystick(w, None).unwrap();
    let got = until_action(motion::ACTION_UP);
    assert!(!motions(&got).is_empty());
    key(keycode::DPAD_LEFT, false);
    drive::perform(
        &c,
        w,
        &Gesture::Key {
            code: keycode::DPAD_DOWN,
            modifiers: vec![],
        },
    )
    .unwrap();
    let got = events_until(Some(&c), &rx, w, Duration::from_secs(3), |e| {
        e.iter()
            .any(|e| matches!(e, InputEvent::Key(k) if k.action == key::ACTION_UP && k.key_code == keycode::DPAD_DOWN))
    });
    let keys: Vec<_> = got
        .iter()
        .filter_map(|e| match e {
            InputEvent::Key(k) => Some((k.action, k.key_code)),
            _ => None,
        })
        .collect();
    assert!(
        keys.contains(&(key::ACTION_DOWN, keycode::DPAD_DOWN)),
        "{keys:?}"
    );
    assert!(motions(&got).is_empty(), "{got:?}");
    c.close(w).unwrap();
}
