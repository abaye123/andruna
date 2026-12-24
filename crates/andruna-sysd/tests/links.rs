//! Links from Windows to apps (ADR 0199) through the production path: an
//! app opens its sign-in page, the test runs the command line that is
//! registered for the app's scheme, as a browser does, and the app gets the
//! link: in onNewIntent while it runs (its window in front, minimized or
//! not) and after a cold start.
//!
//! `tests/link-app/links.apk` (`org.andruna.links`) opens the page with the
//! steps of the sign-in and Custom Tabs libraries; its schemes are its own.
//! Nothing of the user's is touched: the schemes are registered under a
//! test key (`ANDRUNA_TEST_CLASSES`), which is removed at the end, and the
//! page goes to the test instead of a browser.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs, and
//! andruna-launch.exe beside andruna-sysd.exe; skipped without it unless
//! `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

#![cfg(windows)]

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_compositor::compositor::WindowId;
use andruna_compositor::drive::Gesture;
use andruna_compositor::sys::win;
use andruna_ipc::proto::links::{LINKS_OFF, LINKS_ON, LINKS_UNDECIDED};
use andruna_ipc::{
    AppLink, Client, Endpoint, ErrorCode, LinkState, PipeListener, PipeSecurity, Request, Response,
};
use andruna_pkg::sys as registry;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::links::{AppLinks, Classes, MARK, TEST_CLASSES_ENV};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Context, Layout, Server, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.links";
const SCHEME: &str = "org.andruna.links.test";
const TAKEN: &str = "org.andruna.links.taken";
const LATER: &str = "org.andruna.links.later";
/// In every link: no log line of sysd or the launcher may have it.
const SECRET: &str = "s3cretcode";
/// How long an ordinary step may take.
const STEP: Duration = Duration::from_secs(30);

fn framework_missing(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The test's registry key, removed with everything in it.
struct TestKey(String);

impl Drop for TestKey {
    fn drop(&mut self) {
        registry::delete_user_key(&self.0).expect("the test key is removed");
    }
}

struct Env {
    root: PathBuf,
    endpoint: Endpoint,
    /// App reports already looked at.
    seen: usize,
    /// What sysd would have opened in the browser.
    opened: Arc<Mutex<Vec<String>>>,
    supervisor: Arc<Supervisor>,
    server: Option<Server>,
    classes: TestKey,
    _inputd: Option<Arc<InputServices>>,
    _sm: KillOnDrop,
    _binder: Binder,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.supervisor.shutdown();
        if let Some(s) = self.server.take() {
            s.stop();
        }
    }
}

fn setup() -> Option<Env> {
    let (art, _) = common::guest()?;
    let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return None;
    }
    let app = common::app_exe()?;
    let launcher =
        Path::new(env!("CARGO_BIN_EXE_andruna-sysd")).with_file_name("andruna-launch.exe");
    if !launcher.is_file() {
        framework_missing("andruna-launch is not built");
        return None;
    }
    let sm_cfg = ServiceManagerConfig::in_system_root(
        std::env::var_os("ANDRUNA_ELF")
            .map(PathBuf::from)
            .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
        &system,
    );
    let Some(sm_cfg) = sm_cfg.filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return None;
    };
    let instance = format!("links{}", std::process::id());
    let classes = TestKey(format!(r"Software\Andruna\Tests\{instance}"));
    // SAFETY: the only test of this binary; no other thread of it reads the
    // environment yet.
    unsafe { std::env::set_var(TEST_CLASSES_ENV, &classes.0) };
    // Inside the build tree, never outside the repository.
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("andruna sysd {instance}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    eprintln!("log: {}", root.join("sysd.log").display());
    let layout = Layout::new(root.clone());
    let config = common::host_config(&root, &art, true)?;
    common::stage_graphics(&system, &config.exe);
    win::init_thread();

    let binder = Binder::start(&format!(r"\\.\pipe\Andruna.binder.{instance}")).unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    let inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
        Arc::new(
            InputServices::start(
                &binder,
                &cfg,
                &root.join("inputd-root"),
                &InputSetup::current(),
            )
            .expect("andruna_inputd starts"),
        )
    });
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
    let activity = Arc::new(Activity::new(Duration::from_secs(3600)));
    let supervisor = Arc::new(
        Supervisor::with(
            config,
            layout.clone(),
            Box::new(DatabaseStore::new(
                store.clone(),
                RecordStore::new(layout.clone()),
            )),
            activity.clone(),
        )
        .unwrap(),
    );
    supervisor.windows().set_input_services(inputd.clone());
    supervisor.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));
    let opened = Arc::new(Mutex::new(Vec::new()));
    let to = opened.clone();
    supervisor
        .uri_handoff()
        .set_opener(Arc::new(move |uri: &str| {
            to.lock().unwrap().push(uri.to_string());
            Ok(())
        }));
    supervisor.set_app_links(Arc::new(AppLinks::new(
        &layout,
        store.clone(),
        Some(Classes::for_server(&launcher, &instance, Some(&root)).expect("a test registry key")),
    )));
    let endpoint = Endpoint::for_current_user(&instance).unwrap();
    let listener =
        PipeListener::bind(&endpoint, &PipeSecurity::current_user_only(&endpoint)).unwrap();
    let server = Server::spawn(
        listener,
        Arc::new(Context {
            layout,
            activity,
            supervisor: supervisor.clone(),
            store,
            started: Instant::now(),
            test_dialogs: false,
            test_automation: false,
            installs: Default::default(),
        }),
    )
    .unwrap();
    Some(Env {
        root,
        endpoint,
        seen: 0,
        opened,
        supervisor,
        server: Some(server),
        classes,
        _inputd: inputd,
        _sm: sm,
        _binder: binder,
    })
}

impl Env {
    fn request(&self, r: &Request) -> Response {
        Client::connect(&self.endpoint, Duration::from_secs(5))
            .unwrap()
            .request(r)
            .unwrap()
    }

    fn links(&self, choice: Option<u8>) -> (u8, Vec<AppLink>) {
        let package = PACKAGE.to_string();
        let r = match choice {
            None => Request::GetAppLinks { package },
            Some(choice) => Request::SetAppLinks { package, choice },
        };
        match self.request(&r) {
            Response::AppLinks { choice, links } => (choice, links),
            r => panic!("{r:?}"),
        }
    }

    fn log_lines(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("sysd.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The app's reports so far.
    fn reports(&self) -> Vec<String> {
        self.log_lines()
            .iter()
            .filter(|l| l.contains("event=app_output"))
            .filter_map(|l| {
                let i = l.find("): links: ")? + "): links: ".len();
                Some(l[i..].trim_end_matches('"').to_string())
            })
            .collect()
    }

    /// Waits for the next report of an activity of `class` that says
    /// `what`; reports up to it count as seen. Returns the instance.
    fn wait(&mut self, class: &str, what: &str) -> String {
        let end = Instant::now() + STEP;
        loop {
            let all = self.reports();
            for (i, l) in all.iter().enumerate().skip(self.seen) {
                if let Some((name, said)) = l.split_once(' ')
                    && name.starts_with(&format!("{class}#"))
                    && said == what
                {
                    self.seen = i + 1;
                    return name.to_string();
                }
            }
            assert!(
                Instant::now() < end,
                "no `{class} {what}` within {STEP:?}; reports after the last match: {:?}",
                &all[self.seen.min(all.len())..]
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Android's window focus, without Windows' (ADR 0164), and a key.
    fn key(&self, window: WindowId, code: i32) {
        let w = self.supervisor.windows();
        w.drive(window, &Gesture::Focus(true)).expect("focus");
        w.wait_idle(window, Duration::from_millis(150), STEP)
            .expect("the window is idle");
        w.drive(
            window,
            &Gesture::Key {
                code,
                modifiers: vec![],
            },
        )
        .expect("key");
    }

    fn window(&self) -> WindowId {
        let w = self.supervisor.windows();
        let id = w.window_of(PACKAGE).expect("a task window");
        w.first_frame(id, Duration::from_secs(60))
            .expect("the first frame");
        id
    }

    fn minimized(&self, window: WindowId) -> bool {
        let h = self
            .supervisor
            .windows()
            .native_window(window)
            .expect("the window exists");
        win::is_minimized(win::Hwnd(h))
    }

    fn until(&self, what: &str, f: impl Fn(&Self) -> bool) {
        let end = Instant::now() + STEP;
        while !f(self) {
            assert!(Instant::now() < end, "not within {STEP:?}: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn command(&self, scheme: &str) -> Option<String> {
        registry::read_user_string(
            &format!(r"{}\{scheme}\shell\open\command", self.classes.0),
            "",
        )
        .ok()
    }

    /// What Windows does for a link of `scheme` a browser hands over: the
    /// registered command line with the link in place of `%1`, as it is.
    fn browse(&self, scheme: &str, uri: &str) -> Option<i32> {
        let command = self.command(scheme).expect("the scheme is registered");
        let line = command.replace("%1", uri);
        let (exe, arguments) = line[1..].split_once('"').expect("a quoted program");
        Command::new(exe)
            .raw_arg(arguments.trim_start())
            .status()
            .expect("the launcher starts")
            .code()
    }
}

#[test]
fn a_sign_in_page_returns_to_the_app() {
    let Some(mut t) = setup() else {
        return;
    };
    // Another program's scheme, registered before the app came.
    let taken = format!(r"{}\{TAKEN}", t.classes.0);
    let other = r#""C:\other.exe" "%1""#;
    registry::write_user_key(
        &format!(r"{taken}\shell\open\command"),
        &[("", registry::RegValue::Str(other))],
    )
    .unwrap();

    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\link-app\links.apk");
    match t.request(&Request::InspectPackage {
        paths: vec![apk.display().to_string()],
        locale: "en".into(),
    }) {
        Response::PackageDetails(d) => assert_eq!(d.link_schemes, [LATER, TAKEN, SCHEME]),
        r => panic!("{r:?}"),
    }
    match t.request(&Request::InstallPackage {
        paths: vec![apk.display().to_string()],
    }) {
        Response::Installed(_) => {}
        r => panic!("{r:?}"),
    }
    // Nothing is registered before the user agreed.
    assert_eq!(t.links(None).0, LINKS_UNDECIDED);
    assert_eq!(t.command(SCHEME), None);
    let state = |scheme: &str, state| AppLink {
        scheme: scheme.into(),
        state,
    };
    assert_eq!(
        t.links(Some(LINKS_ON)),
        (
            LINKS_ON,
            vec![
                state(LATER, LinkState::Off),
                state(TAKEN, LinkState::Taken),
                state(SCHEME, LinkState::Registered),
            ]
        )
    );
    assert!(t.command(SCHEME).is_some());
    assert_eq!(t.command(LATER), None, "its activity is disabled");
    assert_eq!(t.command(TAKEN).as_deref(), Some(other), "left alone");
    assert_eq!(t.command("org.andruna.links.hidden"), None, "not BROWSABLE");

    // A cold start: neither the app nor the system server runs.
    let link = |host: &str, n: u32| format!("{SCHEME}://{host}?code={SECRET}{n}&state=a%2Fb");
    let seen = |uri: &str| format!("{uri} browsable=true extras=0");
    assert_eq!(t.browse(SCHEME, &link("direct", 1)), Some(0));
    let direct = t.wait("direct", &format!("create {}", seen(&link("direct", 1))));
    assert_eq!(t.wait("direct", "resume"), direct);
    let w = t.window();

    // While it runs and is on top: the same activity (singleTop).
    assert_eq!(t.browse(SCHEME, &link("direct", 2)), Some(0));
    let newintent = |uri: &str| format!("newintent {}", seen(uri));
    assert_eq!(t.wait("direct", &newintent(&link("direct", 2))), direct);
    assert_eq!(t.wait("direct", "resume"), direct);

    // A window without the focus is asked to come forward before the link
    // counts as delivered, and does so beside it: later than the next step,
    // that would bring the minimized window back.
    t.until("the window came forward", |t| {
        let lines = t.log_lines();
        let count = |what: &str| lines.iter().filter(|l| l.contains(what)).count();
        count("event=focus_task") == count("line=\"@andruna focus ")
    });

    // Minimized: the window comes back with the link.
    assert!(t.supervisor.windows().minimize_package(PACKAGE));
    t.until("the window is minimized", |t| t.minimized(w));
    assert_eq!(t.browse(SCHEME, &link("direct", 3)), Some(0));
    assert_eq!(t.wait("direct", &newintent(&link("direct", 3))), direct);
    t.until("the window is restored", |t| !t.minimized(w));

    // The sign-in of a library: the app finds a browser (Windows'), opens
    // the page there, and the redirect reaches the activity that waits for
    // it, which answers the first screen. No second one is created.
    t.supervisor.stop(PACKAGE).expect("stop");
    t.until("the app ended", |t| {
        t.supervisor.host_pid(PACKAGE).is_none()
    });
    t.seen = t.reports().len();
    t.supervisor.start(PACKAGE).expect("start");
    let home = t.wait("home", "resume");
    let w = t.window();
    t.key(w, keycode::O);
    assert_eq!(t.wait("home", "browser true signed true tabs false"), home);
    let signin = t.wait("signin", "resume");
    t.until("the page opened", |t| !t.opened.lock().unwrap().is_empty());
    let page = t.opened.lock().unwrap().remove(0);
    assert!(
        page.starts_with("https://signin.invalid/authorize?redirect_uri=")
            && page.ends_with("&state=library"),
        "{page}"
    );
    let back = link("oauth", 4);
    assert_eq!(t.browse(SCHEME, &back), Some(0));
    t.wait("redirect", &format!("create {}", seen(&back)));
    assert_eq!(
        t.wait(
            "signin",
            &format!("newintent {back} browsable=false extras=0")
        ),
        signin
    );
    assert_eq!(t.wait("home", &format!("result 9 -1 {back}")), home);
    assert_eq!(t.wait("home", "resume"), home);

    // Without a Custom Tabs service the client library's intent is an
    // ordinary page for the browser.
    t.key(w, keycode::T);
    t.wait("home", "tabs service false bound false");
    t.wait("home", "tab opened");
    t.until("the tab's page opened", |t| {
        t.opened
            .lock()
            .unwrap()
            .iter()
            .any(|u| u.ends_with("&state=tab"))
    });

    // Links no activity takes from outside, and attempts to pass the
    // launcher options: refused, nothing starts, nothing is uninstalled.
    std::thread::sleep(Duration::from_secs(10)); // sysd's limit of links
    t.seen = t.reports().len();
    for host in ["hidden", "private", "guarded", "nothing"] {
        assert_eq!(t.browse(SCHEME, &link(host, 5)), Some(3), "{host}");
    }
    for bad in [
        format!(r#"{SCHEME}://direct" --uninstall {PACKAGE} ""#),
        format!(r#"{SCHEME}://direct" --view "{SCHEME}://direct"#),
        "--uninstall".to_string(),
        format!("{SCHEME}://direct?{}", "a".repeat(9000)),
        format!(r"{SCHEME}:\\server\share\x.exe{}", "\u{202e}\u{7f}"),
    ] {
        assert_ne!(t.browse(SCHEME, &bad), Some(0), "{bad:.60}");
    }
    assert_eq!(t.reports().len(), t.seen, "{:?}", &t.reports()[t.seen..]);
    assert!(matches!(
        t.request(&Request::OpenLink {
            package: "org.example.other".into(),
            uri: link("direct", 6),
        }),
        Response::Error {
            code: ErrorCode::NotInstalled,
            ..
        }
    ));

    // The app enables and disables a link's activity.
    t.key(w, keycode::E);
    t.until("the scheme is registered", |t| t.command(LATER).is_some());
    t.key(w, keycode::X);
    t.until("the scheme is removed", |t| t.command(LATER).is_none());

    // The user turns links off, on again, and uninstalls the app.
    assert_eq!(t.links(Some(LINKS_OFF)).0, LINKS_OFF);
    assert_eq!(t.command(SCHEME), None);
    assert!(matches!(
        t.request(&Request::OpenLink {
            package: String::new(),
            uri: link("direct", 7),
        }),
        Response::Error {
            code: ErrorCode::NotInstalled,
            ..
        }
    ));
    t.links(Some(LINKS_ON));
    assert!(t.command(SCHEME).is_some());
    let key = format!(r"{}\{SCHEME}", t.classes.0);
    assert!(registry::read_user_string(&key, MARK).is_ok());
    match t.request(&Request::UninstallPackage {
        package: PACKAGE.into(),
        keep_data: false,
    }) {
        Response::Uninstalled => {}
        r => panic!("{r:?}"),
    }
    assert!(!registry::user_key_exists(&key), "the scheme is removed");
    assert_eq!(t.command(TAKEN).as_deref(), Some(other), "left alone");

    // No part of a link in what sysd, the system server and the launcher
    // log; only the app's own reports have them.
    for l in t.log_lines() {
        assert!(
            !l.contains(SECRET) || l.contains("): links: "),
            "a link in the log: {l}"
        );
        assert!(!l.contains("event=app_crashed"), "a crash: {l}");
    }
    for e in std::fs::read_dir(&t.root).unwrap().flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "log") && p.file_name().unwrap() != "sysd.log" {
            let text = String::from_utf8_lossy(&std::fs::read(&p).unwrap()).into_owned();
            assert!(!text.contains(SECRET), "a link in {}", p.display());
        }
    }
}
