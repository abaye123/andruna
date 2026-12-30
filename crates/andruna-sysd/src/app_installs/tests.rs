//! Tests of [`super`]: installs apps ask for, with a real store and a
//! user answered for here.

use std::sync::OnceLock;

use andruna_pkg::store::StoreConfig;
use andruna_pkg::testkit::apk::ApkSpec;
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};

use super::*;

#[test]
fn names_are_plain_file_names() {
    for ok in [
        "base.apk",
        "split_config.arm64_v8a.apk",
        "PackageName-12",
        "a",
    ] {
        assert!(valid_name(ok), "{ok}");
    }
    for bad in [
        "",
        ".hidden",
        "../x",
        "a/b",
        "a\\b",
        "c:x",
        "a b",
        &"x".repeat(101),
    ] {
        assert!(!valid_name(bad), "{bad}");
    }
    assert_eq!(file_name("base.apk"), "base.apk");
    assert_eq!(file_name("Base.APK"), "Base.APK");
    assert_eq!(file_name("package"), "package.apk");
}

#[test]
fn store_errors_are_android_codes() {
    assert_eq!(legacy_status(ErrorCode::Downgrade), -25);
    assert_eq!(legacy_status(ErrorCode::SignerMismatch), -7);
    assert_eq!(legacy_status(ErrorCode::InvalidSignature), -103);
    assert_eq!(legacy_status(ErrorCode::IncompatibleAbi), -113);
    assert_eq!(legacy_status(ErrorCode::Cancelled), -115);
    assert_eq!(legacy_status(ErrorCode::Busy), -110);
}

const STORE: &str = "org.example.store";
const OTHER: &str = "org.example.other";
const APP: &str = "org.example.app";
const EXTRA: &str = "org.example.extra";

fn key(n: usize) -> &'static TestKey {
    static K: OnceLock<[TestKey; 2]> = OnceLock::new();
    &K.get_or_init(|| ["One", "Two"].map(|n| TestKey::generate(KeyKind::P256, n)))[n]
}

fn apk(spec: &ApkSpec, k: usize) -> Vec<u8> {
    spec.build(&SignConfig::new(key(k).clone()))
}

fn spec(package: &str, version: u32) -> ApkSpec {
    let mut a = ApkSpec::new(package);
    a.version_code = version;
    a
}

/// What the test's host saw, and what it answers.
#[derive(Default)]
struct Seen {
    denied: Mutex<Vec<String>>,
    running: Mutex<Vec<String>>,
    /// An app someone starts again after its first stop.
    comes_back: Mutex<Option<String>>,
    log: Mutex<Vec<String>>,
}

struct TestHost {
    seen: Arc<Seen>,
    root: PathBuf,
}

impl Host for TestHost {
    fn allows_installs(&self, package: &str) -> bool {
        !self
            .seen
            .denied
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == package)
    }
    fn stop(&self, package: &str) -> Result<(), String> {
        self.seen
            .log
            .lock()
            .unwrap()
            .push(format!("stop {package}"));
        let mut running = self.seen.running.lock().unwrap();
        running.retain(|p| p != package);
        let back = self
            .seen
            .comes_back
            .lock()
            .unwrap()
            .take_if(|p| p == package);
        running.extend(back);
        Ok(())
    }
    fn running(&self, package: &str) -> bool {
        self.seen
            .running
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == package)
    }
    fn installed(&self, package: &str) {
        self.seen
            .log
            .lock()
            .unwrap()
            .push(format!("installed {package}"));
    }
    fn data_deleted(&self, package: &str) {
        self.seen
            .log
            .lock()
            .unwrap()
            .push(format!("data deleted {package}"));
    }
    fn uninstall(&self, _package: &str) -> Response {
        Response::Uninstalled
    }
    fn open_file(&self, package: &str, path: &str) -> Result<(File, u64), DocError> {
        let data = self.root.join("data").join(package);
        open_own(&data, package, path, &|rel| {
            Ok(Place::new(data.join("sdcard"), rel))
        })
    }
}

struct Env {
    root: PathBuf,
    store: Arc<Store>,
    dialogs: Arc<Dialogs>,
    seen: Arc<Seen>,
    installs: Arc<AppInstalls>,
}

impl Env {
    /// Two apps that may install others.
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "andruna-app-installs-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let env = Self::open(root);
        for p in [STORE, OTHER] {
            let mut s = spec(p, 1);
            s.permissions = vec![REQUEST_INSTALL_PACKAGES.into()];
            env.put(&s);
        }
        env
    }

    /// sysd as it starts on what is there.
    fn open(root: PathBuf) -> Self {
        let mut cfg = StoreConfig::new(root.clone());
        cfg.abis = vec!["x86_64".into()];
        let store = Arc::new(Store::open(cfg).unwrap());
        let dialogs = Arc::new(Dialogs::new(Box::new(|_| true)));
        let seen = Arc::new(Seen::default());
        let installs = Arc::new(AppInstalls::new(
            root.join("staged"),
            store.clone(),
            dialogs.clone(),
            Box::new(TestHost {
                seen: seen.clone(),
                root: root.clone(),
            }),
        ));
        Self {
            root,
            store,
            dialogs,
            seen,
            installs,
        }
    }

    /// Installs `s` as the manager does.
    fn put(&self, s: &ApkSpec) {
        let p = self.root.join("put.apk");
        std::fs::write(&p, apk(s, 0)).unwrap();
        self.store.install(&[p]).unwrap();
    }

    fn caller(&self, package: &str) -> Caller {
        Caller {
            uid: self.store.get(package).map_or(0, |r| r.uid),
            pid: 0,
            package: package.into(),
        }
    }

    fn write(&self, package: &str, session: u32, name: &str, bytes: &[u8]) {
        let (mut f, _) = self
            .installs
            .write(&self.caller(package), session, name, 0, 0)
            .unwrap();
        f.write_all(bytes).unwrap();
    }

    fn answer(&self, with: u16) -> std::thread::JoinHandle<DialogBody> {
        let d = self.dialogs.clone();
        std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(30);
            loop {
                if let (_, Some(c)) = d.wait(1, Duration::from_millis(200)) {
                    d.shown(1, c.id).unwrap();
                    d.finish(1, c.id, with).unwrap();
                    return c.body;
                }
                assert!(Instant::now() < end, "no dialog came");
            }
        })
    }

    fn commit(&self, package: &str, session: u32, parts: &[InstallPart]) -> Outcome {
        outcome(
            self.installs
                .commit(&self.caller(package), session, false, parts),
        )
    }

    fn version(&self, package: &str) -> Option<u64> {
        self.store.get(package).map(|r| r.version_code)
    }

    fn staged(&self) -> Vec<String> {
        let mut v: Vec<String> = andruna_pkg::tree::files(&self.root.join("staged"))
            .unwrap_or_default()
            .iter()
            .map(|p| p.display().to_string().replace('\\', "/"))
            .collect();
        v.sort();
        v
    }

    fn close(self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[derive(Debug, PartialEq)]
struct Outcome {
    status: i32,
    package: String,
    message: String,
    installed: Vec<String>,
}

fn outcome(r: Reply) -> Outcome {
    let Reply::InstallResult {
        status,
        package,
        message,
        installed,
    } = r
    else {
        panic!("not an install's result: {r:?}");
    };
    Outcome {
        status,
        package,
        message,
        installed,
    }
}

fn part(session: u32) -> InstallPart {
    InstallPart {
        session,
        package: String::new(),
        inherit: false,
        remove: Vec::new(),
    }
}

fn code(r: Reply) -> BrokerError {
    match r {
        Reply::Error { code, .. } => code,
        r => panic!("not an error: {r:?}"),
    }
}

#[test]
fn a_session_belongs_to_its_app_and_installs_once() {
    let env = Env::new("owner");
    env.write(STORE, 7, "base.apk", &apk(&spec(APP, 1), 0));
    // The other app's session 7 is another one.
    let o = env.commit(OTHER, 7, &[part(7)]);
    assert_eq!(o.status, status::INVALID_APK, "{o:?}");
    assert_eq!(env.installs.abandon(&env.caller(OTHER), 7), Reply::Done);
    assert_eq!(env.staged(), [format!("{STORE}/00000007/base.apk")]);

    let asked = env.answer(choice::INSTALL);
    let o = env.commit(STORE, 7, &[part(7)]);
    assert_eq!((o.status, o.installed), (1, vec![APP.to_string()]));
    let DialogBody::Install(d) = asked.join().unwrap() else {
        panic!("not an install question");
    };
    assert_eq!((d.package.as_str(), d.version_code), (APP, 1));
    let r = env.store.get(APP).unwrap();
    assert_eq!(r.installer.as_deref(), Some(STORE));
    assert!(env.staged().is_empty());
    // Again: nothing is there to install, and nobody is asked.
    let o = env.commit(STORE, 7, &[part(7)]);
    assert_eq!(o.status, status::INVALID_APK, "{o:?}");
    assert!(env.dialogs.is_empty());
    env.close();
}

#[test]
fn of_two_commits_at_once_one_installs() {
    let env = Env::new("twice");
    env.write(STORE, 7, "base.apk", &apk(&spec(APP, 1), 0));
    let (i, c) = (env.installs.clone(), env.caller(STORE));
    let first = std::thread::spawn(move || i.commit(&c, 7, false, &[part(7)]));
    let end = Instant::now() + Duration::from_secs(30);
    while env.dialogs.is_empty() {
        assert!(Instant::now() < end, "no question");
        std::thread::sleep(Duration::from_millis(10));
    }
    let o = env.commit(STORE, 7, &[part(7)]);
    assert_eq!(o.status, status::INTERNAL_ERROR, "{o:?}");
    // Nor can it be written, abandoned or swept while the user decides.
    let w = env.installs.write(&env.caller(STORE), 7, "base.apk", 0, 0);
    assert_eq!(code(w.unwrap_err()), BrokerError::Denied);
    env.installs.abandon(&env.caller(STORE), 7);
    env.installs.sync(&[]);
    assert_eq!(env.staged().len(), 1);
    env.answer(choice::INSTALL).join().unwrap();
    assert_eq!(outcome(first.join().unwrap()).status, 1);
    assert_eq!(env.version(APP), Some(1));
    let log = env.seen.log.lock().unwrap().clone();
    assert_eq!(log, [format!("installed {APP}")]);
    env.close();
}

#[test]
fn a_partial_session_adds_to_the_installed_app() {
    let env = Env::new("inherit");
    let base = spec(APP, 3);
    env.put(&base);
    env.seen.running.lock().unwrap().push(APP.into());
    let inherit = |session, remove: &[&str]| InstallPart {
        session,
        package: APP.into(),
        inherit: true,
        remove: remove.iter().map(|s| s.to_string()).collect(),
    };
    env.write(STORE, 1, "split_a", &apk(&ApkSpec::split_of(&base, "a"), 0));
    let asked = env.answer(choice::INSTALL);
    let o = env.commit(STORE, 1, &[inherit(1, &[])]);
    assert_eq!((o.status, o.package.as_str()), (1, APP), "{o:?}");
    let DialogBody::Install(d) = asked.join().unwrap() else {
        panic!("not an install question");
    };
    assert_eq!((d.version_code, d.installed_version_code), (3, 3));
    assert_eq!(env.store.get(APP).unwrap().splits, ["a"]);
    // The app ran: it was stopped before.
    let log = env.seen.log.lock().unwrap().clone();
    assert_eq!(log, [format!("stop {APP}"), format!("installed {APP}")]);

    // Only a removal, which has no files.
    let asked = env.answer(choice::INSTALL);
    let o = env.commit(STORE, 2, &[inherit(2, &["a"])]);
    assert_eq!(o.status, 1, "{o:?}");
    asked.join().unwrap();
    assert!(env.store.get(APP).unwrap().splits.is_empty());
    assert!(env.staged().is_empty());

    // Another signer's split is refused before anybody is asked.
    env.write(STORE, 3, "x", &apk(&ApkSpec::split_of(&base, "x"), 1));
    let o = env.commit(STORE, 3, &[inherit(3, &[])]);
    assert_eq!(o.status, status::INVALID_APK, "{o:?}");
    let o = env.commit(STORE, 4, &[inherit(4, &["no"])]);
    assert_eq!(o.status, status::INVALID_APK, "{o:?}");
    assert!(env.store.get(APP).unwrap().splits.is_empty());
    env.close();
}

#[test]
fn several_apps_are_asked_about_and_installed_together() {
    let env = Env::new("set");
    env.put(&spec(APP, 1));
    let write = |second: Vec<u8>| {
        env.write(STORE, 11, "base.apk", &apk(&spec(APP, 2), 0));
        env.write(STORE, 12, "base.apk", &second);
    };
    let parts = [part(11), part(12)];

    // One that is refused: the other is not installed, nobody is asked.
    write(b"not an APK".to_vec());
    let o = env.commit(STORE, 10, &parts);
    assert_ne!(o.status, 1);
    assert_eq!((env.version(APP), env.version(EXTRA)), (Some(1), None));
    assert!(env.staged().is_empty() && env.dialogs.is_empty());
    // The same app twice.
    write(apk(&spec(APP, 3), 0));
    let o = env.commit(STORE, 10, &parts);
    assert_eq!(o.status, status::INVALID_APK, "{o:?}");
    // "Cancel".
    write(apk(&spec(EXTRA, 1), 1));
    let asked = env.answer(choice::DISMISSED);
    let o = env.commit(STORE, 10, &parts);
    assert_eq!((o.status, o.package.as_str()), (status::ABORTED, ""));
    let DialogBody::InstallSet(d) = asked.join().unwrap() else {
        panic!("not a question about several apps");
    };
    let names: Vec<&str> = d.apps.iter().map(|a| a.package.as_str()).collect();
    assert_eq!(names, [APP, EXTRA], "every app is named");
    assert!(d.apps[0].is_update() && !d.apps[1].is_update());
    assert_eq!((env.version(APP), env.version(EXTRA)), (Some(1), None));

    write(apk(&spec(EXTRA, 1), 1));
    let asked = env.answer(choice::INSTALL);
    let o = env.commit(STORE, 10, &parts);
    asked.join().unwrap();
    assert_eq!(o.status, 1, "{o:?}");
    assert_eq!(o.installed, [APP, EXTRA]);
    assert_eq!((env.version(APP), env.version(EXTRA)), (Some(2), Some(1)));
    assert!(env.staged().is_empty());

    // One that starts again before its files are replaced is stopped again.
    env.write(STORE, 11, "base.apk", &apk(&spec(APP, 3), 0));
    env.write(STORE, 12, "base.apk", &apk(&spec(EXTRA, 2), 1));
    env.seen.running.lock().unwrap().push(EXTRA.into());
    *env.seen.comes_back.lock().unwrap() = Some(EXTRA.into());
    let asked = env.answer(choice::INSTALL);
    let o = env.commit(STORE, 10, &parts);
    asked.join().unwrap();
    assert_eq!(o.status, 1, "{o:?}");
    assert_eq!((env.version(APP), env.version(EXTRA)), (Some(3), Some(2)));

    // No children, too many, the same one twice.
    assert_ne!(env.commit(STORE, 10, &[]).status, 1);
    let many: Vec<InstallPart> = (0..9).map(part).collect();
    assert_ne!(env.commit(STORE, 10, &many).status, 1);
    assert_ne!(env.commit(STORE, 10, &[part(1), part(1)]).status, 1);
    env.close();
}

#[test]
fn kept_data_of_a_newer_version_goes_only_when_the_user_says_so() {
    let env = Env::new("newer-data");
    let app = "org.example.notes";
    env.put(&spec(app, 5));
    let file = env.store.data_dir(app).join("notes.db");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"5").unwrap();
    env.store.uninstall(app, true).unwrap();

    // "Install" is no answer to this question, and closing it is "Cancel".
    env.write(STORE, 7, "base.apk", &apk(&spec(app, 4), 0));
    let asked = env.answer(choice::DISMISSED);
    assert_eq!(env.commit(STORE, 7, &[part(7)]).status, status::ABORTED);
    let body = asked.join().unwrap();
    let DialogBody::Install(d) = &body else {
        panic!("{body:?}");
    };
    assert_eq!(d.newer_data_version_code, 5);
    assert!(!body.accepts(choice::INSTALL) && body.accepts(choice::INSTALL_DELETING_DATA));
    assert!(file.is_file() && env.version(app).is_none());

    // With another app no question is asked.
    env.write(STORE, 8, "base.apk", &apk(&spec(app, 4), 0));
    env.write(STORE, 9, "base.apk", &apk(&spec("org.example.extra", 1), 0));
    let r = env.commit(STORE, 10, &[part(8), part(9)]);
    assert_eq!((r.status, &*r.package), (status::VERSION_DOWNGRADE, app));
    assert!(file.is_file() && env.version("org.example.extra").is_none());

    env.write(STORE, 11, "base.apk", &apk(&spec(app, 4), 0));
    let asked = env.answer(choice::INSTALL_DELETING_DATA);
    let r = env.commit(STORE, 11, &[part(11)]);
    asked.join().unwrap();
    assert_eq!(r.status, status::INSTALL_SUCCEEDED, "{}", r.message);
    assert!(!file.exists());
    assert_eq!(env.version(app), Some(4));
    assert_eq!(
        *env.seen.log.lock().unwrap(),
        [format!("data deleted {app}"), format!("installed {app}")]
    );
    env.close();
}

#[test]
fn staged_files_outlive_a_restart_until_the_system_server_drops_them() {
    let env = Env::new("restart");
    let bytes = apk(&spec(APP, 1), 0);
    for (app, session) in [(STORE, 1), (STORE, 2), (STORE, 3), (OTHER, 1), (OTHER, 5)] {
        env.write(app, session, "base.apk", &bytes);
    }
    // The install of session 3 had begun when sysd ended.
    begun(&env.installs.session_dir(STORE, 3)).unwrap();
    std::fs::create_dir_all(
        env.root
            .join("staged")
            .join("org.example.gone")
            .join("00000001"),
    )
    .unwrap();
    std::fs::create_dir_all(env.root.join("staged").join(STORE).join("junk")).unwrap();
    let env = Env::open(env.root);
    let left = |s: &str, n: u32| format!("{s}/{n:08x}/base.apk");
    assert_eq!(
        env.staged(),
        [
            left(OTHER, 1),
            left(OTHER, 5),
            left(STORE, 1),
            left(STORE, 2)
        ]
    );
    assert!(!env.root.join("staged").join("org.example.gone").exists());
    assert!(!env.root.join("staged").join(STORE).join("junk").exists());

    let kept = |owner: Caller, session, files| KeptInstall {
        owner,
        session,
        files,
    };
    let mut stranger = env.caller(OTHER);
    stranger.uid += 7;
    let r = env.installs.sync(&[
        kept(env.caller(STORE), 1, true),
        // Its install had begun, so its files are gone.
        kept(env.caller(STORE), 3, true),
        // Nothing was written to it yet.
        kept(env.caller(STORE), 4, false),
        kept(env.caller(OTHER), 5, true),
        // The app was installed again since.
        kept(stranger, 1, true),
    ]);
    assert_eq!(r, Reply::InstallSessions(vec![1, 4, 5]));
    assert_eq!(env.staged(), [left(OTHER, 5), left(STORE, 1)]);

    let asked = env.answer(choice::INSTALL);
    assert_eq!(env.commit(STORE, 1, &[part(1)]).status, 1);
    asked.join().unwrap();
    assert_eq!(env.version(APP), Some(1));
    assert_eq!(env.installs.sync(&[]), Reply::InstallSessions(vec![]));
    assert!(env.staged().is_empty());
    env.close();
}

#[test]
fn a_file_is_written_on_from_an_offset() {
    let env = Env::new("offset");
    let c = env.caller(STORE);
    let at = env.installs.session_dir(STORE, 1).join("a.apk");
    env.write(STORE, 1, "a.apk", b"0123456789");
    let from = |offset, length, bytes: &[u8]| {
        let (mut f, size) = env.installs.write(&c, 1, "a.apk", offset, length).unwrap();
        assert_eq!(size, if offset > 0 { offset } else { 10 });
        f.write_all(bytes).unwrap();
        // As Session.fsync does.
        f.sync_all().unwrap();
        std::fs::read(&at).unwrap()
    };
    // From the start what is there stays, as on Android.
    assert_eq!(from(0, 0, b"ab"), b"ab23456789");
    assert_eq!(from(10, 2, b"XY"), b"ab23456789XY");
    assert_eq!(from(4, 0, b"-"), b"ab23-");
    assert_eq!(from(7, 1, b"!"), b"ab23-\0\0!");
    let e = env.installs.write(&c, 1, "a.apk", 2, 1).unwrap_err();
    assert_eq!(code(e), BrokerError::Unsupported);
    let e = env.installs.write(&c, 1, "a.apk", u64::MAX, 1).unwrap_err();
    assert_eq!(code(e), BrokerError::Invalid);
    assert_eq!(std::fs::read(&at).unwrap(), b"ab23-\0\0!");
    env.close();
}

#[test]
fn a_session_takes_no_more_than_the_limits() {
    let mut env = Env::new("limits");
    Arc::get_mut(&mut env.installs).unwrap().max_bytes = 100;
    let c = env.caller(STORE);
    env.write(STORE, 1, "a", &[1; 60]);
    let open = |session, name: &str, offset, length| {
        env.installs
            .write(&c, session, name, offset, length)
            .map(|_| ())
            .map_err(code)
    };
    assert_eq!(open(1, "b", 0, 41), Err(BrokerError::Io));
    assert_eq!(open(1, "b", 41, 0), Err(BrokerError::Io));
    assert_eq!(open(1, "a", 60, 41), Err(BrokerError::Io));
    assert_eq!(open(1, "b", 0, 40), Ok(()));
    assert_eq!(open(1, "a", 0, 60), Ok(()), "over itself");
    // Written past what was said, through the app's own descriptor.
    env.write(STORE, 1, "b", &[1; 41]);
    let o = env.commit(STORE, 1, &[part(1)]);
    assert_eq!(o.status, status::INSUFFICIENT_STORAGE, "{o:?}");
    assert!(env.staged().is_empty());
    // Files and sessions.
    for i in 0..MAX_FILES {
        assert_eq!(open(1, &format!("f{i}"), 0, 0), Ok(()));
    }
    assert_eq!(open(1, "more", 0, 0), Err(BrokerError::Io));
    assert_eq!(open(1, "f0", 0, 0), Ok(()));
    for i in 2..=MAX_SESSIONS as u32 {
        assert_eq!(open(i, "a", 0, 0), Ok(()));
    }
    assert_eq!(open(100, "a", 0, 0), Err(BrokerError::Io));
    env.close();
}

#[test]
fn a_file_still_open_for_writing_is_not_installed() {
    let env = Env::new("open");
    let (mut f, _) = env
        .installs
        .write(&env.caller(STORE), 1, "base.apk", 0, 0)
        .unwrap();
    f.write_all(&apk(&spec(APP, 1), 0)).unwrap();
    let o = env.commit(STORE, 1, &[part(1)]);
    assert_eq!(o.status, status::INTERNAL_ERROR);
    assert!(o.message.contains("still open"), "{o:?}");
    assert_eq!(env.version(APP), None);
    drop(f);
    env.close();
}

#[test]
fn the_user_and_the_manifest_decide_who_installs() {
    let env = Env::new("allowed");
    env.write(STORE, 1, "base.apk", &apk(&spec(APP, 1), 0));
    env.seen.denied.lock().unwrap().push(STORE.into());
    let o = env.commit(STORE, 1, &[part(1)]);
    assert_eq!(o.status, status::ABORTED, "{o:?}");
    // An app that does not request the permission.
    env.put(&spec(EXTRA, 1));
    env.write(EXTRA, 1, "base.apk", &apk(&spec(APP, 1), 0));
    let o = env.commit(EXTRA, 1, &[part(1)]);
    assert_eq!(o.status, status::ABORTED, "{o:?}");
    assert_eq!(env.version(APP), None);
    assert!(env.staged().is_empty());
    env.close();
}

#[test]
fn a_file_address_is_read_from_the_apps_own_files_only() {
    let mut env = Env::new("file");
    let mut old = spec("org.example.old", 1);
    old.target_sdk = 23;
    env.put(&old);
    let me = "org.example.old";
    let data = env.root.join("data").join(me);
    let put = |at: PathBuf, text: &[u8]| {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    };
    let private = data.join("data").join("user").join("0").join(me);
    put(private.join("files").join("a.apk"), b"private");
    put(
        data.join("sdcard").join("Download").join("b.apk"),
        b"shared",
    );
    let fixed = data.join("storage").join("emulated").join("0");
    put(fixed.join("c.apk"), b"fixed");
    let other = env.root.join("data").join(OTHER);
    put(other.join("sdcard").join("d.apk"), b"other's");
    put(
        other
            .join("data")
            .join("user")
            .join("0")
            .join(OTHER)
            .join("d.apk"),
        b"other's",
    );
    let c = env.caller(me);
    let staged = env.installs.session_dir(me, 1).join("base.apk");
    for (path, want) in [
        (format!("/data/user/0/{me}/files/a.apk"), &b"private"[..]),
        (format!("/data/data/{me}/files/a.apk"), b"private"),
        ("/sdcard/Download/b.apk".into(), b"shared"),
        ("/storage/emulated/0/Download/b.apk".into(), b"shared"),
        ("/storage/emulated/0/c.apk".into(), b"fixed"),
    ] {
        assert_eq!(env.installs.copy(&c, 1, &path), Reply::Done, "{path}");
        assert_eq!(std::fs::read(&staged).unwrap(), want, "{path}");
    }
    env.installs.abandon(&c, 1);
    for (path, want) in [
        (format!("/data/user/0/{OTHER}/d.apk"), BrokerError::Denied),
        (format!("/data/user/0/{me}x/d.apk"), BrokerError::Denied),
        (
            format!("/data/user/0/{me}/../{OTHER}/d.apk"),
            BrokerError::Denied,
        ),
        (
            format!("/sdcard/../../{OTHER}/sdcard/d.apk"),
            BrokerError::Denied,
        ),
        ("/sdcard/C:/Windows/win.ini".into(), BrokerError::Denied),
        (
            "/system/framework/framework.jar".into(),
            BrokerError::Denied,
        ),
        ("C:/Windows/win.ini".into(), BrokerError::Denied),
        (String::new(), BrokerError::Denied),
        ("/sdcard/none.apk".into(), BrokerError::NotFound),
    ] {
        assert_eq!(code(env.installs.copy(&c, 1, &path)), want, "{path}");
    }
    // A link in the place of a folder above the storage or the data.
    let link = |at: &Path, to: &Path| {
        std::fs::remove_dir_all(at).unwrap();
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(at)
            .arg(to)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let elsewhere = env.root.join("elsewhere");
    put(elsewhere.join("0").join("d.apk"), b"other's");
    put(elsewhere.join("0").join(me).join("d.apk"), b"other's");
    let emulated = data.join("storage").join("emulated");
    let user = data.join("data").join("user");
    if link(&emulated, &elsewhere) && link(&user, &elsewhere) {
        for path in ["/sdcard/d.apk".into(), format!("/data/user/0/{me}/d.apk")] {
            let got = code(env.installs.copy(&c, 1, &path));
            assert_eq!(got, BrokerError::Denied, "{path}");
        }
        std::fs::remove_dir(&emulated).unwrap();
        std::fs::remove_dir(&user).unwrap();
    } else {
        eprintln!("skipped: no junction");
    }
    // A directory link the app made leads out of its storage.
    let link = data.join("sdcard").join("link");
    let made = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&link)
        .arg(other.join("sdcard"))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let r = env.installs.copy(&c, 1, "/sdcard/link/d.apk");
    assert_eq!(code(r), BrokerError::Denied);
    std::fs::remove_dir(&link).unwrap();
    // An app for API 24 has no such addresses.
    let r = env.installs.copy(&env.caller(STORE), 1, "/sdcard/x.apk");
    assert_eq!(code(r), BrokerError::Denied);
    // The limit holds while it is copied.
    Arc::get_mut(&mut env.installs).unwrap().max_bytes = 5;
    let r = env.installs.copy(&c, 1, "/sdcard/Download/b.apk");
    assert_eq!(code(r), BrokerError::Io);
    assert!(env.staged().is_empty(), "{:?}", env.staged());
    env.close();
}
