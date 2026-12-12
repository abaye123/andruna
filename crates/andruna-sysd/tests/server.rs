//! The pipe server, in this test process: the real listener, server,
//! supervisor and request handling, with a client on the test thread. The
//! app processes are real (`andruna-app --host` running ART in the
//! package's AppContainer); the tests that start one skip without the ART
//! root (see `common`).

mod common;

use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::proto;
use andruna_ipc::{
    Client, Endpoint, ErrorCode, PROTOCOL_VERSION, PipeListener, PipeSecurity, Request, Response,
};
use andruna_sysd::appcontainer::Salt;
use andruna_sysd::apps::store::{DatabaseStore, InstalledPackage, Launchable, RecordStore};
use andruna_sysd::{Activity, Context, Layout, Server, Supervisor};

struct Fixture {
    endpoint: Endpoint,
    root: PathBuf,
    ctx: Arc<Context>,
    server: Option<Server>,
    salts: std::sync::Mutex<Vec<(String, Salt)>>,
}

impl Fixture {
    fn new(name: &str) -> Self {
        Self::make(name, false, true).expect("no app host needed")
    }

    /// A sysd started without `--test-dialogs`, as in the product.
    fn without_test_dialogs(name: &str) -> Self {
        Self::make(name, false, false).expect("no app host needed")
    }

    /// A fixture whose supervisor starts andruna-app with the ART root;
    /// `None` (skipped) without them.
    fn with_apps(name: &str) -> Option<Self> {
        Self::make(name, true, true)
    }

    fn make(name: &str, apps: bool, test_dialogs: bool) -> Option<Self> {
        let instance = format!("t{}-{name}", std::process::id());
        let root = andruna_sysd::appcontainer::ledger::test_data_dir(&format!("sysd-{name}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let endpoint = Endpoint::for_current_user(&instance).unwrap();
        let listener =
            PipeListener::bind(&endpoint, &PipeSecurity::current_user_only(&endpoint)).unwrap();
        let layout = Layout::new(root.clone());
        let activity = Arc::new(Activity::new(Duration::from_secs(3600)));
        let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
        let supervisor = if apps {
            let (art, _) = common::guest()?;
            let config = common::host_config(&root, &art, true)?;
            Supervisor::with(
                config,
                layout.clone(),
                Box::new(DatabaseStore::new(
                    store.clone(),
                    RecordStore::new(layout.clone()),
                )),
                activity.clone(),
            )
        } else {
            // No app host: starts fail before any process is made.
            let exe = root.join("missing").join("andruna-app.exe");
            Supervisor::new(exe, layout.clone(), activity.clone())
        };
        let supervisor = Arc::new(supervisor.unwrap());
        let ctx = Arc::new(Context {
            layout,
            activity,
            supervisor,
            store,
            started: Instant::now(),
            test_dialogs,
            test_automation: false,
            installs: Default::default(),
        });
        let server = Server::spawn(listener, ctx.clone()).unwrap();
        Some(Self {
            endpoint,
            root,
            ctx,
            server: Some(server),
            salts: std::sync::Mutex::new(vec![]),
        })
    }

    fn client(&self) -> Client {
        Client::connect(&self.endpoint, Duration::from_secs(5)).unwrap()
    }

    /// Makes a package look installed to the supervisor (its directory
    /// exists) without a database record, for the host tests.
    fn install_dir_only(&self, package: &str) {
        fs::create_dir_all(self.root.join("app").join(package)).unwrap();
    }

    /// Installs a package whose main is Faults with `args`.
    fn install_faults(&self, package: &str, args: &[&str]) {
        let (_, dex) = common::guest().unwrap();
        let salt = common::install(
            &self.ctx.layout,
            package,
            Some(&dex.join("faults.dex")),
            "Faults",
            args,
        );
        self.salts.lock().unwrap().push((package.to_string(), salt));
    }

    /// Waits until the activity counts reach `want`.
    fn wait_counts(&self, want: (u32, u32)) {
        let t = Instant::now();
        while self.ctx.activity.counts() != want {
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "counts {:?}, want {want:?}",
                self.ctx.activity.counts()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.ctx.supervisor.shutdown();
        if let Some(s) = self.server.take() {
            s.stop();
        }
        for (p, salt) in self.salts.lock().unwrap().iter() {
            let _ = andruna_sysd::appcontainer::uninstall(
                &andruna_sysd::Layout::new(self.root.clone()),
                p,
                salt,
            );
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// What the manager's picker asks sysd: the places chosen, and how the app
/// was seen to ask for its location, until its data is cleared.
#[test]
fn location_settings_say_how_the_app_asks() {
    use andruna_ipc::{LocationUses, ManualLocation};
    let f = Fixture::new("location-uses");
    let mut c = f.client();
    let mut ask = |package: &str| {
        let r = c.request(&Request::GetLocationSettings {
            package: package.into(),
        });
        match r.unwrap() {
            Response::LocationSettings { app, uses, .. } => (app, uses),
            r => panic!("{r:?}"),
        }
    };
    assert_eq!(ask("com.example.maps"), (None, LocationUses::default()));
    let location = f.ctx.supervisor.location();
    let place = ManualLocation::from_degrees(32.8, 35.0, 10, "Haifa");
    location
        .set_manual("com.example.maps", place.clone())
        .unwrap();
    location.note_use("com.example.maps", LocationUses::MICROG);
    assert_eq!(
        ask("com.example.maps"),
        (place.clone(), LocationUses::MICROG)
    );
    assert_eq!(ask("com.example.other"), (None, LocationUses::default()));
    f.ctx
        .supervisor
        .reset_package_in_framework("com.example.maps", false);
    assert_eq!(ask("com.example.maps"), (place, LocationUses::default()));
}

#[test]
fn ping_status_and_packages() {
    let f = Fixture::new("basic");
    let mut c = f.client();
    assert_eq!(c.server_pid(), std::process::id());
    assert_eq!(
        c.request(&Request::Ping).unwrap(),
        Response::Pong {
            protocol: PROTOCOL_VERSION
        }
    );
    match c.request(&Request::Status).unwrap() {
        Response::Status(s) => {
            assert_eq!(s.pid, std::process::id());
            assert_eq!(s.connections, 1);
            assert_eq!(s.hosts, 0);
            assert_eq!(s.idle_timeout_ms, 3_600_000);
            assert_eq!(s.version, env!("CARGO_PKG_VERSION"));
        }
        r => panic!("{r:?}"),
    }
    // Nothing installed: an empty list, not an invented one.
    assert_eq!(
        c.request(&Request::ListPackages).unwrap(),
        Response::Packages { packages: vec![] }
    );
    // A directory alone is not an installed package: the list comes from
    // the package database.
    f.install_dir_only("org.example.two");
    assert_eq!(
        c.request(&Request::ListPackages).unwrap(),
        Response::Packages { packages: vec![] }
    );
    // A second client is counted while open.
    let mut c2 = f.client();
    match c2.request(&Request::Status).unwrap() {
        Response::Status(s) => assert_eq!(s.connections, 2),
        r => panic!("{r:?}"),
    }
    drop(c2);
    drop(c);
    f.wait_counts((0, 0));
}

#[test]
fn start_refusals() {
    let f = Fixture::new("refuse");
    let mut c = f.client();
    let code = |r: Response| match r {
        Response::Error { code, .. } => code,
        r => panic!("{r:?}"),
    };
    let r = c
        .request(&Request::StartPackage {
            package: "com.example.missing".into(),
        })
        .unwrap();
    assert_eq!(code(r), ErrorCode::NotInstalled);
    let r = c
        .request(&Request::StartPackage {
            package: "..\\x".into(),
        })
        .unwrap();
    assert_eq!(code(r), ErrorCode::InvalidPackageName);
    let r = c
        .request(&Request::FocusWindow {
            package: "com.example.missing".into(),
        })
        .unwrap();
    assert_eq!(code(r), ErrorCode::NotRunning);
}

/// Sends `StartPackage` for `package` on its own connection; the answer
/// comes through the returned channel.
fn start_async(f: &Fixture, package: &str) -> std::sync::mpsc::Receiver<Response> {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut c = f.client();
    let package = package.to_string();
    std::thread::spawn(move || {
        let r = c.request(&Request::StartPackage { package }).unwrap();
        let _ = tx.send(r);
    });
    rx
}

/// sysd answers on its pipe before Binder, servicemanager and the framework
/// are set up (`serve`); a start in that window waits for the startup
/// instead of running a framework app without the framework, while other
/// requests are answered.
#[test]
fn start_waits_for_sysd_startup() {
    let f = Fixture::new("startup-wait");
    f.ctx.supervisor.begin_startup(Duration::from_secs(60));
    let rx = start_async(&f, "com.example.missing");
    assert!(matches!(
        f.client().request(&Request::Ping).unwrap(),
        Response::Pong { .. }
    ));
    assert!(
        rx.recv_timeout(Duration::from_millis(500)).is_err(),
        "the start was answered before the startup ended"
    );
    f.ctx.supervisor.finish_startup(true);
    match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        Response::Error { code, .. } => assert_eq!(code, ErrorCode::NotInstalled),
        r => panic!("{r:?}"),
    }
}

/// A startup that takes longer than the bound: the start is refused with
/// Busy and a message saying why, not run without the framework.
#[test]
fn start_is_refused_when_sysd_startup_takes_too_long() {
    let f = Fixture::new("startup-slow");
    f.ctx.supervisor.begin_startup(Duration::from_millis(300));
    let t = Instant::now();
    match start_async(&f, "com.example.missing")
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
    {
        Response::Error { code, message } => {
            assert_eq!(code, ErrorCode::Busy);
            assert!(message.contains("still starting"), "{message}");
        }
        r => panic!("{r:?}"),
    }
    assert!(
        t.elapsed() >= Duration::from_millis(250),
        "{:?}",
        t.elapsed()
    );
}

/// A startup that failed (sysd is going down): waiting starts are refused.
#[test]
fn start_is_refused_when_sysd_startup_failed() {
    let f = Fixture::new("startup-failed");
    f.ctx.supervisor.begin_startup(Duration::from_secs(60));
    let rx = start_async(&f, "com.example.missing");
    std::thread::sleep(Duration::from_millis(100));
    f.ctx.supervisor.finish_startup(false);
    match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        Response::Error { code, .. } => assert_eq!(code, ErrorCode::Internal),
        r => panic!("{r:?}"),
    }
}

#[test]
fn start_focus_and_exit_of_a_host() {
    let Some(f) = Fixture::with_apps("host") else {
        return;
    };
    f.install_faults("com.example.demo", &["wait"]);
    let mut c = f.client();
    let start = Request::StartPackage {
        package: "com.example.demo".into(),
    };
    let pid = match c.request(&start).unwrap() {
        Response::Started {
            pid,
            already_running: false,
        } => pid,
        r => panic!("{r:?}"),
    };
    assert_ne!(pid, std::process::id());
    assert_eq!(f.ctx.supervisor.host_pid("com.example.demo"), Some(pid));
    match c.request(&start).unwrap() {
        Response::Started {
            pid: again,
            already_running: true,
        } => assert_eq!(again, pid),
        r => panic!("{r:?}"),
    }
    // The app runs (in ART) but has no window yet: an honest answer.
    let focus = Request::FocusWindow {
        package: "com.example.demo".into(),
    };
    match c.request(&focus).unwrap() {
        Response::Error {
            code: ErrorCode::NoWindow,
            ..
        } => {}
        r => panic!("{r:?}"),
    }
    f.wait_counts((1, 1));
    // Ending the job ends the host; the supervisor notices.
    f.ctx.supervisor.shutdown();
    f.wait_counts((1, 0));
    assert_eq!(f.ctx.supervisor.host_pid("com.example.demo"), None);
}

#[test]
fn start_without_an_app_host_fails_honestly() {
    let f = Fixture::new("nohost");
    f.install_dir_only("com.example.demo");
    RecordStore::write(
        &f.ctx.layout,
        &InstalledPackage {
            name: "com.example.demo".into(),
            salt: Salt::generate().unwrap(),
            launch: Launchable::Framework,
            mode: "jit".into(),
            permissions: vec![],
            uid: None,
        },
    )
    .unwrap();
    let mut c = f.client();
    match c
        .request(&Request::StartPackage {
            package: "com.example.demo".into(),
        })
        .unwrap()
    {
        Response::Error {
            code: ErrorCode::HostStartFailed,
            message,
        } => assert!(message.contains("andruna-app.exe"), "{message}"),
        r => panic!("{r:?}"),
    }
    // Installed without a package record: also an honest failure.
    f.install_dir_only("com.example.norecord");
    match c
        .request(&Request::StartPackage {
            package: "com.example.norecord".into(),
        })
        .unwrap()
    {
        Response::Error {
            code: ErrorCode::HostStartFailed,
            message,
        } => assert!(message.contains("record"), "{message}"),
        r => panic!("{r:?}"),
    }
    f.wait_counts((1, 0));
}

/// Opens the pipe as a plain file to send hand-made frames.
fn raw(f: &Fixture) -> fs::File {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(f.endpoint.pipe_name())
        .unwrap()
}

fn read_response(file: &mut fs::File) -> Option<(u32, Response)> {
    proto::read_frame(file)
        .unwrap()
        .map(|p| Response::decode(&p).unwrap())
}

#[test]
fn protocol_errors() {
    let f = Fixture::new("proto");

    // Another protocol version: answered in ours, then closed.
    let mut p = raw(&f);
    let mut payload = Request::Ping.encode(42);
    payload[0] = 9;
    proto::write_frame(&mut p, &payload).unwrap();
    match read_response(&mut p) {
        Some((
            42,
            Response::Error {
                code: ErrorCode::UnsupportedVersion,
                ..
            },
        )) => {}
        r => panic!("{r:?}"),
    }
    assert!(read_response(&mut p).is_none(), "connection is closed");

    // An unknown request kind: answered, connection stays usable.
    drop(p);
    let mut p = raw(&f);
    let mut payload = Request::Ping.encode(7);
    payload[2] = 0x77;
    proto::write_frame(&mut p, &payload).unwrap();
    match read_response(&mut p) {
        Some((
            7,
            Response::Error {
                code: ErrorCode::UnknownRequest,
                ..
            },
        )) => {}
        r => panic!("{r:?}"),
    }
    proto::write_frame(&mut p, &Request::Ping.encode(8)).unwrap();
    assert!(matches!(
        read_response(&mut p),
        Some((8, Response::Pong { .. }))
    ));

    // A malformed body: answered, then closed.
    drop(p);
    let mut p = raw(&f);
    let mut payload = Request::Ping.encode(3);
    payload.push(0);
    proto::write_frame(&mut p, &payload).unwrap();
    assert!(matches!(
        read_response(&mut p),
        Some((
            3,
            Response::Error {
                code: ErrorCode::Malformed,
                ..
            }
        ))
    ));
    assert!(read_response(&mut p).is_none());

    // An oversized length prefix: closed without reading the body.
    drop(p);
    let mut p = raw(&f);
    p.write_all(&u32::MAX.to_le_bytes()).unwrap();
    let mut buf = [0u8; 1];
    assert!(matches!(p.read(&mut buf), Ok(0) | Err(_)));

    f.wait_counts((0, 0));
}

fn started_pid(r: Response) -> u32 {
    match r {
        Response::Started { pid, .. } => pid,
        r => panic!("{r:?}"),
    }
}

#[test]
fn a_crashed_host_is_an_event_and_waiters_are_passive() {
    use andruna_ipc::EventKind;
    let Some(f) = Fixture::with_apps("crash") else {
        return;
    };
    f.install_faults("com.example.crash", &["wait"]);
    let mut waiter = f.client();
    let (epoch, next) = match waiter
        .request(&Request::WaitEvents {
            epoch: 0,
            after: u64::MAX,
            timeout_ms: 0,
        })
        .unwrap()
    {
        Response::Events {
            epoch,
            next,
            events,
            ..
        } => {
            assert!(events.is_empty());
            (epoch, next)
        }
        r => panic!("{r:?}"),
    };
    // The waiting connection does not count as activity.
    f.wait_counts((0, 0));

    let mut c = f.client();
    let pid = started_pid(
        c.request(&Request::StartActivity {
            package: "com.example.crash".into(),
            activity: ".Main".into(),
        })
        .unwrap(),
    );
    drop(c);
    f.wait_counts((0, 1));
    // The host ends with a Windows exception code, as an access violation
    // ends it: a crash (an outside kill, `taskkill /F`, is not one).
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
        // SAFETY: the handle is opened, used once and closed here.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, false, pid).expect("open the host process");
            TerminateProcess(h, 0xC000_0005).expect("terminate");
            let _ = CloseHandle(h);
        }
    }
    let events = match waiter
        .request(&Request::WaitEvents {
            epoch,
            after: next,
            timeout_ms: 10_000,
        })
        .unwrap()
    {
        Response::Events { events, missed, .. } => {
            assert!(!missed);
            events
        }
        r => panic!("{r:?}"),
    };
    assert_eq!(events.len(), 1);
    match &events[0].kind {
        EventKind::AppCrashed {
            package,
            pid: p,
            exit_code,
            ..
        } => {
            assert_eq!(package, "com.example.crash");
            assert_eq!(*p, pid);
            assert_ne!(*exit_code, 0);
        }
        k => panic!("{k:?}"),
    }
    // The crash dialog waits for the manager (ADR 0070).
    let mut manager = f.client();
    match manager
        .request(&Request::WaitDialog {
            locale: "en".into(),
            timeout_ms: 5000,
        })
        .unwrap()
    {
        Response::Dialogs {
            dialog: Some(d), ..
        } => {
            assert_eq!(d.package, "com.example.crash");
            match d.body {
                andruna_ipc::DialogBody::Crash(c) => assert_eq!(c.pid, pid),
                b => panic!("{b:?}"),
            }
            assert_eq!(
                manager
                    .request(&Request::FinishDialog {
                        id: d.id,
                        choice: andruna_ipc::choice::CRASH_CLOSE,
                    })
                    .unwrap(),
                Response::DialogFinished
            );
        }
        r => panic!("{r:?}"),
    }
}

#[test]
fn missing_functions_are_reported_only_by_hosts() {
    use andruna_ipc::MissingFunction;
    let f = Fixture::new("missing");
    let mut c = f.client();
    // This test process is not a host: refused.
    match c
        .request(&Request::ReportMissingFunctions {
            entries: vec![MissingFunction {
                name: "lx:x".into(),
                calls: 1,
            }],
        })
        .unwrap()
    {
        Response::Error {
            code: ErrorCode::NotPermitted,
            ..
        } => {}
        r => panic!("{r:?}"),
    }
    assert_eq!(
        c.request(&Request::GetMissingFunctions {
            package: "com.example.app".into()
        })
        .unwrap(),
        Response::MissingFunctions {
            updated_ms: 0,
            entries: vec![]
        }
    );
    // What a host reported (written through the same store) is read back.
    andruna_sysd::diagnostics::add(
        &f.root.join("diagnostics"),
        "com.example.app",
        &[MissingFunction {
            name: "service:package.getInstalledModules".into(),
            calls: 3,
        }],
    )
    .unwrap();
    match c
        .request(&Request::GetMissingFunctions {
            package: "com.example.app".into(),
        })
        .unwrap()
    {
        Response::MissingFunctions {
            updated_ms,
            entries,
        } => {
            assert!(updated_ms > 0);
            assert_eq!(entries[0].calls, 3);
        }
        r => panic!("{r:?}"),
    }
    match c
        .request(&Request::GetMissingFunctions {
            package: "..".into(),
        })
        .unwrap()
    {
        Response::Error {
            code: ErrorCode::InvalidPackageName,
            ..
        } => {}
        r => panic!("{r:?}"),
    }
    match c
        .request(&Request::StartActivity {
            package: "com.example.app".into(),
            activity: "a/b".into(),
        })
        .unwrap()
    {
        Response::Error {
            code: ErrorCode::InvalidPackageName,
            ..
        } => {}
        r => panic!("{r:?}"),
    }
}

fn camera() -> andruna_ipc::DialogBody {
    andruna_ipc::DialogBody::Permission(andruna_ipc::PermissionDialog {
        group: "android.permission-group.CAMERA".into(),
        permissions: vec!["android.permission.CAMERA".into()],
        one_time: true,
        windows_location: andruna_ipc::WindowsLocation::Unknown,
    })
}

/// The test trigger queues a permission dialog; a manager connection takes
/// it (passive, as the event stream), reports it shown and answers; the
/// requester gets the choice and the time until it was shown.
#[test]
fn permission_dialog_through_the_pipe() {
    use andruna_ipc::{Dialog, DialogBody, choice};
    let f = Fixture::new("dialog");
    let mut manager = f.client();
    // Nothing queued: an empty answer after the wait.
    assert_eq!(
        manager
            .request(&Request::WaitDialog {
                locale: "he-IL".into(),
                timeout_ms: 0,
            })
            .unwrap(),
        Response::Dialogs {
            cancelled: vec![],
            dialog: None
        }
    );
    // The waiting connection does not count as activity.
    f.wait_counts((0, 0));

    let endpoint = f.endpoint.clone();
    let requester = std::thread::spawn(move || {
        let mut c = Client::connect(&endpoint, Duration::from_secs(5)).unwrap();
        c.request(&Request::RequestDialog {
            package: "com.example.camera".into(),
            body: camera(),
            timeout_ms: 20_000,
        })
        .unwrap()
    });
    let d: Dialog = match manager
        .request(&Request::WaitDialog {
            locale: "he-IL".into(),
            timeout_ms: 10_000,
        })
        .unwrap()
    {
        Response::Dialogs {
            cancelled,
            dialog: Some(d),
        } => {
            assert!(cancelled.is_empty());
            d
        }
        r => panic!("{r:?}"),
    };
    // Not installed: the package name is the label, and there is no icon.
    assert_eq!(d.package, "com.example.camera");
    assert_eq!(d.label, "com.example.camera");
    assert_eq!(d.icon_png, "");
    assert_eq!(d.body, camera());
    // Only while the requester's connection is open does sysd count it.
    f.wait_counts((1, 0));
    assert_eq!(
        manager.request(&Request::DialogShown { id: d.id }).unwrap(),
        Response::DialogShownNoted
    );
    let refused = |r: Response, want: ErrorCode| match r {
        Response::Error { code, .. } => assert_eq!(code, want),
        r => panic!("{r:?}"),
    };
    refused(
        manager
            .request(&Request::FinishDialog {
                id: d.id + 100,
                choice: choice::DENY,
            })
            .unwrap(),
        ErrorCode::UnknownDialog,
    );
    refused(
        manager
            .request(&Request::FinishDialog {
                id: d.id,
                choice: 77,
            })
            .unwrap(),
        ErrorCode::InvalidChoice,
    );
    assert_eq!(
        manager
            .request(&Request::FinishDialog {
                id: d.id,
                choice: choice::ALLOW_ONCE,
            })
            .unwrap(),
        Response::DialogFinished
    );
    match requester.join().unwrap() {
        Response::DialogResult {
            choice: c,
            shown_us,
        } => {
            assert_eq!(c, choice::ALLOW_ONCE);
            assert!(shown_us > 0);
        }
        r => panic!("{r:?}"),
    }
    // Unknown types and bad package names are refused.
    let mut c = f.client();
    refused(
        c.request(&Request::RequestDialog {
            package: "nodots".into(),
            body: camera(),
            timeout_ms: 100,
        })
        .unwrap(),
        ErrorCode::InvalidPackageName,
    );
    refused(
        c.request(&Request::RequestDialog {
            package: "a.b".into(),
            body: DialogBody::Unknown(9),
            timeout_ms: 100,
        })
        .unwrap(),
        ErrorCode::Malformed,
    );
}

/// A chooser through the pipe: its apps get names in the manager's locale
/// (a package that is not installed keeps its own), Windows' handler keeps
/// its name, and only an app that was offered is an answer.
#[test]
fn chooser_through_the_pipe() {
    use andruna_ipc::{ChooserDialog, ChooserTarget, DialogBody, choice};
    let f = Fixture::new("chooser");
    let target = |package: &str, label: &str| ChooserTarget {
        package: package.into(),
        activity: "Share".into(),
        label: label.into(),
        ..Default::default()
    };
    let asked = |mail: &str| {
        DialogBody::Chooser(ChooserDialog {
            title: "Share".into(),
            targets: vec![target("com.example.mail", mail), target("", "Outlook")],
            offer_always: true,
        })
    };
    let (endpoint, body) = (f.endpoint.clone(), asked(""));
    let requester = std::thread::spawn(move || {
        Client::connect(&endpoint, Duration::from_secs(5))
            .unwrap()
            .request(&Request::RequestDialog {
                package: "com.example.notes".into(),
                body,
                timeout_ms: 20_000,
            })
            .unwrap()
    });
    let mut manager = f.client();
    let wait = Request::WaitDialog {
        locale: "he-IL".into(),
        timeout_ms: 10_000,
    };
    let id = match manager.request(&wait).unwrap() {
        Response::Dialogs {
            dialog: Some(d), ..
        } => {
            assert_eq!(d.body, asked("com.example.mail"));
            d.id
        }
        r => panic!("{r:?}"),
    };
    let mut finish = |choice| {
        manager
            .request(&Request::FinishDialog { id, choice })
            .unwrap()
    };
    for wrong in [3, choice::CHOOSER_ALWAYS, choice::CHOOSER_ALWAYS | 2] {
        assert!(
            matches!(
                finish(wrong),
                Response::Error {
                    code: ErrorCode::InvalidChoice,
                    ..
                }
            ),
            "{wrong:#x}"
        );
    }
    let first = choice::chooser_target(0) | choice::CHOOSER_ALWAYS;
    assert_eq!(finish(first), Response::DialogFinished);
    match requester.join().unwrap() {
        Response::DialogResult { choice, .. } => assert_eq!(choice, first),
        r => panic!("{r:?}"),
    }
}

/// The requester gives up: the manager learns that its dialog was
/// cancelled; without a manager the request fails with NoDialogHost.
#[test]
fn dialog_timeouts() {
    let f = Fixture::new("dialog-timeout");
    let mut c = f.client();
    match c
        .request(&Request::RequestDialog {
            package: "a.b".into(),
            body: camera(),
            timeout_ms: 300,
        })
        .unwrap()
    {
        Response::Error { code, .. } => assert_eq!(code, ErrorCode::NoDialogHost),
        r => panic!("{r:?}"),
    }

    let endpoint = f.endpoint.clone();
    let requester = std::thread::spawn(move || {
        let mut c = Client::connect(&endpoint, Duration::from_secs(5)).unwrap();
        c.request(&Request::RequestDialog {
            package: "a.b".into(),
            body: camera(),
            timeout_ms: 1500,
        })
        .unwrap()
    });
    let mut manager = f.client();
    let id = match manager
        .request(&Request::WaitDialog {
            locale: String::new(),
            timeout_ms: 10_000,
        })
        .unwrap()
    {
        Response::Dialogs {
            dialog: Some(d), ..
        } => d.id,
        r => panic!("{r:?}"),
    };
    match requester.join().unwrap() {
        Response::Error { code, .. } => assert_eq!(code, ErrorCode::DialogTimedOut),
        r => panic!("{r:?}"),
    }
    assert_eq!(
        manager
            .request(&Request::WaitDialog {
                locale: String::new(),
                timeout_ms: 10_000,
            })
            .unwrap(),
        Response::Dialogs {
            cancelled: vec![id],
            dialog: None
        }
    );
}

/// In the product (no `--test-dialogs`) clients cannot queue dialogs.
#[test]
fn request_dialog_needs_the_test_flag() {
    let f = Fixture::without_test_dialogs("dialog-product");
    let mut c = f.client();
    match c
        .request(&Request::RequestDialog {
            package: "a.b".into(),
            body: camera(),
            timeout_ms: 100,
        })
        .unwrap()
    {
        Response::Error { code, .. } => assert_eq!(code, ErrorCode::NotPermitted),
        r => panic!("{r:?}"),
    }
}

/// A file picker through the pipe, as the manager answers it: sysd
/// grants the chosen file and the requester gets its content URI.
#[test]
fn a_file_picker_is_answered_with_paths_and_granted() {
    use andruna_ipc::{FilePickerDialog, PickerMode};
    let f = Fixture::new("picker");
    let file = f.root.join("\u{5e1}\u{5e4}\u{5e8}.txt");
    fs::write(&file, "abc").unwrap();
    let picker = andruna_ipc::DialogBody::FilePicker(FilePickerDialog {
        mode: PickerMode::Open,
        mime_types: vec!["text/plain".into()],
        patterns: vec!["*.txt".into()],
        multiple: false,
        suggested_name: String::new(),
        initial_dir: f.root.display().to_string(),
    });
    let endpoint = f.endpoint.clone();
    let body = picker.clone();
    let requester = std::thread::spawn(move || {
        let mut c = Client::connect(&endpoint, Duration::from_secs(5)).unwrap();
        c.request(&Request::RequestDialog {
            package: "com.example.notes".into(),
            body,
            timeout_ms: 20_000,
        })
        .unwrap()
    });
    let mut manager = f.client();
    let d = match manager
        .request(&Request::WaitDialog {
            locale: "en-US".into(),
            timeout_ms: 10_000,
        })
        .unwrap()
    {
        Response::Dialogs {
            dialog: Some(d), ..
        } => d,
        r => panic!("{r:?}"),
    };
    assert_eq!(d.body, picker);
    manager.request(&Request::DialogShown { id: d.id }).unwrap();
    // PICKED needs paths; two paths are too many for this picker.
    for bad in [
        Request::FinishDialog {
            id: d.id,
            choice: andruna_ipc::choice::PICKED,
        },
        Request::FinishPicker {
            id: d.id,
            paths: vec!["C:\\a".into(), "C:\\b".into()],
        },
    ] {
        match manager.request(&bad).unwrap() {
            Response::Error { code, .. } => assert_eq!(code, ErrorCode::InvalidChoice),
            r => panic!("{r:?}"),
        }
    }
    assert_eq!(
        manager
            .request(&Request::FinishPicker {
                id: d.id,
                paths: vec![file.display().to_string()],
            })
            .unwrap(),
        Response::DialogFinished
    );
    match requester.join().unwrap() {
        Response::PickResult {
            shown_us,
            documents,
        } => {
            assert!(shown_us > 0);
            assert_eq!(documents.len(), 1);
            assert!(
                documents[0]
                    .uri
                    .starts_with("content://org.andruna.documents/document/")
            );
            assert_eq!(documents[0].display_name, "\u{5e1}\u{5e4}\u{5e8}.txt");
            assert_eq!(documents[0].mime_type, "text/plain");
            assert_eq!(documents[0].size, 3);
            let (mut file, _) = f
                .ctx
                .supervisor
                .documents()
                .open("com.example.notes", &documents[0].uri, "r")
                .unwrap();
            let mut s = String::new();
            file.read_to_string(&mut s).unwrap();
            assert_eq!(s, "abc");
        }
        r => panic!("{r:?}"),
    }
}

/// The page of the saved passwords (ADR 0208) is the user's: a process
/// that is not known, or in any AppContainer, is refused, and a process in
/// an app's container cannot open sysd's pipe at all.
#[test]
fn saved_passwords_are_not_for_app_processes() {
    use andruna_sysd::appcontainer::{self, Launch};
    use std::os::windows::io::{AsHandle, AsRawHandle};

    let f = Fixture::new("passwords");
    let list = || {
        Request::Passwords(andruna_ipc::PasswordsRequest::List {
            locale: "en".into(),
        })
    };
    let refused = |pid: Option<u32>| {
        let r = f.ctx.handle_from(list(), pid);
        assert!(
            matches!(
                &r,
                Response::Error {
                    code: ErrorCode::NotPermitted,
                    ..
                }
            ),
            "{pid:?}: {r:?}"
        );
    };
    refused(None);
    refused(Some(0));
    // No such process (process ids are multiples of 4).
    refused(Some(u32::MAX));
    // Through the pipe, as the manager asks.
    let r = f.client().request(&list()).unwrap();
    assert!(matches!(r, Response::Passwords(_)), "{r:?}");

    let name = format!("org.andruna.test.passwords.p{}", std::process::id());
    let salt = Salt::generate().unwrap();
    let layout = Layout::new(f.root.join("pkg"));
    let temp = layout.root.join("tmp");
    fs::create_dir_all(&temp).unwrap();
    let sb = appcontainer::install(&layout, &name, &salt).unwrap();
    appcontainer::grant_runtime(&temp).unwrap();
    let env = appcontainer::container_environment(&temp);
    let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
    let open = format!(
        "echo started && (echo x>{}) && echo opened",
        f.endpoint.pipe_name()
    );
    // The command does open it outside a container.
    let o = std::process::Command::new(&cmd)
        .args(["/d", "/c", &open])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("opened"),
        "{o:?}"
    );
    for lpac in [false, true] {
        let (mut r, w) = std::io::pipe().unwrap();
        let args = vec!["/d".to_string(), "/c".to_string(), open.clone()];
        let p = appcontainer::launch(&Launch {
            sandbox: &sb,
            capabilities: &[],
            exe: &cmd,
            args: &args,
            stdio: [None, Some(w.as_handle()), Some(w.as_handle())],
            inherit: &[],
            job: None,
            environment: Some(&env),
            handle_env: None,
            current_dir: None,
            suspended: true,
            less_privileged: Some(lpac),
        })
        .unwrap();
        drop(w);
        // Not in the supervisor's record, as WebView2's processes are not.
        // SAFETY: a valid process handle borrowed for the call.
        let pid = unsafe {
            windows::Win32::System::Threading::GetProcessId(windows::Win32::Foundation::HANDLE(
                p.process().as_raw_handle(),
            ))
        };
        assert!(f.ctx.supervisor.package_for_pid(pid).is_none());
        refused(Some(pid));
        p.resume().unwrap();
        assert!(p.wait(Duration::from_secs(20)).unwrap().is_some());
        refused(Some(pid));
        let mut out = String::new();
        r.read_to_string(&mut out).unwrap();
        assert!(out.contains("started") && !out.contains("opened"), "{out}");
    }
    let _ = appcontainer::uninstall(&layout, &name, &salt);
}
