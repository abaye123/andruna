//! Several windows of one app (ADR 0270), through the production path with
//! a real app (`tests/documents-app`, `org.andruna.documents`): a home
//! screen that opens documents (`FLAG_ACTIVITY_NEW_DOCUMENT`), each with a
//! title and an icon of its own, a `documentLaunchMode="always"` and a
//! `singleInstance` activity, and a page that stays in the task that opens
//! it.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

#![cfg(windows)]

use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_compositor::compositor::WindowId;
use andruna_compositor::drive::{Gesture, Point};
use andruna_compositor::sys::win::{self, Hwnd};
use andruna_ipc::window::FromApp;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetWindowTextW, GetWindowThreadProcessId, ICON_BIG,
    IsWindowVisible, SMTO_ABORTIFHUNG, SW_SHOWMINNOACTIVE, SendMessageTimeoutW, ShowWindowAsync,
    WM_GETICON,
};
use windows::core::{BOOL, PCWSTR, w};

#[allow(dead_code)]
#[path = "common/apps.rs"]
mod apps;
mod common;
#[allow(dead_code)]
#[path = "common/uia.rs"]
mod uia;

use apps::{Env, STEP};
use uia::{Client, invoke};

const APP: &str = "org.andruna.documents";
/// How long a window may stay open after its last activity finished.
const CLOSE_LIMIT: Duration = Duration::from_secs(2);
/// How long what must not happen is watched for.
const QUIET: Duration = Duration::from_secs(1);

struct T {
    env: Env,
    home: WindowId,
    pid: u32,
}

impl T {
    /// The app's home screen is open; `one`: the user chose one window for
    /// the app.
    fn new(test: &str, one: bool) -> Option<T> {
        let apk = common::repo().join(r"tests\documents-app\documents.apk");
        let env = Env::new(test, "app", &[apk], "documents: ")?;
        env.store
            .update_runtime(APP, |s| {
                s.grant(andruna_pkg::permissions::POST_NOTIFICATIONS, false);
                true
            })
            .expect("allow notifications");
        if one {
            let file = env.layout.root.join(r"system\window-settings.txt");
            let text = std::fs::read_to_string(&file).unwrap();
            std::fs::write(&file, format!("{text}windows.{APP}=one\n")).unwrap();
        }
        let (home, pid) = env.open(APP);
        env.focus(home);
        env.wait_for(0, "home focus true", STEP);
        Some(T { env, home, pid })
    }

    fn now(&self) -> usize {
        self.env.reports().len()
    }

    fn after(&self, from: usize, what: &str) -> String {
        self.env.wait_for(from, what, STEP).0
    }

    /// Presses `key` in `window` and waits for a report that starts with
    /// `what`.
    fn ask(&self, window: WindowId, key: i32, what: &str) -> String {
        let from = self.now();
        self.env.key(window, key);
        self.after(from, what)
    }

    /// Presses a key that closes the window, which may be gone before the
    /// key is up.
    fn last_key(&self, window: WindowId, code: i32) {
        let key = Gesture::Key {
            code,
            modifiers: vec![],
        };
        let _ = self.env.supervisor.windows().drive(window, &key);
    }

    /// Nothing that starts with `what` is reported after `from`, for a while.
    fn never(&self, from: usize, what: &str) {
        std::thread::sleep(QUIET);
        let all = self.env.reports();
        assert!(
            !all[from..].iter().any(|l| l.starts_with(what)),
            "`{what}` in {:?}",
            &all[from..]
        );
    }

    fn windows(&self) -> Vec<WindowId> {
        let mut all = self.env.supervisor.windows().windows_of(APP);
        all.sort_by_key(|w| w.0);
        all
    }

    /// Presses `key` in the home window, which opens another window; that
    /// one, shown and with Android's focus.
    fn opens(&self, key: i32, who: &str) -> WindowId {
        let before = self.windows();
        let from = self.now();
        self.env.key(self.home, key);
        let made = self.after(from, &format!("{who} created "));
        assert!(made.ends_with(" root true"), "{made}");
        self.after(from, &format!("{who} resumed"));
        let new: Vec<WindowId> = self
            .windows()
            .into_iter()
            .filter(|w| !before.contains(w))
            .collect();
        assert_eq!(new.len(), 1, "{who}: {new:?} beside {before:?}");
        let wm = self.env.supervisor.windows();
        wm.first_frame(new[0], STEP).expect("its first frame");
        assert_eq!(
            wm.windows_of_process(APP, self.pid).len(),
            before.len() + 1,
            "in the same process"
        );
        self.env.focus(new[0]);
        self.after(from, &format!("{who} focus true"));
        new[0]
    }

    fn hwnd(&self, window: WindowId) -> HWND {
        let wm = self.env.supervisor.windows();
        HWND(wm.native_window(window).expect("a native window") as *mut _)
    }

    fn title(&self, window: WindowId) -> String {
        let mut text = [0u16; 256];
        // SAFETY: reads a window's title into a buffer of this frame.
        let n = unsafe { GetWindowTextW(self.hwnd(window), &mut text) };
        String::from_utf16_lossy(&text[..n as usize])
    }

    fn wait_title(&self, window: WindowId, want: &str) {
        let end = Instant::now() + STEP;
        while self.title(window) != want {
            assert!(
                Instant::now() < end,
                "the title is `{}`, not `{want}`",
                self.title(window)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The window's own icon (`WM_GETICON`), 0 without one.
    fn icon(&self, window: WindowId) -> usize {
        let mut icon = 0;
        // SAFETY: a query of a window, with an out value of this frame.
        unsafe {
            SendMessageTimeoutW(
                self.hwnd(window),
                WM_GETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                5000,
                Some(&mut icon),
            );
        }
        icon
    }

    fn minimize(&self, window: WindowId) {
        // SAFETY: shows a window by handle; a stale handle only fails.
        let _ = unsafe { ShowWindowAsync(self.hwnd(window), SW_SHOWMINNOACTIVE) };
        self.minimized(window, true);
    }

    fn minimized(&self, window: WindowId, want: bool) {
        let end = Instant::now() + STEP;
        while win::is_minimized(Hwnd(self.hwnd(window).0 as isize)) != want {
            assert!(Instant::now() < end, "minimized is not {want}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The user's click on the window's close button.
    fn click_close(&self, window: WindowId) {
        win::post(
            Hwnd(self.hwnd(window).0 as isize),
            0x0010, /* WM_CLOSE */
        );
    }

    fn closes(&self, window: WindowId, limit: Duration) {
        assert!(
            self.env.supervisor.windows().wait_closed(window, limit),
            "the window stays"
        );
    }

    fn lives(&self) {
        assert_eq!(self.env.supervisor.host_pid(APP), Some(self.pid));
    }
}

/// Two documents side by side: each window has its own title, icon, focus,
/// input and back stack, and closing one leaves the others.
#[test]
fn each_document_has_a_window() {
    let Some(t) = T::new("several-documents", false) else {
        return;
    };
    let own_icon = t.icon(t.home);
    let a = t.opens(keycode::A, "document a");
    let b = t.opens(keycode::B, "document b");
    assert_eq!(t.windows().len(), 3);
    t.wait_title(t.home, "Documents");
    t.wait_title(a, "Document a - Documents");
    t.wait_title(b, "Document b - Documents");
    let end = Instant::now() + STEP;
    while t.icon(a) == own_icon || t.icon(b) == own_icon {
        assert!(Instant::now() < end, "no icon of its own");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(t.icon(t.home), own_icon);

    // A key goes to the window it is pressed in, and to no other.
    for (window, who) in [(a, "document a"), (t.home, "home"), (b, "document b")] {
        t.env.focus(window);
        let from = t.now();
        t.ask(window, keycode::Q, &format!("{who} key KEYCODE_Q"));
        std::thread::sleep(Duration::from_millis(200));
        let keys: Vec<String> = t.env.reports().split_off(from);
        let heard = keys.iter().filter(|l| l.contains(" key ")).count();
        assert_eq!(heard, 1, "{keys:?}");
    }

    // A document's page is in its window; Back there leaves it alone.
    let from = t.now();
    t.env.key(b, keycode::P);
    t.after(from, "page focus true");
    assert_eq!(t.windows().len(), 3, "a page got a window of its own");
    let from = t.now();
    t.env.key(b, keycode::BACK);
    t.after(from, "page destroyed");
    t.after(from, "document b resumed");
    t.never(from, "document a");

    // The same document again: its own window comes back, no other opens.
    t.minimize(a);
    t.after(0, "document a stopped");
    let from = t.now();
    t.env.key(t.home, keycode::A);
    t.after(from, "document a again");
    t.minimized(a, false);
    t.after(from, "document a resumed");
    assert_eq!(t.windows().len(), 3);

    // The close button closes that one.
    let from = t.now();
    t.click_close(a);
    t.closes(a, STEP);
    t.after(from, "document a destroyed");
    t.never(from, "document b destroyed");
    assert_eq!(t.windows().len(), 2);
    t.lives();
    t.env.focus(b);
    t.ask(b, keycode::Q, "document b key KEYCODE_Q");

    // The home window closes, the document stays.
    let from = t.now();
    t.click_close(t.home);
    t.closes(t.home, STEP);
    t.after(from, "home destroyed");
    t.lives();
    t.env.focus(b);
    t.ask(b, keycode::Q, "document b key KEYCODE_Q");
    // And a document that finishes its task takes its window with it, the
    // last one of the app.
    t.last_key(b, keycode::C);
    t.closes(b, STEP);
    assert!(t.windows().is_empty());
}

/// Which starts make a window, and what the app does to its tasks.
#[test]
fn tasks_and_their_windows() {
    let Some(t) = T::new("several-tasks", false) else {
        return;
    };
    // In the task of who starts it: no window.
    let made = t.ask(t.home, keycode::P, "page created ");
    assert!(made.ends_with(" root false"), "{made}");
    assert_eq!(t.windows(), [t.home]);
    t.after(0, "page focus true");
    t.env.key(t.home, keycode::BACK);
    t.after(0, "page destroyed");
    t.never(0, "page has the focus too early");

    let a = t.opens(keycode::A, "document a");
    let b = t.opens(keycode::B, "document b");
    let tasks = |want: &str| {
        t.env.focus(t.home);
        let l = t.ask(t.home, keycode::L, "home tasks");
        let mut words: Vec<&str> = l.split(' ').skip(2).collect();
        words.sort_unstable();
        assert_eq!(words.join(" "), want);
    };
    tasks("a=1 b=1 home=1");

    // AppTask.moveToFront and finishAndRemoveTask reach the right window.
    t.minimize(a);
    t.env.key(t.home, keycode::F);
    t.minimized(a, false);
    let from = t.now();
    t.env.key(t.home, keycode::X);
    t.after(from, "document b destroyed");
    t.closes(b, CLOSE_LIMIT);
    tasks("a=1 home=1");

    // Another window of the same document, and an activity that is always a
    // new document.
    let again = t.opens(keycode::M, "document a");
    assert_ne!(again, a);
    let always = t.opens(keycode::D, "always");
    let always2 = t.opens(keycode::D, "always");
    assert_ne!(always, always2);

    // singleInstance: one, in its own window.
    let only = t.opens(keycode::O, "only");
    let count = t.windows().len();
    let from = t.now();
    t.env.key(t.home, keycode::O);
    t.after(from, "only again");
    t.never(from, "only created");
    assert_eq!(t.windows().len(), count);
    assert_ne!(only, always2);

    // Seven beside the first one: the eighth further task shares a window.
    let from = t.now();
    while t.windows().len() < 8 {
        t.opens(keycode::D, "always");
    }
    let shared = t.now();
    t.env.key(t.home, keycode::D);
    t.after(shared, "always resumed");
    assert_eq!(t.windows().len(), 8, "{:?}", &t.env.reports()[from..]);
    t.lives();
}

/// What the user types while another screen opens in the window is for that
/// one: neither for the one it replaces nor lost.
#[test]
fn keys_wait_for_the_screen_that_opens() {
    let Some(t) = T::new("several-keys", false) else {
        return;
    };
    let from = t.now();
    t.env.key(t.home, keycode::W);
    // The page takes a second to be created.
    t.after(from, "home paused");
    t.env.key(t.home, keycode::A);
    t.env.key(t.home, keycode::BACK);
    t.after(from, "page key KEYCODE_A");
    t.after(from, "page destroyed");
    t.after(from, "home resumed");
    t.never(from, "page has the focus too early");
    t.never(from, "home key KEYCODE_A");
    // The one that comes back has the focus and takes keys again.
    t.ask(t.home, keycode::L, "home tasks home=1");
    t.lives();
}

/// A notification of a document opens it in its window.
#[test]
fn a_notification_opens_the_window_of_its_document() {
    let Some(t) = T::new("several-notification", false) else {
        return;
    };
    let a = t.opens(keycode::A, "document a");
    t.env.focus(t.home);
    t.ask(t.home, keycode::N, "home notified");
    t.minimize(a);
    let from = t.now();
    let click = || {
        t.env
            .supervisor
            .click_notification(APP, 7, "doc", None)
            .expect("click")
    };
    click();
    t.after(from, "document a again");
    t.minimized(a, false);
    assert_eq!(t.windows().len(), 2);

    // Its window is gone: the click opens another.
    t.click_close(a);
    t.closes(a, STEP);
    let from = t.now();
    click();
    t.after(from, "document a resumed");
    assert_eq!(t.windows().len(), 2);
    t.lives();
}

/// The user chose one window: documents are tasks in it, as before.
#[test]
fn with_one_window_documents_share_it() {
    let Some(t) = T::new("several-off", true) else {
        return;
    };
    let from = t.now();
    t.env.key(t.home, keycode::A);
    let made = t.after(from, "document a created ");
    assert!(made.ends_with(" root true"), "{made}");
    t.after(from, "document a resumed");
    t.after(from, "home stopped");
    assert_eq!(t.windows(), [t.home]);
    t.wait_title(t.home, "Documents");
    t.env.focus(t.home);
    t.ask(t.home, keycode::Q, "document a key KEYCODE_Q");
    // Finishing it shows what was below.
    let from = t.now();
    t.env.key(t.home, keycode::C);
    t.after(from, "home resumed");
    t.after(from, "document a destroyed");
    assert_eq!(t.windows(), [t.home]);
    t.lives();
}

/// The end of the process closes all its windows; a document that does not
/// answer loses its window only.
#[test]
fn ends_of_the_process_and_of_a_window() {
    let Some(mut t) = T::new("several-ends", false) else {
        return;
    };
    // The main thread hangs while the user closes one of the windows: that
    // one closes after 3 s, and the process stays for the other.
    let a = t.opens(keycode::A, "document a");
    t.ask(a, keycode::H, "document a key KEYCODE_H");
    let start = Instant::now();
    t.click_close(a);
    t.closes(a, Duration::from_secs(10));
    assert!(start.elapsed() > Duration::from_secs(2), "it did not hang");
    t.lives();
    assert_eq!(t.windows(), [t.home]);

    // The process ends: no window of it stays, and the app opens again.
    t.env.kill(t.pid);
    t.closes(t.home, STEP);
    let (home, pid) = t.env.open(APP);
    (t.home, t.pid) = (home, pid);
    t.env.focus(home);
    let b = t.opens(keycode::B, "document b");
    let from = t.now();
    t.last_key(b, keycode::X);
    t.closes(b, STEP);
    t.closes(home, STEP);
    t.never(from, "home resumed");
}

/// The user closes a window before the document showed anything: the
/// document ends with it, and opens again in a new one.
#[test]
fn a_window_closed_before_its_first_frame() {
    let Some(t) = T::new("several-early", false) else {
        return;
    };
    let from = t.now();
    t.env.key(t.home, keycode::S);
    t.after(from, "document slow created ");
    let slow = *t.windows().iter().find(|w| **w != t.home).unwrap();
    let wm = t.env.supervisor.windows();
    assert!(wm.first_frame(slow, Duration::ZERO).is_none(), "too late");
    t.click_close(slow);
    t.closes(slow, STEP);
    t.after(from, "document slow destroyed");
    t.never(from, "document slow focus true");
    assert_eq!(t.windows(), [t.home]);
    t.lives();
    assert_ne!(t.opens(keycode::S, "document slow"), slow);
    t.lives();
}

/// The top-level windows of this process that show: sysd's splashes.
fn own_windows() -> Vec<isize> {
    unsafe extern "system" fn each(h: HWND, all: LPARAM) -> BOOL {
        let mut pid = 0;
        // SAFETY: `all` is the list below, which outlives the enumeration;
        // the queries take any handle.
        unsafe {
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == std::process::id() && IsWindowVisible(h).as_bool() {
                (*(all.0 as *mut Vec<isize>)).push(h.0 as isize);
            }
        }
        true.into()
    }
    let mut all: Vec<isize> = Vec::new();
    // SAFETY: `each` gets the list only during the call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut all as isize)) };
    all
}

/// The user closes the splash that stands in for a document's window: the
/// document ends too, and opens again in a new one.
#[test]
fn a_splash_that_is_closed_ends_its_document() {
    let Some(t) = T::new("several-splash", false) else {
        return;
    };
    let before = own_windows();
    let from = t.now();
    t.env.key(t.home, keycode::S);
    let splash = uia::until("the splash", || {
        own_windows().into_iter().find(|h| !before.contains(h))
    });
    t.after(from, "document slow created ");
    win::post(Hwnd(splash), 0x0010 /* WM_CLOSE */);
    t.after(from, "document slow destroyed");
    t.never(from, "document slow focus true");
    assert_eq!(t.windows(), [t.home]);
    t.lives();
    t.opens(keycode::S, "document slow");
    t.lives();
}

/// The user closes both windows of an app that hangs, the second while the
/// first still waits for the app: no process without a window stays.
#[test]
fn the_last_window_to_close_ends_a_process_that_hangs() {
    let Some(t) = T::new("several-last", false) else {
        return;
    };
    let a = t.opens(keycode::A, "document a");
    t.ask(a, keycode::H, "document a key KEYCODE_H");
    t.click_close(a);
    std::thread::sleep(Duration::from_millis(500));
    t.click_close(t.home);
    t.closes(a, Duration::from_secs(10));
    t.closes(t.home, Duration::from_secs(10));
    let end = Instant::now() + STEP;
    while t.env.supervisor.host_pid(APP).is_some() {
        assert!(Instant::now() < end, "the process stays without a window");
        std::thread::sleep(Duration::from_millis(50));
    }
    // And the app starts again.
    let (_, pid) = t.env.open(APP);
    assert_ne!(pid, t.pid);
}

/// The user closes a document, and then one that has not shown anything
/// yet, while the first still saves its work: that is saved.
#[test]
fn a_window_that_closes_has_time_to_save() {
    let Some(t) = T::new("several-save", false) else {
        return;
    };
    let a = t.opens(keycode::A, "document a");
    t.click_close(t.home);
    t.closes(t.home, STEP);
    t.env.focus(a);
    t.ask(a, keycode::U, "document a edited");
    let from = t.now();
    t.env.key(a, keycode::S);
    t.after(from, "document slow created ");
    let slow = *t.windows().iter().find(|w| **w != a).unwrap();
    let wm = t.env.supervisor.windows();
    t.click_close(a);
    // Its close is under way before the other's.
    uia::until("the first window hides", || {
        // SAFETY: a query of a window by handle.
        (!unsafe { IsWindowVisible(t.hwnd(a)) }.as_bool()).then_some(())
    });
    assert!(wm.first_frame(slow, Duration::ZERO).is_none(), "too late");
    t.click_close(slow);
    t.closes(slow, STEP);
    t.after(from, "document a saved");
    t.closes(a, STEP);
    t.never(from, "document slow focus true");

    // The app opens again, and has what was saved.
    let from = t.now();
    let (home, _) = t.env.open(APP);
    t.env.focus(home);
    t.after(from, "home focus true");
    assert_eq!(t.ask(home, keycode::G, "home saved "), "home saved [a]");
}

/// The user closes one window of a slow app, the other one ends by itself,
/// and the user starts the app before the first is gone: it opens.
#[test]
fn a_start_while_the_last_windows_close_opens_a_window() {
    let Some(t) = T::new("several-start", false) else {
        return;
    };
    let a = t.opens(keycode::A, "document a");
    t.ask(a, keycode::U, "document a edited");
    let b = t.opens(keycode::B, "document b");
    t.click_close(t.home);
    t.closes(t.home, STEP);
    t.env.focus(b);
    let from = t.now();
    t.last_key(b, keycode::Z);
    t.after(from, "document b ending");
    t.click_close(a);
    t.closes(b, STEP);
    let wm = t.env.supervisor.windows();
    assert!(wm.native_window(a).is_some(), "too late");
    let from = t.now();
    let (home, _) = t.env.open(APP);
    assert_ne!(home, a);
    t.after(from, "home resumed");
    t.env.focus(home);
    t.after(from, "home focus true");
    assert_eq!(t.windows(), [home]);
    assert_eq!(t.ask(home, keycode::G, "home saved "), "home saved [a]");
    // Nothing of the closing is left: the next start is a quick one.
    let start = Instant::now();
    t.env.supervisor.start(APP).expect("start");
    assert!(start.elapsed() < Duration::from_secs(2), "it waited");
    assert_eq!(t.windows(), [home]);
}

/// A screen reader gets of each window what is in it, and what happens in
/// one is told there only.
#[test]
fn a_screen_reader_reads_each_window_by_itself() {
    let Some(t) = T::new("several-reader", false) else {
        return;
    };
    let a = t.opens(keycode::A, "document a");
    t.ask(a, keycode::T, "document a field at ");
    let b = t.opens(keycode::B, "document b");
    t.ask(b, keycode::T, "document b field at ");
    let c = Client::new();
    let [wa, wb] = [a, b].map(|w| c.window(t.hwnd(w).0 as isize));
    let press_a = c.find(&wa, "Press a");
    c.find(&wb, "Press b");
    c.find(&wb, "Field b");
    assert!(c.try_find(&wa, "Press b").is_err(), "{}", c.dump(&wa));
    assert!(c.try_find(&wb, "Press a").is_err(), "{}", c.dump(&wb));

    // Pressed in the window that is not in front.
    let (heard_a, heard_b) = (c.listen(&wa), c.listen(&wb));
    let from = t.now();
    invoke(&press_a).expect("invoked");
    t.after(from, "document a pressed");
    heard_a.wait("name Pressed a");
    c.find(&wa, "Pressed a");
    std::thread::sleep(QUIET);
    let other = heard_b.all();
    assert!(!other.iter().any(|l| l.contains("Pressed")), "{other:?}");

    // One closes, the other is read and operated as before.
    t.click_close(a);
    t.closes(a, STEP);
    let from = t.now();
    invoke(&c.find(&wb, "Press b")).expect("invoked");
    t.after(from, "document b pressed");
    heard_b.wait("name Pressed b");
    c.stop_listening();
    t.lives();
}

/// Each window has a touch keyboard of its own: the one with the field asks,
/// and only the one it covers makes room. A click asks for it and is
/// refused, so none opens in front of the user.
#[test]
fn each_window_has_its_touch_keyboard() {
    let Some(t) = T::new("several-keyboard", false) else {
        return;
    };
    let fields = |key, who: &str| {
        let w = t.opens(key, who);
        let l = t.ask(w, keycode::T, &format!("{who} field at "));
        let n: Vec<f32> = l.split(' ').filter_map(|w| w.parse().ok()).collect();
        (w, Point::app(n[0], n[1]))
    };
    let a = fields(keycode::A, "document a");
    let b = fields(keycode::B, "document b");
    let wm = t.env.supervisor.windows();
    let answers = |from: usize| -> Vec<String> {
        let mut l = t.env.log_lines().split_off(from);
        l.retain(|l| l.contains("event=touch_keyboard "));
        l
    };
    // As Windows does it: one loses the focus, then the other gets it.
    let focus = |from: WindowId, to: WindowId, who: &str| {
        wm.drive(from, &Gesture::Focus(false)).unwrap();
        let at = t.now();
        t.env.focus(to);
        t.after(at, &format!("{who} focus true"));
    };
    wm.drive(a.0, &Gesture::Focus(false)).unwrap();
    for ((window, at), other, who) in [(a, b.0, "document a"), (b, a.0, "document b")] {
        focus(other, window, who);
        let from = t.env.log_lines().len();
        let click = Gesture::Click {
            at,
            secondary: false,
        };
        wm.drive(window, &click).unwrap();
        let mine = format!(" window={} ", window.0);
        uia::until("the window's answer", || {
            answers(from)
                .iter()
                .any(|l| l.contains(&mine))
                .then_some(())
        });
        std::thread::sleep(Duration::from_millis(300));
        let all = answers(from);
        assert!(all.iter().all(|l| l.contains("visible=false")), "{all:?}");
        assert!(all.iter().all(|l| l.contains(&mine)), "{all:?}");
    }

    // The window says that the keyboard covers it, as when the user opened
    // it there.
    let cover = |window, visible, bottom| {
        let m = FromApp::Keyboard {
            asked: 0,
            visible,
            bottom,
        };
        assert!(wm.app_message(window, m));
    };
    let from = t.now();
    cover(b.0, true, 100);
    t.after(from, "document b insets true 100");
    t.never(from, "document a insets true");
    // It closes with it, and the other one can have its own.
    let from = t.now();
    t.click_close(b.0);
    t.closes(b.0, STEP);
    t.env.focus(a.0);
    cover(a.0, true, 80);
    t.after(from, "document a insets true 80");
    cover(a.0, false, 0);
    t.after(from, "document a insets false 0");
    t.lives();
}

/// A WebView is in the window of the document that has it.
#[test]
fn a_web_view_is_in_its_document_s_window() {
    let Some(t) = T::new("several-web", false) else {
        return;
    };
    let views = |w: WindowId| {
        let mut n = 0;
        let mut last = None;
        let next = |last: Option<HWND>| {
            let (parent, class) = (Some(t.hwnd(w)), w!("Andruna.WebView"));
            // SAFETY: walks the child windows of a window; a stale one ends it.
            unsafe { FindWindowExW(parent, last, class, PCWSTR::null()) }
        };
        while let Ok(h) = next(last) {
            n += 1;
            last = Some(h);
        }
        n
    };
    let until = |w: WindowId, want: usize| {
        let end = Instant::now() + STEP;
        while views(w) != want {
            assert!(Instant::now() < end, "{} views, not {want}", views(w));
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let a = t.opens(keycode::A, "document a");
    let b = t.opens(keycode::B, "document b");
    let shown = Duration::from_secs(60);
    for (w, who) in [(a, "document a page shown"), (b, "document b page shown")] {
        let from = t.now();
        t.env.focus(w);
        t.env.key(w, keycode::W);
        t.env.wait_for(from, who, shown);
        until(w, 1);
    }
    assert_eq!((views(t.home), views(a), views(b)), (0, 1, 1));
    // Closing one leaves the other's view.
    t.click_close(a);
    t.closes(a, STEP);
    until(b, 1);
    t.lives();
}
