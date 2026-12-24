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

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_compositor::compositor::WindowId;
use andruna_compositor::drive::Gesture;
use andruna_compositor::sys::win::{self, Hwnd};
use andruna_sysd::appcontainer::{self, Sid};
use andruna_sysd::process_limits::ProcessLimits;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateProcessW, DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess,
    PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, PROCESS_CREATE_PROCESS, PROCESS_INFORMATION,
    STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

#[allow(dead_code)]
#[path = "common/apps.rs"]
mod apps;
mod common;

use apps::{Env, STEP};

const APP: &str = "org.andruna.remote";
const REMOTE: &str = "org.andruna.remote:remote";
const COMMON: &str = "org.andruna.common";
const PAGE: &str = "org.andruna.remote:page";
/// `hardening::job`'s time for a browser that no process needs.
const BROWSER_TIME: Duration = Duration::from_secs(5);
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
        let wm = self.env.supervisor.windows();
        assert_eq!(wm.windows_of_process(APP, self.main), [self.window]);
    }

    /// Opens an activity with `key` in the main process, waits until the
    /// one that reports as `who` is resumed and focuses its window; the
    /// process and the window.
    fn page(&self, key: i32, who: &str, process: &str) -> (u32, WindowId) {
        let from = self.now();
        self.env.key(self.window, key);
        let made = self.after(from, &format!("{who} created in "));
        self.after(from, &format!("{who} resumed"));
        self.after(from, "main paused");
        assert!(made.contains(" root false by "), "{made}");
        let pid = self.pid(process);
        assert_eq!(number(&made, "in"), pid);
        let wm = self.env.supervisor.windows();
        let own = wm.windows_of_process(APP, pid);
        assert_eq!(own.len(), 1, "{who}: {own:?}");
        wm.first_frame(own[0], STEP).expect("its first frame");
        self.env.focus(own[0]);
        self.after(from, &format!("{who} focus true"));
        (pid, own[0])
    }

    /// Presses a key that closes the window, which may be gone before the
    /// key is up.
    fn last_key(&self, window: WindowId, code: i32) {
        let key = Gesture::Key {
            code,
            modifiers: vec![],
        };
        let _ = self.env.supervisor.windows().drive(window, &key);
    }

    fn hwnd(&self, window: WindowId) -> Hwnd {
        let wm = self.env.supervisor.windows();
        Hwnd(wm.native_window(window).expect("a native window"))
    }

    fn closed(&self, window: WindowId) {
        assert!(
            self.env.supervisor.windows().wait_closed(window, STEP),
            "the window stays"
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

/// The container of the process `pid`.
fn container(pid: u32) -> Sid {
    let sid = appcontainer::pid_sid(pid).expect("its token");
    sid.expect("a container")
}

fn in_container(sid: &Sid) -> Vec<u32> {
    appcontainer::container_pids(sid).expect("its processes")
}

/// Waits until no process of the container `sid` is left: Windows ends the
/// processes of a job one after another, some after the app's own is gone.
fn programs_end(sid: &Sid) {
    let end = Instant::now() + STEP;
    loop {
        let left = in_container(sid);
        if left.is_empty() {
            return;
        }
        assert!(Instant::now() < end, "its programs go on: {left:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A program that an app started ends with the app's process.
#[test]
fn a_program_ends_with_its_app() {
    let Some(t) = T::new("remote-program") else {
        return;
    };
    let sid = container(t.main);
    let before = in_container(&sid).len();
    t.ask(keycode::V, "main program true");
    assert!(in_container(&sid).len() > before);
    t.env.supervisor.stop(APP).expect("stop");
    t.until(&[], STEP);
    programs_end(&sid);
}

/// Starts `image` with `args` as a child of the process `parent`, as native
/// code there can: in its container and job, with what it lets children
/// inherit.
fn child_of(parent: u32, image: &Path, args: &str) -> OwnedHandle {
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let exe = wide(image.to_str().unwrap());
    let mut line = wide(&format!("\"{}\" {args}", image.display()));
    // SAFETY: the attribute list lives in `room`, which has the size
    // Windows asked for, until it is deleted; the strings, the parent's
    // handle and the structures outlive the call that reads them. The new
    // handles are owned at once.
    unsafe {
        let h = OpenProcess(PROCESS_CREATE_PROCESS, false, parent).expect("the parent");
        let h = OwnedHandle::from_raw_handle(h.0);
        let raw = HANDLE(h.as_raw_handle());
        let mut size = 0;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut room = vec![0u64; size.div_ceil(8)];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(room.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size).expect("a list");
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
            Some((&raw const raw).cast()),
            size_of::<HANDLE>(),
            None,
            None,
        )
        .expect("the parent attribute");
        let mut start = STARTUPINFOEXW::default();
        start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        start.lpAttributeList = list;
        let mut made = PROCESS_INFORMATION::default();
        let r = CreateProcessW(
            PCWSTR(exe.as_ptr()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | DETACHED_PROCESS,
            None,
            None,
            (&raw const start).cast(),
            &mut made,
        );
        DeleteProcThreadAttributeList(list);
        r.expect("a child");
        drop(OwnedHandle::from_raw_handle(made.hThread.0));
        OwnedHandle::from_raw_handle(made.hProcess.0)
    }
}

fn runs(p: &OwnedHandle) -> bool {
    // SAFETY: a process handle owned by the caller.
    unsafe { WaitForSingleObject(HANDLE(p.as_raw_handle()), 0) != WAIT_OBJECT_0 }
}

/// A program that native code starts from a file of the app ends with it
/// too, whatever its name is, and does not keep the app from starting
/// again, though it holds the app's output.
#[test]
fn a_program_of_another_image_ends_with_its_app() {
    let Some(t) = T::new("remote-image") else {
        return;
    };
    let cmd = PathBuf::from(std::env::var("SystemRoot").unwrap()).join(r"System32\cmd.exe");
    // The name of WebView2's processes, which are left to end by themselves.
    let image = t.env.store.data_dir(APP).join("msedgewebview2.exe");
    std::fs::copy(cmd, &image).expect("a copy");
    let child = child_of(t.main, &image, "/d /c for /l %i in (0,0,1) do @rem");
    let sid = container(t.main);
    std::thread::sleep(Duration::from_millis(500));
    assert!(runs(&child), "it ended by itself");
    assert!(in_container(&sid).len() > 1, "not in the app's container");
    let at = Instant::now();
    t.env.supervisor.stop(APP).expect("stop");
    t.until(&[], STEP);
    assert!(!runs(&child), "the program goes on");
    assert!(at.elapsed() < Duration::from_secs(4), "{:?}", at.elapsed());
    let (_, pid) = t.env.open(APP);
    assert_ne!(pid, t.main);
}

/// Two processes of an app share a browser (it targets an API level where
/// they may): it survives the process that started it, and ends when no
/// process of the app is left.
#[test]
fn a_shared_browser_outlives_the_process_that_started_it() {
    const WEB: &str = "org.andruna.remoteother:web";
    let Some(t) = T::new("remote-browser") else {
        return;
    };
    let (other, main) = t.env.open(OTHER);
    t.env.focus(other);
    let from = t.now();
    t.env.key(other, keycode::W);
    t.after(from, "other web loaded org.andruna.remoteother ");
    let sid = container(main);
    let browser = in_container(&sid);
    let from = t.now();
    t.env.key(other, keycode::P);
    t.after(from, &format!("other web loaded {WEB} "));
    let web = pid_of(&t.env, OTHER, WEB).expect("its process");
    let wm = t.env.supervisor.windows();
    let page = wm.windows_of_process(OTHER, web)[0];
    t.env.focus(page);
    t.after(from, "other page focus true");
    let from = t.now();
    t.env.key(page, keycode::E);
    t.after(from, &format!("other web says 42 {WEB} "));

    t.env.kill(main);
    until(&t.env, OTHER, &[WEB], STEP);
    // Longer than a browser that nobody needs gets.
    std::thread::sleep(BROWSER_TIME + Duration::from_secs(2));
    let left = in_container(&sid);
    assert!(
        browser.iter().filter(|p| left.contains(p)).count() > 1,
        "started by the first: {browser:?}, now: {left:?}"
    );
    let from = t.now();
    t.env.key(page, keycode::E);
    t.after(from, &format!("other web says 42 {WEB} "));

    // The end of the app does not wait for the browser, which ends too.
    let at = Instant::now();
    t.env.supervisor.stop(OTHER).expect("stop");
    until(&t.env, OTHER, &[], STEP);
    let took = at.elapsed();
    assert!(took < Duration::from_secs(4), "{took:?}");
    while !in_container(&sid).is_empty() {
        let limit = BROWSER_TIME + STEP;
        assert!(at.elapsed() < limit, "{:?}", in_container(&sid));
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("ended in {took:?}, its browser in {:?}", at.elapsed());
}

/// The services of isolated processes: one for each instance, strangers to
/// their app, with nothing left of them afterwards.
#[test]
fn isolated_services_are_strangers_to_their_app() {
    const SERVICE: &str = "org.andruna.remote.IsolatedService";
    let Some(t) = T::new("remote-isolated") else {
        return;
    };
    let box_of = |instance: &str| format!("{APP}:box:{SERVICE}{instance}");
    let names = [box_of(""), box_of(":one"), box_of(":two")];
    let running: Vec<&str> = std::iter::once(APP)
        .chain(names.iter().map(String::as_str))
        .collect();
    let app_uid = number(&t.after(0, "main starts in "), "uid");
    let folders = || -> Vec<PathBuf> {
        let dir = t.env.layout.root.join("isolated");
        std::fs::read_dir(dir).map_or(vec![], |d| d.map(|e| e.unwrap().path()).collect())
    };

    let bind = || {
        let from = t.now();
        t.env.key(t.window, keycode::I);
        t.after(from, "main isolated bind true true true");
        // Its process has the name of a page's, with the app's data.
        t.after(from, "main isolated twin false");
        t.after(
            from,
            "main isolated refused Can't use instance name 'one' with non-isolated",
        );
        ["first", "one", "two"].map(|n| {
            let r = t.after(from, &format!("main isolated {n} in "));
            assert!(r.ends_with(&format!(" isolated 1 as {SERVICE}")), "{r}");
            let uid = number(&r, "uid");
            assert!((99_000..=99_999).contains(&uid), "{r}");
            assert_eq!(number(&r, "seen"), uid, "{r}");
            (number(&r, "in"), uid)
        })
    };
    let first = bind();
    t.until(&running, STEP);
    for ((pid, _), name) in first.iter().zip(&names) {
        assert_eq!(t.pid(name), *pid);
    }
    let uids: std::collections::BTreeSet<u32> = first.iter().map(|(_, u)| *u).collect();
    assert_eq!(uids.len(), 3, "{first:?}");

    // To Windows too: each has a container of its own.
    let sids: std::collections::BTreeSet<String> = first
        .iter()
        .map(|(pid, _)| *pid)
        .chain([t.main])
        .map(|pid| container(pid).to_string_sid())
        .collect();
    assert_eq!(sids.len(), 4, "{sids:?}");
    assert_eq!(folders().len(), 3);

    // The app does not have them among its processes.
    let l = t.ask(keycode::L, "main others");
    assert_eq!(l, "main others");

    let from = t.now();
    t.env.key(t.window, keycode::T);
    let who = format!(":box:{SERVICE}");
    t.after(from, &format!("{who} tried"));
    for (what, answer) in [
        ("file", "refused FileNotFoundException"),
        ("write", "refused FileNotFoundException"),
        ("network", "refused "),
        (
            "service",
            "refused SecurityException Isolated process not allowed to call startService",
        ),
        (
            "provider",
            "refused SecurityException Isolated process not allowed to call getContentProvider",
        ),
        ("type", "gives null"),
        ("program", "gives true"),
        ("permission", "gives -1"),
        ("connectivity", "gives null"),
        ("package", &format!("gives {app_uid}")),
    ] {
        t.after(from, &format!("{who} tries {what} {answer}"));
    }

    // The provider's process was not started for them.
    t.until(&running, STEP);
    let sid = container(first[0].0);
    assert!(in_container(&sid).len() > 1, "it and its program");

    // Nobody needs them: they end at once, and the next ones are new.
    t.ask(keycode::N, "main isolated unbound");
    t.until(&[APP], STEP);
    programs_end(&sid);
    let end = Instant::now() + STEP;
    while !folders().is_empty() {
        assert!(Instant::now() < end, "left: {:?}", folders());
        std::thread::sleep(Duration::from_millis(20));
    }
    for ((pid, uid), (_, before)) in bind().iter().zip(&first) {
        assert_ne!(uid, before);
        assert!(!first.iter().any(|(p, u)| p == pid || u == uid));
    }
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
    until(&t.env, APP, &[], STEP);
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

/// What was asked for before a stop comes to nothing, however late sysd hears
/// of it; what is asked for after it starts.
#[test]
fn a_stop_is_final_for_what_was_asked_before_it() {
    let Some(t) = T::new("remote-final") else {
        return;
    };
    let s = t.env.supervisor.clone();
    let server = s.system_server().expect("the system server");
    let side = format!("{OTHER}:remote");
    // OTHER starts its service; the system server asks sysd for the
    // process, and sysd does not hear it yet.
    let asks = || {
        let (other, _) = t.env.open(OTHER);
        t.env.focus(other);
        let held = server.hold_line("@andruna start-process org.andruna.remoteother ");
        t.env.key(other, keycode::S);
        assert!(held.wait(STEP), "no process was asked for");
        held
    };
    let nothing_comes = |want: &[&str]| {
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            assert_eq!(names(&t.env, OTHER), want);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(t.count("other service in "), 0);
    };

    let held = asks();
    s.stop(OTHER).expect("stop");
    until(&t.env, OTHER, &[], STEP);
    drop(held);
    nothing_comes(&[]);

    // So with its data.
    let held = asks();
    let r = clear(&t.env, OTHER);
    assert!(
        matches!(r, andruna_ipc::Response::DataCleared { .. }),
        "{r:?}"
    );
    drop(held);
    nothing_comes(&[]);

    // The user opens the app right after the stop.
    let held = asks();
    s.stop(OTHER).expect("stop");
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        t.env.open(OTHER);
    });
    nothing_comes(&[OTHER]);
    s.stop(OTHER).expect("stop");

    // Another app starts the same service after the stop, while the request
    // from before it is still on its way.
    let held = asks();
    s.stop(OTHER).expect("stop");
    std::thread::sleep(Duration::from_millis(500));
    let from = t.now();
    t.env.focus(t.window);
    t.env.key(t.window, keycode::H);
    t.after(from, "main starts the other's service");
    std::thread::sleep(Duration::from_millis(500));
    drop(held);
    t.after(from, &format!("other service in {side} "));
    assert_eq!(names(&t.env, OTHER), [side.as_str()]);
    assert_eq!(t.count("other service in "), 1);
    t.main_lives();
}

/// The app runs again after `end`, in a new main process with one window
/// where the old one was, and the user is told nothing; the new one.
fn restarted(t: &T, main: u32, window: WindowId, end: impl FnOnce()) -> (u32, WindowId) {
    let wm = t.env.supervisor.windows();
    let place = |w| {
        let r = win::window_rect(t.hwnd(w));
        (r.left, r.top)
    };
    let before = place(window);
    let from = t.now();
    end();
    t.after(from, "main starts in ");
    t.after(from, "main resumed");
    t.until(&[APP], STEP);
    let next = t.pid(APP);
    assert_ne!(next, main, "it did not end");
    let own = wm.windows_of_process(APP, next);
    assert_eq!(own.len(), 1, "{own:?}");
    wm.first_frame(own[0], STEP).expect("its first frame");
    assert_eq!(wm.windows_of(APP), own, "a window is left over");
    assert_eq!(place(own[0]), before, "it opened elsewhere");
    let me = std::process::id();
    let told = t.env.supervisor.dialogs().wait(me, Duration::from_secs(2));
    assert!(told.1.is_none(), "the user is told: {:?}", told.1);
    assert_eq!(t.pid(APP), next, "it ended again");
    (next, own[0])
}

/// An app that restarts itself: a helper in a process of its own (an
/// activity, a service) ends the main process and starts it anew, or the app
/// starts itself (directly, by an alarm) and exits.
#[test]
fn an_app_restarts_itself() {
    let Some(t) = T::new("remote-restart") else {
        return;
    };
    let (mut main, mut window) = (t.main, t.window);
    for (how, key) in [
        ("a page", keycode::Y),
        ("a page", keycode::Y),
        ("a page", keycode::Y),
        ("a service", keycode::M),
        ("a service", keycode::M),
        ("itself", keycode::NUM_1),
        ("itself", keycode::NUM_1),
        ("an alarm", keycode::NUM_2),
    ] {
        eprintln!("restart by {how}");
        if key == keycode::NUM_2 {
            // The alarm comes 5 s later at the earliest, as on Android; an
            // app that was there for less than that long "closed at once".
            std::thread::sleep(andruna_sysd::exits::AT_ONCE);
        }
        t.env.focus(window);
        (main, window) = restarted(&t, main, window, || t.last_key(window, key));
    }
}

/// An activity whose process ends before it handled the launch starts in a
/// new one, as on Android; not for ever, and not after a crash.
#[test]
fn an_activity_whose_process_ends_at_its_start_starts_again() {
    for (test, key, created, resumed) in [
        // The first process ends, the second one shows it.
        ("remote-ending-one", keycode::NUM_3, 2, true),
        // Each one ends: given up.
        ("remote-ending-all", keycode::NUM_4, 3, false),
        // Each one starts it anew and ends.
        ("remote-ending-anew", keycode::NUM_6, 3, false),
        ("remote-ending-crash", keycode::NUM_5, 1, false),
    ] {
        let Some(t) = T::new(test) else {
            return;
        };
        let from = t.now();
        t.last_key(t.window, key);
        t.after(from, &format!("main ending created {created}"));
        if resumed {
            t.after(from, "main ending resumed");
        } else {
            t.until(&[], STEP);
        }
        std::thread::sleep(Duration::from_secs(4));
        assert_eq!(t.count("main ending created "), created, "key {key}");
        assert_eq!(names(&t.env, APP).len(), usize::from(resumed));
    }
}

/// The user's stop is not such an end.
#[test]
fn a_stop_while_an_app_restarts_itself_is_final() {
    let Some(t) = T::new("remote-restart-stop") else {
        return;
    };
    let server = t.env.supervisor.system_server().expect("the system server");
    let held = server.hold_line("@andruna start org.andruna.remote org.andruna.remote ");
    t.last_key(t.window, keycode::NUM_1);
    assert!(held.wait(STEP), "it is not started again");
    // Its process ended by itself: "not running" is fine.
    let _ = t.env.supervisor.stop(APP);
    drop(held);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(names(&t.env, APP), [""; 0]);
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

/// `ClearPackageData` for everything.
fn clear(env: &Env, package: &str) -> andruna_ipc::Response {
    let ctx = andruna_sysd::Context {
        layout: env.layout.clone(),
        activity: std::sync::Arc::new(andruna_sysd::Activity::new(Duration::from_secs(3600))),
        supervisor: env.supervisor.clone(),
        store: env.store.clone(),
        started: Instant::now(),
        test_dialogs: false,
        test_automation: false,
        installs: Default::default(),
    };
    andruna_sysd::pkg::clear_data(&ctx, package, false)
}

/// Clearing the data of an app whose browser runs leaves nothing of either.
#[test]
fn clearing_data_waits_for_no_browser_and_leaves_none() {
    let Some(t) = T::new("remote-clear-web") else {
        return;
    };
    let (other, main) = t.env.open(OTHER);
    t.env.focus(other);
    let from = t.now();
    t.env.key(other, keycode::W);
    t.after(from, "other web loaded org.andruna.remoteother ");
    let sid = container(main);
    let data = t.env.store.data_dir(OTHER);
    assert!(data.join("webview2").is_dir());
    let r = clear(&t.env, OTHER);
    assert!(
        matches!(r, andruna_ipc::Response::DataCleared { .. }),
        "{r:?}"
    );
    assert!(in_container(&sid).is_empty(), "its browser goes on");
    assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0);
    t.main_lives();
}

/// Clearing the data and taking a permission back end every process of the
/// app, and none comes back by itself with what it had.
#[test]
fn clearing_data_and_a_revoked_permission_reach_every_process() {
    const CALENDAR: &str = "android.permission-group.CALENDAR";
    let Some(t) = T::new("remote-cleared") else {
        return;
    };
    let s = t.env.supervisor.clone();
    s.set_permission(APP, CALENDAR, true).expect("allow");
    assert_eq!(names(&t.env, APP), [APP], "allowing ends nothing");
    t.ask(keycode::S, ":remote service start first");
    let pids = s.process_ids(APP);
    assert_eq!(pids.len(), 2, "{pids:?}");
    s.set_permission(APP, CALENDAR, false).expect("take back");
    for (name, pid) in &pids {
        let r = s.wait_exit(APP, *pid, STEP).expect("its end");
        assert_eq!(&r.key.process, name);
        assert!(r.stopped && r.crash.is_none(), "{r:?}");
    }

    // The files of both processes go.
    until(&t.env, APP, &[], STEP);
    let (window, _) = t.env.open(APP);
    t.env.focus(window);
    let from = t.now();
    t.env.key(window, keycode::B);
    t.after(from, "main connected");
    t.env.key(window, keycode::F);
    t.after(from, "main files free ");
    t.env.key(window, keycode::S);
    t.after(from, ":remote service start first");
    assert_eq!(s.process_ids(APP).len(), 2);
    let data = t.env.store.data_dir(APP);
    let from = t.now();
    let r = clear(&t.env, APP);
    assert!(
        matches!(r, andruna_ipc::Response::DataCleared { .. }),
        "{r:?}"
    );
    let left: Vec<_> = std::fs::read_dir(&data).unwrap().flatten().collect();
    assert!(left.is_empty(), "{left:?}");
    // The sticky service does not come back after a clear.
    std::thread::sleep(Duration::from_secs(3));
    assert!(names(&t.env, APP).is_empty(), "{:?}", s.process_ids(APP));
    let after: Vec<String> = t.env.reports().split_off(from);
    assert!(!after.iter().any(|l| l.contains("starts in")), "{after:?}");
}

/// An activity whose manifest names another process runs there, in a window
/// of that process over the app's, in the caller's task: its result comes
/// back, and its end uncovers the caller.
#[test]
fn an_activity_of_another_process_has_a_window_there() {
    let Some(t) = T::new("remote-activity") else {
        return;
    };
    let (pid, page) = t.page(keycode::A, ":page PageActivity", PAGE);
    assert_ne!(pid, t.main);
    assert_ne!(page, t.window);
    let task = |r: &str| number(r, "task");
    let first = t.after(0, ":page PageActivity created");
    let (over, under) = (t.hwnd(page), t.hwnd(t.window));
    assert_eq!(win::window_rect(over), win::window_rect(under));

    // An activity of the main process above it: in the main one's window.
    let from = t.now();
    t.env.key(page, keycode::T);
    let top = t.after(from, "main TopActivity created");
    assert_eq!(task(&top), task(&first), "one task");
    t.after(from, ":page PageActivity paused");
    t.after(from, "main TopActivity resumed");
    assert_eq!(t.env.supervisor.windows().windows_of(APP).len(), 2);
    t.env.focus(t.window);
    t.after(from, "main TopActivity focus true");
    let from = t.now();
    t.env.key(t.window, keycode::Y);
    t.after(from, ":page PageActivity resumed");
    assert!(
        !t.env.reports()[from..].iter().any(|l| l == "main resumed"),
        "the one below was resumed: {:?}",
        t.env.reports()
    );

    // Its result, from its process.
    t.env.focus(page);
    let from = t.now();
    t.last_key(page, keycode::Y);
    let r = t.after(from, "main page result ");
    assert_eq!(r, format!("main page result 1 5 from {pid}"));
    t.after(from, "main resumed");
    // The activity that finished above it has its window a while longer:
    // keys are for the one that is in front now.
    t.env.key(t.window, keycode::Q);
    t.after(from, "main who failed ");
    assert!(
        !t.env.reports()[from..]
            .iter()
            .any(|l| l == "main TopActivity focus true"),
        "one that finishes got the focus: {:?}",
        t.env.reports()
    );
    t.closed(page);
    t.main_lives();

    // Once more, in the same process.
    let (again, page) = t.page(keycode::A, ":page PageActivity", PAGE);
    assert_eq!(again, pid, "a second process");
    assert_eq!(t.count(":page starts in "), 1);

    // The user closes that window: the caller hears of it as of a cancel.
    let from = t.now();
    win::post(t.hwnd(page), 0x0010 /* WM_CLOSE */);
    t.after(from, "main page result 1 0 from 0");
    t.after(from, "main resumed");
    t.closed(page);
    t.main_lives();
}

/// A task goes to the back with each window that shows it, and the app
/// comes forward where the user was.
#[test]
fn a_task_goes_to_the_back_with_all_its_windows() {
    let Some(t) = T::new("remote-back") else {
        return;
    };
    let (_, page) = t.page(keycode::A, ":page PageActivity", PAGE);
    let from = t.now();
    t.last_key(page, keycode::M);
    t.after(from, ":page PageActivity back true");
    for w in [page, t.window] {
        let (h, at) = (t.hwnd(w), Instant::now());
        while !win::is_minimized(h) {
            assert!(at.elapsed() < STEP, "a window of the task stays");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let from = t.now();
    t.env.supervisor.focus(APP).expect("the app has a window");
    t.after(from, ":page PageActivity resumed");
    assert!(win::is_minimized(t.hwnd(t.window)), "the one below it");
    assert!(!win::is_minimized(t.hwnd(page)));
    t.main_lives();
}

/// The crash of a process with an activity: the one below comes back, and
/// the main process goes on.
#[test]
fn the_crash_of_an_activitys_process_uncovers_the_caller() {
    let Some(t) = T::new("remote-page-crash") else {
        return;
    };
    let (pid, page) = t.page(keycode::A, ":page PageActivity", PAGE);
    let from = t.now();
    t.last_key(page, keycode::X);
    let r = t.env.supervisor.wait_exit(APP, pid, STEP);
    let r = r.expect("its end");
    assert_eq!(r.key.process, PAGE);
    assert!(r.crash.is_some(), "{r:?}");
    t.after(from, "main page result 1 0 from 0");
    t.after(from, "main resumed");
    t.closed(page);
    t.main_lives();
    t.env.focus(t.window);

    // And opens again.
    let (next, page) = t.page(keycode::A, ":page PageActivity", PAGE);
    assert_ne!(next, pid);

    // A stop ends both, with their windows.
    t.env.supervisor.stop(APP).expect("stop");
    until(&t.env, APP, &[], STEP);
    t.closed(page);
    t.closed(t.window);
}

/// A process that runs for its service gets a window for an activity, and
/// goes on without it.
#[test]
fn a_services_process_shows_an_activity() {
    let Some(t) = T::new("remote-service-activity") else {
        return;
    };
    t.ask(keycode::S, ":remote service start first");
    let service = t.pid(REMOTE);
    let (pid, window) = t.page(keycode::R, ":remote RemotePage", REMOTE);
    assert_eq!(pid, service, "the service's process");
    let from = t.now();
    t.last_key(window, keycode::Y);
    t.after(from, &format!("main page result 2 5 from {pid}"));
    t.closed(window);
    t.env.focus(t.window);
    t.ask(keycode::B, "main connected");
    let who = t.ask(keycode::Q, "main who ");
    assert_eq!(who, format!("main who {service} created 1"));
    t.main_lives();
}

/// `WebView.setDataDirectorySuffix` gives a process web views of its own
/// beside the main process's.
#[test]
fn a_process_with_a_suffix_has_web_views_of_its_own() {
    let Some(t) = T::new("remote-suffix") else {
        return;
    };
    t.ask(keycode::B, "main connected");
    t.ask(keycode::W, "main web ");
    let (_, page) = t.page(keycode::A, ":page PageActivity", PAGE);
    let from = t.now();
    t.env.key(page, keycode::W);
    let r = t.after(from, ":page PageActivity web ");
    assert_eq!(r, ":page PageActivity web made");
    let data = t.env.store.data_dir(APP);
    let end = Instant::now() + STEP;
    while !["webview2", "webview2_page"]
        .iter()
        .all(|d| data.join(d).join("EBWebView").is_dir())
    {
        assert!(Instant::now() < end, "no profile of its own");
        std::thread::sleep(Duration::from_millis(50));
    }
    t.main_lives();
}
