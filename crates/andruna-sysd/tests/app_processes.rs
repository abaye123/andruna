//! Services, broadcasts and windows across the processes of several apps
//! (docs/plan/activity-process-model.md, stages 6 and 7), through the
//! production path with real apps (`tests/process-app`):
//!
//! - `org.andruna.procservice`: a sticky service that counts, a receiver
//!   and an activity that shows the count;
//! - `org.andruna.procslow`: an app that takes six seconds to start, with a
//!   receiver and a service;
//! - `org.andruna.procclient`: uses the others, a step for each key.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

#![cfg(windows)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;

#[path = "common/apps.rs"]
mod apps;
mod common;

use apps::{Env, STEP};

const SERVICE: &str = "org.andruna.procservice";
const SLOW: &str = "org.andruna.procslow";
const CLIENT: &str = "org.andruna.procclient";

fn apk(name: &str) -> PathBuf {
    common::repo().join(format!(r"tests\process-app\process-{name}.apk"))
}

/// Waits for `what` at most `limit` after `since`.
fn within(env: &Env, from: usize, what: &str, since: Instant, limit: Duration) -> usize {
    let (_, i) = env.wait_for(from, what, STEP);
    let took = since.elapsed();
    println!("`{what}` after {took:?}");
    assert!(took < limit, "`{what}` took {took:?}, not {limit:?}");
    i
}

#[test]
fn services_and_broadcasts_app_owned() {
    services_and_broadcasts("app");
}

#[test]
fn services_and_broadcasts_sysd_owned() {
    services_and_broadcasts("sysd");
}

fn services_and_broadcasts(owner: &str) {
    let apks = [apk("client"), apk("service"), apk("slow")];
    let Some(env) = Env::new("processes", owner, &apks, "proc: ") else {
        return;
    };
    let s = env.supervisor.clone();
    let (window, _) = env.open(CLIENT);
    env.focus(window);
    env.wait_for(0, "client focus true", STEP);

    // Another app's service, in a process without a window.
    env.key(window, keycode::S);
    env.wait_for(0, "client connected counter", STEP);
    env.wait_for(0, "service start first", STEP);
    let first = s.host_pid(SERVICE).expect("the service's process runs");
    env.wait_for(0, &format!("service created in {first}"), STEP);

    // Its process is ended from outside: the service comes back in a new
    // one, with a start without an intent, and the client gets its binder.
    let from = env.reports().len();
    env.kill(first);
    let (_, gone) = env.wait_for(from, "client disconnected counter", STEP);
    env.wait_for(from, "service start none", STEP);
    env.wait_for(gone, "client connected counter", STEP);
    let second = s.host_pid(SERVICE).expect("a new process");
    assert_ne!(first, second);
    env.key(window, keycode::Q);
    env.wait_for(from, &format!("client counter {second} "), STEP);

    // An app that takes 6 s to start holds back nobody else's broadcast.
    let from = env.reports().len();
    let sent = Instant::now();
    env.key(window, keycode::E);
    within(
        &env,
        from,
        "service event one",
        sent,
        Duration::from_secs(2),
    );
    let (_, _) = env.wait_for(from, "slow event one", STEP);
    assert!(
        sent.elapsed() > Duration::from_secs(5),
        "the slow app was not slow: {:?}",
        sent.elapsed()
    );

    // A start sysd refuses is known at once: the app is gone from the
    // store, and the client hears that its binding died.
    let slow = s.host_pid(SLOW).expect("the slow app runs");
    s.stop(SLOW).expect("stop");
    assert!(s.wait_exit(SLOW, slow, STEP).is_some());
    env.store.uninstall(SLOW, false).expect("uninstall");
    let from = env.reports().len();
    let asked = Instant::now();
    env.key(window, keycode::B);
    env.wait_for(from, "client bind idle true", STEP);
    within(
        &env,
        from,
        "client binding died idle",
        asked,
        Duration::from_secs(1),
    );

    // Stopped by the user, the service stays away, and its client knows.
    let from = env.reports().len();
    s.stop(SERVICE).expect("stop");
    env.wait_for(from, "client binding died counter", STEP);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(s.host_pid(SERVICE), None, "a stopped app came back");
    let log = env.log_lines();
    for p in [CLIENT, SERVICE, SLOW] {
        assert!(
            !log.iter()
                .any(|l| l.contains(&format!("event=app_crashed package={p}"))),
            "{p} crashed"
        );
    }
}
