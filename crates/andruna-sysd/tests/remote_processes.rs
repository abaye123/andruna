//! Several processes of one app (ADR 0262, stage 3), through the production
//! path with real apps (`tests/remote-app`): `org.andruna.remote` has a
//! service, a receiver, a provider and a job in `:remote` and a service in
//! `org.andruna.common`; `org.andruna.remoteother` has a slow process
//! `:remote` and a process with that same global name.
//!
//! Every report an app makes starts with its process's name, so a failure
//! shows which one said what; it prints the processes sysd knows too.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

#![cfg(windows)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_compositor::compositor::WindowId;
use andruna_sysd::process_limits::ProcessLimits;

#[allow(dead_code)]
#[path = "common/apps.rs"]
mod apps;
mod common;

use apps::{Env, STEP};

const APP: &str = "org.andruna.remote";
const REMOTE: &str = "org.andruna.remote:remote";
const COMMON: &str = "org.andruna.common";
const OTHER: &str = "org.andruna.remoteother";

struct T {
    env: Env,
    window: WindowId,
    main: u32,
}

impl T {
    /// The app opened, alone in its main process.
    fn new(test: &str) -> Option<T> {
        let apks = ["remote", "remote-other"]
            .map(|n| -> PathBuf { common::repo().join(format!(r"tests\remote-app\{n}.apk")) });
        let env = Env::new(test, "app", &apks, "remote: ")?;
        let (window, main) = env.open(APP);
        env.focus(window);
        env.wait_for(0, "main focus true", STEP);
        assert_eq!(names(&env, APP), [APP], "a process nobody asked for");
        Some(T { env, window, main })
    }

    fn now(&self) -> usize {
        self.env.reports().len()
    }

    /// Presses `key` and waits for a report that starts with `what`.
    fn ask(&self, key: i32, what: &str) -> String {
        let from = self.now();
        self.env.key(self.window, key);
        self.after(from, what)
    }

    fn after(&self, from: usize, what: &str) -> String {
        self.env.wait_for(from, what, STEP).0
    }

    /// The pid of the app's process `name`.
    fn pid(&self, name: &str) -> u32 {
        pid_of(&self.env, APP, name).unwrap_or_else(|| {
            panic!(
                "{name} does not run; {:?}",
                self.env.supervisor.process_ids(APP)
            )
        })
    }

    /// Waits until the app's processes are `want` (the main one first).
    fn until(&self, want: &[&str], limit: Duration) {
        until(&self.env, APP, want, limit);
    }

    /// The main process, its window and nothing of a crash.
    fn main_lives(&self) {
        assert_eq!(self.env.supervisor.host_pid(APP), Some(self.main));
        assert_eq!(
            self.env.supervisor.windows().window_of(APP),
            Some(self.window)
        );
    }

    fn count(&self, what: &str) -> usize {
        self.env
            .reports()
            .iter()
            .filter(|l| l.starts_with(what))
            .count()
    }
}

fn names(env: &Env, package: &str) -> Vec<String> {
    let all = env.supervisor.process_ids(package);
    all.into_iter().map(|(n, _)| n).collect()
}

fn pid_of(env: &Env, package: &str, name: &str) -> Option<u32> {
    let all = env.supervisor.process_ids(package);
    all.into_iter().find(|(n, _)| n == name).map(|(_, p)| p)
}

fn until(env: &Env, package: &str, want: &[&str], limit: Duration) {
    let end = Instant::now() + limit;
    while names(env, package) != want {
        assert!(
            Instant::now() < end,
            "{package}: want {want:?}, there are {:?}; reports: {:#?}",
            env.supervisor.process_ids(package),
            env.reports()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The number after `word` in a report.
fn number(report: &str, word: &str) -> u32 {
    let mut words = report.split(' ').skip_while(|w| *w != word);
    words
        .nth(1)
        .and_then(|w| w.parse().ok())
        .unwrap_or_else(|| panic!("no number after `{word}` in `{report}`"))
}

/// Each kind of component runs in the process its manifest names, and every
/// place that names a process tells the truth.
#[test]
fn components_run_in_the_process_their_manifest_names() {
    let Some(t) = T::new("remote-components") else {
        return;
    };
    let main = t.after(0, "main starts in ");
    assert_eq!(number(&main, "in"), t.main);
    assert!(main.contains(&format!(" cmdline {APP} ")), "{main}");

    // A started service. It says of its process what the main one says of
    // its own, but for the name.
    t.ask(keycode::S, ":remote service start first");
    let remote = t.pid(REMOTE);
    assert_ne!(remote, t.main);
    let starts = t.after(0, ":remote starts in ");
    assert_eq!(number(&starts, "in"), remote);
    assert_eq!(number(&starts, "uid"), number(&main, "uid"));
    assert!(starts.contains(&format!(" cmdline {REMOTE} ")), "{starts}");
    let after = |s: &str, w: &str| s.split_once(w).map(|(_, r)| r.to_string());
    assert_eq!(
        after(&starts, " app "),
        after(&main, " app "),
        "app and data"
    );

    // The same process for all that is in it.
    t.ask(keycode::B, "main connected");
    assert_eq!(number(&t.ask(keycode::Q, "main who "), "who"), remote);
    assert_eq!(
        number(&t.ask(keycode::C, "main callback "), "callback"),
        t.main
    );
    let p = t.ask(keycode::P, "main provider in ");
    assert_eq!(p, format!("main provider in {remote} each in {}", t.main));
    assert_eq!(t.count("main provider created"), 0, "a second copy");
    assert_eq!(t.count(":remote provider created"), 1);
    t.ask(keycode::J, ":remote job 7");

    // The result of an ordered broadcast comes from there, to here.
    assert_eq!(number(&t.ask(keycode::O, "main result "), "result"), remote);

    // What the app sees of its processes.
    let l = t.ask(keycode::L, "main others");
    assert_eq!(l, format!("main others {REMOTE}={remote}={REMOTE}=true"));

    // Files the processes share.
    let from = t.now();
    t.env.key(t.window, keycode::F);
    let held = t.after(from, "main files ");
    assert!(held.starts_with("main files held "), "{held}");
    t.after(from, "main files free ");

    assert_eq!(t.count(":remote starts in "), 1, "one process for all");
    assert_eq!(names(&t.env, APP), [APP, REMOTE]);
    t.main_lives();
}

/// Starts at the same time make one process of each name; two packages with
/// the same process name have one each.
#[test]
fn starts_at_the_same_time_make_one_process() {
    let Some(t) = T::new("remote-together") else {
        return;
    };
    let (other, _) = t.env.open(OTHER);
    t.env.focus(other);
    let from = t.now();
    t.env.key(other, keycode::S);
    t.env.key(other, keycode::G);
    t.env.focus(t.window);
    t.env.key(t.window, keycode::G);
    for what in [
        ":remote service start together",
        ":remote event together",
        "main provider in ",
        "org.andruna.common global start together",
        "org.andruna.common global start again",
        "other common in org.andruna.common",
        "other service in org.andruna.remoteother:remote",
    ] {
        t.after(from, what);
    }
    assert_eq!(t.count(":remote starts in "), 1);
    assert_eq!(t.count("org.andruna.common starts in "), 1);
    assert_eq!(names(&t.env, APP), [APP, COMMON, REMOTE]);
    assert_eq!(
        names(&t.env, OTHER),
        [OTHER, COMMON, "org.andruna.remoteother:remote"]
    );
    let ours = t.pid(COMMON);
    assert_ne!(pid_of(&t.env, OTHER, COMMON), Some(ours));

    // Stopping one app leaves the other as it is.
    t.env.supervisor.stop(OTHER).expect("stop");
    until(&t.env, OTHER, &[], STEP);
    assert_eq!(names(&t.env, APP), [APP, COMMON, REMOTE]);
    assert_eq!(t.pid(COMMON), ours);
    t.main_lives();
}

/// The end of a process beside the main one: in the middle of a call, by a
/// signal of its sibling, by a crash.
#[test]
fn the_end_of_a_sibling_leaves_the_main_process() {
    let Some(t) = T::new("remote-ends") else {
        return;
    };
    t.ask(keycode::S, ":remote service start first");
    t.ask(keycode::B, "main connected");
    let first = t.pid(REMOTE);

    // In the middle of a call: the caller hears of it, then the binding,
    // and the sticky service comes back in a new process.
    let from = t.now();
    t.env.key(t.window, keycode::D);
    t.after(from, "main call failed DeadObjectException");
    t.after(from, "main binder died");
    t.after(from, "main disconnected");
    t.after(from, ":remote service start none");
    t.after(from, "main connected");
    let second = t.pid(REMOTE);
    assert_ne!(second, first);
    assert_eq!(number(&t.ask(keycode::Q, "main who "), "who"), second);
    t.main_lives();

    // Process.killProcess of a sibling.
    let from = t.now();
    t.env.key(t.window, keycode::K);
    t.after(from, &format!("main kills {second}"));
    t.after(from, "main disconnected");
    let r = t.env.supervisor.wait_exit(APP, second, STEP);
    let r = r.expect("the sibling's end");
    assert_eq!(r.key.process, REMOTE);
    assert!(r.crash.is_none(), "{r:?}");
    t.after(from, "main connected");
    t.main_lives();

    // A crash is recorded with the process's own name, without a dialog.
    let third = t.pid(REMOTE);
    let from = t.now();
    t.env.key(t.window, keycode::X);
    t.after(from, "main disconnected");
    let r = t.env.supervisor.wait_exit(APP, third, STEP);
    let r = r.expect("the crash");
    assert_eq!(r.key.process, REMOTE);
    assert!(r.crash.is_some(), "{r:?}");
    assert!(
        t.env
            .log_lines()
            .iter()
            .any(|l| l.contains("event=app_crashed")
                && l.contains(&format!("pid={third}"))
                && l.contains(REMOTE)),
        "the crash is not in the log as {REMOTE}'s"
    );
    t.main_lives();
}

/// The main process ends and the service in the other one goes on; a stop
/// ends every process, and none comes back.
#[test]
fn a_stop_reaches_every_process() {
    let Some(t) = T::new("remote-stop") else {
        return;
    };
    let s = t.env.supervisor.clone();
    t.ask(keycode::S, ":remote service start first");
    let remote = t.pid(REMOTE);
    t.env.kill(t.main);
    t.until(&[REMOTE], STEP);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(t.pid(REMOTE), remote, "the service's process ended too");

    // The app opens again beside it.
    let (window, main) = t.env.open(APP);
    assert_ne!(main, t.main);
    assert_eq!(t.pid(REMOTE), remote);
    t.env.focus(window);
    let from = t.now();
    s.stop(APP).expect("stop");
    assert!(names(&t.env, APP).is_empty(), "{:?}", s.process_ids(APP));
    std::thread::sleep(Duration::from_secs(3));
    assert!(names(&t.env, APP).is_empty(), "{:?}", s.process_ids(APP));
    let after: Vec<String> = t.env.reports().split_off(from);
    assert!(!after.iter().any(|l| l.contains("starts in")), "{after:?}");

    // A stop while a process is starting: it comes to nothing.
    let (other, _) = t.env.open(OTHER);
    t.env.focus(other);
    let from = t.now();
    t.env.key(other, keycode::S);
    t.after(from, "other slow start in");
    s.stop(OTHER).expect("stop");
    std::thread::sleep(Duration::from_secs(4));
    assert!(
        names(&t.env, OTHER).is_empty(),
        "{:?}",
        s.process_ids(OTHER)
    );
    assert_eq!(t.count("other service in "), 0);

    // And right after the request, with nothing of the process there yet.
    for round in 0..5 {
        let (other, _) = t.env.open(OTHER);
        t.env.focus(other);
        t.env.key(other, keycode::S);
        std::thread::sleep(Duration::from_millis(round * 40));
        s.stop(OTHER).expect("stop");
        std::thread::sleep(Duration::from_secs(1));
        let left = s.process_ids(OTHER);
        assert!(left.is_empty(), "round {round}: {left:?}");
    }
}

/// A process nobody needs ends, by the app's request and by the limits; the
/// main one and its window stay.
#[test]
fn unused_processes_end() {
    let Some(t) = T::new("remote-unused") else {
        return;
    };
    // A started service alone does not keep it from the app's request.
    t.ask(keycode::S, ":remote service start first");
    let first = t.pid(REMOTE);
    let from = t.now();
    t.env.key(t.window, keycode::E);
    let r = t.env.supervisor.wait_exit(APP, first, STEP);
    assert!(r.expect("its end").crash.is_none());
    t.after(from, ":remote service start none");
    t.main_lives();

    // With no room for cached processes, one ends once its service stops.
    t.env.supervisor.set_process_limits(ProcessLimits {
        cached: 0,
        ..ProcessLimits::DEFAULT
    });
    t.ask(keycode::B, "main connected");
    let from = t.now();
    t.env.key(t.window, keycode::Z);
    t.env.key(t.window, keycode::U);
    t.after(from, "main unbound");
    t.after(from, ":remote service destroyed");
    t.until(&[APP], STEP);
    t.main_lives();
}

/// Until each process has a profile of its own, a second process that makes
/// a WebView gets Android's exception.
#[test]
fn a_second_process_gets_androids_webview_exception() {
    let Some(t) = T::new("remote-webview") else {
        return;
    };
    t.ask(keycode::B, "main connected");
    let r = t.ask(keycode::W, "main web ");
    assert!(
        r.starts_with("main web Using WebView from more than one process at once"),
        "{r}"
    );
    t.main_lives();
}
