//! A sysd with the system server and some installed apps, for tests that
//! drive real apps through the production path: sysd's supervisor starts
//! them, keys come from the background driver (ADR 0164), and what the
//! apps report is read from sysd's log.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use andruna_compositor::compositor::WindowId;
use andruna_compositor::drive::Gesture;
use andruna_compositor::sys::win;
use andruna_pkg::store::Store;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

/// How long an ordinary step may take.
pub const STEP: Duration = Duration::from_secs(20);

pub fn framework_missing(what: &str) {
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

/// The log `current` with what was rotated out of it before, the oldest
/// first: the tests of one file share it. Its lines keep their numbers until
/// the oldest file goes (`log::KEEP_FILES` MiB later).
fn whole_log(current: &Path) -> String {
    let old = |n| current.with_file_name(format!("sysd.{n}.log"));
    let newest_old = || std::fs::read_to_string(old(1)).unwrap_or_default();
    loop {
        let before = newest_old();
        let mut all: String = (2..=andruna_sysd::log::KEEP_FILES)
            .rev()
            .map(|n| std::fs::read_to_string(old(n)).unwrap_or_default())
            .collect();
        all += &before;
        all += &std::fs::read_to_string(current).unwrap_or_default();
        // Not while it is rotated.
        if newest_old() == before {
            return all;
        }
    }
}

/// sysd's log is set up once per process, in the data root of the first
/// test; the tests run one at a time and skip the lines of earlier ones.
static SYSD_LOG: OnceLock<PathBuf> = OnceLock::new();
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

pub struct Env {
    log: PathBuf,
    base: usize,
    /// What starts an app's report in its log ("proc: ").
    prefix: &'static str,
    pub supervisor: Arc<Supervisor>,
    pub store: Arc<Store>,
    #[allow(dead_code)] // Some tests use it.
    pub layout: Layout,
    _inputd: Option<Arc<InputServices>>,
    _sm: KillOnDrop,
    _binder: Binder,
    _turn: MutexGuard<'static, ()>,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.supervisor.shutdown();
    }
}

impl Env {
    /// sysd for `test` with `apks` installed and `window_owner` set to
    /// `owner`; `None` when the guest is not there. `prefix` starts the
    /// apps' reports.
    pub fn new(test: &str, owner: &str, apks: &[PathBuf], prefix: &'static str) -> Option<Env> {
        let turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let (art, _) = crate::common::guest()?;
        let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::common::repo().join(r"out\guest\x64\system-root"));
        if let Err(e) = andruna_sysd::framework_files(&art) {
            framework_missing(&format!("the framework is not staged: {e}"));
            return None;
        }
        let app = crate::common::app_exe()?;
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
        // Inside the build tree, never outside the repository.
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "andruna-sysd-{test}-{owner}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("system")).unwrap();
        std::fs::write(
            root.join("system").join("window-settings.txt"),
            format!("window_owner={owner}\n"),
        )
        .unwrap();
        let log = SYSD_LOG
            .get_or_init(|| {
                let _ = andruna_sysd::log::init(&root, "sysd");
                root.join("sysd.log")
            })
            .clone();
        eprintln!("log: {}", log.display());
        let layout = Layout::new(root.clone());
        let config = crate::common::host_config(&root, &art, true)?;
        crate::common::stage_graphics(&system, &config.exe);
        win::init_thread();
        let binder = Binder::start(&format!(
            r"\\.\pipe\Andruna.binder.{test}-{owner}.{}",
            std::process::id()
        ))
        .unwrap();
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
        let supervisor = Arc::new(
            Supervisor::with(
                config,
                layout.clone(),
                Box::new(DatabaseStore::new(
                    store.clone(),
                    RecordStore::new(layout.clone()),
                )),
                Arc::new(Activity::new(Duration::from_secs(3600))),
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
        for apk in apks {
            store.install(std::slice::from_ref(apk)).expect("install");
        }
        let base = whole_log(&log).lines().count();
        Some(Env {
            log,
            base,
            prefix,
            supervisor,
            store,
            layout,
            _inputd: inputd,
            _sm: sm,
            _binder: binder,
            _turn: turn,
        })
    }

    pub fn log_lines(&self) -> Vec<String> {
        whole_log(&self.log)
            .lines()
            .skip(self.base)
            .map(str::to_string)
            .collect()
    }

    /// The apps' reports so far.
    pub fn reports(&self) -> Vec<String> {
        let start = format!("): {}", self.prefix);
        self.log_lines()
            .iter()
            .filter(|l| l.contains("event=app_output"))
            .filter_map(|l| {
                let i = l.find(&start)? + start.len();
                Some(l[i..].trim_end_matches('"').to_string())
            })
            .collect()
    }

    /// Waits until a report after the first `from` starts with `what`;
    /// the report and its index.
    pub fn wait_for(&self, from: usize, what: &str, limit: Duration) -> (String, usize) {
        let end = Instant::now() + limit;
        loop {
            let all = self.reports();
            if let Some((i, l)) = all
                .iter()
                .enumerate()
                .skip(from)
                .find(|(_, l)| l.starts_with(what))
            {
                return (l.clone(), i);
            }
            assert!(
                Instant::now() < end,
                "no `{what}` within {limit:?}; reports: {:?}",
                &all[from.min(all.len())..]
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Starts `package` and waits for its first frame; its window and pid.
    pub fn open(&self, package: &str) -> (WindowId, u32) {
        let s = &self.supervisor;
        let (pid, _) = s.start(package).expect("start");
        let window = s.windows().window_of(package).expect("a task window");
        s.wait_resumed(package, Duration::from_secs(180))
            .expect("the activity resumed");
        s.windows()
            .first_frame(window, Duration::from_secs(60))
            .unwrap_or_else(|| {
                let there = s.windows().window_of(package) == Some(window);
                panic!("{package}: no first frame; its window is still there: {there}")
            });
        (window, pid)
    }

    /// Android's window focus, without Windows' (ADR 0164).
    pub fn focus(&self, window: WindowId) {
        self.supervisor
            .windows()
            .drive(window, &Gesture::Focus(true))
            .expect("focus");
    }

    pub fn key(&self, window: WindowId, code: i32) {
        self.supervisor
            .windows()
            .drive(
                window,
                &Gesture::Key {
                    code,
                    modifiers: vec![],
                },
            )
            .expect("key");
    }

    /// Ends the process `pid` from outside sysd, as the Task Manager does.
    pub fn kill(&self, pid: u32) {
        let out = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .output()
            .expect("taskkill runs");
        assert!(out.status.success(), "{out:?}");
    }
}

/// What a process holds.
#[derive(Clone, Copy, Debug)]
pub struct Counters {
    pub handles: u32,
    pub gdi_objects: u32,
    pub user_objects: u32,
}

/// What the process `pid` holds now.
pub fn counters(pid: u32) -> Counters {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::{
        GR_GDIOBJECTS, GR_USEROBJECTS, GetGuiResources, GetProcessHandleCount, OpenProcess,
        PROCESS_QUERY_INFORMATION,
    };
    // SAFETY: plain calls with a handle owned here and an out value.
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_INFORMATION, false, pid).expect("the process");
        let p = OwnedHandle::from_raw_handle(p.0);
        let process = HANDLE(p.as_raw_handle());
        let mut handles = 0;
        GetProcessHandleCount(process, &mut handles).expect("the handle count");
        Counters {
            handles,
            gdi_objects: GetGuiResources(process, GR_GDIOBJECTS),
            user_objects: GetGuiResources(process, GR_USEROBJECTS),
        }
    }
}
