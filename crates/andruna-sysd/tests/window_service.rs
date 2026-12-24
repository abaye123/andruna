//! What the window service gets from sysd's task windows (ADR 0085, ADR
//! 0086), through sysd's real `WindowManager` and compositor thread:
//!
//! - `task_window_notices_for_the_window_service`: a task window whose app
//!   has its main surface reports the surface id and layout
//!   (`surface_of`), which become the `window` control line
//!   (`WindowInfo::from_layout`: bounds below the title bar, density); a resize
//!   of the Windows window is a `Layout` notice with the new frame; the
//!   window's `InputChannel` is a sequenced-packet pipe (what the system
//!   server's host installs as a descriptor); closing the window is a
//!   `Closed` notice.
//!
//! The end-to-end test with a framework app is `tests/window_activity.rs`.

use std::os::windows::io::BorrowedHandle;
use std::sync::mpsc;
use std::time::Duration;

use andruna_compositor::geom::Size;
use andruna_sysd::framework::WindowInfo;
use andruna_sysd::processes::Run;
use andruna_sysd::task_windows::WindowRun;
use andruna_sysd::wm::{TaskSpec, WindowManager, WindowNotice};

/// A window manager with sysd's own task windows (`window_owner = "sysd"`,
/// the fallback of ADR 0172): this test drives sysd's compositor, which has
/// no window to open when the apps own theirs. `None` (reported) when
/// `ANDRUNA_WINDOW_OWNER` asks for the apps' windows.
fn sysd_windows(name: &str) -> Option<std::sync::Arc<WindowManager>> {
    use andruna_sysd::wm::{WindowOwner, WindowSettings};
    if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::Sysd) {
        eprintln!("skipped: ANDRUNA_WINDOW_OWNER chooses the apps' windows");
        return None;
    }
    let dir = std::env::temp_dir().join(format!("andruna-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("window-settings.txt"), "window_owner=sysd\n").unwrap();
    let wm = WindowManager::new();
    wm.set_window_settings(Some(WindowSettings::new(dir)));
    Some(wm)
}

#[test]
fn task_window_notices_for_the_window_service() {
    let Some(wm) = sysd_windows("window-service") else {
        return;
    };
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    wm.set_listener(Some(Box::new(move |n| {
        let _ = tx.lock().unwrap().send(n);
    })));
    let task = match wm.open_task(&TaskSpec {
        package: "org.andruna.windowservice".into(),
        activity: None,
        title: "Andruna window service test".into(),
        icon: None,
        client_size: Some(Size::new(640, 480)),
        ..Default::default()
    }) {
        Ok(t) => t,
        Err(e) => {
            // No desktop (a service session): sysd runs apps headless.
            eprintln!("skipped: no compositor: {e}");
            return;
        }
    };
    let w = task.window;
    assert!(wm.surface_of(w).is_none(), "no surface before the app runs");

    // The app process: this one (any process with PROCESS_DUP_HANDLE).
    // SAFETY: the pseudo handle of the current process is always valid.
    let me = unsafe {
        BorrowedHandle::borrow_raw(windows::Win32::System::Threading::GetCurrentProcess().0)
    };
    let sid = wm
        .attach_app(w, std::process::id(), me)
        .expect("main surface");
    let (s2, layout) = wm.surface_of(w).expect("surface and layout");
    assert_eq!(s2, sid);
    let info = WindowInfo::from_layout(sid.0, &layout);
    assert_eq!(info.surface, sid.0);
    assert!(info.density >= 160, "density {}", info.density);
    // The client area holds the title bar above the app's window (ADR
    // 0163) and the bottom bar below it (ADR 0145).
    let dpi = info.density * 96 / 160;
    let bar = andruna_compositor::chrome::bar_height(true, dpi);
    let caption = andruna_compositor::config::dip_to_px(32, dpi);
    assert_eq!((info.width, info.height), (640, 480 - caption - bar));
    assert_eq!(layout.content.top, caption);
    let package = "org.andruna.windowservice";
    let run = WindowRun::first(Run::new(package, package, 7));
    let line = andruna_sysd::framework::window_line(&run, &info);
    assert!(
        line.starts_with(&format!("window {package} {package} 7 {} ", sid.0)),
        "{line}"
    );

    // A resize: a layout notice with the new frame, for the same surface.
    wm.compositor()
        .unwrap()
        .set_client_size(w, Size::new(400, 600))
        .unwrap();
    let n = loop {
        match rx
            .recv_timeout(Duration::from_secs(10))
            .expect("layout notice")
        {
            WindowNotice::Layout {
                surface, layout, ..
            } if layout.config.window.bounds.width() == 400 => break (surface, layout),
            _ => continue,
        }
    };
    assert_eq!(n.0, sid);
    let resized = WindowInfo::from_layout(sid.0, &n.1);
    // The title bar (ADR 0163) is above the app's window, the bottom bar
    // (ADR 0145) below it.
    assert_eq!((resized.width, resized.height), (400, 600 - caption - bar));

    // The window's InputChannel for addToDisplay.
    let pipe = wm.input_channel(w, 1).expect("input channel");
    assert!(andruna_seqpacket::is_seqpacket(pipe.as_raw_handle()));
    drop(pipe);

    // Closing the window.
    wm.close(w);
    let closed = loop {
        match rx
            .recv_timeout(Duration::from_secs(10))
            .expect("closed notice")
        {
            WindowNotice::Closed { run } => break run,
            _ => continue,
        }
    };
    let package = "org.andruna.windowservice";
    let run = Run::new(package, package, std::process::id());
    assert_eq!(closed, WindowRun::first(run));
    assert!(wm.wait_closed(w, Duration::from_secs(5)));
    assert!(wm.surface_of(w).is_none());
    drop(task);
    wm.shutdown();
}
