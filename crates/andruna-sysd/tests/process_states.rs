//! How important the apps' processes are, which of them are kept without a
//! use and when those end (docs/plan/activity-process-model.md, stage 8),
//! through the production path with real apps:
//!
//! - `org.andruna.procplayer`: a foreground service that counts, and
//!   reports of its importance, of `onTrimMemory` and of `onTaskRemoved`,
//!   and a service declared `stopWithTask`;
//! - `org.andruna.procclient`: stays open and sends the player events;
//! - other test apps with a window, as processes to keep.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

#![cfg(windows)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_compositor::compositor::WindowId;
use andruna_compositor::sys::win::{self, Hwnd};

#[allow(dead_code)] // Other tests use the rest.
#[path = "common/apps.rs"]
mod apps;
mod common;

use andruna_ipc::RunState;
use apps::{Env, STEP};

const CLIENT: &str = "org.andruna.procclient";
const PLAYER: &str = "org.andruna.procplayer";

/// ActivityManager.RunningAppProcessInfo.IMPORTANCE_*.
const FOREGROUND: &str = "importance 100";
const FOREGROUND_SERVICE: &str = "importance 125";

/// Apps with a window to fill the list of kept processes with. None of
/// them may finish its activity by itself, on any PC.
const OTHERS: [(&str, &str); 4] = [
    (
        "org.andruna.procservice",
        r"process-app\process-service.apk",
    ),
    ("org.andruna.toast", r"toast-app\toast.apk"),
    ("org.andruna.tasks", r"tasks-app\tasks.apk"),
    ("org.andruna.locales", r"locales-app\locales.apk"),
];

fn apk(path: &str) -> PathBuf {
    common::repo().join("tests").join(path)
}

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + STEP;
    while !f() {
        assert!(Instant::now() < end, "not within {STEP:?}: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What the manager shows about `package`.
fn state(env: &Env, package: &str) -> Option<RunState> {
    let apps = env.supervisor.running_apps();
    apps.iter().find(|a| a.package == package).map(|a| a.state)
}

/// The title bar's close button.
fn close(env: &Env, window: WindowId) {
    let wm = env.supervisor.windows();
    let h = wm.native_window(window).expect("the window exists");
    win::post(Hwnd(h), 0x0010 /* WM_CLOSE */);
    assert!(wm.wait_closed(window, STEP), "the window is still open");
}

/// The count of the player's service, asked by the client.
fn count(env: &Env, client: WindowId) -> (u32, String) {
    let from = env.reports().len();
    env.key(client, keycode::C);
    let (r, _) = env.wait_for(from, "player count ", STEP);
    let mut w = r.splitn(4, ' ').skip(2);
    let n = w.next().unwrap().parse().unwrap();
    (n, w.next().unwrap().to_string())
}

#[test]
fn processes_are_kept_and_ended_app_owned() {
    processes_are_kept_and_ended("app");
}

#[test]
fn processes_are_kept_and_ended_sysd_owned() {
    processes_are_kept_and_ended("sysd");
}

fn processes_are_kept_and_ended(owner: &str) {
    let mut apks = vec![
        apk(r"process-app\process-client.apk"),
        apk(r"process-app\process-player.apk"),
    ];
    apks.extend(OTHERS.map(|(_, p)| apk(p)));
    let Some(env) = Env::new("process-states", owner, &apks, "proc: ") else {
        return;
    };
    let s = env.supervisor.clone();
    let (client, client_pid) = env.open(CLIENT);
    env.focus(client);
    env.wait_for(0, "client focus true", STEP);

    // An app nobody uses may start no service in the background.
    env.key(client, keycode::R);
    let (said, _) = env.wait_for(0, "player start ", STEP);
    assert_eq!(
        said,
        "player start refused BackgroundServiceStartNotAllowedException"
    );
    until("a process that has nothing to do is cached", || {
        s.is_cached(PLAYER)
    });

    // Its window opens, in the same process when that can have one.
    let before = s.host_pid(PLAYER).expect("the player's process");
    let (window, pid) = env.open(PLAYER);
    if owner == "app" {
        assert_eq!(pid, before, "the cached process was not used");
    }
    until("a process with a window is not cached", || {
        !s.is_cached(PLAYER)
    });
    assert_eq!(state(&env, PLAYER), Some(RunState::Window));
    env.focus(window);
    env.wait_for(0, "player focus true", STEP);
    let from = env.reports().len();
    env.key(window, keycode::I);
    env.wait_for(from, &format!("player {FOREGROUND}"), STEP);

    // It plays on after its window is closed, also when memory is low.
    // Closing the window removes the task: the started service hears
    // onTaskRemoved with the task's root intent, and the one declared
    // stopWithTask stops instead.
    env.key(window, keycode::P);
    env.wait_for(from, "player plays, type 2", STEP);
    env.key(window, keycode::T);
    env.wait_for(from, "player with-task started", STEP);
    close(&env, window);
    env.wait_for(from, "player activity destroyed", STEP);
    env.wait_for(from, "player task removed .MainActivity", STEP);
    env.wait_for(from, "player with-task stopped", STEP);
    assert!(
        !env.reports()[from..]
            .iter()
            .any(|r| r.contains("with-task told of the removed task")),
        "a stopWithTask service was told of the removed task instead of stopped"
    );
    env.wait_for(from, "player trim 20", STEP);
    let (a, importance) = count(&env, client);
    assert_eq!(importance, FOREGROUND_SERVICE);
    assert_eq!(state(&env, PLAYER), Some(RunState::Background));
    assert_eq!(state(&env, CLIENT), Some(RunState::Window));
    let shown = s.media().shown(PLAYER).expect("in the media controls");
    assert_eq!((shown.title.as_str(), shown.state), ("Counting", 3));
    let from = env.reports().len();
    s.set_low_memory(true, 0);
    env.wait_for(from, "player trim 10", STEP);
    std::thread::sleep(Duration::from_secs(3));
    let (b, _) = count(&env, client);
    s.set_low_memory(false, 0);
    assert!(b >= a + 10, "it stopped counting: {a}, then {b}");
    assert_eq!(s.host_pid(PLAYER), Some(pid), "the player ended");
    assert_eq!(s.host_pid(CLIENT), Some(client_pid), "a visible app ended");

    // Opened again it finds its service; with that stopped and the window
    // closed it is kept, and opens again in the same process.
    let from = env.reports().len();
    let (window, again) = env.open(PLAYER);
    if owner == "app" {
        assert_eq!(again, pid, "another process");
        let (seen, _) = env.wait_for(from, &format!("player activity in {pid} sees "), STEP);
        let seen: u32 = seen.rsplit(' ').next().unwrap().parse().unwrap();
        assert!(seen >= b, "the service began again");
    }
    env.focus(window);
    env.wait_for(from, "player focus true", STEP);
    env.key(window, keycode::X);
    env.wait_for(from, "player stop ", STEP);
    until("the media controls end with the service", || {
        s.media().shown(PLAYER).is_none()
    });
    close(&env, window);
    until("the closed player is cached", || s.is_cached(PLAYER));
    assert_eq!(s.host_pid(PLAYER), Some(again));
    assert_eq!(state(&env, PLAYER), Some(RunState::Cached));
    let began = Instant::now();
    let (window, third) = env.open(PLAYER);
    println!("{PLAYER}: opened again in {:?}", began.elapsed());
    if owner == "app" {
        assert_eq!(third, again, "the kept process was not used");
    }
    close(&env, window);
    until("the closed player is cached", || s.is_cached(PLAYER));

    // Four are kept; the fifth ends the one closed first.
    let mut kept = vec![(PLAYER, third)];
    let private = |kept: &[(&str, u32)]| -> usize {
        kept.iter()
            .filter_map(|(p, _)| Some(s.host_memory(p)?.ok()?.private_commit))
            .sum::<usize>()
            >> 20
    };
    for (package, _) in OTHERS {
        let began = Instant::now();
        let (w, pid) = env.open(package);
        let cold = began.elapsed();
        close(&env, w);
        until("a closed app is cached", || s.is_cached(package));
        kept.push((package, pid));
        // The numbers the limits of the cache were chosen by.
        println!(
            "{package}: first frame after {cold:?}; {} kept: {} MiB private",
            kept.len().min(4),
            private(&kept[kept.len().saturating_sub(4)..])
        );
    }
    assert!(s.wait_exit(PLAYER, third, STEP).is_some(), "five are kept");
    let log = env.log_lines();
    assert!(
        log.iter().any(|l| l.contains(&format!(
            "event=kill_process package={PLAYER} pid={third} reason=idle"
        ))),
        "the player ended for another reason"
    );
    for (package, pid) in &kept[1..] {
        assert_eq!(s.host_pid(package), Some(*pid), "{package} ended too");
    }

    // Low memory ends them one after another, the least recently used
    // first, and nobody else.
    s.set_low_memory(true, 0);
    for (package, pid) in &kept[1..] {
        let exit = s.wait_exit(package, *pid, STEP);
        assert!(exit.is_some(), "{package} survived low memory");
    }
    std::thread::sleep(Duration::from_secs(3));
    s.set_low_memory(false, 0);
    let log = env.log_lines();
    let ended: Vec<&str> = log
        .iter()
        .filter(|l| l.contains("event=kill_process ") && l.contains("reason=memory"))
        .filter_map(|l| l.split("package=").nth(1)?.split(' ').next())
        .collect();
    assert_eq!(ended, OTHERS.map(|(p, _)| p));
    assert_eq!(s.host_pid(CLIENT), Some(client_pid), "a visible app ended");
    let crash = log.iter().find(|l| l.contains("event=app_crashed"));
    assert!(crash.is_none(), "{crash:?}");
}

/// The issue of an app that let go of another app's service after it left
/// the foreground, and whose service then starts a service of its own app
/// from `onDestroy`: allowed within the minute after the service's app went
/// to the background (BACKGROUND_SETTLE_TIME), refused after it, as on
/// Android (ADR 0218).
#[test]
fn a_start_from_on_destroy_after_the_client_left() {
    let apks = [
        apk(r"process-app\process-client.apk"),
        apk(r"process-app\process-player.apk"),
    ];
    let Some(env) = Env::new("background-grace", "app", &apks, "proc: ") else {
        return;
    };
    for (key, after, said) in [
        (keycode::U, "3000", "player bound destroyed start allowed"),
        (
            keycode::W,
            "65000",
            "player bound destroyed start refused BackgroundServiceStartNotAllowedException",
        ),
    ] {
        let from = env.reports().len();
        let (client, _) = env.open(CLIENT);
        env.focus(client);
        env.wait_for(from, "client focus true", STEP);
        env.key(client, key);
        env.wait_for(from, "client bind bound true", STEP);
        env.wait_for(from, "client connected bound", STEP);
        env.wait_for(from, "player bound created", STEP);
        // The client leaves the foreground, and lets go later.
        close(&env, client);
        env.wait_for(from, &format!("client unbinds in {after}"), STEP);
        let limit = STEP + Duration::from_millis(after.parse().unwrap());
        env.wait_for(from, "client unbound", limit);
        let (got, _) = env.wait_for(from, "player bound destroyed ", STEP);
        assert_eq!(got, said, "unbound after {after} ms");
        if key == keycode::U {
            env.wait_for(from, "player helper started", STEP);
        }
    }
    let log = env.log_lines();
    let crash = log.iter().find(|l| l.contains("event=app_crashed"));
    assert!(crash.is_none(), "{crash:?}");
}
