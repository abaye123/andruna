//! Windows' UI Automation reads and operates an Android app's window
//! (ADR 0269): the client of this test asks the app's real window, whose
//! provider in the app's process asks the app's views through the system
//! server, as for Narrator.
//!
//! `tests/screen-reader-app` shows views of every kind, draws a view with
//! virtual nodes (what toolkits that draw their own views have), and has
//! buttons that open a dialog, hang, lie and end the process.
//!
//! No screen reader is started and Windows is not told that one runs. What
//! Narrator makes of it needs a listener. Needs what `tests/window.rs`
//! needs; missing pieces skip the test unless
//! `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use andruna_ipc::accessibility::Request;
use andruna_ipc::broker::Secret;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, RECT};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::Threading::{
    GetThreadTimes, OpenThread, ResumeThread, SuspendThread, THREAD_QUERY_LIMITED_INFORMATION,
    THREAD_SUSPEND_RESUME,
};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos,
};
use windows::core::BSTR;

#[allow(dead_code)]
#[path = "common/apps.rs"]
mod apps;
mod common;
#[allow(dead_code)]
#[path = "common/uia.rs"]
mod uia;

use apps::{Env, STEP};
use uia::{Client, Element, has, invoke, kind, name, pattern, until};

const APP: &str = "org.andruna.screenreader";

fn apk() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\screen-reader-app\screen-reader.apk")
}

struct Reader {
    env: Env,
    client: Client,
    window: Element,
    pid: u32,
}

impl Reader {
    fn open(test: &str) -> Option<Reader> {
        let env = Env::new(test, "app", &[apk()], "a11y: ")?;
        let (window, pid) = env.open(APP);
        let hwnd = env
            .supervisor
            .windows()
            .native_window(window)
            .expect("the window's handle");
        let client = Client::new();
        let window = client.window(hwnd);
        Some(Reader {
            env,
            client,
            window,
            pid,
        })
    }

    /// Gives the window the height `dip`, where it is.
    fn set_height(&self, dip: i32) {
        // SAFETY: calls on the app's window by handle; `r` lives through its own.
        unsafe {
            let h = HWND(
                self.window
                    .CurrentNativeWindowHandle()
                    .expect("its handle")
                    .0,
            );
            let mut r = RECT::default();
            GetWindowRect(h, &mut r).expect("its place");
            let height = dip * GetDpiForWindow(h) as i32 / 96;
            let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(h, None, 0, 0, r.right - r.left, height, flags).expect("its size");
        }
    }

    /// How far the page is scrolled, once it stands still.
    fn scrolled(&self) -> i32 {
        let at = || {
            let reports = self.env.reports();
            let last = reports
                .iter()
                .rev()
                .find_map(|l| l.strip_prefix("scrolled "));
            last.map_or(0, |y| y.parse::<i32>().expect("a place"))
        };
        let mut last = at();
        until("the page standing still", || {
            std::thread::sleep(Duration::from_millis(500));
            let now = at();
            (std::mem::replace(&mut last, now) == now).then_some(now)
        })
    }

    fn find(&self, name: &str) -> Element {
        self.client.find(&self.window, name)
    }

    /// Does `f` and waits for the app's report of it.
    fn does(&self, what: &str, f: impl FnOnce()) {
        let from = self.env.reports().len();
        f();
        self.env.wait_for(from, what, STEP);
    }

    fn press(&self, button: &str, what: &str) {
        let b = self.find(button);
        self.does(what, || invoke(&b).expect("invoked"));
    }

    /// Waits until the app is told that nobody listens: 30 seconds after
    /// the last look, seen within 5 more. Another program of the PC that
    /// follows the focus looks too, each time the window gets the focus
    /// back, so the time counts from the last of these.
    fn hears_nobody(&self) {
        let start = Instant::now();
        let (mut last, mut seen) = (start, 0);
        loop {
            let reports = self.env.reports();
            let changed = reports.iter().rfind(|l| l.starts_with("changed"));
            if changed.is_some_and(|l| l == "changed enabled false touch false services 0") {
                return;
            }
            let lines = self.env.log_lines();
            let focused = lines
                .iter()
                .filter(|l| l.contains("event=task_window_state") && l.contains("state=focused"))
                .count();
            if focused != seen {
                (last, seen) = (Instant::now(), focused);
            }
            assert!(
                last.elapsed() < Duration::from_secs(60),
                "still on {:?} after the focus came last; reports: {reports:?}",
                last.elapsed()
            );
            assert!(
                start.elapsed() < Duration::from_secs(300),
                "the window never kept or lost the focus for long enough"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Holds the first thread of a process, on which the app's runtime starts:
/// the app does not attach while this lives, as on a slow PC, and its
/// window, which has threads of its own, is there.
struct Held(HANDLE);

impl Held {
    fn first_thread(pid: u32) -> Held {
        let mut first: Option<(u64, HANDLE)> = None;
        // SAFETY: the snapshot and the threads' handles are open while they
        // are used and closed once; the structures live through the calls.
        unsafe {
            let all = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).expect("the threads");
            let mut e = THREADENTRY32 {
                dwSize: size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut more = Thread32First(all, &mut e);
            while more.is_ok() {
                let access = THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION;
                if e.th32OwnerProcessID == pid
                    && let Ok(h) = OpenThread(access, false, e.th32ThreadID)
                {
                    let mut t = [FILETIME::default(); 4];
                    let [created, ended, kernel, user] = &mut t;
                    GetThreadTimes(h, created, ended, kernel, user).expect("its times");
                    let at = u64::from(t[0].dwHighDateTime) << 32 | u64::from(t[0].dwLowDateTime);
                    match first {
                        Some((f, _)) if f <= at => CloseHandle(h).unwrap(),
                        old => {
                            if let Some((_, h)) = old {
                                CloseHandle(h).unwrap();
                            }
                            first = Some((at, h));
                        }
                    }
                }
                more = Thread32Next(all, &mut e);
            }
            CloseHandle(all).unwrap();
            let (_, h) = first.expect("a thread");
            assert_ne!(SuspendThread(h), u32::MAX, "suspended");
            Held(h)
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: the handle is open and this suspended the thread once.
        unsafe {
            ResumeThread(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// The app started, with its window there and its process not attached.
fn open_before_attach(test: &str) -> Option<(Reader, Held)> {
    let env = Env::new(test, "app", &[apk()], "a11y: ")?;
    let (pid, _) = env.supervisor.start(APP).expect("start");
    let hwnd = until("the window", || {
        let windows = env.supervisor.windows();
        windows.native_window(windows.window_of(APP)?)
    });
    let held = Held::first_thread(pid);
    std::thread::sleep(Duration::from_millis(200));
    let attached = env
        .log_lines()
        .iter()
        .any(|l| l.contains("event=app_attached") && l.contains(APP));
    assert!(!attached, "the process attached before the test held it");
    let client = Client::new();
    let window = client.window(hwnd);
    let r = Reader {
        env,
        client,
        window,
        pid,
    };
    Some((r, held))
}

/// A client can look as soon as the window is there, long before the app's
/// runtime is: it is heard once the process attached.
#[test]
fn a_reader_that_came_before_the_app_attached() {
    let Some((r, held)) = open_before_attach("screen-reader-early") else {
        return;
    };
    let heard = r.client.listen(&r.window);
    let _ = r.client.below(&r.window);
    // Longer than a question waits for the process.
    std::thread::sleep(Duration::from_secs(3));
    drop(held);
    r.env
        .wait_for(0, "start enabled true", Duration::from_secs(60));
    r.press("Press", "pressed 1");
    heard.wait("name Pressed 1");
    invoke(&r.find("Announce")).expect("invoked");
    heard.wait("said Announced");
}

/// One that left again before the app attached is not taken to be there.
#[test]
fn a_reader_that_left_before_the_app_attached() {
    let Some((r, held)) = open_before_attach("screen-reader-left") else {
        return;
    };
    // As the window says it; it waits half a minute before it says off.
    for on in [true, false] {
        let request = Secret::new(Request::Listen { on }.encode());
        let windows = r.env.supervisor.windows();
        windows
            .accessibility()
            .request(APP.into(), r.pid, 1, request);
    }
    std::thread::sleep(Duration::from_secs(3));
    drop(held);
    r.env
        .wait_for(0, "start enabled false", Duration::from_secs(60));
    std::thread::sleep(Duration::from_secs(2));
    let reports = r.env.reports();
    assert!(
        !reports.iter().any(|l| l.starts_with("changed")),
        "{reports:?}"
    );
}

#[test]
fn a_reader_reads_and_operates_the_views() {
    let Some(r) = Reader::open("screen-reader") else {
        return;
    };
    // Nobody read yet: accessibility is off for the app, as without a
    // screen reader, and it answers truthfully once somebody reads.
    let reports = r.env.reports();
    assert!(
        reports.contains(&"start enabled false touch false services 0".to_string()),
        "{reports:?}"
    );
    let title = r.find("\u{5db}\u{5d5}\u{5ea}\u{5e8}\u{5ea} Title");
    r.env
        .wait_for(0, "changed enabled true touch false services 1", STEP);
    assert_eq!(kind(&title), UIA_TextControlTypeId);
    assert!(!has(&title, UIA_SelectionItemPatternId));
    // SAFETY: property reads and calls on live elements, here and below.
    unsafe {
        let level = title.GetCurrentPropertyValue(UIA_HeadingLevelPropertyId);
        assert_eq!(i32::try_from(&level.unwrap()), Ok(HeadingLevel1.0));
        let status = r.find("Nothing yet");
        let live = status.GetCurrentPropertyValue(UIA_LiveSettingPropertyId);
        assert_eq!(i32::try_from(&live.unwrap()), Ok(Polite.0));

        // Where it is: inside the window, and a point leads back to it.
        let button = r.find("Press");
        assert_eq!(kind(&button), UIA_ButtonControlTypeId);
        assert!(button.CurrentIsEnabled().unwrap().as_bool());
        let (b, w) = (
            button.CurrentBoundingRectangle().unwrap(),
            r.window.CurrentBoundingRectangle().unwrap(),
        );
        assert!(b.right > b.left && b.bottom > b.top, "{b:?}");
        assert!(
            b.left >= w.left && b.right <= w.right && b.top > w.top,
            "{b:?} in {w:?}"
        );

        // Up from it is the window, down from the window is it.
        let walker = r.client.automation.ControlViewWalker().unwrap();
        let mut at = button.clone();
        let mut steps = 0;
        while !r
            .client
            .automation
            .CompareElements(&at, &r.window)
            .unwrap()
            .as_bool()
        {
            at = walker.GetParentElement(&at).expect("the window is above");
            steps += 1;
            assert!(steps < 20);
        }
        // Layouts are not in the way of a reader.
        assert!(steps <= 3, "{steps} levels");
    }
    r.press("Press", "pressed 1");
    r.find("Pressed 1");
    r.press("Press", "pressed 2");

    // The focus.
    let edit = r.find("Your name");
    assert_eq!(kind(&edit), UIA_EditControlTypeId);
    r.does("name focused true", || {
        // SAFETY: a call on a live element.
        unsafe { edit.SetFocus() }.expect("focused")
    });

    // A view that draws its own.
    let part = r.find("Part 2");
    assert_eq!(kind(&part), UIA_ButtonControlTypeId);
    r.press("Part 2", "part 2");
}

#[test]
fn a_reader_sets_texts_and_values() {
    let Some(r) = Reader::open("screen-reader-values") else {
        return;
    };
    let edit = r.find("Your name");
    // SAFETY: property reads and calls on live elements.
    unsafe {
        let v: IUIAutomationValuePattern = pattern(&edit, UIA_ValuePatternId);
        assert_eq!(v.CurrentValue().unwrap(), "", "a hint is no value");
        r.does("text \u{5d3}\u{5e0}\u{5d4} Dana", || {
            v.SetValue(&BSTR::from("\u{5d3}\u{5e0}\u{5d4} Dana"))
                .expect("set")
        });
        until("the new value", || {
            (v.CurrentValue().ok()? == "\u{5d3}\u{5e0}\u{5d4} Dana").then_some(())
        });
        assert_eq!(name(&edit), "Your name", "still named by its hint");
        let t: IUIAutomationTextPattern = pattern(&edit, UIA_TextPatternId);
        let range = t.DocumentRange().unwrap();
        assert_eq!(range.GetText(-1).unwrap(), "\u{5d3}\u{5e0}\u{5d4} Dana");
        range.ExpandToEnclosingUnit(TextUnit_Word).unwrap();
        assert_eq!(range.Move(TextUnit_Word, 1).unwrap(), 1);
        assert_eq!(range.GetText(-1).unwrap(), "Dana");
        range.Select().expect("selected");
        until("the selection", || {
            let s = t.GetSelection().ok()?.GetElement(0).ok()?;
            (s.GetText(-1).ok()? == "Dana").then_some(())
        });

        // A field is named by the view that labels it.
        until("a field named by its label", || {
            r.client
                .below(&r.window)
                .ok()?
                .iter()
                .any(|e| kind(e) == UIA_EditControlTypeId && name(e) == "City")
                .then_some(())
        });

        // A password is told to nobody.
        let secret = r.find("Password");
        assert!(secret.CurrentIsPassword().unwrap().as_bool());
        assert!(!has(&secret, UIA_TextPatternId));
        let v: IUIAutomationValuePattern = pattern(&secret, UIA_ValuePatternId);
        assert_eq!(v.CurrentValue().unwrap_or_default(), "");
        for e in r.client.below(&r.window).unwrap() {
            assert!(!name(&e).contains("made-up"));
        }

        let agree = r.find("Agree");
        assert_eq!(kind(&agree), UIA_CheckBoxControlTypeId);
        let p: IUIAutomationTogglePattern = pattern(&agree, UIA_TogglePatternId);
        assert_eq!(p.CurrentToggleState().unwrap(), ToggleState_Off);
        r.does("agree true", || p.Toggle().expect("toggled"));
        until("the box checked", || {
            (p.CurrentToggleState().ok()? == ToggleState_On).then_some(())
        });

        let red: IUIAutomationSelectionItemPattern =
            pattern(&r.find("Red"), UIA_SelectionItemPatternId);
        let blue: IUIAutomationSelectionItemPattern =
            pattern(&r.find("Blue"), UIA_SelectionItemPatternId);
        r.does("Red true", || red.Select().expect("selected"));
        r.does("Blue true", || blue.Select().expect("selected"));
        until("only one selected", || {
            (blue.CurrentIsSelected().ok()?.as_bool() && !red.CurrentIsSelected().ok()?.as_bool())
                .then_some(())
        });

        let volume = r.find("Volume");
        assert_eq!(kind(&volume), UIA_SliderControlTypeId);
        let p: IUIAutomationRangeValuePattern = pattern(&volume, UIA_RangeValuePatternId);
        assert_eq!(
            (
                p.CurrentMinimum().unwrap(),
                p.CurrentMaximum().unwrap(),
                p.CurrentValue().unwrap()
            ),
            (0.0, 10.0, 3.0)
        );
        assert!(p.SetValue(11.0).is_err());
        r.does("volume 7", || p.SetValue(7.0).expect("set"));

        // Many views: they are there up to the limit of one parent, and
        // the page scrolls. In a low window, as on a small screen, the page
        // moved already to show the view that has the focus.
        r.set_height(600);
        r.press("Many", "many");
        r.find("Row 900");
        let at = Instant::now();
        let names: Vec<String> = r
            .client
            .below(&r.window)
            .unwrap()
            .iter()
            .map(name)
            .collect();
        eprintln!("{} elements read in {:?}", names.len(), at.elapsed());
        assert!(names.len() > 900);
        assert!(!names.iter().any(|n| n == "Row 1499"));
        let page = r
            .client
            .below(&r.window)
            .unwrap()
            .into_iter()
            .find(|e| has(e, UIA_ScrollPatternId))
            .expect("a view that scrolls");
        let p: IUIAutomationScrollPattern = pattern(&page, UIA_ScrollPatternId);
        assert!(p.CurrentVerticallyScrollable().unwrap().as_bool());
        let mut at = r.scrolled();
        assert!(at > 0, "the page did not move to the focused view");
        for (amount, way) in [
            (ScrollAmount_LargeIncrement, 1),
            (ScrollAmount_LargeIncrement, 1),
            (ScrollAmount_LargeDecrement, -1),
        ] {
            p.Scroll(ScrollAmount_NoAmount, amount).expect("scrolled");
            // By about a window.
            until("the page scrolled", || {
                ((r.scrolled() - at) * way > 200).then_some(())
            });
            at = r.scrolled();
        }
        assert!(
            p.Scroll(ScrollAmount_LargeIncrement, ScrollAmount_NoAmount)
                .is_err(),
            "it does not scroll sideways"
        );
    }
}

#[test]
fn a_dialog_covers_the_window_and_an_empty_one_is_empty() {
    let Some(r) = Reader::open("screen-reader-dialog") else {
        return;
    };
    invoke(&r.find("Dialog")).expect("invoked");
    let yes = r.find("YES");
    r.find("Really?");
    until("the window below is out of reach", || {
        r.client
            .try_find(&r.window, "Announce")
            .is_err()
            .then_some(())
    });
    let dialog = r.client.children(&r.window).unwrap().into_iter().any(|e| {
        // SAFETY: a property read of a live element.
        unsafe { e.GetCurrentPropertyValue(UIA_IsDialogPropertyId) }
            .is_ok_and(|v| bool::try_from(&v) == Ok(true))
    });
    assert!(dialog);
    r.does("yes", || invoke(&yes).expect("invoked"));
    r.find("Announce");
    r.press("Empty", "empty");
    until("nothing", || {
        let all = r.client.below(&r.window).ok()?;
        all.iter()
            .all(|e| kind(e) != UIA_EditControlTypeId && name(e) != "Press")
            .then_some(())
    });
}

/// An app that hangs keeps nobody waiting for long, one that lies does not
/// end the reading, and one that ends is gone.
#[test]
fn a_reader_survives_the_app() {
    let Some(r) = Reader::open("screen-reader-survives") else {
        return;
    };
    let hang = r.find("Hang");
    let press = r.find("Press");
    let from = r.env.reports().len();
    let at = Instant::now();
    // The click runs into the hang: it is said not to have answered.
    assert!(invoke(&hang).is_err());
    assert!(at.elapsed() < Duration::from_secs(4), "{:?}", at.elapsed());
    r.env.wait_for(from, "hangs", STEP);
    let at = Instant::now();
    for _ in 0..20 {
        let _ = name(&press);
        assert!(invoke(&press).is_err());
    }
    assert!(at.elapsed() < Duration::from_secs(4), "{:?}", at.elapsed());
    let (_, from) = r.env.wait_for(from, "goes on", STEP);
    until("it answers again", || invoke(&press).ok());
    r.env.wait_for(from, "pressed", STEP);

    // Found before: to look for what is after such a view is to walk it.
    let end = r.find("End");
    r.press("Lie", "lies");
    let at = Instant::now();
    let _ = r.client.below(&r.window);
    eprintln!("a tree without end: {:?}", at.elapsed());
    assert!(
        at.elapsed() < Duration::from_secs(120),
        "{:?}",
        at.elapsed()
    );
    r.press("Press", "pressed");

    let at = Instant::now();
    let _ = invoke(&end);
    let _ = r.client.below(&r.window);
    until("the process gone", || {
        (!r.env.supervisor.windows().windows_of(APP).iter().any(|w| {
            r.env
                .supervisor
                .windows()
                .windows_of_process(APP, r.pid)
                .contains(w)
        }))
        .then_some(())
    });
    assert!(r.client.below(&r.window).map_or(0, |v| v.len()) == 0);
    assert!(at.elapsed() < Duration::from_secs(30));
}

/// What happens in the app reaches a listener without its asking, and
/// after the last one left accessibility goes off again for the app.
#[test]
fn a_listener_hears_what_changes() {
    let Some(r) = Reader::open("screen-reader-events") else {
        return;
    };
    // One that only follows the focus of the desktop is no reader.
    r.client.follow_focus();
    std::thread::sleep(Duration::from_secs(1));
    let reports = r.env.reports();
    assert!(
        !reports.iter().any(|l| l.starts_with("changed")),
        "{reports:?}"
    );

    let heard = r.client.listen(&r.window);
    // Read once, as a screen reader does on arriving.
    r.client.below(&r.window).unwrap();
    r.press("Press", "pressed 1");
    heard.wait("name Pressed 1");
    heard.wait("live Pressed 1");
    invoke(&r.find("Announce")).expect("invoked");
    heard.wait("said Announced");

    let edit = r.find("Your name");
    let v: IUIAutomationValuePattern = pattern(&edit, UIA_ValuePatternId);
    r.does("text Dana", || {
        // SAFETY: a call on a live element, as those below.
        unsafe { v.SetValue(&BSTR::from("Dana")) }.unwrap()
    });
    heard.wait("value Your name = Dana");
    heard.wait("text Your name");
    let p: IUIAutomationTogglePattern = pattern(&r.find("Agree"), UIA_TogglePatternId);
    r.does("agree true", || {
        // SAFETY: as above.
        unsafe { p.Toggle() }.unwrap()
    });
    heard.wait("toggle Agree = 1");

    // A password is not told by its events either.
    let v: IUIAutomationValuePattern = pattern(&r.find("Password"), UIA_ValuePatternId);
    // SAFETY: as above.
    unsafe { v.SetValue(&BSTR::from("other-secret")) }.unwrap();
    heard.clear();
    r.press("Many", "many");
    heard.wait("structure");
    let all = heard.all();
    assert!(!all.iter().any(|s| s.contains("secret")), "{all:#?}");

    r.client.stop_listening();
    r.hears_nobody();
}

/// Views an app marks as sensitive, by themselves, by the view above or by
/// their filter for touches, are told in nodes and in events only while a
/// screen reader runs. Windows is not told that one does: sysd is.
#[test]
fn sensitive_views_are_for_a_screen_reader() {
    let Some(r) = Reader::open("screen-reader-sensitive") else {
        return;
    };
    let runs = Arc::new(AtomicBool::new(false));
    let check = runs.clone();
    let of_sysd = r.env.supervisor.windows().accessibility();
    of_sysd.set_check(move || check.load(Ordering::SeqCst));
    of_sysd.poll();
    let heard = r.client.listen(&r.window);
    r.find("Tell");
    for on in [false, true, false] {
        runs.store(on, Ordering::SeqCst);
        of_sysd.poll();
        for view in ["Marked", "Filtered"] {
            until("the views told as they should be", || {
                (r.client.try_find(&r.window, view).is_ok() == on).then_some(())
            });
        }
        heard.clear();
        invoke(&r.find("Tell")).expect("invoked");
        heard.wait("said From all");
        // They were announced before it, and events keep their order.
        let all = heard.all();
        for said in ["said From marked", "said From filtered"] {
            assert_eq!(all.iter().any(|s| s == said), on, "{said}: {all:#?}");
        }
    }
}

/// The screen of an activity opened above another one is no dialog, though
/// its window has a surface of its own.
#[test]
fn a_second_screen_is_no_dialog() {
    const WEB: &str = "org.andruna.webview";
    let page =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\webview-activity\webview.apk");
    let Some(env) = Env::new("screen-reader-second", "app", &[page], "webview: ") else {
        return;
    };
    let s = &env.supervisor;
    s.start_activity(WEB, "org.andruna.webview.OpenerActivity")
        .expect("start");
    let window = s.windows().window_of(WEB).expect("a task window");
    env.wait_for(0, "click-console press ready", Duration::from_secs(180));
    let client = Client::new();
    let element = client.window(s.windows().native_window(window).expect("the handle"));
    // The app's windows are told once its views are asked for.
    client.find(&element, "X");
    std::thread::sleep(Duration::from_secs(2));
    let dialogs = client.children(&element).unwrap().into_iter().filter(|e| {
        // SAFETY: a property read of a live element.
        unsafe { e.GetCurrentPropertyValue(UIA_IsDialogPropertyId) }
            .is_ok_and(|v| bool::try_from(&v) == Ok(true))
    });
    assert_eq!(dialogs.count(), 0);
}

/// A small screen that lets touches through does not hide the one below.
#[test]
fn a_small_screen_leaves_the_one_below_to_the_reader() {
    const TASKS: &str = "org.andruna.tasks";
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\tasks-app\tasks.apk");
    let Some(env) = Env::new("screen-reader-small", "app", &[apk], "tasks: ") else {
        return;
    };
    let s = &env.supervisor;
    s.start_activity(TASKS, "org.andruna.tasks.HomeActivity")
        .expect("start");
    let window = s.windows().window_of(TASKS).expect("a task window");
    env.wait_for(0, "home#1 focus true", Duration::from_secs(180));
    env.focus(window);
    env.key(window, andruna_compositor::android::keycode::NUM_5);
    env.wait_for(0, "float#2 resume", STEP);
    let client = Client::new();
    let element = client.window(s.windows().native_window(window).expect("the handle"));
    client.find(&element, "float#2");
    client.find(&element, "home#1");
}

/// A web page is read by its engine's own provider, below the window: the
/// WebView needs no bridge.
#[test]
fn a_reader_reads_a_page_in_a_webview() {
    const WEB: &str = "org.andruna.webview";
    let page =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\webview-activity\webview.apk");
    let Some(env) = Env::new("screen-reader-web", "app", &[page], "webview: ") else {
        return;
    };
    let s = &env.supervisor;
    s.start_activity(WEB, "org.andruna.webview.ClickActivity")
        .expect("start");
    let window = s.windows().window_of(WEB).expect("a task window");
    env.wait_for(0, "click-console press ready", Duration::from_secs(180));
    let client = Client::new();
    let element = client.window(s.windows().native_window(window).expect("the handle"));
    let button = client.find(&element, "X");
    assert_eq!(kind(&button), UIA_ButtonControlTypeId);
    let from = env.reports().len();
    // The engine takes no input for a page it has not painted yet: a press
    // of the first second can be lost there, a later one is not.
    until("a press on the page", || {
        invoke(&button).expect("invoked");
        std::thread::sleep(Duration::from_millis(500));
        env.reports()[from..]
            .iter()
            .any(|l| l.starts_with("click-console press click"))
            .then_some(())
    });
}
