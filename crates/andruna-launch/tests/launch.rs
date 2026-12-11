//! The launcher executable end to end: it starts the real andruna-sysd when
//! none runs, waits for its ready signal, sends start-package and exits.
//!
//! andruna-sysd.exe must be built next to andruna-launch.exe, which
//! `cargo test --workspace` does (sysd has integration tests, so its binary
//! is built too). The test that starts an app needs andruna-app and the
//! ART root (`ANDRUNA_ART_ROOT`, default `out/guest/x64/art-root`) and the
//! test dex files (`ANDRUNA_TEST_DEX`, default `out/s1/java`); without them
//! it reports that and passes, unless `ANDRUNA_REQUIRE_GUEST=1`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use andruna_ipc::{Client, Endpoint, Request, Response};

const LAUNCH: &str = env!("CARGO_BIN_EXE_andruna-launch");

fn sysd_exe() -> PathBuf {
    let p = Path::new(LAUNCH).with_file_name("andruna-sysd.exe");
    assert!(
        p.is_file(),
        "{} is missing; build the workspace (cargo test --workspace) first",
        p.display()
    );
    p
}

/// The other tests start sysd processes in parallel; the starting
/// window's timing test runs alone (it takes this for writing).
static TIMING: std::sync::RwLock<()> = std::sync::RwLock::new(());

struct Env {
    /// Shared with other tests, exclusive for a timing test.
    _timing: Timing,
    instance: String,
    root: PathBuf,
    /// The app host and ART root sysd uses (development overrides).
    apps: Option<(PathBuf, PathBuf)>,
    packages: Vec<(String, andruna_sysd::appcontainer::Salt)>,
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// andruna-app (copied into an install directory under `root`), the ART
/// root and the dex directory, or None.
fn guest(root: &Path) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let art = std::env::var_os("ANDRUNA_ART_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join(r"out\guest\x64\art-root"));
    let dex = std::env::var_os("ANDRUNA_TEST_DEX")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join(r"out\s1\java"));
    let app = std::env::var_os("ANDRUNA_APP_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(LAUNCH).with_file_name("andruna-app.exe"));
    if !art.join(r"lib64\libart.so").is_file()
        || !dex.join("faults.dex").is_file()
        || !app.is_file()
    {
        if std::env::var_os("ANDRUNA_REQUIRE_GUEST").is_some() {
            panic!("the ART root, the test dex files or andruna-app is missing");
        }
        eprintln!("skipped: the ART root, the test dex files or andruna-app is missing");
        return None;
    }
    let install = root.join("install");
    fs::create_dir_all(&install).unwrap();
    let exe = install.join("andruna-app.exe");
    fs::copy(&app, &exe).unwrap();
    Some((exe, std::path::absolute(art).unwrap(), dex))
}

impl Env {
    fn new(test: &str) -> Self {
        let read = TIMING.read().unwrap_or_else(|e| e.into_inner());
        Self::with(test, Timing::Shared(read))
    }

    /// An environment for a test that measures time: no other test runs.
    fn alone(test: &str) -> Self {
        let write = TIMING.write().unwrap_or_else(|e| e.into_inner());
        Self::with(test, Timing::Alone(write))
    }

    fn with(test: &str, timing: Timing) -> Self {
        sysd_exe();
        let instance = format!("l{}-{test}", std::process::id());
        let root = andruna_sysd::appcontainer::ledger::test_data_dir(&format!("launch-{test}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self {
            _timing: timing,
            instance,
            root,
            apps: None,
            packages: vec![],
        }
    }

    /// Installs a package whose main is Faults with `args` (it waits), as
    /// the package manager will. False when the guest is not built.
    fn install_app(&mut self, package: &str, args: &[&str]) -> bool {
        use andruna_sysd::apps::store::{InstalledPackage, Launchable, RecordStore};
        use andruna_sysd::{Layout, appcontainer};
        let Some((exe, art, dex)) = guest(&self.root) else {
            return false;
        };
        let layout = Layout::new(self.root.clone());
        let salt = appcontainer::Salt::generate().unwrap();
        appcontainer::install(&layout, package, &salt).unwrap();
        let code = appcontainer::app_dir(&layout, package).join("faults.dex");
        fs::copy(dex.join("faults.dex"), &code).unwrap();
        RecordStore::write(
            &layout,
            &InstalledPackage {
                name: package.into(),
                salt: salt.clone(),
                launch: Launchable::Main {
                    code: vec![code],
                    class: "Faults".into(),
                    args: args.iter().map(|a| a.to_string()).collect(),
                },
                mode: "jit".into(),
                permissions: vec![],
                uid: None,
            },
        )
        .unwrap();
        self.packages.push((package.into(), salt));
        self.apps = Some((exe, art));
        true
    }

    fn launch(&self, package: &str) -> Output {
        self.command(package).output().unwrap()
    }

    fn command(&self, package: &str) -> Command {
        let mut c = Command::new(LAUNCH);
        c.args(["--quiet", "--instance", &self.instance, "--root"])
            .arg(&self.root)
            .arg(package);
        // The sysd the launcher starts inherits these.
        if let Some((exe, art)) = &self.apps {
            c.env("ANDRUNA_APP_EXE", exe).env("ANDRUNA_ART_ROOT", art);
        }
        c
    }

    fn client(&self) -> Option<Client> {
        Client::connect(
            &Endpoint::for_current_user(&self.instance).unwrap(),
            Duration::ZERO,
        )
        .ok()
    }

    fn status(&self) -> andruna_ipc::Status {
        match self.client().unwrap().request(&Request::Status).unwrap() {
            Response::Status(s) => s,
            r => panic!("{r:?}"),
        }
    }
}

impl Env {
    /// Ends the sysd a launch started, if one runs.
    fn end_sysd(&self) {
        // Ending sysd ends its job and with it the hosts.
        if let Some(c) = self.client() {
            let pid = c.server_pid();
            drop(c);
            let _ = Command::new("taskkill")
                .args(["/F", "/PID", &pid.to_string()])
                .output();
        }
        let t = Instant::now();
        while self.client().is_some() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.end_sysd();
        for (p, salt) in &self.packages {
            let _ = andruna_sysd::appcontainer::uninstall(
                &andruna_sysd::Layout::new(self.root.clone()),
                p,
                salt,
            );
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A guard held for a test's whole run (only kept, never read).
#[allow(dead_code)]
enum Timing {
    Shared(std::sync::RwLockReadGuard<'static, ()>),
    Alone(std::sync::RwLockWriteGuard<'static, ()>),
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn starts_sysd_then_reuses_it() {
    let mut env = Env::new("start");
    if !env.install_app("com.example.demo", &["wait"]) {
        return;
    }
    assert!(env.client().is_none(), "no sysd before the first launch");

    let t = Instant::now();
    let out = env.launch("com.example.demo");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    eprintln!(
        "cold launch (sysd start + host start) took {:?}",
        t.elapsed()
    );

    let s = env.status();
    assert_eq!(s.hosts, 1);
    let sysd_pid = s.pid;

    // sysd runs the launcher's own sibling executable.
    let t = Instant::now();
    let out = env.launch("com.example.demo");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    eprintln!("warm launch (already running) took {:?}", t.elapsed());
    let s = env.status();
    assert_eq!(s.pid, sysd_pid, "the same sysd served the second launch");
    assert_eq!(s.hosts, 1, "the running app was focused, not started again");

    // The app's own output reaches sysd's log once ART runs it.
    let t = Instant::now();
    let log = loop {
        let log = fs::read_to_string(env.root.join("logs").join("sysd.log")).unwrap();
        if log.contains("faults: waiting") || t.elapsed() > Duration::from_secs(30) {
            break log;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(log.contains("event=host_started"), "{log}");
    assert!(log.contains("faults: waiting"), "{log}");
}

/// ADR 0132: sysd stops on its own the idle timeout after the last app
/// ended, and the launcher starts it again for the next app. The timeout
/// is shortened through sysd's test-only override, which the sysd the
/// launcher starts inherits.
#[test]
fn starts_sysd_again_after_it_stopped_when_idle() {
    let mut env = Env::new("idle");
    // Without arguments the test program runs briefly and exits.
    if !env.install_app("com.example.brief", &[]) {
        return;
    }
    let idle_ms = 2000;
    let launch = |env: &Env| {
        let out = env
            .command("com.example.brief")
            .env(andruna_sysd::IDLE_TIMEOUT_ENV, idle_ms.to_string())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    };
    launch(&env);
    let s = env.status();
    assert_eq!(s.idle_timeout_ms, idle_ms, "the override reached sysd");
    let first = s.pid;

    // The app ends and nothing is connected: sysd stops by itself. Watched
    // through its log: a connection to ask would count as activity.
    let read_log = || fs::read_to_string(env.root.join("logs").join("sysd.log")).unwrap();
    let t = Instant::now();
    while !read_log().contains("event=stopped") {
        assert!(
            t.elapsed() < Duration::from_secs(60),
            "sysd did not stop when idle:\n{}",
            read_log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // Its pipe closes as it exits.
    while env.client().is_some() {
        assert!(t.elapsed() < Duration::from_secs(70), "sysd did not exit");
        std::thread::sleep(Duration::from_millis(100));
    }
    let log = read_log();
    assert!(log.contains("event=idle_shutdown"), "{log}");
    assert!(log.contains("event=host_exited"), "{log}");

    // The next launch starts a new sysd, which starts the app.
    launch(&env);
    let log = fs::read_to_string(env.root.join("logs").join("sysd.log")).unwrap();
    assert_eq!(log.matches("event=host_started").count(), 2, "{log}");
    if let Some(c) = env.client() {
        assert_ne!(c.server_pid(), first, "a new sysd");
    }
}

#[test]
fn reports_a_package_that_is_not_installed() {
    let env = Env::new("missing");
    let out = env.launch("com.example.missing");
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("not installed"), "{}", stderr(&out));

    // The launcher's own log says what was asked and why it failed; sysd's
    // log has the request as it arrived.
    let launch = fs::read_to_string(env.root.join("logs").join("launch.log")).unwrap();
    let lines: Vec<&str> = launch.lines().collect();
    assert!(
        lines[0].contains("event=launch package=com.example.missing action=start"),
        "{launch}"
    );
    assert!(
        lines.iter().any(|l| l.contains("event=sysd_started pid=")),
        "{launch}"
    );
    let failed = lines.last().unwrap();
    assert!(failed.contains("level=error"), "{launch}");
    assert!(
        failed.contains(
            "event=launch_failed error=not_installed exit=3 package=com.example.missing detail="
        ),
        "{launch}"
    );
    let sysd = fs::read_to_string(env.root.join("logs").join("sysd.log")).unwrap();
    let request = sysd
        .lines()
        .find(|l| l.contains("event=start_request"))
        .unwrap_or_else(|| panic!("no start_request:\n{sysd}"));
    assert!(request.contains("level=info"), "{request}");
    assert!(request.contains("package=com.example.missing"), "{request}");
    assert!(request.contains("source=StartPackage"), "{request}");
    assert!(request.contains("background=false"), "{request}");
    assert!(!request.contains("client_pid=\"\""), "{request}");
}

#[test]
fn uninstalls_quietly() {
    use andruna_pkg::testkit::apk::ApkSpec;
    use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};
    let env = Env::new("uninstall");
    let uninstall = |package: &str| {
        Command::new(LAUNCH)
            .args([
                "--quiet",
                "--uninstall",
                "--instance",
                &env.instance,
                "--root",
            ])
            .arg(&env.root)
            .arg(package)
            .output()
            .unwrap()
    };
    // Not installed: refused; this also started sysd.
    let out = uninstall("org.example.gone");
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("not installed"), "{}", stderr(&out));

    let key = TestKey::generate(KeyKind::P256, "launch test");
    let apk = env.root.join("app.apk");
    fs::write(
        &apk,
        ApkSpec::new("org.example.gone").build(&SignConfig::new(key)),
    )
    .unwrap();
    let mut c = env.client().unwrap();
    let r = c
        .request(&Request::InstallPackage {
            paths: vec![apk.display().to_string()],
        })
        .unwrap();
    assert!(matches!(r, Response::Installed(_)), "{r:?}");

    let out = uninstall("org.example.gone");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        c.request(&Request::ListPackages).unwrap(),
        Response::Packages { packages: vec![] }
    );
    // `<package>/<activity>` is not a valid uninstall target.
    let out = uninstall("org.example.gone/.Main");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
}

#[test]
fn rejects_bad_command_lines_without_starting_sysd() {
    let env = Env::new("usage");
    let out = env.launch("not a package");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("not a valid Android package name"));
    let out = env.launch("com.example.demo/not an activity");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("not a valid activity name"));

    let out = Command::new(LAUNCH).arg("--quiet").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("Usage"));
    for bad in ["x", "1:7", "1:zz", "1:ff", ""] {
        let out = env
            .command("com.example.demo")
            .args(["--notification", bad])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{bad}: {}", stderr(&out));
    }
    for bad in [
        &["--action", "1:a"][..],
        &["--notification", "1", "--action", "1"],
        &["--notification", "1", "--action", "256:a"],
        &["--notification", "1", "--action", "1:x"],
        &["--notification", "1", "--reply-stdin"],
    ] {
        let out = env.command("com.example.demo").args(bad).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{bad:?}: {}", stderr(&out));
    }
    assert!(env.client().is_none());
}

/// A press on a button without a system server that knows its notification
/// opens the app too, and the typed text is in no log.
#[test]
fn a_press_on_an_old_notification_opens_the_app() {
    let mut env = Env::new("press");
    if !env.install_app("com.example.demo", &["wait"]) {
        return;
    }
    let press = |text: &[u8]| {
        use std::io::Write;
        let mut child = env
            .command("com.example.demo")
            .args(["--notification", "7", "--action", "0:ab", "--reply-stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A launcher that refuses may be gone before it read all.
        let _ = child.stdin.take().unwrap().write_all(text);
        child.wait_with_output().unwrap()
    };
    for _ in 0..2 {
        let out = press("typed-secret \u{5d0}".as_bytes());
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        assert_eq!(env.status().hosts, 1);
    }
    for bad in [&b"\xff"[..], &vec![b'x'; andruna_ipc::MAX_REPLY + 1]] {
        assert_eq!(press(bad).status.code(), Some(1));
    }
    let read = |f: &str| fs::read_to_string(env.root.join("logs").join(f)).unwrap_or_default();
    let (sysd, launch) = (read("sysd.log"), read("launch.log"));
    assert!(sysd.contains("source=PressNotificationAction"), "{sysd}");
    assert!(launch.contains("notification_action=0"), "{launch}");
    assert!(!sysd.contains("secret") && !launch.contains("secret"));
}

/// A click on a notification without a system server that knows it opens
/// the app, whether sysd runs or not.
#[test]
fn a_click_on_an_old_notification_opens_the_app() {
    let mut env = Env::new("click");
    if !env.install_app("com.example.demo", &["wait"]) {
        return;
    }
    let click = |env: &Env| {
        let out = env
            .command("com.example.demo")
            .args(["--notification", "-5:742031"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        assert_eq!(env.status().hosts, 1);
    };
    click(&env);
    click(&env);
    let log = fs::read_to_string(env.root.join("logs").join("sysd.log")).unwrap_or_default();
    assert!(log.contains("source=ClickNotification"), "{log}");
}

#[test]
fn concurrent_launches_share_one_sysd() {
    let mut env = Env::new("race");
    if !env.install_app("com.example.a", &["wait"]) || !env.install_app("com.example.b", &["wait"])
    {
        return;
    }
    let a = {
        let mut c = env.command("com.example.a");
        std::thread::spawn(move || c.output().unwrap())
    };
    let b = env.launch("com.example.b");
    let a = a.join().unwrap();
    assert_eq!(a.status.code(), Some(0), "{}", stderr(&a));
    assert_eq!(b.status.code(), Some(0), "{}", stderr(&b));
    assert_eq!(env.status().hosts, 2);
}

#[test]
fn starts_one_activity() {
    let mut env = Env::new("activity");
    if !env.install_app("com.example.demo", &["wait"]) {
        return;
    }
    let out = env.launch("com.example.demo/.SettingsActivity");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(env.status().hosts, 1);
    // sysd logs the activity the app was started for (a main-class app
    // has no activities; the framework entry receives it).
    let log = fs::read_to_string(env.root.join("logs").join("sysd.log")).unwrap_or_default();
    assert!(log.contains("activity=.SettingsActivity"), "{log}");
}

/// The starting window (ADR 0165) shows within 300 ms of the launcher's
/// start, before sysd answers, with the package's AppUserModelID and the
/// background its install cached; a start that fails closes it (and
/// reports the failure).
#[test]
fn shows_the_starting_window_at_once() {
    use andruna_compositor::sys::shell;
    let env = Env::alone("starting");
    let package = "com.example.starting";
    // An install's cache without a package record: the start fails
    // after the window showed.
    let dir = env.root.join("app").join(package);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(andruna_pkg::theme::FILE_NAME),
        "background=C62828\nbackground.night=C62828\nlabel=Starting\n",
    )
    .unwrap();
    let id = andruna_pkg::desktop::app_user_model_id(package);
    assert!(shell::find_window(&id).is_none());
    // Up to three launches, each checked in full: the first after the
    // other tests may pay for their sysd processes still exiting and for
    // cold file caches; the bound must hold for one of them.
    let mut times = Vec::new();
    for _ in 0..3 {
        let shown = launch_with_starting_window(&env, package, &id);
        times.push(shown.as_millis());
        if shown < Duration::from_millis(300) {
            return;
        }
        // With sysd running the launcher shows no window of its own.
        env.end_sysd();
    }
    panic!("the starting window took {times:?} ms");
}

/// Launches `package`, whose start fails, and checks its starting
/// window; returns how long the window took to show.
fn launch_with_starting_window(env: &Env, package: &str, id: &str) -> Duration {
    use andruna_compositor::sys::{capture, shell, win};
    let t = Instant::now();
    let child = env.command(package).spawn().unwrap();
    let h = loop {
        if let Some(h) = shell::find_window(id) {
            break win::Hwnd(h);
        }
        assert!(t.elapsed() < Duration::from_secs(5), "no starting window");
        std::thread::sleep(Duration::from_millis(1));
    };
    let shown = t.elapsed();
    eprintln!("starting window after {} ms", shown.as_millis());
    // Its content is the cached background.
    let mut center = [0u8; 3];
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end && shell::find_window(id).is_some() {
        let r = win::window_rect(h);
        if let Ok(img) = capture::window(h, r.width(), r.height()) {
            let i = ((img.height / 2 * img.width + img.width / 2) * 4) as usize;
            center = [img.bgra[i + 2], img.bgra[i + 1], img.bgra[i]];
            if center == [0xC6, 0x28, 0x28] {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(center, [0xC6, 0x28, 0x28]);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(shell::find_window(id).is_none());
    shown
}
