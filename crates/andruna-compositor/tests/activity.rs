//! The activity's window attributes applied after the window opened
//! (`Compositor::set_activity`, ADR 0088): a non-resizable activity gets its
//! fixed content size, and resizing its window changes no configuration
//! field but the bounds (size compatibility, ADR 0031); a resizable one
//! gets configuration changes with its size.

use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use andruna_compositor::chrome::Button;
use andruna_compositor::compositor::{Compositor, Event, WindowId, WindowSpec};
use andruna_compositor::config::{
    ActivitySpec, HeldSize, Hold, RequestedOrientation, WindowLayout,
};
use andruna_compositor::geom::Size;
use andruna_compositor::sys::{uia, win};

/// The latest configuration of `w` within `timeout`.
fn last_config(
    rx: &Receiver<Event>,
    w: WindowId,
    timeout: Duration,
) -> Option<(WindowLayout, u32)> {
    let end = Instant::now() + timeout;
    let mut last = None;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(Event::Configuration {
                window,
                layout,
                changes,
            }) if window == w => last = Some((layout, changes)),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    last
}

#[test]
fn a_non_resizable_activity_keeps_its_size_in_dp() {
    win::init_thread();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "activity attributes".into(),
            client_size: Some(Size::new(900, 700)),
            no_activate: true,
            ..Default::default()
        })
        .unwrap();
    let (first, _) = last_config(&rx, w, Duration::from_millis(500)).expect("first");
    assert!(first.config.screen_width_dp > first.config.screen_height_dp);

    // The manifest says: not resizable, portrait.
    c.set_activity(
        w,
        ActivitySpec {
            resizeable: false,
            orientation: RequestedOrientation::Portrait,
            ..Default::default()
        },
    )
    .unwrap();
    let (fixed, changes) = last_config(&rx, w, Duration::from_millis(500)).expect("fixed");
    eprintln!(
        "set_activity: {}x{} dp -> {}x{} dp (changes {changes:#x})",
        first.config.screen_width_dp,
        first.config.screen_height_dp,
        fixed.config.screen_width_dp,
        fixed.config.screen_height_dp
    );
    assert!(
        fixed.config.screen_height_dp > fixed.config.screen_width_dp,
        "portrait fixed size"
    );
    assert_ne!(changes, 0);
    assert_eq!(c.layout(w).unwrap(), Some(fixed));

    // A bigger window (maximized, or the user's resize through the
    // system): the app keeps its dp size.
    c.maximize(w, true).unwrap();
    if let Some((after, _)) = last_config(&rx, w, Duration::from_millis(800)) {
        assert_eq!(after.config.screen_width_dp, fixed.config.screen_width_dp);
        assert_eq!(after.config.screen_height_dp, fixed.config.screen_height_dp);
        assert_eq!(after.config.density_dpi, fixed.config.density_dpi);
        assert!(after.letterboxed || after.content != fixed.content || after == fixed);
    }
    // The same attributes again change nothing, and are answered.
    c.maximize(w, false).unwrap();
    let _ = last_config(&rx, w, Duration::from_millis(500));
    c.set_activity(
        w,
        ActivitySpec {
            resizeable: false,
            orientation: RequestedOrientation::Portrait,
            ..Default::default()
        },
    )
    .unwrap();
    let now = c.layout(w).unwrap().unwrap();
    assert_eq!(
        last_config(&rx, w, Duration::from_millis(300)),
        Some((now, 0))
    );
    c.close(w).unwrap();
}

/// An activity that locks its orientation keeps the size it opened with
/// (ADR 0293): maximized, resized and after another activity had the
/// window; "Fit to window" gives it the window's.
#[test]
fn an_open_activity_keeps_its_size_until_it_is_fitted() {
    win::init_thread();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "held size".into(),
            client_size: Some(Size::new(500, 800)),
            no_activate: true,
            ..Default::default()
        })
        .unwrap();
    let h = win::Hwnd(c.native_window(w).unwrap().unwrap());
    let settle = || last_config(&rx, w, Duration::from_millis(500));
    let fit = || uia::find(h, Button::Fit.automation_id()).is_some();
    settle().expect("first");
    let open = |id, size| {
        let activity = ActivitySpec {
            orientation: RequestedOrientation::Portrait,
            hold: Some(Hold { id, size }),
            ..Default::default()
        };
        c.set_activity(w, activity).unwrap();
        settle().expect("answered").0
    };
    let first = open(1, None);
    assert_eq!(first.scale, 1.0);
    assert!(!fit(), "nothing to fit");

    // Every change of the window: told where the content is, never of a
    // change of the configuration.
    let same = |what: &str| {
        let mut changed = Vec::new();
        let end = Instant::now() + Duration::from_millis(600);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            if let Ok(Event::Configuration { changes, .. }) = rx.recv_timeout(left) {
                changed.push(changes);
            }
        }
        assert!(changed.iter().all(|c| *c == 0), "{what}: {changed:x?}");
        let l = c.layout(w).unwrap().unwrap();
        assert_eq!(l.config, first.config, "{what}");
        l
    };
    c.maximize(w, true).unwrap();
    let max = same("maximized");
    assert!(max.letterboxed && max.scale != 1.0, "{max:?}");
    assert!(fit(), "the button shows");

    // Another activity opens at the window's size; the first comes back.
    let second = open(2, None);
    assert_ne!(second.config, first.config);
    assert_eq!(second.scale, 1.0);
    assert!(!fit());
    let size = Some(HeldSize {
        size: first.config.window.bounds.size(),
        density_dpi: first.config.density_dpi,
    });
    assert_eq!(open(1, size), max);

    c.maximize(w, false).unwrap();
    assert_eq!(same("restored"), first);
    c.set_client_size(w, Size::new(620, 800)).unwrap();
    assert!(same("wider").letterboxed);

    // The user wants the window's size: once, and kept from then on.
    assert!(uia::invoke(h, Button::Fit.automation_id()));
    let (fitted, changes) = settle().expect("fitted");
    assert_ne!(changes, 0);
    assert!(fitted.config.screen_width_dp > first.config.screen_width_dp);
    assert_eq!(fitted.scale, 1.0);
    assert!(!fit());
    c.set_client_size(w, Size::new(500, 800)).unwrap();
    settle();
    assert_eq!(c.layout(w).unwrap().unwrap().config, fitted.config);
    c.close(w).unwrap();
}
