//! An app's data saved to an encrypted file and restored (ADR 0263), over
//! the real pipe, with the real package store, containers and keystore. The
//! APKs are made and signed here; no app code runs, so what its process
//! would write is written by the test. The file format, the names in it and
//! a restore that is cut off at each step are tested in andruna-backup.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::account::Secret;
use andruna_ipc::{
    BackupKeys, BackupRequest, BackupResponse, Client, Endpoint, ErrorCode, PipeListener,
    PipeSecurity, Request, Response,
};
use andruna_keystore::params::{algorithm, block_mode, padding, purpose, tag};
use andruna_keystore::{KeyParam, KeyRef, wire};
use andruna_pkg::testkit::apk::{ApkSpec, BackupSpec};
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};
use andruna_sysd::appcontainer::{self, Launch, Salt};
use andruna_sysd::apps::HostConfig;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::backup::Purpose;
use andruna_sysd::{Activity, Context, Layout, Server, Supervisor};

const NOTES: &str = "com.example.notes";
const OTHER: &str = "com.example.other";
const PASSWORD: &str = "a made-up password";

struct Fixture {
    endpoint: Endpoint,
    root: PathBuf,
    /// Where the user keeps the files: outside of Andruna's root.
    files: PathBuf,
    ctx: Arc<Context>,
    server: Option<Server>,
    key: TestKey,
}

impl Fixture {
    fn new(name: &str) -> Self {
        // SAFETY: Windows' own environment functions are thread-safe, and no
        // code here reads the environment of the C runtime.
        unsafe { std::env::set_var("ANDRUNA_KEYSTORE", "software") };
        let instance = format!("b{}-{name}", std::process::id());
        let dir = appcontainer::ledger::test_data_dir(&format!("backup-{name}"));
        let _ = fs::remove_dir_all(&dir);
        let (root, files) = (dir.join("root"), dir.join("files"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&files).unwrap();
        let endpoint = Endpoint::for_current_user(&instance).unwrap();
        let listener =
            PipeListener::bind(&endpoint, &PipeSecurity::current_user_only(&endpoint)).unwrap();
        let layout = Layout::new(root.clone());
        let activity = Arc::new(Activity::new(Duration::from_secs(3600)));
        let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
        let supervisor = Arc::new(
            Supervisor::with(
                HostConfig::beside(&root.join("missing")),
                layout.clone(),
                Box::new(DatabaseStore::new(
                    store.clone(),
                    RecordStore::new(layout.clone()),
                )),
                activity.clone(),
            )
            .unwrap(),
        );
        let ctx = Arc::new(Context {
            layout,
            activity,
            supervisor,
            store,
            started: Instant::now(),
            test_dialogs: false,
            test_automation: false,
            installs: Default::default(),
        });
        let server = Server::spawn(listener, ctx.clone()).unwrap();
        Self {
            endpoint,
            root,
            files,
            ctx,
            server: Some(server),
            key: TestKey::generate(KeyKind::P256, "One"),
        }
    }

    fn ask(&self, r: Request) -> Response {
        Client::connect(&self.endpoint, Duration::from_secs(5))
            .unwrap()
            .request(&r)
            .unwrap()
    }

    fn backup(&self, r: BackupRequest) -> Response {
        self.ask(Request::Backup(r))
    }

    fn install(&self, spec: &ApkSpec, key: &TestKey) {
        let p = self.root.join("app.apk");
        fs::write(&p, spec.build(&SignConfig::new(key.clone()))).unwrap();
        let r = self.ask(Request::InstallPackage {
            paths: vec![p.display().to_string()],
        });
        assert!(matches!(r, Response::Installed { .. }), "{r:?}");
    }

    fn uninstall(&self, package: &str) {
        let r = self.ask(uninstall(package));
        assert!(matches!(r, Response::Uninstalled), "{r:?}");
    }

    fn data(&self, package: &str) -> PathBuf {
        self.root.join("data").join(package)
    }

    fn app_file(&self, package: &str, name: &str) -> PathBuf {
        let mut p = self.data(package).join("data").join("user").join("0");
        p.push(package);
        p.extend(name.split('/'));
        p
    }

    fn write(&self, package: &str, name: &str, content: &[u8]) {
        let p = self.app_file(package, name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    fn file(&self, name: &str) -> String {
        self.files.join(name).display().to_string()
    }

    /// Follows a begun job to its end.
    fn end_of(&self, begun: Response) -> Response {
        let Response::Backup(BackupResponse::Begun { job }) = begun else {
            return begun;
        };
        // One process: another connection may follow it.
        let mut client = Client::connect(&self.endpoint, Duration::from_secs(5)).unwrap();
        let mut after = 0;
        loop {
            let wait = BackupRequest::Wait {
                job,
                after,
                timeout_ms: 1000,
            };
            match client.request(&Request::Backup(wait)).unwrap() {
                Response::Backup(BackupResponse::Progress(p)) => {
                    assert!(p.done <= p.total, "{p:?}");
                    after = p.seq;
                }
                end => return end,
            }
        }
    }

    fn save(&self, package: &str, file: &str) -> Response {
        self.end_of(self.backup(save(package, &self.file(file), PASSWORD)))
    }

    fn restore(&self, package: &str, file: &str) -> Response {
        self.restore_with(package, file, PASSWORD)
    }

    fn restore_with(&self, package: &str, file: &str, password: &str) -> Response {
        self.end_of(self.backup(BackupRequest::Restore {
            package: package.into(),
            path: self.file(file),
            password: Secret::from(password),
        }))
    }

    fn make_key(&self, package: &str, alias: &str) {
        let generate = wire::Request::Generate {
            alias: alias.into(),
            attestation_key: false,
            params: vec![
                KeyParam::int(tag::ALGORITHM, algorithm::AES),
                KeyParam::int(tag::KEY_SIZE, 256),
                KeyParam::int(tag::PURPOSE, purpose::ENCRYPT),
                KeyParam::int(tag::BLOCK_MODE, block_mode::GCM),
                KeyParam::int(tag::PADDING, padding::NONE),
                KeyParam::int(tag::MIN_MAC_LENGTH, 128),
            ],
        };
        let r = self
            .ctx
            .supervisor
            .keystore()
            .handle(package, &generate.encode());
        let r = wire::Response::decode(&r).unwrap();
        assert!(matches!(r, wire::Response::Metadata(_)), "{r:?}");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for r in self.ctx.store.list() {
            let _ = self.ctx.store.uninstall(&r.package, false);
        }
        self.ctx.supervisor.shutdown();
        if let Some(s) = self.server.take() {
            s.stop();
        }
        let _ = fs::remove_dir_all(self.root.parent().unwrap());
    }
}

fn save(package: &str, path: &str, password: &str) -> BackupRequest {
    BackupRequest::Save {
        package: package.into(),
        path: path.into(),
        password: Secret::from(password),
    }
}

fn uninstall(package: &str) -> Request {
    Request::UninstallPackage {
        package: package.into(),
        keep_data: false,
    }
}

fn clear(package: &str) -> Request {
    Request::ClearPackageData {
        package: package.into(),
        cache_only: false,
    }
}

fn start(package: &str) -> Request {
    Request::StartPackage {
        package: package.into(),
    }
}

fn check(package: &str) -> BackupRequest {
    BackupRequest::Check {
        package: package.into(),
    }
}

/// Every file under `dir` with its content, and every directory.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let name = p.strip_prefix(base).unwrap().to_path_buf();
            if p.is_dir() {
                out.insert(name, None);
                walk(base, &p, out);
            } else {
                out.insert(name, Some(fs::read(&p).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

#[track_caller]
fn refused(r: Response, want: ErrorCode) {
    match r {
        Response::Error { code, message } => {
            assert_eq!(code, want, "{message}");
            assert!(!message.contains(PASSWORD), "{message}");
        }
        r => panic!("not refused with {want:?}: {r:?}"),
    }
}

#[track_caller]
fn restored(r: Response, files: u64, keys: BackupKeys, missing: u32) {
    match r {
        Response::Backup(BackupResponse::Restored {
            files: f,
            keys: k,
            missing_keys,
            ..
        }) => assert_eq!((f, k, missing_keys), (files, keys, missing)),
        r => panic!("{r:?}"),
    }
}

#[track_caller]
fn saved(r: Response, files: u64) {
    match r {
        Response::Backup(BackupResponse::Saved {
            files: f,
            length,
            left_out,
            ..
        }) => {
            assert_eq!((f, left_out), (files, 0));
            assert!(length > 0);
        }
        r => panic!("{r:?}"),
    }
}

#[test]
fn data_comes_back_as_it_was_and_no_other_app_changes() {
    let f = Fixture::new("round");
    f.install(&ApkSpec::new(NOTES), &f.key.clone());
    f.install(&ApkSpec::new(OTHER), &f.key.clone());
    assert_eq!(
        f.backup(check(NOTES)),
        Response::Backup(BackupResponse::Possible)
    );

    // An app that never ran has no files.
    saved(f.save(NOTES, "empty.andbackup"), 0);

    f.write(NOTES, "shared_prefs/token.xml", b"sign-in");
    saved(f.save(NOTES, "one.andbackup"), 1);

    for i in 0..60 {
        f.write(NOTES, &format!("files/d{}/n{i}", i % 7), &[i as u8; 5000]);
    }
    f.write(NOTES, "cache/picture", b"left out");
    f.write(NOTES, "no_backup/device", b"left out");
    f.write(OTHER, "files/mine", b"other");
    f.make_key(NOTES, "master");
    let security = || {
        let s = appcontainer::entry_security(&f.data(NOTES)).unwrap();
        format!("{:?}", s.unwrap())
    };
    let secured = security();
    let before = tree(&f.data(NOTES));
    let others = tree(&f.data(OTHER));
    saved(f.save(NOTES, "many.andbackup"), 61);
    assert_eq!(tree(&f.data(NOTES)), before, "a backup changes nothing");
    let file = fs::read(f.file("many.andbackup")).unwrap();
    for secret in [&b"sign-in"[..], b"token.xml", NOTES.as_bytes()] {
        assert!(!file.windows(secret.len()).any(|w| w == secret));
    }

    let mut want = before.clone();
    want.retain(|p, _| {
        !p.to_string_lossy().contains("cache\\") && !p.to_string_lossy().contains("no_backup\\")
    });
    // The same restore twice, over changed data and over its own result.
    f.write(NOTES, "shared_prefs/token.xml", b"signed out");
    f.write(NOTES, "files/later", b"goes");
    for _ in 0..2 {
        restored(
            f.restore(NOTES, "many.andbackup"),
            61,
            BackupKeys::Present,
            0,
        );
        let mut now = tree(&f.data(NOTES));
        now.retain(|p, v| v.is_some() || want.contains_key(p));
        want.retain(|p, v| v.is_some() || now.contains_key(p));
        assert_eq!(now, want);
        assert_eq!(
            security(),
            secured,
            "the app alone, and the user, open its data"
        );
    }
    assert_eq!(tree(&f.data(OTHER)), others);
    let left: Vec<_> = fs::read_dir(f.root.join("data"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().starts_with('.'))
        .collect();
    assert!(left.is_empty(), "{left:?}");

    // A backup without files empties the app's data.
    restored(f.restore(NOTES, "empty.andbackup"), 0, BackupKeys::None, 0);
    assert!(!f.app_file(NOTES, "shared_prefs/token.xml").exists());

    // The keys of the backup are not on this PC any more; one of the same
    // name is not one of them.
    let delete = wire::Request::Delete {
        key: KeyRef::Alias("master".into()),
    };
    let ks = f.ctx.supervisor.keystore();
    ks.handle(NOTES, &delete.encode());
    restored(
        f.restore(NOTES, "many.andbackup"),
        61,
        BackupKeys::Missing,
        1,
    );
    f.make_key(NOTES, "master");
    restored(
        f.restore(NOTES, "many.andbackup"),
        61,
        BackupKeys::Missing,
        1,
    );
}

#[test]
fn what_is_refused_changes_nothing() {
    let f = Fixture::new("refused");
    let key = f.key.clone();
    let version = |package: &str, code: u32| {
        let mut s = ApkSpec::new(package);
        s.version_code = code;
        s
    };
    f.install(&version(NOTES, 2), &key);
    f.write(NOTES, "files/a", b"saved");
    saved(f.save(NOTES, "a.andbackup"), 1);
    f.write(NOTES, "files/a", b"present");
    let present = tree(&f.data(NOTES));

    refused(
        f.restore_with(NOTES, "a.andbackup", "another password"),
        ErrorCode::WrongPassword,
    );
    refused(
        f.restore_with(NOTES, "a.andbackup", ""),
        ErrorCode::WrongPassword,
    );
    refused(f.restore(NOTES, "missing.andbackup"), ErrorCode::BackupFile);
    fs::write(f.file("photo.andbackup"), [7u8; 4096]).unwrap();
    refused(f.restore(NOTES, "photo.andbackup"), ErrorCode::NotABackup);
    let whole = fs::read(f.file("a.andbackup")).unwrap();
    fs::write(f.file("cut.andbackup"), &whole[..whole.len() - 1]).unwrap();
    refused(f.restore(NOTES, "cut.andbackup"), ErrorCode::BackupDamaged);
    let mut changed = whole.clone();
    *changed.last_mut().unwrap() ^= 1;
    fs::write(f.file("changed.andbackup"), &changed).unwrap();
    refused(
        f.restore(NOTES, "changed.andbackup"),
        ErrorCode::BackupDamaged,
    );

    // Another app's.
    f.install(&version(OTHER, 2), &key);
    refused(f.restore(OTHER, "a.andbackup"), ErrorCode::BackupOfOtherApp);

    // A backup's password that is too short, and places it cannot go to.
    let short = f.backup(save(NOTES, &f.file("s.andbackup"), "ninechars"));
    refused(short, ErrorCode::Malformed);
    for place in [
        f.data(NOTES).join("in-the-app.andbackup"),
        f.files.join("no-such-directory").join("a.andbackup"),
        PathBuf::from("relative.andbackup"),
    ] {
        let r = f.end_of(f.backup(save(NOTES, &place.display().to_string(), PASSWORD)));
        refused(r, ErrorCode::BackupFile);
        assert!(!place.exists());
    }
    for r in [
        f.backup(check("com.example.absent")),
        f.save("com.example.absent", "x.andbackup"),
        f.restore("com.example.absent", "a.andbackup"),
    ] {
        refused(r, ErrorCode::NotInstalled);
    }
    refused(f.backup(check("..\\x")), ErrorCode::InvalidPackageName);
    assert_eq!(tree(&f.data(NOTES)), present);

    // An older version installed than the one saved, unless the app takes
    // the data of any version.
    f.uninstall(NOTES);
    f.install(&version(NOTES, 1), &key);
    f.write(NOTES, "files/a", b"older");
    let present = tree(&f.data(NOTES));
    refused(
        f.restore(NOTES, "a.andbackup"),
        ErrorCode::BackupOfNewerVersion,
    );
    assert_eq!(tree(&f.data(NOTES)), present);
    f.uninstall(NOTES);
    let mut any = version(NOTES, 1);
    any.backup = BackupSpec {
        restore_any_version: true,
        ..Default::default()
    };
    f.install(&any, &key);
    restored(f.restore(NOTES, "a.andbackup"), 1, BackupKeys::None, 0);
    assert_eq!(fs::read(f.app_file(NOTES, "files/a")).unwrap(), b"saved");

    // Another signer.
    f.uninstall(NOTES);
    f.install(&version(NOTES, 2), &TestKey::generate(KeyKind::P256, "Two"));
    f.write(NOTES, "files/a", b"of another");
    let present = tree(&f.data(NOTES));
    refused(
        f.restore(NOTES, "a.andbackup"),
        ErrorCode::BackupOfOtherSigner,
    );
    assert_eq!(tree(&f.data(NOTES)), present);

    // An app that does not want backups, also when an earlier version did.
    f.uninstall(NOTES);
    let mut no = version(NOTES, 3);
    no.backup = BackupSpec {
        allow: Some(false),
        ..Default::default()
    };
    f.install(&no, &key);
    refused(f.backup(check(NOTES)), ErrorCode::BackupNotAllowed);
    refused(f.save(NOTES, "no.andbackup"), ErrorCode::BackupNotAllowed);
    refused(f.restore(NOTES, "a.andbackup"), ErrorCode::BackupNotAllowed);
    assert!(!Path::new(&f.file("no.andbackup")).exists());
}

#[test]
fn nothing_else_happens_to_the_app_meanwhile() {
    let f = Fixture::new("busy");
    f.install(&ApkSpec::new(NOTES), &f.key.clone());
    f.write(NOTES, "files/a", b"a");
    let backups = f.ctx.supervisor.backups();
    {
        let _claim = backups.claim(NOTES, Purpose::Backup).ok().unwrap();
        // At once, not when the backup ends.
        let t = Instant::now();
        refused(f.ask(start(NOTES)), ErrorCode::Busy);
        refused(f.ask(clear(NOTES)), ErrorCode::Busy);
        refused(f.ask(uninstall(NOTES)), ErrorCode::Busy);
        refused(f.save(NOTES, "b.andbackup"), ErrorCode::Busy);
        refused(f.restore(NOTES, "b.andbackup"), ErrorCode::Busy);
        assert!(t.elapsed() < Duration::from_secs(10));
    }
    {
        let _claim = backups.claim(NOTES, Purpose::Change).ok().unwrap();
        refused(f.save(NOTES, "b.andbackup"), ErrorCode::Busy);
    }
    {
        // An install or update of the app goes on.
        let _hold = f.ctx.store.hold(NOTES).unwrap();
        refused(f.save(NOTES, "b.andbackup"), ErrorCode::Busy);
    }
    assert_eq!(fs::read(f.app_file(NOTES, "files/a")).unwrap(), b"a");
    // Free again after each.
    saved(f.save(NOTES, "b.andbackup"), 1);
    let r = f.ask(clear(NOTES));
    assert!(matches!(r, Response::DataCleared { .. }), "{r:?}");
    restored(f.restore(NOTES, "b.andbackup"), 1, BackupKeys::None, 0);

    // Two at once: one begins, the other is refused.
    let begun = f.backup(save(NOTES, &f.file("c.andbackup"), PASSWORD));
    refused(f.save(NOTES, "d.andbackup"), ErrorCode::Busy);
    saved(f.end_of(begun), 1);
    assert!(!Path::new(&f.file("d.andbackup")).exists());
}

#[test]
fn a_process_left_in_the_apps_container_is_ended() {
    let f = Fixture::new("process");
    f.install(&ApkSpec::new(NOTES), &f.key.clone());
    f.write(NOTES, "files/a", b"a");
    let record = f.ctx.store.get(NOTES).unwrap();
    let sandbox =
        appcontainer::sandbox(NOTES, &Salt::parse(&record.install_salt).unwrap()).unwrap();
    let temp = f.data(NOTES).join("tmp");
    fs::create_dir_all(&temp).unwrap();
    let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32\\cmd.exe");
    let env = appcontainer::container_environment(&temp);
    // `cmd` waits for input that never comes.
    let (_input, theirs) = std::io::pipe().map(|(r, w)| (w, r)).unwrap();
    let p = appcontainer::launch(&Launch {
        sandbox: &sandbox,
        capabilities: &[],
        exe: &cmd,
        args: &[],
        stdio: [
            Some(std::os::windows::io::AsHandle::as_handle(&theirs)),
            None,
            None,
        ],
        inherit: &[],
        job: None,
        environment: Some(&env),
        handle_env: None,
        current_dir: Some(&temp),
        suspended: false,
        less_privileged: None,
    })
    .unwrap();
    assert_eq!(p.wait(Duration::from_millis(500)).unwrap(), None, "it runs");
    // A wrong file does not end the app.
    refused(f.restore(NOTES, "missing.andbackup"), ErrorCode::BackupFile);
    assert_eq!(p.wait(Duration::ZERO).unwrap(), None, "it still runs");
    saved(f.save(NOTES, "a.andbackup"), 1);
    assert!(p.wait(Duration::from_secs(5)).unwrap().is_some());
}

#[test]
fn a_cancelled_backup_leaves_no_file_and_keeps_an_existing_one() {
    let f = Fixture::new("cancel");
    f.install(&ApkSpec::new(NOTES), &f.key.clone());
    f.write(NOTES, "files/a", b"a");
    // Reads as zeros without having been written.
    let big = fs::File::create(f.app_file(NOTES, "files/big")).unwrap();
    big.set_len(3 << 30).unwrap();
    drop(big);
    fs::write(f.file("old.andbackup"), b"an earlier file").unwrap();
    let begun = f.backup(save(NOTES, &f.file("old.andbackup"), PASSWORD));
    let Response::Backup(BackupResponse::Begun { job }) = begun else {
        panic!("{begun:?}");
    };
    refused(
        f.backup(BackupRequest::Cancel { job: job ^ 1 }),
        ErrorCode::UnknownInstall,
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        f.backup(BackupRequest::Cancel { job }),
        Response::Backup(BackupResponse::CancelNoted { cancelling: true })
    );
    refused(
        f.end_of(Response::Backup(BackupResponse::Begun { job })),
        ErrorCode::Cancelled,
    );
    // Its end is given once.
    let wait = BackupRequest::Wait {
        job,
        after: 0,
        timeout_ms: 0,
    };
    refused(f.backup(wait), ErrorCode::UnknownInstall);
    let files: Vec<_> = fs::read_dir(&f.files)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(files, ["old.andbackup"]);
    assert_eq!(
        fs::read(f.file("old.andbackup")).unwrap(),
        b"an earlier file"
    );
}

/// sysd ended while a restore had the present data aside.
#[test]
fn a_restore_that_was_cut_off_is_undone_before_anything_else() {
    let f = Fixture::new("cut");
    f.install(&ApkSpec::new(NOTES), &f.key.clone());
    f.write(NOTES, "files/a", b"present");
    let whole = tree(&f.data(NOTES));
    let staging = f.root.join("data").join(format!(".restore-{NOTES}"));
    let cut = || {
        fs::create_dir_all(staging.join("new")).unwrap();
        fs::write(staging.join("new").join("half"), b"restored").unwrap();
        fs::write(staging.join("journal"), "swap 1\n").unwrap();
        fs::rename(f.data(NOTES), staging.join("old")).unwrap();
    };
    let settled = |when: &str| {
        assert!(!staging.exists(), "{when}");
        assert_eq!(tree(&f.data(NOTES)), whole, "{when}");
    };
    cut();
    andruna_sysd::backup::settle_at_start(&f.ctx.layout);
    settled("at sysd's start");

    // When it could not be ended then: at the app's start, which fails here
    // for the want of an app host.
    cut();
    let r = f.ask(start(NOTES));
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    settled("at the app's start");

    // At a backup, and at an update.
    cut();
    saved(f.save(NOTES, "a.andbackup"), 1);
    settled("at a backup");
    cut();
    let mut newer = ApkSpec::new(NOTES);
    newer.version_code = 2;
    f.install(&newer, &f.key.clone());
    settled("at an update");

    // An uninstall leaves nothing of either.
    cut();
    f.uninstall(NOTES);
    assert!(!staging.exists() && !f.data(NOTES).exists());

    // A journal that cannot be read: the app does not start, and nothing of
    // its data is deleted.
    f.install(&ApkSpec::new(NOTES), &f.key.clone());
    f.write(NOTES, "files/a", b"present");
    cut();
    fs::write(staging.join("journal"), "?").unwrap();
    refused(f.ask(start(NOTES)), ErrorCode::AppDataInUse);
    refused(f.ask(clear(NOTES)), ErrorCode::AppDataInUse);
    refused(f.save(NOTES, "a.andbackup"), ErrorCode::AppDataInUse);
    assert!(staging.join("old").exists());
    fs::write(staging.join("journal"), "swap 1\n").unwrap();
    andruna_sysd::backup::settle_at_start(&f.ctx.layout);
    assert!(f.app_file(NOTES, "files/a").exists());
}
