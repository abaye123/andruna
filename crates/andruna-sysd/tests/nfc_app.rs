//! Contactless cards through the real guest (ADR 0230): the test APK
//! (tests/nfc-app) reads a card in reader mode and by foreground dispatch
//! with IsoDep, on a card reader made by this test (the PC's readers are
//! not used). Without a reader there is no NFC: no feature, no adapter.
//!
//! Needs what crates/andruna-sysd/tests/audio_app.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use andruna_nfc::pcsc::{Card, Error, ReaderState, Readers};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::wm::{TaskChange, TaskWindowState};
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.nfc";
/// SELECT of the application F0 01, as the app sends it.
const SELECT: [u8; 8] = [0, 0xa4, 4, 0, 2, 0xf0, 1, 0];

/// A reader with at most one card, or (without `reader`) a PC without one.
#[derive(Default)]
struct Bench {
    reader: Mutex<Option<ReaderState>>,
    changed: Condvar,
}

impl Bench {
    fn put(&self) {
        let mut g = self.reader.lock().unwrap();
        let r = g.as_mut().unwrap();
        r.present = true;
        r.count += 1;
        r.atr = vec![0x3b, 0x81, 0x80, 0x01, 0x80, 0x80];
        self.changed.notify_all();
    }

    fn take(&self) {
        let mut g = self.reader.lock().unwrap();
        let r = g.as_mut().unwrap();
        r.present = false;
        r.count += 1;
        r.atr.clear();
        self.changed.notify_all();
    }

    fn holds(&self, count: u16) -> bool {
        let g = self.reader.lock().unwrap();
        g.as_ref().is_some_and(|r| r.present && r.count == count)
    }
}

struct TestReaders(Arc<Bench>);

impl Readers for TestReaders {
    fn wait(&self, last: &[ReaderState], timeout: Duration) -> Result<Vec<ReaderState>, Error> {
        let g = self.0.reader.lock().unwrap();
        let (g, _) = self
            .0
            .changed
            .wait_timeout_while(g, timeout, |r| r.as_slice() == last)
            .unwrap();
        Ok(g.iter().cloned().collect())
    }

    fn connect(&self, _reader: &str) -> Result<Box<dyn Card>, Error> {
        let count = self
            .0
            .reader
            .lock()
            .unwrap()
            .as_ref()
            .ok_or(Error::Lost)?
            .count;
        Ok(Box::new(TestCard(self.0.clone(), count)))
    }
}

/// A type A card with one application.
struct TestCard(Arc<Bench>, u16);

impl Card for TestCard {
    fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>, Error> {
        if !self.0.holds(self.1) {
            return Err(Error::Lost);
        }
        Ok(match apdu {
            [0xff, 0xca, 0, ..] => vec![0x08, 0x11, 0x22, 0x33, 0x90, 0],
            [0xff, 0xca, 1, ..] => vec![6, 0x75, 0x77, 0x81, 0x02, 0x80, 0x90, 0],
            a if a == SELECT => vec![0x6f, 0, 0x90, 0],
            _ => vec![0x6d, 0],
        })
    }

    fn reset(&mut self) -> Result<(), Error> {
        if self.0.holds(self.1) {
            Ok(())
        } else {
            Err(Error::Lost)
        }
    }
}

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

/// The app's events in sysd's log: "nfc-app: <event> at <ms> ms".
fn events(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| {
            let s = l.split("nfc-app: ").nth(1)?;
            Some(s.rsplit_once(" at ")?.0.to_string())
        })
        .collect()
}

struct Run {
    sup: Arc<Supervisor>,
    log_file: PathBuf,
    /// Events of earlier steps.
    skip: usize,
}

impl Run {
    /// Waits for an event of this run that starts with `want`, with the
    /// app's window told as focused (the desktop of a test may be locked).
    fn wait(&self, want: &str, secs: u64) -> Vec<String> {
        let t = Instant::now();
        loop {
            if let Some(s) = self.sup.system_server() {
                let pid = self.sup.host_pid(PACKAGE).unwrap_or(0);
                let run = andruna_sysd::processes::Run::new(PACKAGE, PACKAGE, pid);
                let run = andruna_sysd::task_windows::WindowRun::first(run);
                let _ = s.task_changed(&run, &TaskChange::State(TaskWindowState::Focused));
            }
            let log = std::fs::read_to_string(&self.log_file).unwrap_or_default();
            assert!(
                !log.contains(&format!("event=app_crashed package={PACKAGE}")),
                "the app crashed:\n{log}"
            );
            let seen = events(&log).split_off(self.skip);
            if seen.iter().any(|e| e.starts_with(want)) {
                return seen;
            }
            assert!(
                t.elapsed() < Duration::from_secs(secs),
                "no `{want}` within {secs} s; seen {seen:?}"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn find<'a>(seen: &'a [String], prefix: &str) -> &'a str {
    seen.iter()
        .find(|e| e.starts_with(prefix))
        .unwrap_or_else(|| panic!("no `{prefix}`; seen {seen:?}"))
}

#[test]
fn an_app_reads_a_card_on_the_pcs_reader() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system: PathBuf = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return;
    };
    let Some(sm_cfg) = ServiceManagerConfig::in_system_root(
        std::env::var_os("ANDRUNA_ELF")
            .map(PathBuf::from)
            .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
        &system,
    )
    .filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return;
    };
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-nfc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let _ = andruna_sysd::log::init(&base, "sysd");
    let log_file = base.join("sysd.log");
    eprintln!("log: {}", log_file.display());

    let mut skip = 0;
    for with_reader in [false, true] {
        let root = base.join(if with_reader { "reader" } else { "none" });
        std::fs::create_dir_all(&root).unwrap();
        let layout = Layout::new(root.clone());
        let Some(config) = common::host_config(&root, &art, true) else {
            return;
        };
        common::stage_graphics(&system, &config.exe);
        let binder = Binder::start(&format!(
            r"\\.\pipe\Andruna.binder.nfc.{}.{with_reader}",
            std::process::id()
        ))
        .unwrap();
        let _sm = KillOnDrop(
            binder
                .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
                .expect("servicemanager starts"),
        );
        assert!(binder.servicemanager_ready());
        let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
        let sup = Arc::new(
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
        let bench = Arc::new(Bench::default());
        if with_reader {
            *bench.reader.lock().unwrap() = Some(ReaderState {
                name: "Test PICC 0".into(),
                contactless: true,
                present: false,
                count: 0,
                atr: Vec::new(),
            });
        }
        sup.set_nfc_readers(Arc::new(TestReaders(bench.clone())));
        sup.enable_framework(FrameworkRuntime::new(
            binder.server().clone(),
            system
                .join("lib64")
                .is_dir()
                .then(|| std::path::absolute(&system).unwrap()),
            vec!["servicemanager.ready=true".into()],
        ));
        let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\nfc-app\nfc.apk");
        let report = store.install(&[apk]).expect("install");
        assert_eq!(report.record.package, PACKAGE);
        let (pid, _) = sup.start(PACKAGE).expect("start");
        let run = Run {
            sup: sup.clone(),
            log_file: log_file.clone(),
            skip,
        };

        if with_reader {
            let seen = run.wait("reader mode", 120);
            assert_eq!(find(&seen, "features "), "features nfc=true hce=false");
            assert_eq!(find(&seen, "adapter "), "adapter enabled=true");
            bench.put();
            let seen = run.wait("select ", 30);
            assert_eq!(find(&seen, "tag "), "tag id=08112233 techs=[IsoDep,NfcA]");
            assert_eq!(find(&seen, "card "), "card hist=80 sak=32");
            assert_eq!(find(&seen, "select "), "select 6f009000");
            bench.take();
            let seen = run.wait("foreground dispatch", 30);
            assert_eq!(
                find(&seen, "lost "),
                "lost TagLostException connected=false"
            );
            bench.put();
            let seen = run.wait("done", 30);
            assert_eq!(
                find(&seen, "intent "),
                "intent android.nfc.action.TECH_DISCOVERED id=08112233"
            );
            assert_eq!(find(&seen, "dispatched "), "dispatched select 6f009000");
            // The intent paused and resumed the app, which asked for cards
            // again: the card that stayed does not come again.
            std::thread::sleep(Duration::from_secs(1));
            let seen = run.wait("done", 1);
            let intents = seen.iter().filter(|e| e.starts_with("intent ")).count();
            assert_eq!(intents, 1, "{seen:?}");
        } else {
            let seen = run.wait("done", 120);
            assert_eq!(find(&seen, "features "), "features nfc=false hce=false");
            assert_eq!(find(&seen, "adapter "), "adapter null");
        }
        let log = std::fs::read_to_string(&log_file).unwrap();
        skip = events(&log).len();
        for e in events(&log) {
            println!("  {e}");
        }
        sup.stop(PACKAGE).expect("stop");
        let _ = sup.wait_exit(PACKAGE, pid, Duration::from_secs(30));
        sup.shutdown();
    }
}
