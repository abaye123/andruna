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

use windows::Win32::UI::Accessibility::*;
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
        // the page scrolls.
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
        r.does("scrolled", || {
            p.Scroll(ScrollAmount_NoAmount, ScrollAmount_LargeIncrement)
                .expect("scrolled")
        });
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

    // Counted before: the app can hear of it before the call returns.
    let from = r.env.reports().len();
    r.client.stop_listening();
    r.env.wait_for(
        from,
        "changed enabled false touch false services 0",
        Duration::from_secs(60),
    );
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
