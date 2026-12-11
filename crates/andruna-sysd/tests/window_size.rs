//! Window sizes through sysd's real `WindowManager` and compositor (ADR
//! 0109): the manager's choices in `system\window-settings.txt` give the
//! size a task window opens at; when the user resizes the window (here a
//! `SetWindowPos` from outside the compositor, as a drag or Snap is), the
//! placement is saved in `system\window-sizes\<package>.txt` and the next
//! launch opens there; deleting that file (the app page's "Reset saved
//! size", or another preset for the app) brings the preset back.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::compositor::WindowId;
use andruna_compositor::config::{self, ActivitySpec, SizePreset};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::sys::win;
use andruna_sysd::wm::{TaskSpec, WindowManager, WindowSettings};

const PACKAGE: &str = "org.andruna.windowsize";

fn temp_system() -> PathBuf {
    let d = std::env::temp_dir().join(format!("andruna-window-size-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let s = d.join("system");
    std::fs::create_dir_all(&s).unwrap();
    s
}

/// sysd's own task windows (`window_owner = "sysd"`, the fallback of ADR
/// 0172), in every settings file this test writes: it drives sysd's
/// compositor.
const SYSD_WINDOWS: &str = "window_owner=sysd\n";

fn open(wm: &Arc<WindowManager>) -> Option<(WindowId, win::Hwnd)> {
    let task = match wm.open_task(&TaskSpec {
        package: PACKAGE.into(),
        activity: None,
        title: "Andruna window size test".into(),
        icon: None,
        client_size: None,
        ..Default::default()
    }) {
        Ok(t) => t,
        Err(e) => {
            // No desktop (a service session): sysd runs apps headless.
            eprintln!("skipped: no compositor: {e}");
            return None;
        }
    };
    let h = win::Hwnd(wm.native_window(task.window).expect("native window"));
    Some((task.window, h))
}

fn close(wm: &Arc<WindowManager>, w: WindowId) {
    wm.close(w);
    assert!(wm.wait_closed(w, Duration::from_secs(5)));
}

/// The client size of a preset: the app's window and, below it, the
/// bottom bar (ADR 0145).
fn preset_size(h: win::Hwnd, preset: SizePreset) -> Size {
    let dpi = win::dpi(h);
    let bar = andruna_compositor::chrome::bar_height(true, dpi);
    let work = win::monitor_of(h).work.size();
    let c = config::initial_client_size(
        &ActivitySpec::default(),
        None,
        Size::new(work.width, work.height - bar),
        dpi,
        preset,
    );
    Size::new(c.width, c.height + bar)
}

fn wait_file(path: &Path, want: &str) -> String {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let got = std::fs::read_to_string(path).unwrap_or_default();
        if got == want || Instant::now() > end {
            return got;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn windows_open_at_the_preset_and_where_the_user_left_them() {
    win::init_thread();
    let system = temp_system();
    use andruna_sysd::wm::WindowOwner;
    if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::Sysd) {
        eprintln!("skipped: ANDRUNA_WINDOW_OWNER chooses the apps' windows");
        return;
    }
    let settings = WindowSettings::new(system.clone());
    std::fs::write(settings.settings_file(), SYSD_WINDOWS).unwrap();
    let wm = WindowManager::new();
    wm.set_window_settings(Some(settings.clone()));

    // First launch, no window size choices: phone portrait.
    let Some((w, h)) = open(&wm) else { return };
    let dpi = win::dpi(h);
    assert_eq!(
        win::client_size(h),
        preset_size(h, SizePreset::PhonePortrait)
    );
    let layout = wm.task_state(PACKAGE).unwrap().0.expect("layout");
    assert!(layout.config.screen_height_dp > layout.config.screen_width_dp);
    // Opening is not the user's move: nothing saved.
    std::thread::sleep(Duration::from_millis(300));
    let saved = settings.placement_file(PACKAGE).unwrap();
    assert!(!saved.exists());

    // The user resizes and moves it.
    let work = win::monitor_of(h).work;
    let client = Size::new(config::dip_to_px(640, dpi), config::dip_to_px(420, dpi));
    let r = win::window_rect(h);
    let now = win::client_size(h);
    let outer = Rect::from_size(
        work.left + 24,
        work.top + 16,
        Size::new(
            client.width + r.width() - now.width,
            client.height + r.height() - now.height,
        ),
    );
    win::set_window_rect(h, outer);
    let want = format!(
        "left={}\ntop={}\nwidth=640\nheight=420\n",
        outer.left, outer.top
    );
    assert_eq!(wait_file(&saved, &want), want);
    close(&wm, w);

    // The next launch opens there, at that size.
    let (w, h) = open(&wm).expect("window");
    assert_eq!(win::client_size(h), client);
    let r = win::window_rect(h);
    assert_eq!((r.left, r.top), (outer.left, outer.top));
    let layout = wm.task_state(PACKAGE).unwrap().0.expect("layout");
    assert!(layout.config.screen_width_dp > layout.config.screen_height_dp);
    close(&wm, w);

    // The app page picks another preset for the app (and deletes the
    // saved size): the preset.
    std::fs::write(
        settings.settings_file(),
        format!(
            "{SYSD_WINDOWS}default=phone_portrait\nremember=yes\napp.{PACKAGE}=tablet_landscape\n"
        ),
    )
    .unwrap();
    std::fs::remove_file(&saved).unwrap();
    let (w, h) = open(&wm).expect("window");
    assert_eq!(
        win::client_size(h),
        preset_size(h, SizePreset::TabletLandscape)
    );
    close(&wm, w);

    // Remembering off: the user's size is not saved, a saved one not used.
    std::fs::write(
        settings.settings_file(),
        format!("{SYSD_WINDOWS}default=large\nremember=no\n"),
    )
    .unwrap();
    let (w, h) = open(&wm).expect("window");
    assert_eq!(win::client_size(h), preset_size(h, SizePreset::Large));
    win::set_window_rect(h, outer);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!saved.exists());
    close(&wm, w);

    wm.shutdown();
    let _ = std::fs::remove_dir_all(system.parent().unwrap());
}
