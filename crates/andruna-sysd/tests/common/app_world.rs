//! A sysd with the framework in the test process: the Binder driver,
//! servicemanager, andruna_inputd, the package store and supervisors over
//! one data root, so that a test can start the system server again and see
//! what it kept.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_pkg::store::Store;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct World {
    pub root: PathBuf,
    pub store: Arc<Store>,
    layout: Layout,
    art: PathBuf,
    system: PathBuf,
    // Dropped in this order: the input services before servicemanager.
    _inputd: Option<InputServices>,
    _sm: KillOnDrop,
    binder: Binder,
}

fn framework_missing(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
}

impl World {
    /// A new data root for `name`, or None (reported, or a panic with
    /// `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`) when a
    /// piece is not built.
    pub fn new(name: &str) -> Option<World> {
        let (art, _) = super::guest()?;
        let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| super::repo().join(r"out\guest\x64\system-root"));
        if let Err(e) = andruna_sysd::framework_files(&art) {
            framework_missing(&format!("the framework is not staged: {e}"));
            return None;
        }
        let app = super::app_exe()?;
        let sm_cfg = match std::env::var_os("ANDRUNA_SERVICEMANAGER") {
            Some(_) => ServiceManagerConfig::locate(app.parent().unwrap()),
            None => ServiceManagerConfig::in_system_root(
                std::env::var_os("ANDRUNA_ELF")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
                &system,
            ),
        };
        let Some(sm_cfg) = sm_cfg.filter(|c| c.elf_runner.is_file()) else {
            framework_missing("servicemanager or andruna-elf is not built");
            return None;
        };
        // Inside the build tree, never outside the repository.
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("andruna-sysd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let _ = andruna_sysd::log::init(&root, "sysd");
        eprintln!("log: {}", root.join("sysd.log").display());
        let layout = Layout::new(root.clone());
        let binder = Binder::start(&format!(
            r"\\.\pipe\Andruna.binder.{name}.{}",
            std::process::id()
        ))
        .unwrap();
        let sm = KillOnDrop(
            binder
                .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
                .expect("servicemanager starts"),
        );
        assert!(binder.servicemanager_ready());
        let inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
            InputServices::start(
                &binder,
                &cfg,
                &root.join("inputd-root"),
                &InputSetup::current(),
            )
            .expect("andruna_inputd starts")
        });
        let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
        Some(World {
            root,
            store,
            layout,
            art,
            system,
            _inputd: inputd,
            _sm: sm,
            binder,
        })
    }

    /// A supervisor with no process yet; the earlier one is shut down.
    pub fn supervisor(&self) -> Arc<Supervisor> {
        let config = super::host_config(&self.root, &self.art, true).expect("host config");
        super::stage_graphics(&self.system, &config.exe);
        let supervisor = Arc::new(
            Supervisor::with(
                config,
                self.layout.clone(),
                Box::new(DatabaseStore::new(
                    self.store.clone(),
                    RecordStore::new(self.layout.clone()),
                )),
                Arc::new(Activity::new(Duration::from_secs(3600))),
            )
            .unwrap(),
        );
        supervisor.enable_framework(FrameworkRuntime::new(
            self.binder.server().clone(),
            self.system
                .join("lib64")
                .is_dir()
                .then(|| std::path::absolute(&self.system).unwrap()),
            vec!["servicemanager.ready=true".into()],
        ));
        supervisor
    }

    /// Installs `tests/<apk>`; its package name.
    pub fn install(&self, apk: &str) -> String {
        let apk = super::repo().join("tests").join(apk);
        self.store.install(&[apk]).expect("install").record.package
    }

    /// [`Self::install`], and the user allowed the app's notifications,
    /// which an app targeting API 33 asks for (ADR 0134).
    pub fn install_notifying(&self, apk: &str) -> String {
        let package = self.install(apk);
        self.store
            .update_runtime(&package, |s| {
                s.grant(andruna_pkg::permissions::POST_NOTIFICATIONS, false);
                true
            })
            .expect("allow notifications");
        package
    }

    /// The lines `package` printed as `<tag>: <line>`.
    pub fn reports(&self, package: &str, tag: &str) -> Vec<String> {
        let text = std::fs::read_to_string(self.root.join("sysd.log")).unwrap_or_default();
        let pkg = format!("package={package} ");
        let mark = format!("): {tag}: ");
        text.lines()
            .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
            .filter_map(|l| {
                let v = &l[l.find(&mark)? + mark.len()..];
                Some(v.strip_suffix('"').unwrap_or(v).to_string())
            })
            .collect()
    }

    /// Waits until the app reported `ready` after its first `before` lines;
    /// the lines since then. Panics when it reports a failure.
    pub fn wait_ready(&self, package: &str, tag: &str, before: usize) -> Vec<String> {
        let end = Instant::now() + Duration::from_secs(180);
        loop {
            let r: Vec<String> = self
                .reports(package, tag)
                .into_iter()
                .skip(before)
                .collect();
            if let Some(f) = r.iter().find(|l| l.starts_with("failed")) {
                panic!("{f} (reports: {r:?})");
            }
            if r.iter().any(|l| l == "ready") {
                return r;
            }
            assert!(Instant::now() < end, "the app did not finish: {r:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The pixel of `png` (RGB or RGBA) at `x`, `y` in thousandths of its
/// sides, as RGBA, and its size.
pub fn png_pixel(png: &[u8], x: usize, y: usize) -> ([u8; 4], (u32, u32)) {
    let mut r = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .expect("a PNG");
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).expect("PNG data");
    let n = info.color_type.samples();
    let (w, h) = (info.width as usize, info.height as usize);
    let at = ((h * y / 1000).min(h - 1) * w + (w * x / 1000).min(w - 1)) * n;
    let p = &buf[at..at + n];
    let pixel = match n {
        3 => [p[0], p[1], p[2], 255],
        4 => [p[0], p[1], p[2], p[3]],
        _ => panic!("{:?}", info.color_type),
    };
    (pixel, (info.width, info.height))
}
