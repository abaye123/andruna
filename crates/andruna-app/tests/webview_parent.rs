//! The app's WebViews in the task window the app process owns (ADR 0172,
//! task T9), in this process: the window is andruna-app's own
//! ([`WindowHost::open`], as with `window_owner = "app"`), and
//! andruna-webview, configured as andruna-app configures it for that
//! window ([`Parent::Window`]), creates the view's host window as a child
//! of it. No adoption is asked for, and the compositor still sends the
//! occluder rectangles that clip the view.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use andruna_app::window_host::WindowHost;
use andruna_compositor::geom::Rect;
use andruna_ipc::window::{self as w, FromApp};
use andruna_webview::proto::{Bounds, Command, Settings};
use andruna_webview::{Config, Host, Parent, configure};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GWL_STYLE, GetParent, GetWindowLongW, GetWindowThreadProcessId, WINDOW_STYLE,
    WS_CHILD, WS_POPUP,
};
use windows::core::{PCWSTR, w};

fn spec() -> w::Spec {
    w::Spec {
        title: "Andruna WebView parent test".into(),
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
        bottom_bar: false,
        chrome_text: w::ChromeText::default(),
        settings: w::Settings {
            app_title_bar: false,
            ..Default::default()
        },
    }
}

#[test]
fn a_webview_is_created_as_a_child_of_the_window_the_app_owns() {
    let (host, connection) = WindowHost::open(&spec(), |_: FromApp| {}).unwrap();
    let task = host.hwnd();

    // Occluders reach the app though nothing was adopted: a surface above
    // the main one is reported.
    let (tx, occluders) = mpsc::channel();
    // As andruna-app wires it: the app's area and the occluders reach the
    // WebView host (its views stay hidden until the area is known).
    connection.set_occluder_handler(Box::new(move |o| {
        andruna_webview::set_task_layout(o.area, o.scale, o.rects.clone());
        let _ = tx.send(o.rects);
    }));
    host.compositor()
        .add_own_surface(host.window(), 2, Rect::new(0, 0, 120, 90), false)
        .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let rects = loop {
        let left = end
            .checked_duration_since(Instant::now())
            .expect("no occluders for the app's own window");
        match occluders.recv_timeout(left) {
            Ok(r) if !r.is_empty() => break r,
            Ok(_) => {}
            Err(_) => panic!("no occluders for the app's own window"),
        }
    };
    assert_eq!(rects.len(), 1, "{rects:?}");
    let first = rects[0].0;
    // One added later below it comes first: the order is that on screen.
    let below = host
        .compositor()
        .add_own_surface(host.window(), 1, Rect::new(0, 0, 60, 30), false)
        .unwrap();
    let ids = loop {
        let left = end
            .checked_duration_since(Instant::now())
            .expect("no occluders for the second surface");
        let r = occluders.recv_timeout(left).expect("occluders");
        if r.len() == 2 {
            break r.into_iter().map(|(id, _)| id).collect::<Vec<_>>();
        }
    };
    assert_eq!(ids, [below.0, first]);

    // The view's host window: a child of the task window from its
    // creation, in this process.
    let root = std::env::temp_dir().join(format!("andruna-app-webview-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    assert!(configure(Config {
        user_data: root.join("app_webview"),
        suffixes: true,
        parent: Parent::Window(task),
        proxy: Default::default(),
    }));
    let web = Host::get();
    web.send(
        Command::Create {
            id: 1,
            bounds: Bounds {
                x: 10,
                y: 20,
                width: 200,
                height: 150,
                visible: true,
                clip: None,
                main: true,
                holes: Vec::new(),
                window: 0,
                surface: 0,
            },
            settings: Settings {
                javascript: true,
                ..Default::default()
            },
            language: None,
        },
        Vec::new(),
    );
    web.send(
        Command::Load {
            id: 1,
            url: "data:text/html,<title>own</title><body style='background:%23c33'>".into(),
            headers: Vec::new(),
        },
        Vec::new(),
    );
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(Instant::now() < end, "the page did not load");
        let Some(e) = web.next_event(Duration::from_millis(200)) else {
            continue;
        };
        eprintln!("event {e}");
        match e["ev"].as_str() {
            Some("created") => assert!(e["ok"] == true, "the view was not created: {e}"),
            Some("processFailed") => panic!("a WebView2 process failed: {e}"),
            Some("pageFinished") => break,
            _ => {}
        }
    }
    let parent = HWND(task as *mut _);
    // SAFETY: window queries with valid arguments; a missing window gives
    // an error or a null handle.
    unsafe {
        let view = FindWindowExW(Some(parent), None, w!("Andruna.WebView"), PCWSTR::null())
            .expect("the view's host window is not a child of the task window");
        assert_eq!(GetParent(view).unwrap(), parent);
        let style = WINDOW_STYLE(GetWindowLongW(view, GWL_STYLE) as u32);
        assert!(
            style.contains(WS_CHILD) && !style.contains(WS_POPUP),
            "{style:?}"
        );
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(view, Some(&mut pid));
        assert_eq!(pid, std::process::id());
    }
    web.send(Command::Destroy { id: 1 }, Vec::new());
    drop(host);
}
