//! The andruna-sysd executable as a process: single instance, logging and
//! idle shutdown.

use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use andruna_ipc::{Client, Endpoint, Request, Response};

const SYSD: &str = env!("CARGO_BIN_EXE_andruna-sysd");

struct Instance {
    name: String,
    root: PathBuf,
}

impl Instance {
    fn new(test: &str) -> Self {
        let name = format!("p{}-{test}", std::process::id());
        let root = andruna_sysd::appcontainer::ledger::test_data_dir(&format!("sysd-{test}"));
        let _ = fs::remove_dir_all(&root);
        Self { name, root }
    }

    fn spawn(&self, idle_ms: u64) -> Child {
        Command::new(SYSD)
            .args(["--instance", &self.name, "--idle-timeout-ms"])
            .arg(idle_ms.to_string())
            .arg("--root")
            .arg(&self.root)
            .spawn()
            .unwrap()
    }

    fn endpoint(&self) -> Endpoint {
        Endpoint::for_current_user(&self.name).unwrap()
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("logs").join("sysd.log")).unwrap_or_default()
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn wait_exit(child: &mut Child, limit: Duration) -> Option<i32> {
    let t = Instant::now();
    while t.elapsed() < limit {
        if let Some(s) = child.try_wait().unwrap() {
            return s.code();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

#[test]
fn second_instance_exits_and_first_keeps_serving() {
    let inst = Instance::new("single");
    let mut first = inst.spawn(60_000);
    let mut client = Client::connect(&inst.endpoint(), Duration::from_secs(10)).unwrap();
    assert_eq!(client.server_pid(), first.id());

    let mut second = inst.spawn(60_000);
    assert_eq!(
        wait_exit(&mut second, Duration::from_secs(10)),
        Some(andruna_sysd::EXIT_ALREADY_RUNNING)
    );
    // The first one is unaffected.
    match client.request(&Request::Status).unwrap() {
        Response::Status(s) => assert_eq!(s.pid, first.id()),
        r => panic!("{r:?}"),
    }
    assert!(first.try_wait().unwrap().is_none());
    // Another instance name is independent.
    let other = Instance::new("single-other");
    let mut third = other.spawn(60_000);
    let c3 = Client::connect(&other.endpoint(), Duration::from_secs(10)).unwrap();
    assert_eq!(c3.server_pid(), third.id());

    drop(client);
    drop(c3);
    first.kill().unwrap();
    third.kill().unwrap();
    let _ = first.wait();
    let _ = third.wait();
    let log = inst.log();
    assert!(log.contains("event=ready"), "{log}");
    assert!(log.contains("event=already_running"), "{log}");
}

#[test]
fn exits_when_idle() {
    let inst = Instance::new("idle");
    let mut sysd = inst.spawn(300);
    // Read before the client disconnects: the idle time starts no earlier.
    let t = {
        // A connected client keeps it alive past the idle timeout.
        let mut c = Client::connect(&inst.endpoint(), Duration::from_secs(10)).unwrap();
        std::thread::sleep(Duration::from_millis(700));
        assert!(matches!(
            c.request(&Request::Ping).unwrap(),
            Response::Pong { .. }
        ));
        assert!(sysd.try_wait().unwrap().is_none());
        Instant::now()
    };
    assert_eq!(
        wait_exit(&mut sysd, Duration::from_secs(10)),
        Some(andruna_sysd::EXIT_OK)
    );
    assert!(
        t.elapsed() >= Duration::from_millis(250),
        "{:?}",
        t.elapsed()
    );
    let log = inst.log();
    assert!(log.contains("event=idle_shutdown"), "{log}");
    assert!(log.contains("event=stopped"), "{log}");
    // The pipe is gone with it.
    assert!(matches!(
        Client::connect(&inst.endpoint(), Duration::ZERO),
        Err(andruna_ipc::Error::NotRunning)
    ));
}

/// A kill-on-close job holding a sysd process and what it starts.
struct KillOnClose(windows::Win32::Foundation::HANDLE);

impl KillOnClose {
    fn with(child: &Child) -> Self {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::*;
        // SAFETY: an unnamed job whose handle this value owns; the info
        // struct is fully initialized and of the size passed; `child` is a
        // live process handle.
        unsafe {
            let job = CreateJobObjectW(None, windows::core::PCWSTR::null()).unwrap();
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&info) as u32,
            )
            .unwrap();
            AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())).unwrap();
            Self(job)
        }
    }
}

impl Drop for KillOnClose {
    fn drop(&mut self) {
        // SAFETY: the job handle is owned by this value and closed once.
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Found by the app sweep: sysd answers on its pipe before Binder,
/// servicemanager and the framework are set up, and a `StartPackage` in
/// that window started a framework app without the framework (it aborted on
/// a missing `/dev/binder`). Starts sysd and sends `StartPackage` as soon as
/// the pipe answers.
///
/// Always: the answer comes only after the startup ended (its last step,
/// `framework_enabled` or `framework_unavailable`, is in sysd's log). With
/// the framework staged (ART root with the framework and
/// `andruna-services.jar`, the system root with servicemanager, andruna-elf;
/// otherwise this part is skipped unless `ANDRUNA_REQUIRE_FRAMEWORK=1`): the
/// framework package's start takes the framework path, which refuses it for
/// having no uid before any process is made; without the wait it went to
/// the plain host start instead.
#[test]
fn start_right_after_launch_waits_for_the_framework() {
    let inst = Instance::new("early-start");
    let package = format!("org.andruna.test.early.p{}", std::process::id());
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let env_or = |v: &str, d: PathBuf| std::env::var_os(v).map(PathBuf::from).unwrap_or(d);
    let art = env_or("ANDRUNA_ART_ROOT", repo.join(r"out\guest\x64\art-root"));
    let system = env_or(
        "ANDRUNA_SYSTEM_ROOT",
        repo.join(r"out\guest\x64\system-root"),
    );
    let elf = env_or(
        "ANDRUNA_ELF",
        PathBuf::from(SYSD).with_file_name("andruna-elf.exe"),
    );
    let framework = match andruna_sysd::framework_files(&art) {
        Ok(()) if system.join(r"bin\servicemanager").is_file() && elf.is_file() => true,
        r => {
            let why = format!(
                "the framework part: {r:?}, servicemanager in {}, {}",
                system.display(),
                elf.display()
            );
            if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
                panic!("{why}");
            }
            eprintln!("skipped: {why}");
            false
        }
    };
    // A framework package without a uid (an install record of the test
    // kit); its profile is removed at the end.
    let salt = framework.then(|| {
        let salt = andruna_sysd::appcontainer::Salt::generate().unwrap();
        let layout = andruna_sysd::Layout::new(inst.root.clone());
        andruna_sysd::appcontainer::install(&layout, &package, &salt).unwrap();
        andruna_sysd::apps::store::RecordStore::write(
            &layout,
            &andruna_sysd::apps::store::InstalledPackage {
                name: package.clone(),
                salt: salt.clone(),
                launch: andruna_sysd::apps::store::Launchable::Framework,
                mode: "jit".into(),
                permissions: vec![],
                uid: None,
            },
        )
        .unwrap();
        salt
    });

    let mut cmd = Command::new(SYSD);
    cmd.args([
        "--instance",
        &inst.name,
        "--idle-timeout-ms",
        "60000",
        "--root",
    ])
    .arg(&inst.root);
    if framework {
        // The app host must exist for a start to get past its checks; the
        // start is refused before any process is made, so a placeholder
        // file is enough.
        let host = inst.root.join(r"install\andruna-app.exe");
        fs::create_dir_all(host.parent().unwrap()).unwrap();
        fs::write(&host, b"").unwrap();
        cmd.env("ANDRUNA_APP_EXE", &host)
            .env("ANDRUNA_ART_ROOT", &art)
            .env("ANDRUNA_SYSTEM_ROOT", &system)
            .env("ANDRUNA_ELF", &elf);
    }
    // servicemanager and andruna_inputd are plain children of sysd here:
    // they end with this job, not with sysd.
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut sysd = cmd.spawn().unwrap();
    let _job = KillOnClose::with(&sysd);
    let mut client = Client::connect(&inst.endpoint(), Duration::from_secs(10)).unwrap();
    let t = Instant::now();
    let r = client
        .request(&Request::StartPackage {
            package: package.clone(),
        })
        .unwrap();
    let answered = t.elapsed();
    let log = inst.log();
    let _ = sysd.kill();
    let _ = sysd.wait();
    if let Some(salt) = &salt {
        let _ = andruna_sysd::appcontainer::uninstall(
            &andruna_sysd::Layout::new(inst.root.clone()),
            &package,
            salt,
        );
    }
    eprintln!("answered after {answered:?}: {r:?}");
    assert!(
        log.contains("event=framework_enabled") || log.contains("event=framework_unavailable"),
        "answered before the startup ended:\n{log}"
    );
    match r {
        Response::Error { code, message } if framework => {
            assert!(log.contains("event=servicemanager_started"), "{log}");
            assert!(log.contains("event=framework_enabled"), "{log}");
            assert_eq!(code, andruna_ipc::ErrorCode::HostStartFailed, "{message}");
            assert!(message.contains("has no uid"), "{message}");
        }
        Response::Error { code, .. } => {
            assert_eq!(code, andruna_ipc::ErrorCode::NotInstalled);
        }
        r => panic!("{r:?}"),
    }
}

#[test]
fn rejects_bad_command_line() {
    let s = Command::new(SYSD).arg("--bogus").status().unwrap();
    assert_eq!(s.code(), Some(andruna_sysd::EXIT_USAGE));
}
