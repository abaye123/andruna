//! The size a task window opens at and what the user does with it (ADR
//! 0109, ADR 0110), on real windows:
//!
//! - `a_new_window_opens_at_its_preset`: phone portrait by default, centered
//!   in the work area, a portrait configuration; an activity that requests
//!   landscape turns it; the frame stays resizable for every app.
//! - `the_users_size_is_reported_and_apps_that_cannot_follow_are_letterboxed`:
//!   a `SetWindowPos` the compositor did not make is an `Event::Placement`;
//!   a landscape-locked app in a portrait window, and a non-resizable app
//!   in a smaller window, are letterboxed or scaled, not refused.
//! - `a_saved_placement_reopens_where_the_user_left_it`.

use std::sync::Mutex;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use andruna_compositor::android::config::*;
use andruna_compositor::compositor::{Compositor, Event, WindowId, WindowSpec};
use andruna_compositor::config::{
    self, ActivitySpec, Placement, RequestedOrientation, SizePreset, WindowLayout,
};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::sys::win;

static DESKTOP: Mutex<()> = Mutex::new(());

/// Serializes the tests; the test thread measures in physical pixels.
fn desktop() -> std::sync::MutexGuard<'static, ()> {
    let g = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    win::init_thread();
    g
}

/// The last configuration of `w` and every placement event within
/// `timeout`.
fn drain(
    rx: &Receiver<Event>,
    w: WindowId,
    timeout: Duration,
) -> (Option<WindowLayout>, Vec<Placement>) {
    let end = Instant::now() + timeout;
    let mut last = None;
    let mut placements = Vec::new();
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(Event::Configuration { window, layout, .. }) if window == w => last = Some(layout),
            Ok(Event::Placement { window, placement }) if window == w => placements.push(placement),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    (last, placements)
}

fn open(c: &Compositor, spec: WindowSpec) -> (WindowId, win::Hwnd) {
    let w = c.create_window(spec).expect("window");
    let h = win::Hwnd(c.native_window(w).unwrap().unwrap());
    (w, h)
}

/// The outer rectangle for a client size at the window's position.
fn outer_for(h: win::Hwnd, client: Size) -> Rect {
    let r = win::window_rect(h);
    let now = win::client_size(h);
    Rect::from_size(
        r.left,
        r.top,
        Size::new(
            client.width + r.width() - now.width,
            client.height + r.height() - now.height,
        ),
    )
}

#[test]
fn a_new_window_opens_at_its_preset() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, h) = open(
        &c,
        WindowSpec {
            title: "Andruna window size test".into(),
            no_activate: true,
            ..Default::default()
        },
    );
    let (layout, placements) = drain(&rx, w, Duration::from_millis(500));
    assert!(placements.is_empty(), "opening is not the user's move");
    let layout = layout.expect("first configuration");
    let dpi = win::dpi(h);
    let mon = win::monitor_of(h);
    let want = config::initial_client_size(
        &ActivitySpec::default(),
        None,
        mon.work.size(),
        dpi,
        SizePreset::PhonePortrait,
    );
    let got = win::client_size(h);
    eprintln!(
        "phone portrait at {dpi} dpi on a {:?} work area: client {got:?}",
        mon.work.size()
    );
    assert_eq!(got, want);
    assert_eq!(layout.config.orientation, ORIENTATION_PORTRAIT);
    assert!(!layout.letterboxed);
    // Centered in the work area.
    let r = win::window_rect(h);
    let mid = (r.left + r.right) / 2;
    assert!(
        (mid - (mon.work.left + mon.work.right) / 2).abs() <= 2,
        "{r:?} in {:?}",
        mon.work
    );
    assert!(win::is_resizable(h));

    // The manifest says landscape: the window is still the preset's, so it
    // turns to a landscape phone.
    let landscape = ActivitySpec {
        orientation: RequestedOrientation::Landscape,
        ..Default::default()
    };
    c.set_activity(w, landscape).unwrap();
    let (l, placements) = drain(&rx, w, Duration::from_millis(500));
    assert!(placements.is_empty());
    let l = l.expect("landscape configuration");
    assert_eq!(l.config.orientation, ORIENTATION_LANDSCAPE);
    assert!(!l.letterboxed);
    assert_eq!(
        win::client_size(h),
        config::initial_client_size(
            &landscape,
            None,
            mon.work.size(),
            dpi,
            SizePreset::PhonePortrait
        )
    );

    // Not resizable: the frame still is (ADR 0110).
    c.set_activity(
        w,
        ActivitySpec {
            resizeable: false,
            ..Default::default()
        },
    )
    .unwrap();
    let _ = drain(&rx, w, Duration::from_millis(300));
    assert!(win::is_resizable(h), "every window keeps its resize border");
    c.close(w).unwrap();
}

/// The activity's attributes arrive after the window opened: the size they
/// give is the app's, and the bottom bar still comes on top of it.
#[test]
fn an_activitys_attributes_keep_the_room_of_the_bottom_bar() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, h) = open(
        &c,
        WindowSpec {
            title: "Andruna bottom bar size test".into(),
            no_activate: true,
            bottom_bar: true,
            ..Default::default()
        },
    );
    let _ = drain(&rx, w, Duration::from_millis(500));
    let opened = win::client_size(h);
    c.set_activity(
        w,
        ActivitySpec {
            orientation: RequestedOrientation::Portrait,
            ..Default::default()
        },
    )
    .unwrap();
    let _ = drain(&rx, w, Duration::from_millis(500));
    assert_eq!(win::client_size(h), opened, "a phone in portrait as before");
    c.close(w).unwrap();
}

#[test]
fn the_users_size_is_reported_and_apps_that_cannot_follow_are_letterboxed() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let landscape = ActivitySpec {
        orientation: RequestedOrientation::Landscape,
        ..Default::default()
    };
    let (w, h) = open(
        &c,
        WindowSpec {
            title: "Andruna user size test".into(),
            activity: landscape,
            no_activate: true,
            ..Default::default()
        },
    );
    let (first, _) = drain(&rx, w, Duration::from_millis(500));
    let first = first.expect("first configuration");
    assert_eq!(first.config.orientation, ORIENTATION_LANDSCAPE);
    let dpi = win::dpi(h);

    // The user makes it a portrait window (any SetWindowPos the compositor
    // did not make itself: a drag, Snap, a tool).
    let client = Size::new(config::dip_to_px(420, dpi), config::dip_to_px(700, dpi));
    win::set_window_rect(h, outer_for(h, client));
    let (l, placements) = drain(&rx, w, Duration::from_millis(500));
    assert_eq!(win::client_size(h), client);
    let p = *placements.last().expect("a placement event");
    assert_eq!((p.width_dip, p.height_dip), (420, 700));
    assert_eq!((p.left, p.top), {
        let r = win::window_rect(h);
        (r.left, r.top)
    });
    // The landscape-locked app stays landscape, letterboxed at its real
    // size: its configuration is the letterbox.
    let l = l.expect("configuration at the new size");
    assert!(l.letterboxed);
    assert_eq!(l.scale, 1.0);
    assert_eq!(l.config.orientation, ORIENTATION_LANDSCAPE);
    assert_eq!(l.content.width(), client.width);
    assert_eq!(
        l.config.screen_width_dp,
        config::px_to_dp(client.width, config::density_dpi(dpi))
    );

    // The same placement again is not reported twice.
    win::set_window_rect(h, win::window_rect(h));
    let (_, again) = drain(&rx, w, Duration::from_millis(300));
    assert!(again.is_empty(), "{again:?}");

    // A non-resizable app: the user can still make its window smaller;
    // its configuration stays, the content is scaled down.
    c.set_activity(
        w,
        ActivitySpec {
            resizeable: false,
            ..Default::default()
        },
    )
    .unwrap();
    let (fixed, _) = drain(&rx, w, Duration::from_millis(500));
    let fixed = fixed.unwrap_or_else(|| c.layout(w).unwrap().unwrap());
    let small = config::min_client_size(&ActivitySpec::default(), dpi);
    win::set_window_rect(h, outer_for(h, small));
    let (s, placements) = drain(&rx, w, Duration::from_millis(500));
    assert_eq!(
        win::client_size(h),
        small,
        "the minimum is the freeform one"
    );
    assert!(!placements.is_empty());
    let s = s.expect("configuration of the small window");
    assert_eq!(s.config.screen_width_dp, fixed.config.screen_width_dp);
    assert_eq!(s.config.screen_height_dp, fixed.config.screen_height_dp);
    assert!(s.scale < 1.0, "scaled down: {s:?}");
    c.close(w).unwrap();
}

#[test]
fn a_saved_placement_reopens_where_the_user_left_it() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let primary = win::monitor_at(0, 0);
    let saved = Placement {
        left: primary.work.left + 40,
        top: primary.work.top + 30,
        width_dip: 500,
        height_dip: 380,
    };
    let (w, h) = open(
        &c,
        WindowSpec {
            title: "Andruna placement test".into(),
            placement: Some(saved),
            no_activate: true,
            ..Default::default()
        },
    );
    let (l, placements) = drain(&rx, w, Duration::from_millis(500));
    assert!(placements.is_empty(), "restoring is not the user's move");
    let dpi = win::dpi(h);
    let r = win::window_rect(h);
    assert_eq!((r.left, r.top), (saved.left, saved.top));
    assert_eq!(
        win::client_size(h),
        Size::new(config::dip_to_px(500, dpi), config::dip_to_px(380, dpi))
    );
    assert_eq!(
        l.expect("configuration").config.orientation,
        ORIENTATION_LANDSCAPE
    );

    // The saved size is the user's: the activity does not change it.
    c.set_activity(
        w,
        ActivitySpec {
            orientation: RequestedOrientation::Portrait,
            ..Default::default()
        },
    )
    .unwrap();
    let (l, _) = drain(&rx, w, Duration::from_millis(400));
    assert_eq!(
        win::client_size(h),
        Size::new(config::dip_to_px(500, dpi), config::dip_to_px(380, dpi))
    );
    let l = l.unwrap_or_else(|| c.layout(w).unwrap().unwrap());
    assert!(l.letterboxed, "a portrait app in a landscape window");
    assert_eq!(l.config.orientation, ORIENTATION_PORTRAIT);
    c.close(w).unwrap();
}
