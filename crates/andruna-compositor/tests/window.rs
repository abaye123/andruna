//! Opens real windows on the desktop: draws through DirectComposition,
//! resizes, checks configuration changes and screenshots, and sends input
//! through Windows' input stack.
//!
//! The tests share the desktop, so they run one at a time (a lock).

use std::sync::Mutex;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use andruna_compositor::android::config::*;
use andruna_compositor::android::{key, keycode, motion};
use andruna_compositor::channel::{DEFAULT_CAPACITY, InputChannel, InputPublisher};
use andruna_compositor::clock;
use andruna_compositor::compositor::{Compositor, Event, SharedDevice, WindowId, WindowSpec};
use andruna_compositor::config::{self, ActivitySpec, RequestedOrientation};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::input::InputEvent;
use andruna_compositor::producer::Connection;
use andruna_compositor::surface::{BufferFormat, NativeSurface, create_device};
use andruna_compositor::sys::gfx::Image;
use andruna_compositor::sys::swapchain::SwapChain;
use andruna_compositor::sys::{inject, win};

static DESKTOP: Mutex<()> = Mutex::new(());

/// Serializes the tests and makes the test thread per-monitor DPI aware,
/// so its window measurements and injected coordinates are physical
/// pixels like the compositor's.
fn desktop() -> std::sync::MutexGuard<'static, ()> {
    let g = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    win::init_thread();
    g
}

fn wait_for<T>(
    rx: &Receiver<Event>,
    timeout: Duration,
    mut f: impl FnMut(&Event) -> Option<T>,
) -> Option<T> {
    let end = Instant::now() + timeout;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(e) => {
                if let Some(t) = f(&e) {
                    return Some(t);
                }
            }
            Err(_) => return None,
        }
    }
    None
}

fn config_of(rx: &Receiver<Event>, w: WindowId) -> Option<(config::WindowLayout, u32)> {
    wait_for(rx, Duration::from_secs(5), |e| match e {
        Event::Configuration {
            window,
            layout,
            changes,
        } if *window == w => Some((*layout, *changes)),
        _ => None,
    })
}

/// (b, g, r) at a pixel.
fn pixel(img: &Image, x: u32, y: u32) -> (u8, u8, u8) {
    let i = ((y * img.width + x) * 4) as usize;
    (img.bgra[i], img.bgra[i + 1], img.bgra[i + 2])
}

fn close(c: (u8, u8, u8), want: (u8, u8, u8)) -> bool {
    let d = |a: u8, b: u8| (a as i32 - b as i32).abs() <= 8;
    d(c.0, want.0) && d(c.1, want.1) && d(c.2, want.2)
}

/// Screenshots until the center has `want` (presents reach the screen
/// on the next composition).
fn wait_for_color(c: &Compositor, w: WindowId, at: (u32, u32), want: (u8, u8, u8)) -> (u8, u8, u8) {
    let mut last = (0, 0, 0);
    for _ in 0..50 {
        let img = c.screenshot(w).expect("screenshot");
        last = pixel(&img, at.0.min(img.width - 1), at.1.min(img.height - 1));
        if close(last, want) {
            return last;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    last
}

#[test]
fn draws_resizes_and_reports_configuration_changes() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna compositor test".into(),
            client_size: Some(Size::new(640, 480)),
            ..Default::default()
        })
        .expect("window");
    let (first, changes) = config_of(&rx, w).expect("first configuration");
    assert_eq!(changes, 0);
    let hwnd = win::Hwnd(c.native_window(w).unwrap().unwrap());
    let dpi = win::dpi(hwnd);
    assert_eq!(first.config.density_dpi, config::density_dpi(dpi));
    // The app's window starts below the title bar (ADR 0163).
    let caption = config::dip_to_px(32, dpi);
    assert_eq!(
        first.config.window.bounds.size(),
        Size::new(640, 480 - caption)
    );
    assert_eq!(first.content, Rect::new(0, caption, 640, 480));
    assert_eq!(first.config.orientation, ORIENTATION_LANDSCAPE);
    assert_eq!(first.config.window.windowing_mode, WINDOWING_MODE_FREEFORM);

    // A surface over the whole window, drawn red by a producer on its own
    // device through the composition surface handle.
    let (_sid, handle) = c
        .create_surface(w, 0, Rect::new(0, 0, 640, 480))
        .expect("surface");
    let device = create_device().expect("device");
    let mut s = NativeSurface::open(&device, &handle, BufferFormat::Rgba8888).expect("swap chain");
    s.clear([1.0, 0.0, 0.0, 1.0]).unwrap();
    s.present(0).unwrap();
    c.first_frame(w).unwrap();
    let got = wait_for_color(&c, w, (320, 300), (0, 0, 255));
    assert!(close(got, (0, 0, 255)), "center is {got:?}, want red");

    // Resize to portrait: screen size, orientation and window bounds
    // change.
    let t0 = Instant::now();
    c.set_client_size(w, Size::new(400, 600)).unwrap();
    let (l, changes) = config_of(&rx, w).expect("configuration change");
    eprintln!(
        "resize: request to configuration event {:.2} ms",
        t0.elapsed().as_secs_f64() * 1000.0
    );
    assert_eq!(l.config.window.bounds.size(), Size::new(400, 600 - caption));
    assert_eq!(l.config.orientation, ORIENTATION_PORTRAIT);
    for bit in [
        CONFIG_SCREEN_SIZE,
        CONFIG_ORIENTATION,
        CONFIG_SMALLEST_SCREEN_SIZE,
        CONFIG_WINDOW_CONFIGURATION,
    ] {
        assert_ne!(changes & bit, 0, "changes {changes:#x} lack {bit:#x}");
    }
    assert_eq!(changes & CONFIG_DENSITY, 0);
    assert_eq!(
        l.config.screen_width_dp,
        config::px_to_dp(400, config::density_dpi(dpi))
    );

    // The producer follows with a new buffer size and color.
    let t1 = Instant::now();
    s.resize(400, 600).unwrap();
    s.clear([0.0, 1.0, 0.0, 1.0]).unwrap();
    s.present(0).unwrap();
    let got = wait_for_color(&c, w, (200, 400), (0, 255, 0));
    eprintln!(
        "resize: producer resize and present to new pixels in a screenshot {:.2} ms",
        t1.elapsed().as_secs_f64() * 1000.0
    );
    assert!(close(got, (0, 255, 0)), "center is {got:?}, want green");
    let shot = c.screenshot(w).unwrap();
    assert_eq!((shot.width, shot.height), (400, 600));

    // Too small: the minimum size (220 dp for the app, the caption above
    // it) holds.
    c.set_client_size(w, Size::new(50, 50)).unwrap();
    let (l, _) = config_of(&rx, w).expect("configuration at minimum");
    let density = config::density_dpi(dpi);
    assert_eq!(
        l.config.window.bounds.width(),
        config::dp_to_px(220, density)
    );
    assert_eq!(
        l.config.window.bounds.height(),
        config::dp_to_px(220, density)
    );
    assert_eq!(
        win::client_size(hwnd).height,
        config::dp_to_px(220, density) + caption
    );

    c.close(w).unwrap();
    assert!(
        wait_for(&rx, Duration::from_secs(5), |e| {
            matches!(e, Event::Destroyed { window } if *window == w).then_some(())
        })
        .is_some()
    );
}

#[test]
fn non_resizable_app_is_letterboxed_when_maximized() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna letterbox test".into(),
            activity: ActivitySpec {
                resizeable: false,
                orientation: RequestedOrientation::Portrait,
                ..Default::default()
            },
            caption_color: Some(0x1565C0),
            ..Default::default()
        })
        .expect("window");
    let (normal, _) = config_of(&rx, w).expect("first configuration");
    assert!(!normal.letterboxed);
    assert_eq!(normal.config.orientation, ORIENTATION_PORTRAIT);
    let (_sid, handle) = c
        .create_surface(
            w,
            0,
            Rect::from_size(0, 0, normal.config.window.bounds.size()),
        )
        .unwrap();
    let device = create_device().unwrap();
    let s = NativeSurface::open(&device, &handle, BufferFormat::Rgbx8888).unwrap();
    s.clear([0.0, 0.0, 1.0, 1.0]).unwrap();
    s.present(0).unwrap();

    // The caption has the app's color (DWM draws its buttons on the
    // same color).
    let caption = c.screenshot(w).unwrap();
    let px = pixel(&caption, 6, (normal.content.top - 4).max(0) as u32);
    assert!(close(px, (0xC0, 0x65, 0x15)), "caption is {px:?}");

    c.maximize(w, true).unwrap();
    let (max, changes) = config_of(&rx, w).expect("maximized configuration");
    assert!(max.letterboxed, "{max:?}");
    // Same app configuration, its bounds included (ADR 0279): only the
    // content's place in the window is told.
    assert_eq!(changes, 0);
    assert_eq!(max.config, normal.config);
    assert_eq!(max.config.screen_width_dp, normal.config.screen_width_dp);
    assert_eq!(max.config.screen_height_dp, normal.config.screen_height_dp);
    // Content centered horizontally.
    let hwnd = win::Hwnd(c.native_window(w).unwrap().unwrap());
    let client = win::client_size(hwnd);
    let mid = max.content.left + max.content.width() / 2;
    assert!(
        (mid - client.width / 2).abs() <= 1,
        "{:?} in {client:?}",
        max.content
    );
    // The content is blue, the side is not.
    let center = (
        (max.content.left + max.content.width() / 2) as u32,
        (max.content.top + max.content.height() / 2) as u32,
    );
    let got = wait_for_color(&c, w, center, (255, 0, 0));
    assert!(close(got, (255, 0, 0)), "content is {got:?}, want blue");
    if max.content.left > 4 {
        let img = c.screenshot(w).unwrap();
        let side = pixel(&img, 2, center.1);
        assert!(
            !close(side, (255, 0, 0)),
            "letterbox is {side:?}, stretched?"
        );
    }
    c.maximize(w, false).unwrap();
    let (back, _) = config_of(&rx, w).expect("restored");
    assert!(!back.letterboxed);

    // A window that only moves is the same to its app.
    while rx.recv_timeout(Duration::from_millis(300)).is_ok() {}
    let r = win::window_rect(hwnd);
    win::set_window_rect(hwnd, r.offset(-40, 15));
    assert_ne!(win::window_rect(hwnd), r, "the window moved");
    while let Ok(e) = rx.recv_timeout(Duration::from_millis(500)) {
        assert!(!matches!(e, Event::Configuration { .. }), "{e:?}");
    }
}

#[test]
fn injected_input_reaches_the_app_with_android_semantics() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna input test".into(),
            client_size: Some(Size::new(500, 400)),
            ..Default::default()
        })
        .expect("window");
    let (layout, _) = config_of(&rx, w).expect("configuration");
    let hwnd = win::Hwnd(c.native_window(w).unwrap().unwrap());
    let (ox, oy) = win::client_origin(hwnd);

    // Keyboard: only when Windows let the window take the foreground (an
    // interactive desktop).
    let input_events = |rx: &Receiver<Event>, n: usize| {
        let mut v = Vec::new();
        wait_for(rx, Duration::from_secs(3), |e| {
            if let Event::Input {
                event,
                delivered_ns,
                ..
            } = e
            {
                v.push((event.clone(), *delivered_ns));
            }
            (v.len() >= n).then_some(())
        });
        v
    };
    // Keyboard messages through the window's own message path (posted,
    // then translated by the message loop): the key's character (from
    // whatever layout is active, 'ש' with the Hebrew one) is not sent as
    // text, since the app gets it from KEYCODE_A through the key
    // character map; a character with no key (an emoji from the emoji
    // panel, a surrogate pair) is committed text.
    const WM_KEYDOWN: u32 = 0x100;
    const WM_KEYUP: u32 = 0x101;
    const WM_CHAR: u32 = 0x102;
    const WM_SYSKEYDOWN: u32 = 0x104;
    const WM_SYSKEYUP: u32 = 0x105;
    let post = |m: u32, wp: usize, lp: isize| inject::post(hwnd, m, wp, lp).unwrap();
    let posted = clock::uptime_ns();
    post(WM_KEYDOWN, 0x41, inject::key_lparam(0x1E, true));

    post(WM_KEYUP, 0x41, inject::key_lparam(0x1E, false));
    post(WM_CHAR, 0xD83D, 1);
    post(WM_CHAR, 0xDE00, 1);
    // Alt+Left is Back.
    post(
        WM_SYSKEYDOWN,
        0x12,
        inject::key_lparam(0x38, true) | 1 << 29,
    );
    post(
        WM_SYSKEYDOWN,
        0x25,
        inject::key_lparam(0xE04B, true) | 1 << 29,
    );
    post(
        WM_SYSKEYUP,
        0x25,
        inject::key_lparam(0xE04B, false) | 1 << 29,
    );
    post(WM_KEYUP, 0x12, inject::key_lparam(0x38, false));
    let mut got = Vec::new();
    let mut first_delivery = None;
    // Committed text goes to the editor's input connection (the input
    // services), not to the window's input channel: it comes as
    // `Event::ImeCommit` after the key events typed before it, and the key
    // events typed after it wait until the editor took it.
    wait_for(&rx, Duration::from_secs(3), |e| {
        match e {
            Event::Input {
                event,
                delivered_ns,
                ..
            } if !matches!(event, InputEvent::Focus { .. }) => {
                first_delivery.get_or_insert(*delivered_ns);
                got.push(event.clone());
            }
            Event::ImeCommit { window, id, text } if *window == w => {
                got.push(InputEvent::Ime(
                    andruna_compositor::input::ImeEvent::Commit { text: text.clone() },
                ));
                c.ime_committed(*id).unwrap();
            }
            _ => {}
        }
        (got.len() >= 7).then_some(())
    });
    let summary: Vec<String> = got
        .iter()
        .map(|e| match e {
            InputEvent::Key(k) => format!("key {} {}", k.action, k.key_code),
            InputEvent::Ime(andruna_compositor::input::ImeEvent::Commit { text }) => {
                format!("commit {text}")
            }
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        summary,
        [
            format!("key 0 {}", keycode::A),
            format!("key 1 {}", keycode::A),
            "commit 😀".to_string(),
            format!("key 0 {}", keycode::ALT_LEFT),
            format!("key 0 {}", keycode::BACK),
            format!("key 1 {}", keycode::BACK),
            format!("key 1 {}", keycode::ALT_LEFT),
        ]
    );
    if let InputEvent::Key(k) = &got[4] {
        assert_eq!(k.flags & key::FLAG_FROM_SYSTEM, key::FLAG_FROM_SYSTEM);
    }
    eprintln!(
        "keyboard (posted): post to compositor event {:.3} ms",
        (first_delivery.unwrap() - posted) as f64 / 1e6
    );

    // Through Windows' input stack: only when Windows lets the window take
    // the foreground (an interactive desktop where the test owns input).
    std::thread::sleep(Duration::from_millis(200));
    let sent = clock::uptime_ns();
    // SendInput is refused on a locked or non-interactive desktop: the
    // posted-message part above already ran, so stop here honestly.
    if let Err(e) = inject::key(0x1E, true) {
        eprintln!("skipping injected input: SendInput refused ({e:?})");
        return;
    }
    inject::key(0x1E, false).unwrap();
    let keys: Vec<_> = input_events(&rx, 2)
        .into_iter()
        .filter_map(|(e, d)| match e {
            InputEvent::Key(k) => Some((k, d)),
            _ => None,
        })
        .collect();
    if keys.is_empty() {
        eprintln!("keyboard: the test window is not in the foreground; skipped");
    } else {
        assert_eq!(keys[0].0.key_code, keycode::A);
        assert_eq!(keys[0].0.action, key::ACTION_DOWN);
        assert_eq!(keys[0].0.scan_code, 30);
        assert!(keys[0].0.event_time_ns >= sent - 20_000_000);
        eprintln!(
            "keyboard: SendInput to compositor event {:.2} ms",
            (keys[0].1 - sent) as f64 / 1e6
        );
    }

    // Touch through a synthetic touch screen: down, move, up.
    match inject::Touch::new(2) {
        Err(e) => eprintln!("touch injection unavailable: {e}; skipped"),
        Ok(t) => {
            let (x, y) = (ox + 250, oy + 200);
            let t0 = clock::uptime_ns();
            let injected = t
                .frame(&[(1, x, y, inject::Phase::Down)])
                .and_then(|_| t.frame(&[(1, x + 10, y + 5, inject::Phase::Move)]))
                .and_then(|_| t.frame(&[(1, x + 10, y + 5, inject::Phase::Up)]));
            if let Err(e) = injected {
                eprintln!("touch: injection refused ({e}): not the foreground process; skipped");
                return;
            }
            let ev: Vec<_> = input_events(&rx, 3)
                .into_iter()
                .filter_map(|(e, d)| match e {
                    InputEvent::Motion(m) => Some((m, d)),
                    _ => None,
                })
                .collect();
            if ev.is_empty() {
                eprintln!("touch: no events (no interactive desktop); skipped");
            } else {
                let actions: Vec<_> = ev.iter().map(|(m, _)| m.action).collect();
                assert_eq!(actions.first(), Some(&motion::ACTION_DOWN), "{actions:?}");
                assert_eq!(actions.last(), Some(&motion::ACTION_UP), "{actions:?}");
                let down = &ev[0].0;
                assert_eq!(
                    down.source,
                    andruna_compositor::android::source::TOUCHSCREEN
                );
                assert_eq!(down.pointers[0].tool_type, motion::TOOL_TYPE_FINGER);
                let p = &down.current()[0];
                assert!(
                    (p.x() - (250 - layout.content.left) as f32).abs() <= 1.0,
                    "{p:?}"
                );
                assert!(
                    (p.y() - (200 - layout.content.top) as f32).abs() <= 1.0,
                    "{p:?}"
                );
                assert!((p.get(motion::AXIS_PRESSURE) - 0.5).abs() < 0.01);
                eprintln!(
                    "touch: injection to compositor event {:.2} ms; event time to delivery {:.2} ms",
                    (ev[0].1 - t0) as f64 / 1e6,
                    (ev[0].1 - down.event_time_ns()) as f64 / 1e6
                );
            }
        }
    }
}

#[test]
fn vsync_follows_the_compositor_clock() {
    let _g = desktop();
    let v = andruna_compositor::vsync::VsyncSource::start().unwrap();
    let rx = v.subscribe();
    match andruna_compositor::vsync::measure(&rx, 60) {
        None => eprintln!("vsync: no compositor clock ticks (no display); skipped"),
        Some((period, events)) => {
            let ms = period.as_secs_f64() * 1000.0;
            eprintln!(
                "vsync: mean period {ms:.3} ms over 60 ticks, reported {:.3} ms, displays {:?}",
                events[0].period_ns as f64 / 1e6,
                events[0].displays
            );
            // Between 30 Hz and 500 Hz.
            assert!((2.0..34.0).contains(&ms), "{ms}");
            assert!(events.windows(2).all(|p| p[1].frame_id > p[0].frame_id));
            assert!(
                events
                    .windows(2)
                    .all(|p| p[1].timestamp_ns > p[0].timestamp_ns)
            );
            let now = clock::uptime_ns();
            let last = events.last().unwrap().timestamp_ns;
            assert!(
                (now - last).abs() < 1_000_000_000,
                "timestamps on the uptime clock"
            );
        }
    }
}

/// A 32x32 32-bit `.ico` of one color (BGRA).
fn ico(bgra: [u8; 4]) -> Vec<u8> {
    let n = 32u32;
    let xor = (n * n * 4) as usize;
    let and = (n * n / 8) as usize;
    let mut v = vec![0, 0, 1, 0, 1, 0, n as u8, n as u8, 0, 0, 1, 0, 32, 0];
    v.extend_from_slice(&((40 + xor + and) as u32).to_le_bytes());
    v.extend_from_slice(&22u32.to_le_bytes());
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&(n as i32).to_le_bytes());
    v.extend_from_slice(&(2 * n as i32).to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&[0u8; 24]);
    for _ in 0..n * n {
        v.extend_from_slice(&bgra);
    }
    v.extend(std::iter::repeat_n(0u8, and));
    v
}

#[test]
fn app_user_model_id_icon_and_focus() {
    use andruna_compositor::sys::shell;
    let _g = desktop();
    let dir = std::env::temp_dir().join(format!("andruna-comp-icon-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let icon = dir.join("icon.ico");
    std::fs::write(&icon, ico([0x20, 0x40, 0xc0, 0xff])).unwrap();

    // The icon as a splash bitmap (scaled from 32 px, so within a step or
    // two of the color).
    let img = shell::icon_image(&icon, 64).expect("icon image");
    assert_eq!((img.width, img.height), (64, 64));
    let p = pixel(&img, 32, 32);
    assert!(close(p, (0x20, 0x40, 0xc0)), "{p:?}");

    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna shell test".into(),
            client_size: Some(Size::new(400, 300)),
            app_user_model_id: Some("Andruna.App.org.andruna.test.shell".into()),
            icon: Some(icon.clone()),
            ..Default::default()
        })
        .expect("window");
    config_of(&rx, w).expect("first configuration");
    let h = c.native_window(w).unwrap().unwrap();
    assert_eq!(
        shell::app_user_model_id(h).as_deref(),
        Some("Andruna.App.org.andruna.test.shell")
    );
    assert_eq!(shell::window_text(h), "Andruna shell test");
    // Focus answers for an existing window (Windows may refuse the
    // foreground change to a test process that does not own it).
    let focused = c.focus(w).unwrap();
    eprintln!("focus: {focused}");
    assert!(!c.focus(WindowId(u64::MAX)).unwrap());
    c.close(w).unwrap();
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The window's `InputChannel` (ADR 0053) from the compositor thread:
/// offered on the window channel, taken by the app side, key messages
/// through the window's message loop arrive as Android `InputMessage`s,
/// the app's finished replies come back as `Event::InputReply`, and text
/// without a key (IME) stays an `Event::Input` for the input method
/// service.
#[test]
fn input_channel_carries_input_messages() {
    use andruna_compositor::channel::{InputChannel, InputPublisher};
    use andruna_compositor::input_channel::Reply;
    use andruna_compositor::inputmsg::{self, Message};
    use andruna_compositor::producer::Connection;

    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna input channel test".into(),
            client_size: Some(Size::new(400, 300)),
            ..Default::default()
        })
        .expect("window");
    config_of(&rx, w).expect("configuration");
    let (comp_end, app_end) = InputChannel::pair(64 * 1024).unwrap();
    c.attach_input(w, InputPublisher::new(comp_end)).unwrap();
    let conn = Connection::from_channel(app_end).unwrap();
    c.offer_input_channel(w, None).unwrap();
    let h = conn
        .take_input_channel(Duration::from_secs(3))
        .expect("input channel on the window channel");
    let app = andruna_seqpacket::SeqPacket::from_handle(h).unwrap();

    let hwnd = win::Hwnd(c.native_window(w).unwrap().unwrap());
    const WM_KEYDOWN: u32 = 0x100;
    const WM_KEYUP: u32 = 0x101;
    const WM_CHAR: u32 = 0x102;
    let post = |m: u32, wp: usize, lp: isize| inject::post(hwnd, m, wp, lp).unwrap();
    let posted = clock::uptime_ns();
    post(WM_KEYDOWN, 0x41, inject::key_lparam(0x1E, true));
    post(WM_KEYUP, 0x41, inject::key_lparam(0x1E, false));
    post(WM_CHAR, 0xD83D, 1);
    post(WM_CHAR, 0xDE00, 1);

    let mut keys = Vec::new();
    while keys.len() < 2 {
        let b = app.recv(Some(Duration::from_secs(3))).expect("key message");
        let at = clock::uptime_ns();
        match inputmsg::decode(&b).unwrap() {
            Message::Key { seq, body } => {
                keys.push((body.action, body.key_code, body.scan_code, at - posted));
                let f = Message::Finished {
                    seq,
                    handled: true,
                    consume_time: at,
                };
                app.send(&inputmsg::encode(&f), andruna_seqpacket::Send::Block)
                    .unwrap();
            }
            // Focus and touch mode come first when the window is focused.
            Message::Focus { seq, .. } | Message::TouchMode { seq, .. } => {
                let f = Message::Finished {
                    seq,
                    handled: false,
                    consume_time: at,
                };
                app.send(&inputmsg::encode(&f), andruna_seqpacket::Send::Block)
                    .unwrap();
            }
            m => panic!("unexpected {m:?}"),
        }
    }
    assert_eq!(
        (keys[0].0, keys[0].1, keys[0].2),
        (key::ACTION_DOWN, keycode::A, 30)
    );
    assert_eq!((keys[1].0, keys[1].1), (key::ACTION_UP, keycode::A));
    println!(
        "posted key message to InputMessage in the app's end: {:.3} ms",
        keys[0].3 as f64 / 1e6
    );
    let mut finished = 0;
    let mut ime = None;
    wait_for(&rx, Duration::from_secs(3), |e| {
        match e {
            Event::InputReply {
                reply: Reply::Finished { handled: true, .. },
                ..
            } => finished += 1,
            // Committed text goes to the editor's input connection, not
            // to the window's input channel, once the keys before it are
            // finished.
            Event::ImeCommit { window, id, text } if *window == w => {
                assert_eq!(finished, 2, "commit before the keys finished");
                ime = Some(andruna_compositor::input::ImeEvent::Commit { text: text.clone() });
                c.ime_committed(*id).unwrap();
            }
            _ => {}
        }
        (finished >= 2 && ime.is_some()).then_some(())
    });
    assert!(
        app.recv(Some(Duration::from_millis(200))).is_err(),
        "committed text on the window's input channel"
    );
    assert_eq!(finished, 2);
    assert_eq!(
        ime,
        Some(andruna_compositor::input::ImeEvent::Commit {
            text: "\u{1F600}".into()
        })
    );
    c.close(w).unwrap();
}

/// Child surfaces (ADR 0120): a producer in the app asks for a child of
/// its window surface on the window channel, places it below the window
/// surface (seen through a transparent hole, as a `SurfaceView`) or above
/// it, crops it and removes it. The window surface is opaque: where it is
/// transparent and nothing is below, its backing shows black, as an
/// opaque layer whose alpha is ignored.
#[test]
fn child_surfaces_below_and_above_their_parent() {
    use andruna_compositor::channel::{InputChannel, InputPublisher};
    use andruna_compositor::producer::Connection;
    use andruna_compositor::surface::SurfaceHandle;
    use andruna_compositor::wire::ChildGeometry;

    const RED: (u8, u8, u8) = (0, 0, 255);
    const BLUE: (u8, u8, u8) = (255, 0, 0);
    const BLACK: (u8, u8, u8) = (0, 0, 0);
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna child surface test".into(),
            client_size: Some(Size::new(400, 300)),
            ..Default::default()
        })
        .expect("window");
    let (layout, _) = config_of(&rx, w).expect("configuration");
    // Probes are in the app's window; the screenshot is the client area,
    // whose title bar is above the app's window (ADR 0163).
    let top = layout.content.top as u32;
    let (comp_end, app_end) = InputChannel::pair(64 * 1024).unwrap();
    c.attach_input(w, InputPublisher::new(comp_end)).unwrap();
    let conn = Connection::from_channel(app_end).unwrap();
    // This process is the app (the pseudo handle of the current process).
    let me = usize::MAX;
    let main = c
        .add_app_surface(w, 0, Rect::new(0, 0, 400, 300), me, false)
        .expect("window surface");
    let ms = conn
        .surface(main.0, Duration::from_secs(5))
        .expect("attached");
    assert!(ms.translucent(), "producers present premultiplied alpha");
    let device = create_device().expect("device");
    let open = |s: &andruna_compositor::producer::RemoteSurface| {
        let (width, height) = s.size();
        NativeSurface::open(
            &device,
            &SurfaceHandle {
                handle: s.handle(),
                width,
                height,
            },
            BufferFormat::Rgba8888,
        )
        .expect("swap chain")
    };
    // Red with a transparent hole, as HWUI draws a window with a
    // SurfaceView below it.
    let main_chain = open(&ms);
    main_chain.clear([1.0, 0.0, 0.0, 1.0]).unwrap();
    main_chain
        .clear_rect([0.0; 4], (100, 80, 300, 220))
        .unwrap();
    main_chain.present(0).unwrap();
    ms.presented(400, 300, false);
    c.first_frame(w).unwrap();
    let got = wait_for_color(&c, w, (20, 150 + top), RED);
    assert!(close(got, RED), "the window surface: {got:?}");
    let got = wait_for_color(&c, w, (200, 150 + top), BLACK);
    assert!(close(got, BLACK), "the hole shows the backing: {got:?}");

    // A child of a surface the window does not have is refused.
    assert_eq!(
        conn.create_child(9999, 10, 10, true, Duration::from_secs(5)),
        None
    );

    let t0 = Instant::now();
    let child = conn
        .create_child(main.0, 200, 140, true, Duration::from_secs(5))
        .expect("child surface");
    eprintln!(
        "child surface: request to id {:.2} ms",
        t0.elapsed().as_secs_f64() * 1000.0
    );
    let cs = conn
        .surface(child, Duration::from_secs(5))
        .expect("child attached");
    assert_eq!(cs.size(), (200, 140));
    let child_chain = open(&cs);
    child_chain.clear([0.0, 0.0, 1.0, 1.0]).unwrap();
    child_chain.present(0).unwrap();
    cs.presented(200, 140, false);
    // Hidden until placed.
    std::thread::sleep(Duration::from_millis(100));
    assert!(close(wait_for_color(&c, w, (200, 150 + top), BLACK), BLACK));

    let below = ChildGeometry {
        surface: child,
        x: 100,
        y: 80,
        scale_x: 1.0,
        scale_y: 1.0,
        sub_z: -2,
        visible: true,
        alpha: 1.0,
        crop: None,
        width: 200,
        height: 140,
    };
    let t1 = Instant::now();
    conn.place_child(below).unwrap();
    let got = wait_for_color(&c, w, (200, 150 + top), BLUE);
    eprintln!(
        "child surface: placed to shown in a screenshot {:.2} ms",
        t1.elapsed().as_secs_f64() * 1000.0
    );
    assert!(
        close(got, BLUE),
        "below the window, through its hole: {got:?}"
    );
    assert!(close(wait_for_color(&c, w, (20, 150 + top), RED), RED));

    // Above the window surface, at its left edge.
    conn.place_child(ChildGeometry {
        x: 0,
        y: 90,
        sub_z: 1,
        ..below
    })
    .unwrap();
    assert!(close(wait_for_color(&c, w, (50, 120 + top), BLUE), BLUE));
    assert!(close(wait_for_color(&c, w, (250, 200 + top), BLACK), BLACK));

    // Bottom-up content (as GL renders), cropped to its upper half as
    // shown: buffer rows 0..70 green, 70..140 blue; shown flipped, the
    // upper half is blue and the lower half is cut off.
    child_chain.clear([0.0, 0.0, 1.0, 1.0]).unwrap();
    child_chain
        .clear_rect([0.0, 1.0, 0.0, 1.0], (0, 0, 200, 70))
        .unwrap();
    child_chain.present(0).unwrap();
    cs.presented(200, 140, true);
    conn.place_child(ChildGeometry {
        x: 0,
        y: 90,
        sub_z: 1,
        crop: Some((0, 0, 200, 70)),
        ..below
    })
    .unwrap();
    assert!(close(wait_for_color(&c, w, (50, 200 + top), RED), RED));
    assert!(close(wait_for_color(&c, w, (50, 120 + top), BLUE), BLUE));

    // Removed: the compositor detaches it.
    conn.remove_child(child).unwrap();
    assert!(close(wait_for_color(&c, w, (50, 120 + top), RED), RED));
    let end = Instant::now() + Duration::from_secs(5);
    while cs.is_open() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!cs.is_open());
    c.close(w).unwrap();
}

/// The handles this process has open.
fn handles() -> u32 {
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut n = 0;
    // SAFETY: the pseudo handle of this process and an out value.
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.expect("the handle count");
    n
}

/// A process opens and closes its window many times (ADR 0187, stage 6):
/// the compositor of a closed window leaves nothing behind.
#[test]
fn closed_compositors_leave_no_handles() {
    let _g = desktop();
    let device = create_device().expect("device");
    let mut seen = Vec::new();
    for _ in 0..12 {
        let shared = SharedDevice::new(device.clone(), false);
        let (c, rx) = Compositor::start_on(Some(shared)).expect("compositor");
        let w = c
            .create_window(WindowSpec {
                title: "Andruna compositor test".into(),
                client_size: Some(Size::new(640, 480)),
                ..Default::default()
            })
            .expect("window");
        config_of(&rx, w).expect("configuration");
        let (theirs, ours) = InputChannel::pair(DEFAULT_CAPACITY).expect("channel");
        c.attach_input(w, InputPublisher::new(theirs)).unwrap();
        let app = Connection::from_channel(ours).expect("connection");
        c.add_own_surface(w, 0, Rect::new(0, 0, 640, 480), false)
            .expect("surface");
        let s = app.next_surface(Duration::from_secs(5)).expect("attached");
        let chain = SwapChain::create(&device, s.handle(), 640, 480, BufferFormat::Rgbx8888, 2)
            .expect("swap chain");
        chain.clear([1.0, 0.0, 0.0, 1.0]).unwrap();
        chain.present(0).unwrap();
        s.presented(640, 480, false);
        c.first_frame(w).unwrap();
        c.close(w).unwrap();
        drop((chain, s, app, c));
        std::thread::sleep(Duration::from_millis(200));
        seen.push(handles());
    }
    println!("handles after each compositor: {seen:?}");
    let grown = seen[11].saturating_sub(seen[3]);
    assert!(grown < 8, "handles per compositor: {seen:?}");
}

/// What an activity's end of its channel got: focus changes, keys and touches;
/// [`got`] finishes them.
#[derive(Debug, PartialEq)]
enum Got {
    Focus(bool),
    /// The action, the code and whether it is canceled.
    Key(i32, i32, bool),
    /// The action.
    Motion(i32),
}

fn got(app: &andruna_seqpacket::SeqPacket) -> Vec<Got> {
    use andruna_compositor::inputmsg::{self, Message};
    let mut all = Vec::new();
    while let Ok(b) = app.recv(Some(Duration::from_millis(300))) {
        let seq = match inputmsg::decode(&b).unwrap() {
            Message::Focus { seq, has_focus, .. } => {
                all.push(Got::Focus(has_focus));
                seq
            }
            Message::Key { seq, body } => {
                all.push(Got::Key(
                    body.action,
                    body.key_code,
                    body.flags & key::FLAG_CANCELED != 0,
                ));
                seq
            }
            Message::Motion { seq, head, .. } => {
                all.push(Got::Motion(head.action));
                seq
            }
            _ => continue,
        };
        let f = Message::Finished {
            seq,
            handled: true,
            consume_time: clock::uptime_ns(),
        };
        app.send(&inputmsg::encode(&f), andruna_seqpacket::Send::Block)
            .unwrap();
    }
    all
}

/// Keys and the focus go to the activity's window that the window service
/// names. While none can take them they wait, neither lost nor for the one
/// that was in front before, but not for ever.
#[test]
fn keys_wait_for_the_window_that_gets_the_focus() {
    use andruna_compositor::drive::Step;
    use key::{ACTION_DOWN, ACTION_UP};
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna key focus test".into(),
            client_size: Some(Size::new(400, 300)),
            no_activate: true,
            ..Default::default()
        })
        .expect("window");
    config_of(&rx, w).expect("configuration");
    let press = |code, down| c.drive(w, Step::Key { code, down }).unwrap();
    let typed = |code| {
        press(code, true);
        press(code, false);
    };
    let whole = |code| {
        [
            Got::Key(ACTION_DOWN, code, false),
            Got::Key(ACTION_UP, code, false),
        ]
    };

    // The first activity: a key pressed before its window is laid out.
    let home = c.create_input_channel(w, Some(1)).unwrap();
    typed(keycode::A);
    assert_eq!(got(&home), []);
    c.focus_input_channel(w, Some(1)).unwrap();
    let mut want = vec![Got::Focus(true)];
    want.extend(whole(keycode::A));
    assert_eq!(got(&home), want);

    // Another one starts: what is typed is for it, from the first key on.
    c.focus_input_channel(w, None).unwrap();
    typed(keycode::B);
    let page = c.create_input_channel(w, Some(2)).unwrap();
    typed(keycode::BACK);
    assert_eq!(got(&page), []);
    c.focus_input_channel(w, Some(2)).unwrap();
    let mut want = vec![Got::Focus(true)];
    want.extend(whole(keycode::B));
    want.extend(whole(keycode::BACK));
    assert_eq!(got(&page), want);
    assert_eq!(got(&home), [Got::Focus(false)]);

    // A press closes it. The release is not for the one below, though its
    // window is there still.
    press(keycode::BACK, true);
    c.focus_input_channel(w, None).unwrap();
    press(keycode::BACK, false);
    typed(keycode::C);
    c.focus_input_channel(w, Some(1)).unwrap();
    let mut want = vec![Got::Focus(true)];
    want.extend(whole(keycode::C));
    assert_eq!(got(&home), want);
    assert_eq!(
        got(&page),
        [
            Got::Key(ACTION_DOWN, keycode::BACK, false),
            Got::Key(ACTION_UP, keycode::BACK, true),
            Got::Focus(false),
        ]
    );
    drop(page);
    typed(keycode::D);
    assert_eq!(got(&home), whole(keycode::D));

    // Nobody takes the focus for longer than Android waits.
    c.focus_input_channel(w, None).unwrap();
    typed(keycode::A);
    std::thread::sleep(Duration::from_millis(5500));
    c.focus_input_channel(w, Some(1)).unwrap();
    assert_eq!(got(&home), [Got::Focus(false), Got::Focus(true)]);
    c.close(w).unwrap();
}

/// The pointer goes where the focus is: a press right after an activity was
/// left is for the one below, though the window of the one that ends is still
/// there. A gesture stays with the window it started in.
#[test]
fn a_press_is_for_the_window_that_has_the_focus() {
    use andruna_compositor::android::motion::{ACTION_DOWN, ACTION_MOVE, ACTION_UP};
    use andruna_compositor::drive::{Contact, Point, Step};
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna pointer focus test".into(),
            client_size: Some(Size::new(400, 300)),
            no_activate: true,
            ..Default::default()
        })
        .expect("window");
    config_of(&rx, w).expect("configuration");
    let touch = |x: f32, down| {
        let at = Point::app(x, 100.0);
        let contacts = vec![Contact { id: 0, at, down }];
        c.drive(w, Step::Touch(contacts)).unwrap();
    };
    let tap = || {
        touch(100.0, true);
        touch(100.0, false);
    };
    let motions = |app: &andruna_seqpacket::SeqPacket| -> Vec<i32> {
        got(app)
            .into_iter()
            .filter_map(|g| match g {
                Got::Motion(action) => Some(action),
                _ => None,
            })
            .collect()
    };
    let whole = [ACTION_DOWN, ACTION_UP];

    let home = c.create_input_channel(w, Some(1)).unwrap();
    c.focus_input_channel(w, Some(1)).unwrap();
    tap();
    assert_eq!(motions(&home), whole);

    // The finger is down while another activity opens.
    touch(100.0, true);
    c.focus_input_channel(w, None).unwrap();
    let page = c.create_input_channel(w, Some(2)).unwrap();
    c.focus_input_channel(w, Some(2)).unwrap();
    touch(150.0, true);
    touch(150.0, false);
    assert_eq!(motions(&home), [ACTION_DOWN, ACTION_MOVE, ACTION_UP]);
    assert_eq!(motions(&page), []);
    tap();
    assert_eq!(motions(&page), whole);
    assert_eq!(motions(&home), []);

    // It is left; its window has not gone yet.
    c.focus_input_channel(w, None).unwrap();
    c.focus_input_channel(w, Some(1)).unwrap();
    tap();
    assert_eq!(motions(&home), whole);
    assert_eq!(motions(&page), []);
    // Nor do the presses after it wait for that.
    drop(page);
    tap();
    assert_eq!(motions(&home), whole);
    c.close(w).unwrap();
}

/// What an input method did as the app's editor is told, for a while; every
/// commit is answered as the editor's.
fn texts(c: &Compositor, rx: &std::sync::mpsc::Receiver<Event>, ms: u64) -> Vec<String> {
    use andruna_compositor::input::ImeEvent;
    let end = std::time::Instant::now() + Duration::from_millis(ms);
    let mut all = Vec::new();
    while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(Event::ImeCommit { id, text, .. }) => {
                c.ime_committed(id).unwrap();
                all.push(format!("commit {text}"));
            }
            Ok(Event::Input {
                event: InputEvent::Ime(e),
                ..
            }) => all.push(match e {
                ImeEvent::Composing { text, .. } => format!("composing {text}"),
                ImeEvent::Commit { text } => format!("event {text}"),
                ImeEvent::FinishComposing => "finish".into(),
            }),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    all
}

/// The app's key character map types the keys of the number pad, as it does
/// the others: their characters are not sent as text too.
#[test]
fn the_number_pad_types_once() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna number pad test".into(),
            client_size: Some(Size::new(400, 300)),
            no_activate: true,
            ..Default::default()
        })
        .expect("window");
    config_of(&rx, w).expect("configuration");
    let hwnd = win::Hwnd(c.native_window(w).unwrap().unwrap());
    // 0 to 9 with Num Lock on, then * + - . and /.
    let digits = [
        0x52, 0x4F, 0x50, 0x51, 0x4B, 0x4C, 0x4D, 0x47, 0x48, 0x49_u16,
    ];
    let pad = digits.into_iter().zip(0x60_usize..).chain([
        (0x37, 0x6A),
        (0x4E, 0x6B),
        (0x4A, 0x6D),
        (0x53, 0x6E),
        (0xE035, 0x6F),
    ]);
    for (scan, vk) in pad {
        inject::post(hwnd, 0x100, vk, inject::key_lparam(scan, true)).unwrap();
        inject::post(hwnd, 0x101, vk, inject::key_lparam(scan, false)).unwrap();
    }
    // WM_CHAR without a key: text.
    inject::post(hwnd, 0x102, 0x5E9, 1).unwrap();
    assert_eq!(texts(&c, &rx, 1500), ["commit \u{5e9}"]);
    c.close(w).unwrap();
}

/// A window with two activities' channels, the first in front with its
/// editor started.
fn two_activities(
    c: &Compositor,
    rx: &std::sync::mpsc::Receiver<Event>,
) -> (
    WindowId,
    andruna_seqpacket::SeqPacket,
    andruna_seqpacket::SeqPacket,
) {
    let w = c
        .create_window(WindowSpec {
            title: "Andruna kept text test".into(),
            client_size: Some(Size::new(400, 300)),
            no_activate: true,
            ..Default::default()
        })
        .expect("window");
    config_of(rx, w).expect("configuration");
    let old = c.create_input_channel(w, Some(1)).unwrap();
    let new = c.create_input_channel(w, Some(2)).unwrap();
    c.focus_input_channel(w, Some(1)).unwrap();
    c.drive(w, andruna_compositor::drive::Step::Focus(true))
        .unwrap();
    c.editor_ready(w).unwrap();
    assert_eq!(got(&old), [Got::Focus(true)]);
    (w, old, new)
}

fn composing(text: &str) -> andruna_compositor::input::ImeEvent {
    andruna_compositor::input::ImeEvent::Composing {
        text: text.into(),
        cursor: text.len() as i32,
        target: None,
    }
}

fn commit(text: &str) -> andruna_compositor::input::ImeEvent {
    andruna_compositor::input::ImeEvent::Commit { text: text.into() }
}

/// All an input method does while the focus moves is for the next editor, in
/// order; what it began in the old one stays there and is not repeated.
#[test]
fn a_composition_belongs_to_one_editor() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, _old, _new) = two_activities(&c, &rx);

    c.focus_input_channel(w, None).unwrap();
    for e in [composing("n"), composing("ni"), commit("ni!")] {
        c.input_method(w, e).unwrap();
    }
    assert_eq!(texts(&c, &rx, 300), [""; 0]);
    c.focus_input_channel(w, Some(2)).unwrap();
    assert_eq!(texts(&c, &rx, 300), [""; 0]);
    c.editor_ready(w).unwrap();
    assert_eq!(
        texts(&c, &rx, 500),
        ["composing n", "composing ni", "commit ni!"]
    );

    // Begun before the focus moves: finished there, and its end is not for
    // the next editor. The one after it is.
    c.input_method(w, composing("ha")).unwrap();
    c.focus_input_channel(w, None).unwrap();
    c.input_method(w, commit("HA")).unwrap();
    c.input_method(w, composing("o")).unwrap();
    c.input_method(w, commit("O")).unwrap();
    c.focus_input_channel(w, Some(1)).unwrap();
    c.editor_ready(w).unwrap();
    assert_eq!(
        texts(&c, &rx, 500),
        ["composing ha", "finish", "composing o", "commit O"]
    );
    c.close(w).unwrap();
}

/// A key that is down when the focus moves is released in the window that
/// got its press, however long the next one takes; its repeats and its
/// release are for nobody.
#[test]
fn a_key_that_is_down_is_released_where_it_was_pressed() {
    use andruna_compositor::drive::Step;
    use key::{ACTION_DOWN, ACTION_UP};
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, old, new) = two_activities(&c, &rx);
    let press = |code, down| c.drive(w, Step::Key { code, down }).unwrap();
    let released = |code| {
        [
            Got::Key(ACTION_DOWN, code, false),
            Got::Key(ACTION_UP, code, true),
            Got::Focus(false),
        ]
    };

    press(keycode::A, true);
    c.focus_input_channel(w, None).unwrap();
    assert_eq!(got(&old), released(keycode::A));
    press(keycode::A, true);
    press(keycode::A, false);
    c.focus_input_channel(w, Some(2)).unwrap();
    assert_eq!(got(&new), [Got::Focus(true)]);
    assert_eq!(got(&old), []);

    // The user leaves the window before the next one is ready.
    press(keycode::B, true);
    c.focus_input_channel(w, None).unwrap();
    press(keycode::B, false);
    c.drive(w, Step::Focus(false)).unwrap();
    assert_eq!(got(&new), released(keycode::B));

    // A key after it is whole again.
    c.drive(w, Step::Focus(true)).unwrap();
    c.focus_input_channel(w, Some(1)).unwrap();
    press(keycode::B, true);
    press(keycode::B, false);
    assert_eq!(
        got(&old),
        [
            Got::Focus(true),
            Got::Key(ACTION_DOWN, keycode::B, false),
            Got::Key(ACTION_UP, keycode::B, false),
        ]
    );
    c.close(w).unwrap();
}

/// Text typed as the focus moves is never for the editor that had it: it
/// waits for the next one's report, and without one it is dropped.
#[test]
fn text_waits_for_the_editor_that_gets_the_focus() {
    use andruna_compositor::drive::Step;
    use key::{ACTION_DOWN, ACTION_UP};
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, old, new) = two_activities(&c, &rx);

    c.focus_input_channel(w, None).unwrap();
    // The old editor's report, late.
    c.editor_ready(w).unwrap();
    c.drive(w, Step::Text("secret".into())).unwrap();
    c.focus_input_channel(w, Some(2)).unwrap();
    assert_eq!(texts(&c, &rx, 400), [""; 0]);
    c.editor_ready(w).unwrap();
    assert_eq!(texts(&c, &rx, 400), ["commit secret"]);
    assert_eq!(got(&new), [Got::Focus(true)]);

    // A screen without an editor: the text goes nowhere, the keys go on.
    c.focus_input_channel(w, Some(1)).unwrap();
    c.focus_input_channel(w, Some(2)).unwrap();
    c.drive(w, Step::Text("secret".into())).unwrap();
    for down in [true, false] {
        c.drive(
            w,
            Step::Key {
                code: keycode::A,
                down,
            },
        )
        .unwrap();
    }
    assert_eq!(got(&new), [Got::Focus(false), Got::Focus(true)]);
    assert_eq!(texts(&c, &rx, 1500), [""; 0]);
    assert_eq!(
        got(&new),
        [
            Got::Key(ACTION_DOWN, keycode::A, false),
            Got::Key(ACTION_UP, keycode::A, false),
        ]
    );

    // An editor that starts later than that gets what is typed from then on.
    c.focus_input_channel(w, Some(1)).unwrap();
    assert_eq!(got(&old).last(), Some(&Got::Focus(true)));
    assert_eq!(texts(&c, &rx, 1200), [""; 0]);
    c.drive(w, Step::Text("secret".into())).unwrap();
    assert_eq!(texts(&c, &rx, 300), [""; 0]);
    c.editor_ready(w).unwrap();
    c.drive(w, Step::Text("late".into())).unwrap();
    assert_eq!(texts(&c, &rx, 400), ["commit late"]);
    c.close(w).unwrap();
}

/// What waited too long for a window is dropped as a whole, not in part.
#[test]
fn half_a_word_never_arrives() {
    use andruna_compositor::drive::Step;
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, _old, new) = two_activities(&c, &rx);
    c.focus_input_channel(w, None).unwrap();
    c.drive(w, Step::Text("wo".into())).unwrap();
    std::thread::sleep(Duration::from_millis(4000));
    c.drive(w, Step::Text("rd".into())).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    c.focus_input_channel(w, Some(2)).unwrap();
    c.editor_ready(w).unwrap();
    assert_eq!(texts(&c, &rx, 400), [""; 0]);
    assert_eq!(got(&new), [Got::Focus(true)]);
    c.close(w).unwrap();
}

/// A screen whose thread is busy has not handled its focus event: the text
/// for it waits, and for its editor once it has, but not for ever.
#[test]
fn text_waits_for_a_busy_screen() {
    use andruna_compositor::drive::Step;
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, old, new) = two_activities(&c, &rx);
    c.focus_input_channel(w, Some(2)).unwrap();
    c.drive(w, Step::Text("slow".into())).unwrap();
    c.input_method(w, composing("er")).unwrap();
    assert_eq!(texts(&c, &rx, 2500), [""; 0]);
    assert_eq!(got(&new), [Got::Focus(true)]);
    assert_eq!(texts(&c, &rx, 300), [""; 0]);
    c.editor_ready(w).unwrap();
    assert_eq!(texts(&c, &rx, 400), ["commit slow", "composing er"]);

    // It hangs.
    c.focus_input_channel(w, Some(1)).unwrap();
    c.drive(w, Step::Text("lost".into())).unwrap();
    assert_eq!(texts(&c, &rx, 5500), ["finish"]);
    c.editor_ready(w).unwrap();
    assert_eq!(texts(&c, &rx, 300), [""; 0]);
    assert_eq!(got(&old), [Got::Focus(false), Got::Focus(true)]);
    c.close(w).unwrap();
}
