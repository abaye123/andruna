//! Files and text dragged from Windows onto an app's window (ADR 0241),
//! with both owners of that window (ADR 0172): from the drop target sysd
//! puts over the window on, through the system server, to the app's views
//! and back.
//!
//! The drag is a data object of this process given to the drop target as
//! OLE gives it. That Windows brings a drag of another program to that
//! target is `tests/drag_cover.rs`; a drag by hand from the Explorer is
//! neither.
//!
//! `tests/drag-in-app/target.apk` takes drags in the upper half of its
//! window and refuses them in the lower; a dropped word makes it do
//! something. `other.apk` is for Android 6, before drags between apps, and
//! tries an address the first was given.
//!
//! Needs what `tests/window.rs` needs; missing pieces skip the test unless
//! `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use andruna_sysd::drag::win::{Target, target_for_test};
use andruna_sysd::drag::{HOLDER, Source};

#[allow(dead_code)]
#[path = "common/apps.rs"]
mod apps;
mod common;
#[path = "common/ole.rs"]
mod ole;

use apps::{Env, STEP};
use ole::{Data, Dragged};

const APP: &str = "org.andruna.dragin";
const OTHER: &str = "org.andruna.dragother";
const USER: Source = Source {
    app_container: false,
    integrity: 0x2000,
};

fn apk(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(r"..\..\tests\drag-in-app")
        .join(name)
}

/// The user's drags over one app's window.
struct Hand<'a> {
    env: &'a Env,
    package: &'static str,
    window: Target,
}

impl<'a> Hand<'a> {
    fn over(env: &'a Env, package: &'static str) -> Self {
        let window = env
            .supervisor
            .windows()
            .drop_targets()
            .into_iter()
            .find(|t| t.package == package)
            .expect("the app's window takes drags");
        assert_ne!(window.hwnd, 0);
        Self {
            env,
            package,
            window,
        }
    }

    /// The app's pixel at the thousandths of its content.
    fn at(&self, x: i32, y: i32) -> (i32, i32) {
        let [l, t, r, b] = self.window.content;
        (100 + (r - l) * x / 1000, 200 + (b - t) * y / 1000)
    }

    fn take_by(&self, data: Data, source: Source) -> Dragged {
        let target = target_for_test(
            self.env.supervisor.drags().clone(),
            self.package,
            (100, 200),
            self.window.scale,
            source,
        );
        Dragged::new(target, data)
    }

    fn take(&self, data: Data) -> Dragged {
        self.take_by(data, USER)
    }

    fn reports(&self) -> usize {
        self.env.reports().len()
    }

    /// The reports from `from` until one starts with `until`.
    fn heard(&self, from: usize, until: &str) -> Vec<String> {
        let (_, i) = self.env.wait_for(from, until, STEP);
        self.env.reports()[from..=i].to_vec()
    }

    /// Whether the drag shows as taken, once the app answered.
    fn taken(&self, d: &Dragged, at: (i32, i32), want: bool) {
        let end = Instant::now() + STEP;
        std::thread::sleep(Duration::from_millis(350));
        while d.over(at.0, at.1) != want {
            assert!(Instant::now() < end, "the drag never shows as taken={want}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Drags `data` to the place, drops it, and lets the drag end; what the
    /// app said until `until`.
    fn drop(&self, data: Data, at: (i32, i32), until: &str) -> Vec<String> {
        let from = self.reports();
        let d = self.take(data);
        assert!(d.enter(at.0, at.1));
        self.taken(&d, at, true);
        assert!(d.drop(at.0, at.1));
        self.env.supervisor.drags().end();
        self.heard(from, until)
    }

    fn word(&self, word: &str, until: &str) -> Vec<String> {
        self.drop(Data::text(word), self.at(500, 250), until)
    }
}

fn has(lines: &[String], line: &str) -> bool {
    lines.iter().any(|l| l == line)
}

#[track_caller]
fn assert_has(lines: &[String], want: &[&str]) {
    for w in want {
        assert!(has(lines, w), "no `{w}` in {lines:#?}");
    }
}

fn drags(owner: &str) {
    let Some(env) = Env::new(
        "dragin",
        owner,
        &[apk("target.apk"), apk("other.apk")],
        "drag-in: ",
    ) else {
        return;
    };
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("drag-in-files-{owner}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = |name: &str, text: &str| {
        let p = dir.join(name);
        std::fs::write(&p, text).unwrap();
        p.display().to_string()
    };
    let one = file("one.txt", "first");
    let two = file("\u{5e9}\u{5ea}\u{5d9}\u{5d9}\u{5dd}.png", "second");
    env.open(APP);
    env.wait_for(0, "main resumed", STEP);
    let hand = Hand::over(&env, APP);
    let upper = hand.at(500, 250);
    let lower = hand.at(500, 750);

    // Text. Before the drop the app sees the types only.
    let l = hand.word("hello", "main ended");
    assert_has(
        &l,
        &[
            "main started text/plain data=false",
            "refuser started text/plain data=false",
            "main entered",
            "main text hello html=null",
            "main ended true",
        ],
    );
    let at = l.iter().find(|l| l.starts_with("main at ")).unwrap();
    assert!(at.ends_with(" data=false"), "{at}");
    assert!(!has(&l, "refuser entered"), "{l:#?}");
    // The upper half's middle, in the view's own pixels.
    let [cl, ct, cr, cb] = hand.window.content;
    let px = |v: i32| (v as f32 / hand.window.scale) as i32;
    let dropped = l.iter().find(|l| l.starts_with("main drop ")).unwrap();
    let (x, y) = dropped
        .rsplit_once(" at ")
        .unwrap()
        .1
        .split_once(',')
        .unwrap();
    let (x, y): (i32, i32) = (x.parse().unwrap(), y.parse().unwrap());
    assert!((x - px((cr - cl) / 2)).abs() <= 2, "{dropped}");
    assert!((y - px((cb - ct) / 4)).abs() <= 2, "{dropped}");

    // The app does not use the drop.
    let l = hand.word("refuse", "main ended");
    assert_has(&l, &["main text refuse html=null", "main ended false"]);

    // One file: read only once the app asked, and never written.
    let l = hand.drop(Data::files(&[&one]), upper, "main ended");
    assert_has(
        &l,
        &[
            "main started text/plain data=false",
            "main before denied",
            "main permissions true",
            "main file text/plain \"first\"",
            "main write denied",
            "main persist denied",
            "main ended true",
        ],
    );
    assert!(l.iter().any(|l| l.starts_with("main drop items=1 ")));
    assert!(!l.iter().any(|l| l.contains("one.txt")), "{l:#?}");
    assert_eq!(std::fs::read_to_string(&one).unwrap(), "first");
    let address = l
        .iter()
        .find_map(|l| l.strip_prefix("main address "))
        .unwrap()
        .to_string();
    // The document is the system's: not the app's by itself, and not
    // another app's that learns the address.
    let documents = env.supervisor.documents();
    assert!(documents.open(HOLDER, &address, "r").is_ok());
    assert!(documents.open(APP, &address, "r").is_err());
    let l = hand.word("pass", "other ");
    assert_has(&l, &["other denied"]);
    // It lasts with the activity, until the app lets go.
    let l = hand.word("check", "main after");
    assert_has(&l, &["main after \"first\""]);
    let l = hand.word("release", "main after");
    assert_has(&l, &["main after denied"]);

    // Several files.
    let l = hand.drop(Data::files(&[&one, &two]), upper, "main ended");
    assert_has(
        &l,
        &[
            "main started text/plain,image/png data=false",
            "main file text/plain \"first\"",
            "main file image/png \"second\"",
            "main ended true",
        ],
    );
    assert!(l.iter().any(|l| l.starts_with("main drop items=2 ")));

    // A folder, alone or beside a file, and what a program without the
    // user's rights drags: the app hears nothing.
    let from = hand.reports();
    let folder = dir.join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    let folder = folder.display().to_string();
    for (data, source) in [
        (Data::files(&[&folder]), USER),
        (Data::files(&[&one, &folder]), USER),
        (
            Data::files(&[&one]),
            Source {
                app_container: true,
                integrity: 0x1000,
            },
        ),
    ] {
        let d = hand.take_by(data, source);
        assert!(!d.enter(upper.0, upper.1));
        assert!(!d.over(upper.0, upper.1));
        assert!(!d.drop(upper.0, upper.1));
        env.supervisor.drags().end();
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(env.reports()[from..], [] as [String; 0]);

    // Over the view that refuses, then the one that takes; it leaves, comes
    // back and is given up.
    let from = hand.reports();
    let d = hand.take(Data::files(&[&one]));
    d.enter(lower.0, lower.1);
    hand.taken(&d, lower, false);
    hand.taken(&d, upper, true);
    hand.taken(&d, lower, false);
    hand.taken(&d, upper, true);
    d.leave();
    hand.heard(from, "main exited");
    d.enter(upper.0, upper.1);
    d.leave();
    env.supervisor.drags().end();
    let l = hand.heard(from, "main ended");
    assert_has(&l, &["main ended false"]);
    let n = |what: &str| l.iter().filter(|l| l.starts_with(what)).count();
    assert_eq!(n("main started"), 1, "{l:#?}");
    assert_eq!(n("main entered"), 3, "{l:#?}");
    assert_eq!(n("main exited"), 3, "{l:#?}");
    assert_eq!(n("main drop"), 0, "{l:#?}");
    assert_eq!(n("refuser entered"), 0, "{l:#?}");

    // With a dialog open: the drag is the dialog's, also at its side.
    hand.word("dialog", "dialog shown");
    let from = hand.reports();
    let middle = hand.at(500, 500);
    let d = hand.take(Data::text("in the dialog"));
    d.enter(upper.0, hand.at(0, 5).1);
    hand.taken(&d, (upper.0, hand.at(0, 5).1), false);
    hand.taken(&d, middle, true);
    assert!(d.drop(middle.0, middle.1));
    env.supervisor.drags().end();
    let l = hand.heard(from, "dialog ended");
    assert_has(
        &l,
        &[
            "main started text/plain data=false",
            "dialog started text/plain data=false",
            "dialog text in the dialog html=null",
            "dialog ended true",
        ],
    );
    assert!(!has(&l, "main entered"), "{l:#?}");
    hand.drop(Data::text("close"), middle, "main alone");

    // Another activity of the app takes a drop; its access ends with it.
    hand.word("second", "second resumed");
    let l = hand.drop(Data::files(&[&two]), middle, "second ended");
    assert_has(
        &l,
        &["second file image/png \"second\"", "second ended true"],
    );
    let l = hand.drop(Data::text("finish"), middle, "second destroyed");
    let from = env.reports().len() - l.len();
    env.wait_for(from, "main resumed", STEP);
    let l = hand.word("check", "main after");
    assert_has(&l, &["main after denied"]);

    // An app for Android 6 gets no drags of others.
    env.open(OTHER);
    let from = hand.reports();
    let other = Hand::over(&env, OTHER);
    let d = other.take(Data::text("hello"));
    d.enter(upper.0, upper.1);
    other.taken(&d, upper, false);
    d.leave();
    env.supervisor.drags().end();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(env.reports()[from..], [] as [String; 0]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn drags_onto_a_window_of_the_app() {
    drags("app");
}

#[test]
fn drags_onto_a_window_of_sysd() {
    drags("sysd");
}
