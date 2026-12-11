//! Saved passwords through the real guest (ADR 0208). org.andruna.signin
//! (tests/sign-in-app) has a sign-in form: what the user signs in with is
//! offered for saving when the form ends, also after the app's process is
//! gone; the next start gets the list under its field, and the choice fills
//! the user name and the password and no one-time code or card field. A
//! changed password updates the saved one, an unchanged one asks nothing,
//! the fields an app excludes are neither offered nor saved, and "never for
//! this app" holds. Another app with the same form, and the same package
//! signed by someone else, are offered nothing; the app itself is again
//! when it comes back. No password is in any file of the data root, and a
//! damaged store is moved aside.
//!
//! The dialogs are answered here as the manager does. The list is only over
//! the window in front, so the test takes the foreground: it runs with
//! `ANDRUNA_TEST_DESKTOP_INPUT=1` (CI) and is skipped without it, as it is
//! on a PC where Windows Hello would ask.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::sys::win;
use andruna_ipc::{DialogBody, PasswordApp, PasswordsRequest, PasswordsResponse, choice};
use andruna_sysd::Supervisor;

mod common;
use common::app_world::World;
use common::keyboard::Keyboard;

const PACKAGE: &str = "org.andruna.signin";
const OTHER: &str = "org.andruna.signin.other";
const WAIT: Duration = Duration::from_secs(150);

/// What every password of the app starts with, and its user `n`; made up.
const PASSWORD: &str = "made-up-secret-";

fn user(n: u32) -> String {
    format!("{n}.made.up.user@example.org")
}

struct Run<'a> {
    world: &'a World,
    sup: Arc<Supervisor>,
}

impl Run<'_> {
    /// Waits until `package` said a line starting with `want`; the line.
    fn said(&self, package: &str, from: usize, want: &str) -> String {
        let t = Instant::now();
        loop {
            let got = self.world.reports(package, "signin");
            if let Some(l) = got.iter().skip(from).find(|l| l.starts_with(want)) {
                return l.clone();
            }
            assert!(t.elapsed() < WAIT, "not said: {want:?}; said {got:#?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Starts the app for its step `n` with its window in front; the lines
    /// it had said before.
    fn step(&self, package: &str, n: u32) -> usize {
        let t = Instant::now();
        while self.sup.host_pid(package).is_some() {
            assert!(t.elapsed() < WAIT, "{package} did not end");
            std::thread::sleep(Duration::from_millis(50));
        }
        let from = self.world.reports(package, "signin").len();
        self.sup.start(package).expect("start");
        let line = self.said(package, from, &format!("start {n} "));
        eprintln!("{package}: {line}");
        assert!(
            line.ends_with("enabled=true supported=true own=false"),
            "{line}"
        );
        let window = loop {
            if let Some(w) = self.sup.windows().window_of(package) {
                break w;
            }
            assert!(t.elapsed() < WAIT, "{package} has no window");
            std::thread::sleep(Duration::from_millis(20));
        };
        Keyboard::new(&self.sup, window).focus();
        self.said(package, from, &format!("focused {n}"));
        from
    }

    /// The next dialog within `wait`, as the manager gets it.
    fn dialog(&self, wait: Duration) -> Option<(String, u64, DialogBody)> {
        let me = std::process::id();
        let t = Instant::now();
        while t.elapsed() < wait {
            if let (_, Some(c)) = self.sup.dialogs().wait(me, Duration::from_millis(200)) {
                self.sup.dialogs().shown(me, c.id).unwrap();
                return Some((c.package.clone(), c.id, c.body.clone()));
            }
        }
        None
    }

    fn finish(&self, id: u64, with: u16) {
        // A list that was withdrawn meanwhile has no answer.
        let _ = self.sup.dialogs().finish(std::process::id(), id, with);
    }

    /// The list under the field of `package`, which must be in its window.
    fn offer(&self, package: &str) -> (u64, Vec<String>) {
        let (p, id, body) = self.dialog(WAIT).expect("no list");
        assert_eq!(p, package);
        let DialogBody::SignInOffer(o) = body else {
            panic!("not the list: {body:?}");
        };
        assert!(!format!("{o:?}").contains("example.org"));
        let w = self.sup.windows();
        let h = win::Hwnd(w.native_window(w.window_of(package).unwrap()).unwrap());
        let ((x, y), size) = (win::client_origin(h), win::client_size(h));
        eprintln!(
            "the list: {} x {} at {}, {}; the window: {} x {} at {x}, {y}",
            o.width, o.height, o.left, o.top, size.width, size.height
        );
        assert!(o.width > 0 && o.height > 0);
        assert!(o.left >= x && o.top > y);
        assert!(o.left + o.width as i32 <= x + size.width);
        assert!(o.top + o.height as i32 <= y + size.height);
        // As wait_dialog does for the manager, whose list Windows keeps
        // above the app's window only with this right.
        w.take_foreground();
        assert!(
            andruna_compositor::sys::shell::allow_foreground(std::process::id()),
            "the app did not pass on the right to the foreground"
        );
        (id, o.users.clone())
    }

    /// The question to save of `package`. Lists that come before it are
    /// closed, or fail the test when there must be `none`.
    fn question(&self, package: &str, none: bool) -> (u64, String, bool) {
        loop {
            let (p, id, body) = self.dialog(WAIT).expect("no question to save");
            assert_eq!(p, package);
            match body {
                DialogBody::SavePassword(s) => return (id, s.user.clone(), s.update),
                DialogBody::SignInOffer(_) => {
                    assert!(!none, "{package} was offered a sign-in");
                    self.finish(id, choice::DISMISSED);
                }
                other => panic!("{other:?}"),
            }
        }
    }

    /// No question to save comes within a few seconds after step `n`.
    fn no_question(&self, package: &str, from: usize, n: u32, offers: bool) {
        self.said(package, from, &format!("done {n}"));
        while let Some((_, id, body)) = self.dialog(Duration::from_secs(6)) {
            assert!(
                offers && matches!(body, DialogBody::SignInOffer(_)),
                "{body:?}"
            );
            self.finish(id, choice::DISMISSED);
        }
    }

    fn list(&self) -> (Vec<(String, String, PasswordApp)>, Vec<String>) {
        let r = self.sup.passwords().manage(
            Some(std::process::id()),
            PasswordsRequest::List {
                locale: "en".into(),
            },
            &|p, _| (p.to_string(), String::new()),
        );
        let Ok(PasswordsResponse::List {
            enabled,
            entries,
            never,
            ..
        }) = r
        else {
            panic!("no list");
        };
        assert!(enabled);
        (
            entries
                .into_iter()
                .map(|e| {
                    let user = String::from_utf8(e.user.expose().to_vec()).unwrap();
                    (e.owner.package, user, e.owner.app)
                })
                .collect(),
            never.into_iter().map(|o| o.package).collect(),
        )
    }

    /// The answer to a question is kept by another thread.
    fn eventually(&self, what: &str, f: impl Fn(&Self) -> bool) {
        let t = Instant::now();
        while !f(self) {
            assert!(t.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Every file below `dir`.
fn files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        match e.file_type() {
            Ok(t) if t.is_dir() => files(&e.path(), out),
            Ok(t) if t.is_file() => out.push(e.path()),
            _ => {}
        }
    }
}

/// No file has a password in it, and no log a user name.
fn nothing_leaked(root: &Path) {
    let has = |data: &[u8], s: &str| {
        let wide: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
        data.windows(s.len()).any(|w| w == s.as_bytes())
            || data.windows(wide.len()).any(|w| w == wide)
    };
    let mut all = Vec::new();
    files(root, &mut all);
    let (mut read, mut logs) = (0, 0);
    for f in &all {
        let Ok(data) = std::fs::read(f) else {
            eprintln!("not read: {}", f.display());
            continue;
        };
        read += 1;
        assert!(!has(&data, PASSWORD), "a password in {}", f.display());
        if f.extension().is_some_and(|e| e == "log" || e == "txt") {
            logs += 1;
            assert!(
                !has(&data, "made.up.user@"),
                "a user name in {}",
                f.display()
            );
        }
    }
    eprintln!("{read} of {} files read, {logs} logs", all.len());
    assert!(logs > 0);
}

#[test]
fn a_sign_in_is_saved_and_filled_for_its_app_only() {
    if std::env::var("ANDRUNA_TEST_DESKTOP_INPUT").as_deref() != Ok("1") {
        eprintln!("skipped: ANDRUNA_TEST_DESKTOP_INPUT=1 is not set (it takes the foreground)");
        return;
    }
    let Some(world) = World::new("passwords") else {
        return;
    };
    assert_eq!(world.install("sign-in-app/signin.apk"), PACKAGE);
    assert_eq!(world.install("sign-in-app/other.apk"), OTHER);
    let run = Run {
        world: &world,
        sup: world.supervisor(),
    };
    if !run.sup.hello().not_set_up() {
        eprintln!("skipped: Windows Hello is set up here and would ask the user");
        return;
    }

    // 1: nothing is saved yet; the user signs in, and saves it.
    let from = run.step(PACKAGE, 1);
    let (id, name, update) = run.question(PACKAGE, true);
    assert_eq!((name, update), (user(1), false));
    assert_eq!(
        run.said(PACKAGE, from, "fields 1 "),
        "fields 1 user=false password=empty code=0 card=0"
    );
    run.said(PACKAGE, from, "done 1");
    assert!(run.list().0.is_empty(), "kept before the answer");
    run.finish(id, choice::PASSWORD_SAVE);
    run.eventually("it was not saved", |r| {
        r.list().0 == [(PACKAGE.into(), user(1), PasswordApp::Installed)]
    });

    // 2: the list, the fill, and a new password.
    let from = run.step(PACKAGE, 2);
    let (id, users) = run.offer(PACKAGE);
    assert_eq!(users, [user(1)]);
    run.finish(id, 1);
    assert_eq!(
        run.said(PACKAGE, from, "fields 2 "),
        "fields 2 user=true password=1 code=0 card=0"
    );
    let (id, name, update) = run.question(PACKAGE, false);
    assert_eq!((name, update), (user(1), true));
    run.finish(id, choice::PASSWORD_SAVE);

    // 3: the new password; what was filled is not asked about.
    let from = run.step(PACKAGE, 3);
    let (id, _) = run.offer(PACKAGE);
    run.finish(id, 1);
    assert_eq!(
        run.said(PACKAGE, from, "fields 3 "),
        "fields 3 user=true password=2 code=0 card=0"
    );
    run.no_question(PACKAGE, from, 3, false);
    assert_eq!(run.list().0.len(), 1);

    // 4: the app excludes its fields.
    let from = run.step(PACKAGE, 4);
    run.no_question(PACKAGE, from, 4, false);
    assert_eq!(
        run.said(PACKAGE, from, "fields 4 "),
        "fields 4 user=false password=empty code=0 card=0"
    );

    // 5 and 6: never for this app.
    run.step(PACKAGE, 5);
    let (id, name, update) = run.question(PACKAGE, false);
    assert_eq!((name, update), (user(4), false));
    run.finish(id, choice::PASSWORD_NEVER);
    run.eventually("never was not kept", |r| r.list().1 == [PACKAGE]);
    let from = run.step(PACKAGE, 6);
    run.no_question(PACKAGE, from, 6, true);
    assert_eq!(run.list().0.len(), 1);

    // Another app is offered nothing, and "not now" keeps nothing.
    let from = run.step(OTHER, 1);
    let (id, _, update) = run.question(OTHER, true);
    assert!(!update);
    run.finish(id, choice::DISMISSED);
    assert_eq!(
        run.said(OTHER, from, "fields 1 "),
        "fields 1 user=false password=empty code=0 card=0"
    );
    run.sup.shutdown();
    drop(run);

    // The same package, signed by someone else: nothing, and its page says so.
    world.store.uninstall(PACKAGE, false).expect("uninstall");
    assert_eq!(world.install("sign-in-app/resigned.apk"), PACKAGE);
    let run = Run {
        world: &world,
        sup: world.supervisor(),
    };
    assert_eq!(
        run.list().0,
        [(PACKAGE.into(), user(1), PasswordApp::OtherSigner)]
    );
    let from = run.step(PACKAGE, 1);
    let (id, _, update) = run.question(PACKAGE, true);
    assert!(!update);
    run.finish(id, choice::DISMISSED);
    assert_eq!(
        run.said(PACKAGE, from, "fields 1 "),
        "fields 1 user=false password=empty code=0 card=0"
    );
    run.sup.shutdown();
    drop(run);

    // The app itself again: its sign-in is there.
    world.store.uninstall(PACKAGE, false).expect("uninstall");
    assert_eq!(world.install("sign-in-app/signin.apk"), PACKAGE);
    let run = Run {
        world: &world,
        sup: world.supervisor(),
    };
    let from = run.step(PACKAGE, 1);
    let (id, users) = run.offer(PACKAGE);
    assert_eq!(users, [user(1)]);
    run.finish(id, 1);
    assert_eq!(
        run.said(PACKAGE, from, "fields 1 "),
        "fields 1 user=true password=2 code=0 card=0"
    );
    run.said(PACKAGE, from, "done 1");
    run.sup.shutdown();
    drop(run);
    nothing_leaked(&world.root);

    // A damaged store: moved aside, and the feature goes on with an empty one.
    let system = world.root.join("system");
    let store = system.join("passwords.dat");
    let kept = std::fs::read(&store).expect("the store");
    std::fs::write(&store, &kept[..kept.len() / 2]).unwrap();
    let run = Run {
        world: &world,
        sup: world.supervisor(),
    };
    assert_eq!(run.list(), (vec![], vec![]));
    let aside = std::fs::read_dir(&system)
        .unwrap()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("passwords") && n != "passwords.dat"
        })
        .count();
    assert_eq!(aside, 1, "the damaged file was not kept aside");
    run.sup.shutdown();
    drop(run);

    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
