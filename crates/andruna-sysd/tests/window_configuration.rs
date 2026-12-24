//! What an app is told of the size of its window (ADR 0088, 0279) and what
//! follows from it, through the production path with a real app
//! (`tests/sizes-app`, `org.andruna.sizes`): where touches are, where
//! dialogs, popups, drop-down lists and menus at the window's edge go, and
//! which configuration the process has while its windows are resized, move
//! to another monitor, open and close. The window is the app's screen: it
//! starts at 0, 0 wherever Windows shows it. And windows are in touch mode
//! until the user takes the keyboard.
//!
//! A second monitor or another scale cannot be made on one PC without
//! changing the user's display settings: [`a_monitor_with_another_scale`]
//! gives the system server what sysd sends it when a window arrives there.
//! What Windows and the compositor do before that is not tested here
//! (andruna-compositor's `config` tests compute the configurations).
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

#![cfg(windows)]

use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_compositor::compositor::WindowId;
use andruna_compositor::config::{self, ActivitySpec, DeviceTraits, WindowLayout, WindowMetrics};
use andruna_compositor::drive::{Gesture, Point};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::sys::win::{self, Hwnd};
use andruna_sysd::processes::{ProcessKey, Run};
use andruna_sysd::task_windows::WindowRun;
use andruna_sysd::wm::{TaskChange, TaskDisplay};

#[allow(dead_code)]
#[path = "common/apps.rs"]
mod apps;
mod common;

use apps::{Env, STEP};

const APP: &str = "org.andruna.sizes";
/// How long nothing more may change once all is as it should be.
const QUIET: Duration = Duration::from_millis(700);

struct T {
    env: Env,
    main: WindowId,
    pid: u32,
}

/// A size as the app reports it.
fn size(l: &WindowLayout) -> String {
    let c = &l.config;
    format!(
        "{}x{}@{}",
        c.screen_width_dp, c.screen_height_dp, c.density_dpi
    )
}

/// What the process reports with the configuration of a window.
fn of_window(l: &WindowLayout) -> String {
    let b = l.config.window.bounds;
    let s = size(l);
    format!("app {s} system {s} real {}x{}", b.width(), b.height())
}

/// What the process reports with the configuration of a monitor.
fn of_monitor(d: &TaskDisplay) -> String {
    let density = d.dpi * 160 / 96;
    let dp = |px: u32| (px as f32 * 160.0 / density as f32 + 0.5) as u32;
    let s = format!("{}x{}@{density}", dp(d.width), dp(d.height));
    format!("app {s} system {s} real {}x{}", d.width, d.height)
}

/// The numbers of a report after `prefix`.
fn numbers(report: &str, prefix: &str) -> Vec<i32> {
    report[prefix.len()..]
        .split_whitespace()
        .map(|n| n.parse().unwrap_or_else(|_| panic!("{report}")))
        .collect()
}

fn inside(outer: Rect, r: Rect) -> bool {
    r.left >= outer.left && r.top >= outer.top && r.right <= outer.right && r.bottom <= outer.bottom
}

/// The view with `text` in a view dump (`DumpViews`), on the screen.
fn view_of(dump: &str, text: &str) -> Option<Rect> {
    let prop = |line: &str, key: &str| -> Option<String> {
        let at = line.find(&format!(" {key}="))? + key.len() + 2;
        let (len, rest) = line[at..].split_once(',')?;
        Some(rest.chars().take(len.parse().ok()?).collect())
    };
    let num = |line: &str, key: &str| -> i32 {
        prop(line, key)
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(0.0) as i32
    };
    let mut window = (0, 0);
    let mut stack: Vec<(i32, i32)> = vec![];
    let mut found = None;
    for line in dump.lines() {
        if let Some(h) = line.strip_prefix("#window ") {
            let mut w = h.split(' ').map_while(|n| n.parse().ok());
            window = (w.next()?, w.next()?);
            stack.clear();
            continue;
        }
        stack.truncate(line.len() - line.trim_start_matches(' ').len());
        let parent = stack.last().copied().unwrap_or(window);
        let left = parent.0 + num(line, "layout:mLeft");
        let top = parent.1 + num(line, "layout:mTop");
        if prop(line, "text:mText").as_deref() == Some(text) {
            let size = Size::new(
                num(line, "layout:getWidth()"),
                num(line, "layout:getHeight()"),
            );
            found = Some(Rect::from_size(left, top, size));
        }
        stack.push((
            left - num(line, "scrolling:mScrollX"),
            top - num(line, "scrolling:mScrollY"),
        ));
    }
    found
}

impl T {
    fn new(test: &str, owner: &str) -> Option<T> {
        let apk = common::repo().join(r"tests\sizes-app\sizes.apk");
        let env = Env::new(test, owner, &[apk], "sizes: ")?;
        let (main, pid) = env.open(APP);
        let t = T { env, main, pid };
        t.focus(main, "main");
        Some(t)
    }

    fn now(&self) -> usize {
        self.env.reports().len()
    }

    fn after(&self, from: usize, what: &str) -> String {
        self.env.wait_for(from, what, STEP).0
    }

    fn focus(&self, window: WindowId, who: &str) {
        self.env.focus(window);
        self.after(0, &format!("{who} focus true"));
    }

    fn layout(&self, window: WindowId) -> WindowLayout {
        let state = self.env.supervisor.windows().window_task_state(window);
        state.expect("the window").0.expect("its layout")
    }

    fn bounds(&self, window: WindowId) -> Rect {
        self.layout(window).config.window.bounds
    }

    fn display(&self, window: WindowId) -> TaskDisplay {
        let state = self.env.supervisor.windows().window_task_state(window);
        state.expect("the window").1.expect("its monitor")
    }

    fn hwnd(&self, window: WindowId) -> Hwnd {
        let wm = self.env.supervisor.windows();
        Hwnd(wm.native_window(window).expect("a native window"))
    }

    /// Does `change` to the Windows window; its layout once that is another.
    fn change(&self, window: WindowId, change: impl FnOnce(Hwnd)) -> WindowLayout {
        let before = self.layout(window);
        {
            let _physical = win::PhysicalPixels::enter();
            change(self.hwnd(window));
        }
        let end = Instant::now() + STEP;
        while self.layout(window) == before {
            assert!(Instant::now() < end, "the window did not change");
            std::thread::sleep(Duration::from_millis(10));
        }
        self.layout(window)
    }

    /// Gives the window another client size, as the user's resize would.
    fn resize(&self, window: WindowId, dw: i32, dh: i32) -> WindowLayout {
        self.change(window, |h| {
            let s = win::client_size(h);
            win::set_client_size(h, Size::new(s.width + dw, s.height + dh));
        })
    }

    /// The last thing the process reported of its size.
    fn process(&self) -> String {
        let all = self.env.reports();
        let last = all.iter().rev().find_map(|l| l.strip_prefix("process "));
        last.expect("the process's size").to_string()
    }

    /// The process gets to `want` and stays there.
    fn process_is(&self, want: &str, when: &str) {
        let end = Instant::now() + STEP;
        while self.process() != want {
            assert!(
                Instant::now() < end,
                "{when}: the process has {}, want {want}; {:?}",
                self.process(),
                self.env.reports()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(QUIET);
        assert_eq!(self.process(), want, "{when}, a moment later");
    }

    /// `who`, which handles its size changes, was told of the size `l`, and
    /// each time with the process's resources already there.
    fn told(&self, from: usize, who: &str, l: &WindowLayout) {
        let b = l.config.window.bounds;
        let max = format!("max {}x{}", b.width(), b.height());
        let start = format!("{who} changed ");
        self.after(from, &format!("{start}{} {max} {}", size(l), of_window(l)));
        for r in self.env.reports()[from..].iter() {
            if let Some(r) = r.strip_prefix(&start) {
                let own = r.split(' ').next().unwrap();
                assert!(
                    r.contains(&format!(" app {own} system {own} ")),
                    "the activity was told before its process: {r}"
                );
            }
        }
    }

    /// Taps `at`, in the pixels of `window`.
    fn tap(&self, window: WindowId, at: (i32, i32)) {
        let g = Gesture::Tap {
            at: Point::app(at.0 as f32, at.1 as f32),
            hold: Duration::ZERO,
        };
        let wm = self.env.supervisor.windows();
        wm.drive(window, &g).expect("tap");
    }

    /// Opens another window; its number.
    fn open_other(&self) -> WindowId {
        let wm = self.env.supervisor.windows();
        let before = wm.windows_of(APP);
        let from = self.now();
        self.env.key(self.main, keycode::O);
        self.after(from, "other resumed");
        let new: Vec<WindowId> = wm
            .windows_of(APP)
            .into_iter()
            .filter(|w| !before.contains(w))
            .collect();
        assert_eq!(new.len(), 1, "{new:?} beside {before:?}");
        wm.first_frame(new[0], STEP).expect("its first frame");
        self.env.focus(new[0]);
        self.after(from, "other focus true");
        new[0]
    }

    /// Closes a window with its key.
    fn close(&self, window: WindowId) {
        let g = Gesture::Key {
            code: keycode::C,
            modifiers: vec![],
        };
        let wm = self.env.supervisor.windows();
        // The window may be gone before the key is up.
        let _ = wm.drive(window, &g);
        assert!(wm.wait_closed(window, STEP), "the window stays");
    }
}

/// A tap at the same point of the window, after it opened, was moved and was
/// resized: the view's own coordinates and those on the screen are the same,
/// and the view starts at the screen's corner. Moving the window tells the
/// app nothing.
fn touches(owner: &str) {
    let Some(t) = T::new("touches", owner) else {
        return;
    };
    let check = |when: &str| {
        let b = t.bounds(t.main);
        assert_eq!((b.left, b.top), (0, 0), "{owner}, {when}");
        t.after(0, &format!("main root at 0 0 {} {}", b.width(), b.height()));
        let at = (b.width() / 4, b.height() / 3);
        let from = t.now();
        t.tap(t.main, at);
        let got = numbers(&t.after(from, "main root touch "), "main root touch ");
        let want = [at.0, at.1, at.0, at.1, 0, 0, b.width(), b.height()];
        assert_eq!(got, want, "{owner}, {when}: view, screen, the view's place");
        println!("touch {owner}, {when}: {got:?}");
    };
    check("opened");
    let from = t.now();
    {
        let _physical = win::PhysicalPixels::enter();
        let h = t.hwnd(t.main);
        let r = win::window_rect(h);
        win::set_window_rect(h, r.offset(-60, 25));
        assert_ne!(win::window_rect(h), r, "the window moved");
    }
    std::thread::sleep(QUIET);
    assert_eq!(t.env.reports()[from..], [""; 0], "{owner}: it only moved");
    check("moved");
    t.resize(t.main, 90, -120);
    check("resized");
}

#[test]
fn touches_in_a_window_of_sysd() {
    touches("sysd");
}

#[test]
fn touches_in_a_window_of_the_app() {
    touches("app");
}

/// Libraries written for phones lay a view over an activity and hand each
/// touch to the view whose place on the screen holds the touch's place in
/// the window: it is found.
#[test]
fn a_touch_is_handed_on_by_its_place_in_the_window() {
    let Some(t) = T::new("handed", "app") else {
        return;
    };
    t.env.key(t.main, keycode::H);
    t.after(0, "main covered");
    let from = t.now();
    t.tap(t.main, (120, 90));
    assert_eq!(t.after(from, "main handed to "), "main handed to Reporter");
}

/// What opens over the activity at its right and bottom edge is inside the
/// window and gets the touches made on it; also after a resize.
fn popups(owner: &str) {
    let Some(t) = T::new("popups", owner) else {
        return;
    };
    let server = t.env.supervisor.system_server().expect("system server");
    for when in ["opened", "resized"] {
        if when == "resized" {
            let from = t.now();
            let l = t.resize(t.main, 90, -120);
            t.told(from, "main", &l);
        }
        let b = t.bounds(t.main);
        for (key, who) in [(keycode::D, "dialog"), (keycode::P, "popup")] {
            let from = t.now();
            t.env.key(t.main, key);
            let at = format!("main {who} at ");
            t.after(from, &at);
            // Where it is once it stays there.
            std::thread::sleep(Duration::from_millis(400));
            let all = t.env.reports().split_off(from);
            let last = all.iter().rfind(|l| l.starts_with(&at)).unwrap();
            let v = numbers(last, &at);
            let r = Rect::from_size(v[0], v[1], Size::new(v[2], v[3]));
            assert!(
                inside(b, r) && r.width() > 0 && r.height() > 0,
                "{owner}, {when}: the {who} {r:?} in the window {b:?}"
            );
            if who == "dialog" {
                assert_eq!((r.right, r.bottom), (b.right, b.bottom), "{when}");
            }
            // Near its bottom right corner.
            let p = (r.width() * 4 / 5, r.height() * 4 / 5);
            let from = t.now();
            t.tap(t.main, (r.left - b.left + p.0, r.top - b.top + p.1));
            let touch = format!("main {who} touch ");
            let got = numbers(&t.after(from, &touch), &touch);
            let want = [
                p.0,
                p.1,
                r.left + p.0,
                r.top + p.1,
                r.left,
                r.top,
                r.width(),
                r.height(),
            ];
            assert_eq!(got, want, "{owner}, {when}: {who}");
            println!("{who} {owner}, {when}: {r:?} in {b:?}");
            let from = t.now();
            t.env.key(t.main, keycode::BACK);
            t.after(from, "main focus true");
        }
        // Another entry each time: the spinner says only what changed.
        let entry = if when == "opened" { 3 } else { 1 };
        for (key, item, who) in [
            (keycode::S, "Entry", "spinner"),
            (keycode::M, "Choice", "menu"),
        ] {
            t.env.key(t.main, key);
            let end = Instant::now() + STEP;
            let mut before = vec![];
            let items = loop {
                assert!(Instant::now() < end, "{when}: no {who}");
                std::thread::sleep(Duration::from_millis(250));
                let dump = server.dump_views(APP, STEP).expect("the views");
                let dump = String::from_utf8_lossy(&dump);
                let items: Vec<Rect> = (0..4)
                    .filter_map(|i| view_of(&dump, &format!("{item} {i}")))
                    .collect();
                // All are shown, and where they stay.
                if items.len() == 4 && items == before {
                    break items;
                }
                before = items;
            };
            for r in &items {
                assert!(
                    inside(b, *r) && r.width() > 0 && r.height() > 0,
                    "{owner}, {when}: the {who}'s {items:?} in the window {b:?}"
                );
            }
            let r = items[entry];
            let from = t.now();
            t.tap(
                t.main,
                (
                    (r.left + r.right) / 2 - b.left,
                    (r.top + r.bottom) / 2 - b.top,
                ),
            );
            t.after(from, &format!("main {who} {entry}"));
            t.after(from, "main focus true");
            println!("{who} {owner}, {when}: {items:?} in {b:?}");
        }
    }
}

#[test]
fn popups_in_a_window_of_sysd() {
    popups("sysd");
}

#[test]
fn popups_in_a_window_of_the_app() {
    popups("app");
}

/// The process, its system resources and the activity follow each resize,
/// the process first; after many quick ones all have the last size.
fn resizes(owner: &str) {
    let Some(t) = T::new("resizes", owner) else {
        return;
    };
    t.process_is(&of_window(&t.layout(t.main)), "opened");
    for (dw, dh) in [(150, 0), (0, -130), (-200, 60)] {
        let from = t.now();
        let l = t.resize(t.main, dw, dh);
        t.told(from, "main", &l);
        t.process_is(&of_window(&l), "resized");
    }
    let from = t.now();
    for i in 0..30 {
        t.resize(t.main, if i < 20 { 9 } else { -11 }, 7);
        std::thread::sleep(Duration::from_millis(8));
    }
    let l = t.layout(t.main);
    t.told(from, "main", &l);
    t.process_is(&of_window(&l), "resized quickly");
}

#[test]
fn resizes_of_a_window_of_sysd() {
    resizes("sysd");
}

#[test]
fn resizes_of_a_window_of_the_app() {
    resizes("app");
}

/// The window comes to a monitor with twice the scale, and back.
#[test]
fn a_monitor_with_another_scale() {
    let Some(t) = T::new("scale", "app") else {
        return;
    };
    let server = t.env.supervisor.system_server().expect("system server");
    let run = WindowRun::first(Run {
        key: ProcessKey::new(APP, APP),
        pid: t.pid,
    });
    let (here, display) = (t.layout(t.main), t.display(t.main));
    let b = here.config.window.bounds;
    let dpi = display.dpi * 2;
    let mut there = config::compute(
        &WindowMetrics {
            client: Size::new(b.width() * 2, b.height() * 2 - 100),
            dpi,
            caption_px: 0,
            bottom_bar_px: 0,
        },
        &ActivitySpec::default(),
        None,
        &DeviceTraits {
            // SCREENLAYOUT_LAYOUTDIR_MASK, _RTL
            rtl: here.config.screen_layout & 0xc0 == 0x80,
            ..DeviceTraits::default()
        },
    );
    // The same PC: only the monitor is another.
    there.config.touchscreen = here.config.touchscreen;
    there.config.keyboard = here.config.keyboard;
    there.config.keyboard_hidden = here.config.keyboard_hidden;
    there.config.hard_keyboard_hidden = here.config.hard_keyboard_hidden;
    there.config.ui_mode = here.config.ui_mode;
    there.config.font_scale = here.config.font_scale;
    let far = TaskDisplay {
        width: 3840,
        height: 2160,
        dpi,
        refresh_hz: 60.0,
    };
    for (l, d, when) in [(there, far, "there"), (here, display, "back")] {
        let from = t.now();
        // In sysd's order.
        server
            .task_changed(&run, &TaskChange::Display(d))
            .expect("the monitor");
        let changes = TaskChange::Configuration {
            layout: l,
            changes: 0,
        };
        server.task_changed(&run, &changes).expect("its size");
        t.told(from, "main", &l);
        t.process_is(&of_window(&l), when);
    }
}

/// Two windows of different sizes: the process has the size of the one whose
/// activity came last, whichever of them changes, and when that one closes,
/// the size of the other.
#[test]
fn windows_of_different_sizes() {
    let Some(t) = T::new("two-windows", "app") else {
        return;
    };
    let other = t.open_other();
    let l = t.resize(other, 160, -140);
    assert_ne!(size(&l), size(&t.layout(t.main)));
    t.process_is(&of_window(&l), "the last one was resized");

    // The first window is resized: its activity follows, the process stays.
    let from = t.now();
    let first = t.resize(t.main, -40, 70);
    t.after(from, &format!("main changed {} ", size(&first)));
    t.process_is(&of_window(&l), "the first one was resized");
    let moved: Vec<String> = t.env.reports().split_off(from);
    assert!(
        !moved.iter().any(|r| r.starts_with("process ")),
        "the process went to and fro: {moved:?}"
    );

    // A dialog in the first window does not bring the process to it.
    t.env.focus(t.main);
    t.env.key(t.main, keycode::D);
    t.after(from, "main dialog at ");
    t.process_is(&of_window(&l), "a dialog in the first one");
    t.env.key(t.main, keycode::BACK);

    t.close(other);
    t.process_is(&of_window(&first), "the last one closed");
    let from = t.now();
    let l = t.resize(t.main, 50, 30);
    t.told(from, "main", &l);
    t.process_is(&of_window(&l), "the one left was resized");

    // The first one closes, the other one stays.
    let other = t.open_other();
    let l = t.resize(other, 80, -90);
    t.env.focus(t.main);
    t.close(t.main);
    t.process_is(&of_window(&l), "the first one closed");
}

/// Without a window a process has the monitor's configuration: one that
/// never had one, one whose last window closed, and one that starts after
/// that.
#[test]
fn processes_without_a_window() {
    let Some(t) = T::new("no-window", "app") else {
        return;
    };
    let monitor = of_monitor(&t.display(t.main));
    let l = t.resize(t.main, 120, -110);
    t.process_is(&of_window(&l), "resized");
    let from = t.now();
    t.env.key(t.main, keycode::B);
    let side = t.after(from, "side app ");
    assert_eq!(side, format!("side {monitor}"), "the side process");
    t.after(from, "side runs");

    t.env.key(t.main, keycode::F);
    t.after(from, "service runs");
    t.close(t.main);
    assert_eq!(t.env.supervisor.host_pid(APP), Some(t.pid));
    t.process_is(&monitor, "the last window closed");

    let from = t.now();
    t.env.kill(t.pid);
    t.after(from, "side starts the main process");
    t.after(from, "service runs");
    let first = t.after(from, "process ");
    assert_eq!(first, format!("process {monitor}"), "the new process");
}

/// Windows start in touch mode, so that no view has the focus or its
/// highlight before the user takes the keyboard. Tab leaves touch mode and
/// gives a view the focus, a touch goes back to it, and a window that opens
/// is in the mode the last one was in.
#[test]
fn windows_start_in_touch_mode() {
    let Some(t) = T::new("touch-mode", "app") else {
        return;
    };
    t.after(0, "main root drawn in touch mode true");
    std::thread::sleep(QUIET);
    let all = t.env.reports();
    assert!(
        !all.iter().any(|l| l.starts_with("main focused ")),
        "{all:?}"
    );

    let from = t.now();
    t.env.key(t.main, keycode::TAB);
    t.after(from, "main root now in touch mode false");
    t.after(from, "main focused Spinner");
    // A touch takes the focus away, and an arrow key brings it back.
    let from = t.now();
    t.tap(t.main, (120, 90));
    t.after(from, "main root now in touch mode true");
    t.after(from, "main focused none");
    let from = t.now();
    t.env.key(t.main, keycode::DPAD_DOWN);
    t.after(from, "main root now in touch mode false");
    t.after(from, "main focused ");
    let from = t.now();
    let other = t.open_other();
    t.after(from, "other root drawn in touch mode false");

    let from = t.now();
    t.tap(other, (60, 60));
    t.after(from, "other root now in touch mode true");
    // A click opens the dialog: no key in between.
    let b = t.bounds(other);
    t.tap(other, (b.width() - 6, b.height() - 6));
    t.after(from, "other dialog drawn in touch mode true");
}
