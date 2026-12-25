//! An app is opened while its last activity finishes: sysd still finds the
//! process with its window and brings that forward, and the window closes.
//! The start is not lost with it: the activity gets a new window, once.
//! ActionsActivity (tests/notification-app) reports `posted` and finishes.
//!
//! Needs what tests/notification.rs needs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_sysd::Supervisor;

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

#[test]
fn a_start_while_the_last_activity_finishes_opens_the_app_once() {
    let Some(world) = World::new("start-while-closing") else {
        return;
    };
    assert_eq!(
        world.install_notifying("notification-app/notify.apk"),
        PACKAGE
    );
    let supervisor = world.supervisor();
    let t = Test { world, supervisor };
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
    // Two of them at once: neither waits for a process that does not come.
    told().expect("tell");
    told().expect("tell");
    t.until_finished(opened + 2);
    std::thread::sleep(Duration::from_secs(2));
    let created = t.created();
    assert!((opened + 2..=opened + 3).contains(&created), "{created}");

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

    drop(server);
    t.supervisor.shutdown();
    let root = t.world.root.clone();
    drop(t);
    let _ = std::fs::remove_dir_all(&root);
}
