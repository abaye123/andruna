//! Input latency of an app-owned window (ADR 0172, task T5) against part B
//! of `docs/plan/spike-results/S9-app-owned-window.md`. Not run by
//! default: it needs the interactive desktop of the main PC, and its last
//! series send real input.
//!
//! ```text
//! cargo test -p andruna-app --release --test input_latency -- --ignored --nocapture
//! ```
//!
//! The window host opens the window in this process with its compositor,
//! creates the main InputChannel there (`WindowHost::create_input_channel`)
//! and gives the app's end up; the end is taken back as sysd would take it
//! (`andruna_sysd::wm::app_input::take_from_app`) and read on a thread of
//! this process, as `ViewRootImpl`'s input receiver reads it in the app.
//! Every event gets its finished signal at once.
//!
//! Timestamps are on the uptime clock (`andruna_compositor::clock`), as in
//! part B: *sent* just before the input is handed to Windows or the
//! driver, *app has it* when `recv` on the app's end returned. One input
//! at a time, 25 ms apart; 10 warm-up samples are dropped and
//! `ANDRUNA_LATENCY_SAMPLES` (default 300) are kept per series.
//!
//! Series:
//!
//! 1. key, posted (`WM_KEYDOWN` with `PostMessageW`): part B's key series.
//!    Skipped when the window drops posted input (the input guard of task
//!    T10).
//! 2. touch move through the background driver: part B's touch series.
//! 3. key through `SendInput` (the window is brought to the foreground).
//! 4. mouse click through `SendInput` (`WM_POINTER*`): time to the
//!    `ACTION_DOWN`.
//! 5. mouse wheel through `SendInput` (`WM_POINTERWHEEL`): time to the
//!    `ACTION_SCROLL`.
//!
//! Series 3 to 5 move the mouse cursor over the window and put it back
//! afterwards; a series whose input does not reach the window (another
//! window in front, a locked desktop) is reported as skipped.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use andruna_app::window_host::WindowHost;
use andruna_compositor::android::{key, motion};
use andruna_compositor::clock::uptime_ns;
use andruna_compositor::drive::{Contact, Point, Step};
use andruna_compositor::inputmsg::{self, Message};
use andruna_compositor::sys::{inject, win};
use andruna_ipc::window::{self as w, FromApp, ToApp};
use andruna_sysd::wm::app_input;

const WM_KEYDOWN: u32 = 0x100;
const WM_KEYUP: u32 = 0x101;
const VK_A: usize = 0x41;
const SCAN_A: u16 = 0x1E;
const WARM_UP: usize = 10;
const PAUSE: Duration = Duration::from_millis(25);

/// What the app's end received, and when.
#[derive(Clone, Copy, Debug)]
struct Got {
    key: Option<i32>,
    motion: Option<i32>,
    at: i64,
}

fn spec() -> w::Spec {
    w::Spec {
        title: "Andruna input latency".into(),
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
        client_size: Some((800, 600)),
        size_preset: w::SizePreset::PhonePortrait,
        placement: None,
        no_activate: false,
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

/// The app's input receiver: reads the end, answers every event and
/// passes what came on.
fn receiver(end: andruna_seqpacket::SeqPacket, out: mpsc::Sender<Got>) {
    while let Ok(b) = end.recv(None) {
        let at = uptime_ns();
        let Ok(m) = inputmsg::decode(&b) else {
            continue;
        };
        let (seq, got) = match &m {
            Message::Key { seq, body } => (
                Some(*seq),
                Got {
                    key: Some(body.action),
                    motion: None,
                    at,
                },
            ),
            Message::Motion { seq, head, .. } => (
                Some(*seq),
                Got {
                    key: None,
                    motion: Some(head.action & motion::ACTION_MASK),
                    at,
                },
            ),
            Message::Focus { seq, .. }
            | Message::TouchMode { seq, .. }
            | Message::Capture { seq, .. }
            | Message::Drag { seq, .. } => (
                Some(*seq),
                Got {
                    key: None,
                    motion: None,
                    at,
                },
            ),
            _ => (
                None,
                Got {
                    key: None,
                    motion: None,
                    at,
                },
            ),
        };
        if let Some(seq) = seq {
            let f = Message::Finished {
                seq,
                handled: true,
                consume_time: uptime_ns(),
            };
            let _ = end.send(&inputmsg::encode(&f), andruna_seqpacket::Send::Block);
        }
        if out.send(got).is_err() {
            return;
        }
    }
}

/// Median and 95th percentile in microseconds.
fn stats(mut v: Vec<i64>) -> (f64, f64) {
    v.sort_unstable();
    let at = |q: usize| v[(v.len() * q / 100).min(v.len() - 1)] as f64 / 1000.0;
    (at(50), at(95))
}

/// One series: `send` hands one input over; the sample ends with the
/// first message `want` accepts. `None` when the first input never
/// arrives.
fn series(
    rx: &mpsc::Receiver<Got>,
    n: usize,
    mut send: impl FnMut(usize),
    want: impl Fn(&Got) -> bool,
) -> Option<Vec<i64>> {
    let mut v = Vec::with_capacity(n);
    for i in 0..n + WARM_UP {
        while rx.try_recv().is_ok() {}
        let sent = uptime_ns();
        send(i);
        let until = Instant::now() + Duration::from_secs(1);
        let got = loop {
            let left = until.checked_duration_since(Instant::now());
            match left.and_then(|l| rx.recv_timeout(l).ok()) {
                Some(g) if want(&g) => break Some(g),
                Some(_) => continue,
                None => break None,
            }
        };
        match got {
            Some(g) if i >= WARM_UP => v.push(g.at - sent),
            Some(_) => {}
            None if i == 0 => return None,
            None => eprintln!("sample {i} lost"),
        }
        std::thread::sleep(PAUSE);
    }
    Some(v)
}

fn report(name: &str, r: Option<Vec<i64>>, part_b: &str) {
    match r {
        Some(v) if !v.is_empty() => {
            let n = v.len();
            let (median, p95) = stats(v);
            println!("| {name} | {median:.0} / {p95:.0} (n {n}) | {part_b} |");
        }
        _ => println!("| {name} | skipped: the input did not reach the window | {part_b} |"),
    }
}

/// A turn of the mouse wheel by one detent, through `SendInput`.
fn wheel() -> std::io::Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
    };
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 120,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // SAFETY: one initialized INPUT of the size passed.
    let n = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    if n == 1 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn cursor() -> (i32, i32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut p = POINT::default();
    // SAFETY: a valid out pointer.
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

#[test]
#[ignore = "desktop and real input: run on the main PC (see the module comment)"]
fn input_latency_of_an_app_owned_window() {
    win::init_thread();
    let n: usize = std::env::var("ANDRUNA_LATENCY_SAMPLES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300)
        .max(1);
    let (tx, reports) = mpsc::channel();
    let (host, _connection) = WindowHost::open(&spec(), move |m: FromApp| {
        let _ = tx.send(m);
    })
    .expect("the window opens");
    let end = Instant::now() + Duration::from_secs(10);
    while !matches!(
        reports.recv_timeout(Duration::from_secs(10)),
        Ok(FromApp::Configuration { .. })
    ) {
        assert!(Instant::now() < end, "no configuration from the window");
    }
    let value = host.create_input_channel(None).unwrap();
    let app_end = app_input::take_from_app(app_input::current_process(), value).unwrap();
    let (got_tx, got) = mpsc::channel();
    std::thread::spawn(move || receiver(app_end, got_tx));
    let c = host.compositor();
    let window = host.window();
    let h = win::Hwnd(host.hwnd());
    let key_down = |g: &Got| g.key == Some(key::ACTION_DOWN);

    // 1. Posted keys.
    let posted = series(
        &got,
        n,
        |_| {
            let _ = inject::post(h, WM_KEYDOWN, VK_A, inject::key_lparam(SCAN_A, true));
            let _ = inject::post(h, WM_KEYUP, VK_A, inject::key_lparam(SCAN_A, false));
        },
        key_down,
    );

    // 2. Touch moves through the driver.
    let at = |i: usize| Point::dp(100.0 + (i % 50) as f32, 150.0);
    c.drive(
        window,
        Step::Touch(vec![Contact {
            id: 1,
            at: at(0),
            down: true,
        }]),
    )
    .unwrap();
    let driven = series(
        &got,
        n,
        |i| {
            let _ = c.drive(
                window,
                Step::Touch(vec![Contact {
                    id: 1,
                    at: at(i + 1),
                    down: true,
                }]),
            );
        },
        |g| g.motion == Some(motion::ACTION_MOVE),
    );
    c.drive(
        window,
        Step::Touch(vec![Contact {
            id: 1,
            at: at(0),
            down: false,
        }]),
    )
    .unwrap();

    // 3 to 5. Through Windows' input stack.
    let home = cursor();
    let _ = host.apply(ToApp::Focus);
    std::thread::sleep(Duration::from_millis(300));
    let sent_keys = series(
        &got,
        n,
        |_| {
            let _ = inject::key(SCAN_A, true);
            let _ = inject::key(SCAN_A, false);
        },
        key_down,
    );
    let r = win::window_rect(h);
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let clicks = series(
        &got,
        n,
        |_| {
            let _ = inject::mouse_click(cx, cy);
        },
        |g| g.motion == Some(motion::ACTION_DOWN),
    );
    let _ = inject::mouse_move(cx, cy);
    let wheels = series(
        &got,
        n,
        |_| {
            let _ = wheel();
        },
        |g| g.motion == Some(motion::ACTION_SCROLL),
    );
    let _ = inject::mouse_move(home.0, home.1);

    println!();
    println!("Input latency of an app-owned window, sent to app has it, us, median / p95");
    println!();
    println!("| Series | This run | Part B, run 1 (today / candidate) |");
    println!("| --- | ---: | ---: |");
    report("key, posted", posted, "117 / 218 / 57 / 96");
    report("touch move, driver", driven, "104 / 214 / -");
    report("key, SendInput", sent_keys, "not measured");
    report(
        "mouse click, SendInput (WM_POINTER)",
        clicks,
        "not measured",
    );
    report(
        "mouse wheel, SendInput (WM_POINTERWHEEL)",
        wheels,
        "not measured",
    );
    let _ = host.apply(ToApp::Close);
}
