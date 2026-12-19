//! The contacts provider and its runtime permission through the real guest
//! (ADR 0231): the test APK (tests/contacts-app, targetSdk 36) asks for
//! `READ_CONTACTS` and `WRITE_CONTACTS` and queries as apps do. The
//! contacts are made up and given to sysd in place of Windows'
//! (`ContactsService::set_source`), so this test never reads the user's;
//! everything from sysd's permission check to the app is the product's.
//!
//! 1. Not granted at install, as an app installed before the permission
//!    was asked for; "Don't allow": every query throws SecurityException.
//! 2. Allow: names in order, phones, lookup of a number, filters, e-mail,
//!    details, photo; writes change nothing; an observer is told of a
//!    change and the next query has it.
//! 3. Turned off in Windows: no contacts, the permission stays, and its
//!    state says so.
//! 4. Revoked on the app's page: refused again, and the dialog, which says
//!    that Windows' contacts are off, is shown again.
//!
//! Needs what crates/andruna-sysd/tests/audio_app.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::contacts::{Address, Contact, Entry, Name, Organization};
use andruna_ipc::{DialogBody, PermissionState, WindowsLocation, choice};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::contacts::{Changed, NoContacts, Source};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.contacts";
const READ: &str = "android.permission.READ_CONTACTS";
const WRITE: &str = "android.permission.WRITE_CONTACTS";
const GROUP: &str = "android.permission-group.CONTACTS";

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

/// Made-up contacts in place of Windows'.
struct MadeUp {
    off: AtomicBool,
    contacts: Mutex<Vec<Contact>>,
    changed: Mutex<Option<Changed>>,
}

impl Source for MadeUp {
    fn enabled(&self) -> bool {
        !self.off.load(Ordering::SeqCst)
    }
    fn read(&self, changed: &Changed) -> Result<Vec<Contact>, NoContacts> {
        *self.changed.lock().unwrap() = Some(changed.clone());
        Ok(self.contacts.lock().unwrap().clone())
    }
    fn photo(&self, id: &str, full: bool) -> Option<Vec<u8>> {
        (id == "dana").then(|| vec![7; if full { 300_000 } else { 1_000 }])
    }
}

fn entry(kind: u8, value: &str) -> Entry {
    Entry {
        kind,
        label: String::new(),
        value: value.into(),
    }
}

fn contact(id: &str, display: &str) -> Contact {
    Contact {
        id: id.into(),
        name: Name {
            display: display.into(),
            ..Name::default()
        },
        ..Contact::default()
    }
}

fn made_up() -> Vec<Contact> {
    let mut dana = contact("dana", "Dana Example");
    dana.photo = true;
    dana.name.given = "Dana".into();
    dana.name.family = "Example".into();
    dana.phones = vec![entry(2, "054-000-0001"), entry(1, "04-000-0001")];
    dana.emails = vec![entry(1, "dana@example.org")];
    dana.organizations = vec![Organization {
        company: "Example Ltd".into(),
        ..Organization::default()
    }];
    dana.addresses = vec![Address {
        kind: 1,
        city: "Haifa".into(),
        country: "Israel".into(),
        ..Address::default()
    }];
    let mut ben = contact("ben", "ben Test");
    ben.phones = vec![entry(2, "+1 202 555 0123")];
    vec![dana, contact("avi", "Avi Example"), ben]
}

/// The app's events in sysd's log: "contacts-app: <event> at <ms> ms".
fn events(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| {
            let s = l.split("contacts-app: ").nth(1)?;
            Some(s.rsplit_once(" at ")?.0.to_string())
        })
        .collect()
}

/// Starts the app, answers its permission dialog with `answer` (None: no
/// dialog is expected), calls `observing` when it waits for a change, and
/// stops it when it is done; returns its events and what the dialog said
/// about Windows.
fn run(
    sup: &Arc<Supervisor>,
    log_file: &Path,
    answer: Option<u16>,
    observing: impl Fn(),
) -> (Vec<String>, Option<WindowsLocation>) {
    let before = events(&std::fs::read_to_string(log_file).unwrap_or_default()).len();
    let (pid, _) = sup.start(PACKAGE).expect("start");
    let me = std::process::id();
    let t = Instant::now();
    let mut note = None;
    let mut observed = false;
    let mut seen = Vec::new();
    while t.elapsed() < Duration::from_secs(360) {
        if let (Some(ch), None) = (answer, note) {
            let (_, claimed) = sup.dialogs().wait(me, Duration::from_millis(200));
            if let Some(c) = claimed {
                assert_eq!(c.package, PACKAGE);
                let DialogBody::Permission(p) = &c.body else {
                    panic!("not a permission dialog: {:?}", c.body);
                };
                assert_eq!(p.group, GROUP);
                assert_eq!(p.permissions, [READ, WRITE]);
                assert!(
                    !p.one_time,
                    "Android has no \"only this time\" for contacts"
                );
                note = Some(p.windows_location);
                sup.dialogs().shown(me, c.id).unwrap();
                sup.dialogs().finish(me, c.id, ch).unwrap();
            }
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
        let log = std::fs::read_to_string(log_file).unwrap_or_default();
        assert!(
            !log.contains(&format!("event=app_crashed package={PACKAGE}")),
            "the app crashed:\n{log}"
        );
        seen = events(&log).split_off(before);
        if !observed && seen.iter().any(|e| e == "observing") {
            observing();
            observed = true;
        }
        if seen.iter().any(|e| e == "done") {
            break;
        }
    }
    for e in &seen {
        println!("  {e}");
    }
    assert!(
        answer.is_none() || note.is_some(),
        "no permission dialog; seen {seen:?}"
    );
    assert!(seen.iter().any(|e| e == "done"), "no `done`; seen {seen:?}");
    sup.stop(PACKAGE).expect("stop");
    assert!(
        sup.wait_exit(PACKAGE, pid, Duration::from_secs(30))
            .is_some(),
        "the app did not end"
    );
    (seen, note)
}

fn expect(seen: &[String], want: &[&str]) {
    for w in want {
        assert!(seen.iter().any(|e| e == w), "{w:?} missing in {seen:#?}");
    }
}

fn state(sup: &Supervisor) -> PermissionState {
    sup.permission_settings(PACKAGE)
        .into_iter()
        .find(|s| s.name == GROUP)
        .expect("the contacts are on the app's page")
        .state
}

#[test]
fn contacts_are_asked_for_and_served_through_sysd() {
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
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-contacts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    eprintln!("log: {}", root.join("sysd.log").display());
    let layout = Layout::new(root.clone());
    let Some(config) = common::host_config(&root, &art, true) else {
        return;
    };
    common::stage_graphics(&system, &config.exe);
    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.contacts.{}",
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
    // Before anything can ask for a contact.
    let source = Arc::new(MadeUp {
        off: AtomicBool::new(false),
        contacts: Mutex::new(made_up()),
        changed: Mutex::new(None),
    });
    sup.contacts().set_source(source.clone());
    sup.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\contacts-app\contacts.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    let log_file = root.join("sysd.log");
    assert_eq!(state(&sup), PermissionState::Off);

    println!("first run (Don't allow):");
    let (seen, note) = run(&sup, &log_file, Some(choice::DENY), || ());
    assert_eq!(note, Some(WindowsLocation::Unknown));
    expect(
        &seen,
        &[
            "permission read=denied write=denied",
            "before threw SecurityException",
            &format!("result 9 {READ}=denied {WRITE}=denied"),
            "names threw SecurityException",
            "phones threw SecurityException",
            "lookup threw SecurityException",
            "filter threw SecurityException",
            "photo threw SecurityException",
            "insert threw SecurityException",
        ],
    );

    println!("second run (Allow):");
    let (seen, _) = run(&sup, &log_file, Some(choice::ALLOW), || {
        source
            .contacts
            .lock()
            .unwrap()
            .push(contact("carl", "Carl New"));
        let changed = source.changed.lock().unwrap().clone();
        changed.expect("the contacts were read")();
    });
    expect(
        &seen,
        &[
            "before threw SecurityException",
            &format!("result 9 {READ}=granted {WRITE}=granted"),
            "names [Avi Example, ben Test, Dana Example]",
            "status [0]",
            "phones [ben Test|+1 202 555 0123|+12025550123|2, Dana Example|054-000-0001|null|2]",
            "with phone [Dana Example, ben Test]",
            "limit [Avi Example]",
            "lookup [Dana Example|054-000-0001]",
            "lookup none []",
            "filter [Avi Example, Dana Example]",
            "phone filter [+1 202 555 0123]",
            "contactables [vnd.android.cursor.item/phone_v2|04-000-0001, vnd.android.cursor.item/phone_v2|054-000-0001, vnd.android.cursor.item/email_v2|dana@example.org]",
            "email [Dana Example|dana@example.org]",
            "details [Dana Example|Dana, Example Ltd|1, Haifa/Israel|1]",
            "raw [null|0, null|0, null|0]",
            "same true",
            "photo small=1000 full=300000",
            "unknown threw IllegalArgumentException",
            "insert null",
            "delete 0",
            "batch threw OperationApplicationException",
            "changed",
            "after [Avi Example, ben Test, Carl New, Dana Example]",
        ],
    );
    let injected = seen.iter().find(|e| e.starts_with("injected ")).unwrap();
    assert!(injected.starts_with("injected threw "), "{injected}");
    assert_eq!(state(&sup), PermissionState::On);

    println!("third run (off in Windows):");
    source.off.store(true, Ordering::SeqCst);
    assert_eq!(state(&sup), PermissionState::OnButOffInWindows);
    let (seen, _) = run(&sup, &log_file, None, || ());
    expect(
        &seen,
        &[
            "permission read=granted write=granted",
            "names []",
            "status [2]",
            "lookup []",
            "photo none",
        ],
    );

    println!("fourth run (revoked):");
    sup.set_permission(PACKAGE, GROUP, false).unwrap();
    assert_eq!(state(&sup), PermissionState::Off);
    let (seen, note) = run(&sup, &log_file, Some(choice::DENY), || ());
    assert_eq!(note, Some(WindowsLocation::Off));
    expect(
        &seen,
        &[
            "permission read=denied write=denied",
            "names threw SecurityException",
        ],
    );

    // Counts only: none of the contacts, outside the app's own lines.
    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(log.contains(&format!("event=contacts_served package={PACKAGE} count=3")));
    for l in log.lines().filter(|l| !l.contains("contacts-app: ")) {
        for private in ["Dana", "dana@", "054-000-0001", "540000001", "Carl"] {
            assert!(!l.contains(private), "a contact in the log: {l}");
        }
    }
}
