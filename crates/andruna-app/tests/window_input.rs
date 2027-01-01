//! InputChannels created in the app process for the task window it owns
//! (ADR 0172, task T5): the window host opens the window in this process,
//! creates the main InputChannel and a further window's channel in its own
//! compositor, and gives the app's ends up as handle values; sysd's side
//! (`andruna_sysd::wm::app_input`) takes them back out of the process and
//! checks them, as it does before passing them to the system server.
//!
//! Input comes from the compositor's background driver (ADR 0164), which
//! applies keys, touches and wheel turns inside the compositor thread and
//! publishes them on the window's channels as the window procedure does
//! for Windows' messages: no real input and no posted messages, so this
//! runs on CI.

use std::sync::Mutex;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use andruna_app::window_host::WindowHost;
use andruna_app::window_input::{FOCUSABLE, TOUCH_MODAL};
use andruna_compositor::android::{key, keycode, motion};
use andruna_compositor::drive::{Contact, Point, Step};
use andruna_compositor::inputmsg::{self, Message};
use andruna_compositor::sys::win;
use andruna_ipc::window::{self as w, FromApp, ToApp};
use andruna_seqpacket::SeqPacket;
use andruna_sysd::wm::app_input;

static DESKTOP: Mutex<()> = Mutex::new(());

fn spec() -> w::Spec {
    w::Spec {
        title: "Andruna app InputChannel test".into(),
        activity: w::ActivitySpec {
            resizeable: true,
            min_width_dp: None,
            min_height_dp: None,
            orientation: w::Orientation::Unspecified,
            min_aspect_ratio: None,
            max_aspect_ratio: None,
            target_sdk: 35,
            hold: None,
        },
        caption_color: None,
        splash: None,
        client_size: Some((480, 640)),
        size_preset: w::SizePreset::PhonePortrait,
        placement: None,
        no_activate: true,
        app_user_model_id: String::new(),
        icon: Vec::new(),
        starting_window: None,
        bottom_bar: true,
        chrome_text: w::ChromeText::default(),
        settings: w::Settings {
            app_title_bar: false,
            ..Default::default()
        },
    }
}

/// Opens the window in this process and waits for its first layout.
fn open() -> (
    WindowHost,
    andruna_compositor::producer::Connection,
    mpsc::Receiver<FromApp>,
) {
    let (tx, rx) = mpsc::channel();
    let (host, connection) = WindowHost::open(&spec(), move |m: FromApp| {
        let _ = tx.send(m);
    })
    .expect("the window opens");
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let left = end
            .checked_duration_since(Instant::now())
            .expect("no configuration from the window");
        match rx.recv_timeout(left).expect("no configuration") {
            FromApp::Configuration { .. } => break,
            _ => continue,
        }
    }
    (host, connection, rx)
}

/// What sysd does with a value the app reported: takes the handle out of
/// the app's process (here this one) and checks it.
fn taken(value: u64) -> SeqPacket {
    app_input::take_from_app(app_input::current_process(), value).expect("sysd takes the app's end")
}

fn seq_of(m: &Message) -> Option<u32> {
    match m {
        Message::Key { seq, .. }
        | Message::Motion { seq, .. }
        | Message::Focus { seq, .. }
        | Message::TouchMode { seq, .. }
        | Message::Capture { seq, .. }
        | Message::Drag { seq, .. } => Some(*seq),
        _ => None,
    }
}

/// Reads the channel as the app's input receiver does (every event gets
/// its finished signal) until `n` messages matched `pick`.
fn read<T>(end: &SeqPacket, n: usize, mut pick: impl FnMut(&Message) -> Option<T>) -> Vec<T> {
    let mut got = Vec::new();
    let until = Instant::now() + Duration::from_secs(10);
    while got.len() < n {
        let left = until
            .checked_duration_since(Instant::now())
            .unwrap_or_else(|| panic!("only {} of {n} input messages", got.len()));
        let b = end.recv(Some(left)).expect("an input message");
        let m = inputmsg::decode(&b).expect("an InputMessage");
        if let Some(seq) = seq_of(&m) {
            let f = Message::Finished {
                seq,
                handled: true,
                consume_time: andruna_compositor::clock::uptime_ns(),
            };
            end.send(&inputmsg::encode(&f), andruna_seqpacket::Send::Block)
                .expect("finished signal");
        }
        if let Some(v) = pick(&m) {
            got.push(v);
        }
    }
    got
}

fn motion_action(m: &Message) -> Option<i32> {
    match m {
        Message::Motion { head, .. } => Some(head.action & motion::ACTION_MASK),
        _ => None,
    }
}

fn touch(down: bool) -> Step {
    Step::Touch(vec![Contact {
        id: 1,
        at: Point::dp(40.0, 60.0),
        down,
    }])
}

#[test]
fn the_app_creates_its_windows_input_channels() {
    let _g = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    win::init_thread();
    let (host, _connection, _reports) = open();
    let c = host.compositor();
    let window = host.window();

    // The main channel: keys, touches and the wheel reach the app's end.
    // sysd's request on the window channel and the app's answer.
    let main = match host.apply(ToApp::InputChannel { id: 3 }).unwrap() {
        Some(FromApp::InputChannel {
            id: 3,
            handle: Some(h),
        }) => taken(h),
        m => panic!("no InputChannel: {m:?}"),
    };
    host.apply(ToApp::FocusInputChannel { id: Some(3) })
        .unwrap();
    c.drive(
        window,
        Step::Key {
            code: keycode::A,
            down: true,
        },
    )
    .unwrap();
    c.drive(
        window,
        Step::Key {
            code: keycode::A,
            down: false,
        },
    )
    .unwrap();
    let keys = read(&main, 2, |m| match m {
        Message::Key { body, .. } => Some((body.action, body.key_code)),
        _ => None,
    });
    assert_eq!(
        keys,
        [(key::ACTION_DOWN, keycode::A), (key::ACTION_UP, keycode::A)]
    );
    c.drive(window, touch(true)).unwrap();
    c.drive(window, touch(false)).unwrap();
    let touches = read(&main, 2, |m| {
        motion_action(m).filter(|a| [motion::ACTION_DOWN, motion::ACTION_UP].contains(a))
    });
    assert_eq!(touches, [motion::ACTION_DOWN, motion::ACTION_UP]);
    c.drive(
        window,
        Step::Scroll {
            at: Point::dp(40.0, 60.0),
            vertical: 1.0,
            horizontal: 0.0,
        },
    )
    .unwrap();
    let scrolls = read(&main, 1, |m| {
        motion_action(m).filter(|a| *a == motion::ACTION_SCROLL)
    });
    assert_eq!(scrolls, [motion::ACTION_SCROLL]);

    // A further window's channel (a dialog): once bound over the window,
    // touch-modal and focusable, it takes the gestures.
    let (child, value) = match host.apply(ToApp::ChildInput { id: 5 }).unwrap() {
        Some(FromApp::ChildInput {
            id: 5,
            channel: Some(c),
        }) => c,
        m => panic!("no child InputChannel: {m:?}"),
    };
    assert_ne!(child, 0);
    let dialog = taken(value);
    let bind = |flags: u32| ToApp::BindChildInput {
        child,
        surface: 0,
        rect: w::Rect::new(0, 0, 4096, 4096),
        flags,
    };
    assert!(
        host.apply(bind(8)).is_err(),
        "unknown flag bits are refused"
    );
    assert_eq!(host.apply(bind(TOUCH_MODAL | FOCUSABLE)).unwrap(), None);
    c.drive(window, touch(true)).unwrap();
    c.drive(window, touch(false)).unwrap();
    let on_dialog = read(&dialog, 2, |m| {
        motion_action(m).filter(|a| [motion::ACTION_DOWN, motion::ACTION_UP].contains(a))
    });
    assert_eq!(on_dialog, [motion::ACTION_DOWN, motion::ACTION_UP]);

    // Hidden, it takes nothing: the main channel has the gestures again.
    host.apply(ToApp::UnplaceChildInput { child }).unwrap();
    c.drive(window, touch(true)).unwrap();
    c.drive(window, touch(false)).unwrap();
    let back = read(&main, 2, |m| {
        motion_action(m).filter(|a| [motion::ACTION_DOWN, motion::ACTION_UP].contains(a))
    });
    assert_eq!(back, [motion::ACTION_DOWN, motion::ACTION_UP]);

    // Removed, its channel closes.
    host.apply(ToApp::RemoveChildInput { child }).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    let closed = loop {
        match dialog.recv(Some(Duration::from_millis(200))) {
            Ok(_) => {}
            Err(andruna_seqpacket::Error::Closed) => break true,
            Err(_) if Instant::now() > until => break false,
            Err(_) => {}
        }
    };
    assert!(closed, "the removed channel did not close");
    assert!(c.input_idle(window).is_ok());
}
