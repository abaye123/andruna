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
use andruna_compositor::drive::Gesture;
use andruna_compositor::sys::inject;
use andruna_compositor::sys::win::{self, Hwnd};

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

#[test]
fn a_running_process_gets_a_window() {
    let apks = [apk("client"), apk("service")];
    let Some(env) = Env::new("process-window", "app", &apks, "proc: ") else {
        return;
    };
    let s = env.supervisor.clone();
    let pid = start_service(&env);
    // Its window closes and opens ten times while the service counts on.
    let rounds = 10;
    let mut used = Vec::new();
    let mut times = Vec::new();
    for round in 0..rounds {
        let from = env.reports().len();
        let asked = Instant::now();
        let (window, now) = env.open(SERVICE);
        times.push(asked.elapsed().as_millis());
        assert_eq!(now, pid, "round {round}: another process");
        let (seen, _) = env.wait_for(from, &format!("service activity in {pid} sees "), STEP);
        let count: u32 = seen.rsplit(' ').next().unwrap().parse().unwrap();
        assert!(count > 0, "round {round}: the service began again: {seen}");
        use_window(&env, window, from, round);
        // The last activity finishes: the window goes, the process stays.
        let hwnd = Hwnd(s.windows().native_window(window).expect("hwnd"));
        // The window may be gone before the key's answer.
        let _ = s.windows().drive(
            window,
            &Gesture::Key {
                code: keycode::F5,
                modifiers: vec![],
            },
        );
        env.wait_for(from, "service activity destroyed", STEP);
        let end = Instant::now() + STEP;
        while win::is_window_of(hwnd, pid) || s.windows().window_of(SERVICE).is_some() {
            assert!(
                Instant::now() < end,
                "round {round}: the window is still there"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(s.host_pid(SERVICE), Some(pid), "the process ended");
        std::thread::sleep(Duration::from_millis(700));
        used.push(apps::counters(pid));
    }
    println!("first frame in the running process, ms: {times:?}");
    for (i, u) in used.iter().enumerate() {
        println!("after window {i}: {u:?}");
    }
    let log = env.log_lines();
    let created = env
        .reports()
        .iter()
        .filter(|l| l.starts_with("service created in"))
        .count();
    assert_eq!(created, 1, "the service was created again");
    assert!(
        !log.iter().any(|l| l.contains("event=background_replaced")),
        "the process was replaced"
    );
    assert_no_crash(&log);
    // Nothing is left per window: from the third on (both kinds of page
    // were made) what the process holds does not grow with the rounds.
    let (a, b) = (used[3], used[rounds - 1]);
    let windows = (rounds - 1 - 3) as u32;
    assert!(
        b.handles < a.handles + 4 * windows,
        "handles per window: {a:?} to {b:?}"
    );
    assert!(
        b.user_objects < a.user_objects + windows,
        "windows: {a:?} to {b:?}"
    );
    assert!(
        b.gdi_objects < a.gdi_objects + windows,
        "GDI: {a:?} to {b:?}"
    );
}

/// Another start of the app (a link, a notification) while its running
/// process gets a window: what was opened last shows, and the app's first
/// screen, when that was opened before it, is below it.
#[test]
fn a_start_while_the_window_opens_is_not_lost() {
    let apks = [apk("client"), apk("service")];
    let Some(env) = Env::new("process-starts", "app", &apks, "proc: ") else {
        return;
    };
    let s = env.supervisor.clone();
    let pid = start_service(&env);
    let other = "org.andruna.procservice.OtherActivity";
    for round in 0..4 {
        let from = env.reports().len();
        if round % 2 == 0 {
            s.start(SERVICE).expect("start");
            s.start_activity(SERVICE, other).expect("start the other");
        } else {
            s.start_activity(SERVICE, other).expect("start the other");
            s.start(SERVICE).expect("start");
        }
        env.wait_for(from, &format!("service other in {pid}"), STEP);
        // Each finishes in turn; the process goes on.
        let end = Instant::now() + STEP;
        while let Some(w) = s.windows().window_of(SERVICE) {
            assert!(Instant::now() < end, "round {round}: the window stays");
            for step in [
                Gesture::Focus(true),
                Gesture::Key {
                    code: keycode::F5,
                    modifiers: vec![],
                },
            ] {
                // The window may be gone before the answer.
                let _ = s.windows().drive(w, &step);
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        assert_eq!(s.host_pid(SERVICE), Some(pid), "round {round}");
        if round % 2 == 0 {
            env.wait_for(from, &format!("service activity in {pid} sees "), STEP);
        }
    }
    assert_no_crash(&env.log_lines());
}

/// sysd's own compositor cannot give a running process a window: opening
/// the app starts a new process, and the service comes back in it for its
/// client.
#[test]
fn a_running_process_is_replaced_with_sysd_owned_windows() {
    let apks = [apk("client"), apk("service")];
    let Some(env) = Env::new("process-window", "sysd", &apks, "proc: ") else {
        return;
    };
    let pid = start_service(&env);
    let from = env.reports().len();
    let (window, now) = env.open(SERVICE);
    assert_ne!(now, pid);
    env.wait_for(from, &format!("service activity in {now} sees "), STEP);
    use_window(&env, window, from, 0);
    assert_no_crash(&env.log_lines());
}

/// The client starts and binds the counting service; its process, which
/// has no window.
fn start_service(env: &Env) -> u32 {
    let (client, _) = env.open(CLIENT);
    env.focus(client);
    env.wait_for(0, "client focus true", STEP);
    env.key(client, keycode::S);
    env.wait_for(0, "client connected counter", STEP);
    env.wait_for(0, "service start first", STEP);
    std::thread::sleep(Duration::from_millis(500));
    let pid = env.supervisor.host_pid(SERVICE).expect("the process runs");
    assert!(env.supervisor.runs_in_background(SERVICE));
    pid
}

/// Keys, composed text and a click on the page reach the window.
fn use_window(
    env: &Env,
    window: andruna_compositor::compositor::WindowId,
    from: usize,
    round: usize,
) {
    env.focus(window);
    env.wait_for(from, "service focus true", STEP);
    // The letter is that of the PC's keyboard layout.
    env.key(window, keycode::A);
    let (typed, _) = env.wait_for(from, "service text ", STEP);
    let dropped = text_dropped(env);
    env.supervisor
        .windows()
        .drive(window, &Gesture::Text("\u{5d1}\u{5d3}".into()))
        .expect("text");
    composed_text(env, from, &typed, dropped, round);
    env.wait_for(from, "service page ready", Duration::from_secs(60));
    let h = Hwnd(
        env.supervisor
            .windows()
            .native_window(window)
            .expect("hwnd"),
    );
    // The page takes the click when it is shown; until then it is posted
    // again, as someone who sees nothing happen clicks again.
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let clicked = env
            .reports()
            .iter()
            .skip(from)
            .any(|l| l.starts_with("service page clicked "));
        if clicked {
            return;
        }
        assert!(
            Instant::now() < end,
            "round {round}: the page took no click"
        );
        if let Some(page) = win::find_descendant(h, "Chrome_RenderWidgetHostHWND").map(Hwnd) {
            let size = win::client_size(page);
            let at = ((size.height as isize / 2) << 16) | (size.width as isize / 2);
            // WM_LBUTTONDOWN with MK_LBUTTON, WM_LBUTTONUP.
            let _ = inject::post(page, 0x0201, 1, at);
            std::thread::sleep(Duration::from_millis(50));
            let _ = inject::post(page, 0x0202, 0, at);
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// The composed text arrives in the field. sysd passes an app-owned
/// window's only on while Windows has that window in the foreground (ADR
/// 0172), which a test on a PC in use may not take: then its own report of
/// the text it held back shows that the window's IME is connected.
fn composed_text(env: &Env, from: usize, typed: &str, dropped: usize, round: usize) {
    let end = Instant::now() + STEP;
    loop {
        let arrived = env
            .reports()
            .iter()
            .skip(from)
            .any(|l| *l == format!("{typed}\u{5d1}\u{5d3}"));
        if arrived {
            return;
        }
        if text_dropped(env) > dropped {
            println!("round {round}: the window is not in the foreground, its text was held back");
            return;
        }
        assert!(Instant::now() < end, "round {round}: no composed text");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// How often sysd held back text of the service's window: another window is
/// in the foreground, or, while the foreground changes, none is.
fn text_dropped(env: &Env) -> usize {
    env.log_lines()
        .iter()
        .filter(|l| {
            l.contains(&format!(
                "event=ime_dropped package={SERVICE} message=commit"
            )) && (l.contains("reason=window_not_foreground")
                || l.contains("reason=no_foreground_window"))
        })
        .count()
}

fn assert_no_crash(log: &[String]) {
    let crash = log.iter().find(|l| l.contains("event=app_crashed"));
    assert!(crash.is_none(), "{crash:?}");
}
