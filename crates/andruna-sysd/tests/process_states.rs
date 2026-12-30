//! How important the apps' processes are, which of them are kept without a
//! use and when those end (docs/plan/activity-process-model.md, stage 8),
//! through the production path with real apps:
//!
//! - `org.andruna.procplayer`: a foreground service that counts, and
//!   reports of its importance, of `onTrimMemory` and of `onTaskRemoved`,
//!   and a service declared `stopWithTask`;
//! - `org.andruna.procclient`: stays open and sends the player events;
//! - other test apps with a window, as processes to keep;
//! - `org.andruna.documents`, which has several windows, for what ends when
//!   the user wants closed apps ended (ADR 0291).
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

/// The user's choice that closing an app's last window ends the app, as the
/// manager writes it.
fn close_ends_app(env: &Env, yes: bool) {
    let file = env.layout.root.join(r"system\window-settings.txt");
    let text = std::fs::read_to_string(&file).unwrap();
    let rest: String = text
        .lines()
        .filter(|l| !l.starts_with("close_ends_app="))
        .map(|l| format!("{l}\n"))
        .collect();
    let yes = if yes { "yes" } else { "no" };
    std::fs::write(&file, format!("{rest}close_ends_app={yes}\n")).unwrap();
}

/// `package`'s process `pid` ends because the user closed its app.
fn ends_closed(env: &Env, package: &str, pid: u32) {
    let exit = env.supervisor.wait_exit(package, pid, STEP);
    assert!(exit.is_some(), "{package} goes on after its window closed");
    let killed = format!("event=kill_process package={package} pid={pid} reason=closed");
    assert!(
        env.log_lines().iter().any(|l| l.contains(&killed)),
        "{package} ended for another reason"
    );
}

/// `package`'s process `pid` is there now and stays.
fn stays(env: &Env, package: &str, pid: u32) {
    std::thread::sleep(Duration::from_secs(3));
    let now = env.supervisor.host_pid(package);
    assert_eq!(now, Some(pid), "{package} ended");
}

#[test]
fn closing_ends_the_app_when_chosen_app_owned() {
    closing_ends_the_app_when_chosen("app");
}

#[test]
fn closing_ends_the_app_when_chosen_sysd_owned() {
    closing_ends_the_app_when_chosen("sysd");
}

/// ADR 0291: a closed app is kept, or ends when the user chose that, after
/// its activity was destroyed and not while its foreground service runs.
fn closing_ends_the_app_when_chosen(owner: &str) {
    let apks = [apk(r"process-app\process-player.apk")];
    let Some(env) = Env::new("close-ends-app", owner, &apks, "proc: ") else {
        return;
    };
    let s = env.supervisor.clone();

    // Off, as it is at first: it is kept.
    let (window, pid) = env.open(PLAYER);
    close(&env, window);
    until("the closed player is cached", || s.is_cached(PLAYER));
    stays(&env, PLAYER, pid);

    // On, for a process that runs already: it ends, after its activity.
    close_ends_app(&env, true);
    let (window, pid) = env.open(PLAYER);
    let from = env.log_lines().len();
    close(&env, window);
    ends_closed(&env, PLAYER, pid);
    let log = env.log_lines();
    let at = |what: &str| {
        let i = log[from..].iter().position(|l| l.contains(what));
        i.unwrap_or_else(|| panic!("no `{what}`"))
    };
    assert!(
        at("proc: player activity destroyed") < at("event=kill_process "),
        "it ended before its activity was destroyed"
    );

    // It plays on, and is shown so that the user can stop it.
    let from = env.reports().len();
    let (window, pid) = env.open(PLAYER);
    env.focus(window);
    env.wait_for(from, "player focus true", STEP);
    env.key(window, keycode::P);
    env.wait_for(from, "player plays, type 2", STEP);
    close(&env, window);
    env.wait_for(from, "player activity destroyed", STEP);
    stays(&env, PLAYER, pid);
    assert_eq!(state(&env, PLAYER), Some(RunState::Background));

    // Off again: kept.
    close_ends_app(&env, false);
    let from = env.reports().len();
    let (window, pid) = env.open(PLAYER);
    env.focus(window);
    env.wait_for(from, "player focus true", STEP);
    env.key(window, keycode::X);
    env.wait_for(from, "player stop ", STEP);
    close(&env, window);
    until("the closed player is cached", || s.is_cached(PLAYER));
    stays(&env, PLAYER, pid);
    let log = env.log_lines();
    let crash = log.iter().find(|l| l.contains("event=app_crashed"));
    assert!(crash.is_none(), "{crash:?}");
}

/// ADR 0291: only the user's close of the last window ends the app.
#[test]
fn only_the_close_of_the_last_window_ends_the_app() {
    const DOCUMENTS: &str = "org.andruna.documents";
    let apks = [apk(r"documents-app\documents.apk")];
    let Some(env) = Env::new("close-last-window", "app", &apks, "documents: ") else {
        return;
    };
    close_ends_app(&env, true);
    let s = env.supervisor.clone();
    let wm = s.windows();
    let two = || {
        let from = env.reports().len();
        let (home, pid) = env.open(DOCUMENTS);
        env.focus(home);
        env.wait_for(from, "home focus true", STEP);
        env.key(home, keycode::A);
        env.wait_for(from, "document a resumed", STEP);
        let all = wm.windows_of(DOCUMENTS);
        let document = all.into_iter().find(|w| *w != home).expect("two windows");
        wm.first_frame(document, STEP).expect("its first frame");
        env.focus(document);
        env.wait_for(from, "document a focus true", STEP);
        (home, document, pid)
    };

    // One of two, then the last.
    let (home, document, pid) = two();
    close(&env, document);
    stays(&env, DOCUMENTS, pid);
    assert_eq!(state(&env, DOCUMENTS), Some(RunState::Window));
    close(&env, home);
    ends_closed(&env, DOCUMENTS, pid);

    // One of two, and the app itself finishes the last.
    let (home, document, pid) = two();
    close(&env, home);
    stays(&env, DOCUMENTS, pid);
    let key = andruna_compositor::drive::Gesture::Key {
        code: keycode::C,
        modifiers: vec![],
    };
    // The window may be gone before the key is up.
    let _ = wm.drive(document, &key);
    assert!(wm.wait_closed(document, STEP), "the document is open");
    until("the finished app is cached", || s.is_cached(DOCUMENTS));
    stays(&env, DOCUMENTS, pid);
}

/// ADR 0291: a start that comes while the closed app ends opens it.
#[test]
fn an_app_opened_while_it_ends_opens() {
    let apks = [apk(r"process-app\process-player.apk")];
    let Some(env) = Env::new("open-while-ending", "app", &apks, "proc: ") else {
        return;
    };
    close_ends_app(&env, true);
    let s = env.supervisor.clone();
    let (mut window, mut pid) = env.open(PLAYER);
    let (mut same, mut other) = (0, 0);
    for round in 0..20 {
        let asked = || {
            let log = env.log_lines();
            let what = "event=task_window_close_requested";
            log.iter().filter(|l| l.contains(what)).count()
        };
        let before = asked();
        let h = s.windows().native_window(window).expect("the window");
        win::post(Hwnd(h), 0x0010 /* WM_CLOSE */);
        let end = Instant::now() + STEP;
        while asked() == before {
            assert!(Instant::now() < end, "round {round}: no close");
            std::thread::sleep(Duration::from_millis(1));
        }
        // From the first moment the window closes until its process ended.
        std::thread::sleep(Duration::from_millis(1 + 4 * (round % 10)));
        let (w, p) = env.open(PLAYER);
        if p == pid {
            same += 1;
        } else {
            other += 1;
        }
        (window, pid) = (w, p);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(s.host_pid(PLAYER), Some(pid), "round {round}: it ended");
        assert_eq!(state(&env, PLAYER), Some(RunState::Window), "round {round}");
    }
    let log = env.log_lines();
    let spared = log
        .iter()
        .filter(|l| l.contains("event=kill_process_ignored "));
    println!(
        "opened while ending: {same} in the same process, {other} in a new one, {} spared",
        spared.count()
    );
    close(&env, window);
    ends_closed(&env, PLAYER, pid);
}

/// ADR 0291: a broadcast from outside still starts an app that ended this
/// way, as an alarm's does, and that process is kept as any other.
#[test]
fn a_broadcast_starts_an_app_that_was_closed() {
    let apks = [
        apk(r"process-app\process-client.apk"),
        apk(r"process-app\process-player.apk"),
    ];
    let Some(env) = Env::new("close-then-broadcast", "app", &apks, "proc: ") else {
        return;
    };
    close_ends_app(&env, true);
    let s = env.supervisor.clone();
    let (client, client_pid) = env.open(CLIENT);
    let (window, pid) = env.open(PLAYER);
    close(&env, window);
    ends_closed(&env, PLAYER, pid);
    env.focus(client);
    // Windows may have left it the focus all along: nothing new is said then.
    until("the client has the focus", || {
        let said = env.reports();
        let last = said.iter().rev().find(|r| r.starts_with("client focus "));
        last.is_some_and(|r| r.starts_with("client focus true"))
    });
    count(&env, client);
    until("the player is cached", || s.is_cached(PLAYER));
    let again = s.host_pid(PLAYER).expect("its process");
    stays(&env, PLAYER, again);
    assert_eq!(s.host_pid(CLIENT), Some(client_pid), "another app ended");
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
