//! The idle stop of ADR 0132 on the production path: the andruna-sysd
//! executable with the framework installs the headless test APK, starts it
//! (the system server first), and when the app's process ends sysd keeps
//! running for the idle timeout, then stops the system server,
//! servicemanager and andruna_inputd and exits. A sysd started again
//! starts the app again, with a new system server, also after its data
//! directory was damaged (the guest directories deleted, the package's
//! access no longer inherited).
//!
//! sysd runs here as in the product: a windows-subsystem process without a
//! console, so the hosts it starts must not get a console window of their
//! own (each host says so in the log when it has one), and the framework's
//! boot image extension, when the ART root has it, must map.
//!
//! An alarm outlives that stop (ADR 0234): the test app sets one, its process
//! and sysd end, and the next sysd starts the system server for it without
//! anybody opening an app; the app's receiver gets it in a new process.
//!
//! Needs what `headless.rs` needs (the ART root with the framework and
//! `andruna-services.jar`, andruna-app, the system root with servicemanager
//! and andruna_inputd, andruna-elf). Without them the test is skipped unless
//! `ANDRUNA_REQUIRE_GUEST=1` or `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use andruna_ipc::{Client, Endpoint, Request, Response};

mod common;

const SYSD: &str = env!("CARGO_BIN_EXE_andruna-sysd");
const PACKAGE: &str = "org.andruna.headless";
/// Short enough for a test, long enough to see that sysd waits.
const IDLE: Duration = Duration::from_secs(6);
/// The instruction set directory of the boot image extension.
const EXT_DIR: &str = if cfg!(target_arch = "x86_64") {
    "x86_64"
} else {
    "arm64"
};

fn framework_missing(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
}

/// A kill-on-close job: sysd and what it started end with the test, also
/// when an assertion fails.
struct KillOnClose(windows::Win32::Foundation::HANDLE);

impl KillOnClose {
    fn new() -> Self {
        use windows::Win32::System::JobObjects::*;
        // SAFETY: an unnamed job whose handle this value owns; the info
        // struct is fully initialized and of the size passed.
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
            Self(job)
        }
    }

    fn add(&self, child: &Child) {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        // SAFETY: the job handle is live (owned by self); `child` is a live
        // process handle.
        unsafe {
            windows::Win32::System::JobObjects::AssignProcessToJobObject(
                self.0,
                HANDLE(child.as_raw_handle()),
            )
            .unwrap();
        }
    }
}

impl Drop for KillOnClose {
    fn drop(&mut self) {
        // SAFETY: the job handle is owned by this value and closed once.
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Whether process `pid` still runs after waiting up to `wait` for it to
/// end.
fn still_runs(pid: u32, wait: Duration) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: a handle opened here and closed once; a failed open means
    // the process is gone.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return false;
        };
        let r = WaitForSingleObject(h, wait.as_millis() as u32);
        let _ = CloseHandle(h);
        r == WAIT_TIMEOUT
    }
}

struct Sysd {
    instance: String,
    root: PathBuf,
    env: Vec<(&'static str, PathBuf)>,
}

impl Sysd {
    fn spawn(&self, job: &KillOnClose) -> Child {
        let mut c = Command::new(SYSD);
        c.args(["--instance", &self.instance, "--idle-timeout-ms"])
            .arg(IDLE.as_millis().to_string())
            .arg("--root")
            .arg(&self.root)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in &self.env {
            c.env(k, v);
        }
        let child = c.spawn().unwrap();
        job.add(&child);
        child
    }

    fn client(&self) -> Client {
        Client::connect(
            &Endpoint::for_current_user(&self.instance).unwrap(),
            Duration::from_secs(20),
        )
        .unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.root.join("logs").join("sysd.log")).unwrap_or_default()
    }

    /// The `pid` of the `n`th (0-based) log line with `event` (and
    /// `package`, when given).
    fn pid(&self, event: &str, package: Option<&str>, n: usize) -> Option<u32> {
        let ev = format!("event={event} ");
        let pk = package.map(|p| format!("package={p} "));
        self.log()
            .lines()
            .filter(|l| l.contains(&ev) && pk.as_ref().is_none_or(|p| l.contains(p.as_str())))
            .nth(n)?
            .split(' ')
            .find_map(|f| f.strip_prefix("pid="))?
            .parse()
            .ok()
    }

    /// Waits until the log has `n + 1` lines with `event` for `package`.
    fn wait_event(&self, event: &str, package: Option<&str>, n: usize, limit: Duration) -> u32 {
        let t = Instant::now();
        loop {
            if let Some(pid) = self.pid(event, package, n) {
                return pid;
            }
            assert!(
                t.elapsed() < limit,
                "no {event} ({n}) within {limit:?}:\n{}",
                self.log()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn start(&self) -> u32 {
        self.start_package(PACKAGE)
    }

    fn start_package(&self, package: &str) -> u32 {
        match self.client().request(&Request::StartPackage {
            package: package.into(),
        }) {
            Ok(Response::Started { pid, .. }) => pid,
            r => panic!("{r:?}\n{}", self.log()),
        }
    }
}

fn wait_exit(child: &mut Child, limit: Duration) -> Option<Instant> {
    let t = Instant::now();
    while t.elapsed() < limit {
        if child.try_wait().unwrap().is_some() {
            return Some(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

fn kill(pid: u32) {
    let out = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

/// A sysd over a new data root and the staged guest; None without it.
fn setup(name: &str) -> Option<Sysd> {
    let (art, _) = common::guest()?;
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return None;
    }
    let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return None;
    };
    let elf = std::env::var_os("ANDRUNA_ELF")
        .map(PathBuf::from)
        .unwrap_or_else(|| app.with_file_name("andruna-elf.exe"));
    if !system.join(r"bin\servicemanager").is_file() || !elf.is_file() {
        framework_missing("servicemanager or andruna-elf is not built");
        return None;
    }
    // Inside the build tree, never outside the repository.
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let config = common::host_config(&root, &art, true).unwrap();
    common::stage_graphics(&system, &config.exe);
    Some(Sysd {
        instance: format!("{name}{}", std::process::id()),
        root: root.clone(),
        env: vec![
            ("ANDRUNA_APP_EXE", config.exe.clone()),
            ("ANDRUNA_ART_ROOT", art.clone()),
            ("ANDRUNA_SYSTEM_ROOT", system.clone()),
            ("ANDRUNA_ELF", elf.clone()),
        ],
    })
}

#[test]
fn stops_after_the_last_app_and_starts_again() {
    let Some(sysd) = setup("idle") else {
        return;
    };
    let (root, art) = (sysd.root.clone(), sysd.env[1].1.clone());
    let job = KillOnClose::new();
    eprintln!("log: {}", root.join(r"logs\sysd.log").display());

    // First run: install, start, the app ends, sysd waits, then stops.
    let mut first = sysd.spawn(&job);
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\headless-activity\headless.apk");
    {
        let mut c = sysd.client();
        let r = c
            .request(&Request::InstallPackage {
                paths: vec![apk.display().to_string()],
            })
            .unwrap();
        assert!(matches!(r, Response::Installed(_)), "{r:?}");
    }
    let t = Instant::now();
    let app_pid = sysd.start();
    sysd.wait_event(
        "activity_resumed",
        Some(PACKAGE),
        0,
        Duration::from_secs(180),
    );
    eprintln!("first start to onResume: {:?}", t.elapsed());
    let server = sysd.wait_event("host_started", Some("android"), 0, Duration::from_secs(5));
    let sm = sysd.wait_event("servicemanager_started", None, 0, Duration::ZERO);
    let inputd = sysd.pid("inputd_started", None, 0);

    // The app's process ends; no client is connected.
    kill(app_pid);
    sysd.wait_event("host_exited", Some(PACKAGE), 0, Duration::from_secs(10));
    let app_ended = Instant::now();
    // Within the idle time sysd and the system server keep running, so the
    // next app starts fast.
    std::thread::sleep(IDLE / 2);
    assert!(first.try_wait().unwrap().is_none(), "sysd stopped early");
    assert!(
        still_runs(server, Duration::ZERO),
        "the system server stopped early"
    );
    let exited = wait_exit(&mut first, IDLE + Duration::from_secs(20))
        .unwrap_or_else(|| panic!("sysd did not stop when idle:\n{}", sysd.log()));
    let after = exited - app_ended;
    eprintln!("sysd exited {after:?} after the app ended (idle timeout {IDLE:?})");
    assert!(after >= IDLE, "{after:?}");
    let log = sysd.log();
    assert!(log.contains("event=idle_shutdown"), "{log}");
    assert!(log.contains("event=stopped"), "{log}");
    assert!(
        !still_runs(server, Duration::from_secs(5)),
        "the system server outlived sysd"
    );
    assert!(
        !still_runs(sm, Duration::from_secs(5)),
        "servicemanager outlived sysd"
    );
    if let Some(p) = inputd {
        assert!(
            !still_runs(p, Duration::from_secs(5)),
            "andruna_inputd outlived sysd"
        );
    }

    // The app's data directory damaged after it was made: the inner data
    // folder deleted, and the package's access taken out and put back
    // without inheritance (as `icacls /grant` without `(OI)(CI)` does), so
    // the directories sysd creates in it would not carry it. The app
    // process cannot create or reach them itself.
    let data = root.join("data").join(PACKAGE);
    std::fs::remove_dir_all(data.join("data")).unwrap();
    let user = andruna_sysd::appcontainer::current_user_sid()
        .unwrap()
        .to_string_sid();
    let pkg_sid = andruna_sysd::appcontainer::entry_security(&data)
        .unwrap()
        .unwrap()
        .allowed
        .iter()
        .map(|a| a.sid.to_string_sid())
        .find(|s| s.starts_with("S-1-15-2-"))
        .expect("the package's entry");
    andruna_sysd::appcontainer::set_descriptor(
        &data,
        &format!("D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)(A;;FA;;;{pkg_sid})"),
    )
    .unwrap();

    // Second run: the first app start after the stop works, with a new
    // system server.
    let mut second = sysd.spawn(&job);
    let t = Instant::now();
    let pid2 = sysd.start();
    sysd.wait_event(
        "activity_resumed",
        Some(PACKAGE),
        1,
        Duration::from_secs(180),
    );
    eprintln!("start after the stop to onResume: {:?}", t.elapsed());
    let server2 = sysd.wait_event("host_started", Some("android"), 1, Duration::from_secs(5));
    assert_ne!(server2, server, "a new system server");
    assert_ne!(pid2, app_pid);
    let log = sysd.log();
    assert!(
        log.contains(&format!(
            "event=appcontainer_dirs_repaired package={PACKAGE} dirs=. "
        )),
        "{log}"
    );
    assert!(data.join(r"data\system").is_dir());
    // No host had a console window (sysd has none, as in the product).
    assert!(
        !log.contains("this host process has a console window"),
        "{log}"
    );
    // The framework's boot image extension maps inside the boot image view.
    if art
        .join("framework")
        .join(EXT_DIR)
        .join("boot-framework.art")
        .is_file()
    {
        assert!(
            !log.contains("Failed to load boot image extension"),
            "{log}"
        );
    } else {
        eprintln!("no boot image extension in the ART root: its mapping not checked");
    }

    // Uninstall (removes the AppContainer profile), then end sysd.
    let r = sysd.client().request(&Request::UninstallPackage {
        package: PACKAGE.into(),
        keep_data: false,
    });
    assert!(matches!(r, Ok(Response::Uninstalled)), "{r:?}");
    let _ = second.kill();
    let _ = second.wait();
    drop(job);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_alarm_outlives_the_stop() {
    const APP: &str = "org.andruna.alarm";
    /// When the test app's alarm is due after it was set.
    const DUE: Duration = Duration::from_secs(60);
    let Some(sysd) = setup("alarmstop") else {
        return;
    };
    let job = KillOnClose::new();
    eprintln!("log: {}", sysd.root.join(r"logs\sysd.log").display());
    let mut first = sysd.spawn(&job);
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\alarm-app\alarm.apk");
    let r = sysd.client().request(&Request::InstallPackage {
        paths: vec![apk.display().to_string()],
    });
    assert!(matches!(r, Ok(Response::Installed(_))), "{r:?}");
    let pid = sysd.start_package(APP);
    let wait_line = |line: &str, limit: Duration| {
        let t = Instant::now();
        while !sysd.log().contains(line) {
            assert!(t.elapsed() < limit, "no `{line}`:\n{}", sysd.log());
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    wait_line("alarm-app: alarms set", Duration::from_secs(180));
    let set = Instant::now();
    kill(pid);
    wait_exit(&mut first, IDLE + Duration::from_secs(20))
        .unwrap_or_else(|| panic!("sysd did not stop when idle:\n{}", sysd.log()));
    assert!(set.elapsed() < DUE, "sysd stopped before the alarm was due");
    assert!(!sysd.log().contains("alarm-app: kept alarm"));

    // Windows' task would start sysd now; a test root has none.
    std::thread::sleep((DUE + Duration::from_secs(1)).saturating_sub(set.elapsed()));
    let mut second = sysd.spawn(&job);
    wait_line("alarm-app: kept alarm hello", Duration::from_secs(180));
    assert!(
        sysd.log().contains("event=system_server_for_alarm"),
        "{}",
        sysd.log()
    );
    // Delivered once, and sysd stops again by itself.
    wait_exit(&mut second, IDLE + Duration::from_secs(60))
        .unwrap_or_else(|| panic!("sysd did not stop after the alarm:\n{}", sysd.log()));
    assert_eq!(sysd.log().matches("alarm-app: kept alarm").count(), 1);
    drop(job);
    let _ = std::fs::remove_dir_all(&sysd.root);
}
