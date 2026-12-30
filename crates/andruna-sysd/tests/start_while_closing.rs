//! An app is opened while its last activity finishes: sysd still finds the
//! process with its window and brings that forward, and the window closes.
//! The start is not lost with it: the activity gets a new window, once.
//! ActionsActivity (tests/notification-app) reports `posted` and finishes.
//!
//! Needs what tests/notification.rs needs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_sysd::Supervisor;
use andruna_sysd::processes::Run;
use andruna_sysd::task_windows::WindowRun;

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.notify";
const ACTIVITY: &str = "org.andruna.notify.ActionsActivity";
/// Well below the 60 s after which the system server gives a lost start up.
const WAIT: Duration = Duration::from_secs(30);
const ROUNDS: usize = 80;
/// How much later each start comes after the activity finished.
const STEP: Duration = Duration::from_micros(250);

struct Test {
    world: World,
    supervisor: Arc<Supervisor>,
}

impl Test {
    fn log(&self) -> String {
        std::fs::read_to_string(self.world.root.join("sysd.log")).unwrap_or_default()
    }

    /// How often the activity was created.
    fn created(&self) -> usize {
        let r = self.world.reports(PACKAGE, "notify");
        r.iter().filter(|l| *l == "posted").count()
    }

    /// Waits until the log has `n` lines with `what`.
    fn until(&self, what: &str, n: usize) {
        let end = Instant::now() + WAIT;
        loop {
            let got = self.log().lines().filter(|l| l.contains(what)).count();
            if got >= n {
                return;
            }
            assert!(Instant::now() < end, "{got} of {n} x `{what}`");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn until_finished(&self, n: usize) {
        self.until("finished its last activity", n);
    }

    fn until_empty(&self, n: usize) {
        self.until("event=task_empty package=org.andruna.notify ", n);
    }
}

// One test: the log they read is one of the test process.
#[test]
fn starts_and_ends_of_windows_in_each_order() {
    let Some(world) = World::new("start-while-closing") else {
        return;
    };
    assert_eq!(
        world.install_notifying("notification-app/notify.apk"),
        PACKAGE
    );
    let supervisor = world.supervisor();
    let t = Test { world, supervisor };
    a_start_while_the_last_activity_finishes_opens_the_app_once(&t);
    a_start_that_waited_for_its_turn_comes_after_the_stop(&t);
    a_close_after_a_start_wins(&t);
    t.supervisor.shutdown();
    let root = t.world.root.clone();
    drop(t);
    let _ = std::fs::remove_dir_all(&root);
}

fn a_start_while_the_last_activity_finishes_opens_the_app_once(t: &Test) {
    let start = || t.supervisor.start_activity(PACKAGE, ACTIVITY);
    let (pid, _) = start().expect("start");
    t.until_empty(1);
    assert_eq!(t.created(), 1);

    // The race, as the user causes it: each start opens the activity once,
    // in the window that is still there or in a new one. The starts come
    // from the moment the activity finishes until its window closed.
    for round in 0..ROUNDS {
        start().expect("start");
        t.until_finished(round + 2);
        std::thread::sleep(STEP * round as u32);
    }
    let opened = ROUNDS + 1;
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(t.created(), opened);
    assert!(
        t.supervisor.runs_in_background(PACKAGE),
        "no window is left"
    );
    assert_eq!(t.supervisor.host_pid(PACKAGE), Some(pid));
    let log = t.log();
    // None of them was put into a window that went.
    let mut open = false;
    for l in log.lines() {
        if l.contains("event=task_window_opened package=org.andruna.notify ") {
            open = true;
        } else if l.contains("@andruna task-empty org.andruna.notify ") {
            open = false;
        } else if l.contains("): notify: posted\"") {
            assert!(open, "an activity without a window: {l}");
        }
    }
    let count = |what: &str| log.lines().filter(|l| l.contains(what)).count();
    println!(
        "start while closing: of {ROUNDS} starts {} found the window, {} of them too late",
        count("already_running=true"),
        count("source=pending_intent")
    );

    // The order that lost the start, for certain: the window is gone in the
    // system server when it hears that sysd brought it forward.
    let server = t.supervisor.system_server().expect("a system server");
    let told = || server.open_activity(PACKAGE, Some(ACTIVITY), t.supervisor.asked());
    told().expect("tell");
    t.until_finished(opened + 1);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(t.created(), opened + 1);
    // Two of them at once: the second start of a standard activity with the
    // task's own intent only shows the task, as on Android.
    told().expect("tell");
    told().expect("tell");
    t.until_finished(opened + 2);
    std::thread::sleep(Duration::from_secs(2));
    let created = opened + 2;
    assert_eq!(t.created(), created);

    // The user stopped the app after that start: it stays stopped.
    let before = t.supervisor.asked();
    t.supervisor.stop(PACKAGE).expect("stop");
    assert!(
        t.supervisor
            .wait_exit(PACKAGE, pid, Duration::from_secs(30))
            .is_some(),
        "the app did not end"
    );
    server
        .open_activity(PACKAGE, Some(ACTIVITY), before)
        .expect("tell");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(t.supervisor.host_pid(PACKAGE), None);
    // A start after the stop comes.
    told().expect("tell");
    t.until_finished(created + 1);
    assert_eq!(t.created(), created + 1);
    assert!(!t.log().contains("did not start"));
}

/// A start waits for sysd, the package is stopped, and another start, which
/// comes after the stop too, brings the app up first: both activities open.
fn a_start_that_waited_for_its_turn_comes_after_the_stop(t: &Test) {
    let before = t.created();
    // Which of the waiting starts is first is up to Windows: most rounds
    // have the one that counts behind another one.
    for round in 1..=6 {
        t.supervisor.begin_startup(WAIT);
        std::thread::scope(|s| {
            let start = |activity: &'static str| {
                let sup = &t.supervisor;
                s.spawn(move || sup.start_activity(PACKAGE, activity).expect("start"))
            };
            start(ACTIVITY);
            std::thread::sleep(Duration::from_millis(200));
            // The number of the stops goes on also when it runs no more.
            let _ = t.supervisor.stop(PACKAGE);
            for _ in 0..5 {
                start("org.andruna.notify.ThreadActivity");
            }
            std::thread::sleep(Duration::from_millis(200));
            t.supervisor.finish_startup(true);
        });
        let end = Instant::now() + WAIT;
        while t.created() < before + round {
            assert!(Instant::now() < end, "round {round}: the start was dropped");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The user opens the app again and closes its window, while the system
/// server is still busy with earlier starts: the app stays closed.
fn a_close_after_a_start_wins(t: &Test) {
    const APP: &str = "org.andruna.documents";
    const HOME: &str = "org.andruna.documents.HomeActivity";
    assert_eq!(
        t.world.install_notifying("documents-app/documents.apk"),
        APP
    );
    let created = || {
        let r = t.world.reports(APP, "documents");
        r.iter().filter(|l| l.starts_with("home created")).count()
    };
    let (pid, _) = t.supervisor.start(APP).expect("start");
    t.until("documents: home resumed", 1);
    let server = t.supervisor.system_server().expect("a system server");
    // Starts of the other app keep it busy.
    for i in 0..200 {
        let activity = ["ThreadActivity", "ActionsActivity"][i % 2];
        let activity = format!("org.andruna.notify.{activity}");
        server
            .open_activity(PACKAGE, Some(&activity), t.supervisor.asked())
            .expect("tell");
    }
    for activity in [HOME, "org.andruna.documents.None"] {
        server
            .open_activity(APP, Some(activity), t.supervisor.asked())
            .expect("tell");
    }
    let run = Run::new(APP, APP, pid);
    server
        .close_request(&WindowRun::first(run), false)
        .expect("close");
    t.until("event=task_empty package=org.andruna.documents ", 1);
    // The start was looked at, and after the close.
    t.until("org.andruna.documents.None: no such activity", 1);
    let log = t.log();
    let at = |what: &str| log.find(what).expect("in the log");
    assert!(
        at("finished its last activity: org.andruna.documents/.HomeActivity")
            < at("org.andruna.documents.None: no such"),
        "the start came before the close"
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(created(), 1, "the app came back");
    assert!(t.supervisor.runs_in_background(APP));

    // A start after the close opens it.
    server
        .open_activity(APP, Some(HOME), t.supervisor.asked())
        .expect("tell");
    t.until("documents: home created", 2);
    assert_eq!(created(), 2);
}
