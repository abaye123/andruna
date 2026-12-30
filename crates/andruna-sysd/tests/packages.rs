//! Package manager requests over the real pipe: inspect, install, list,
//! start activity, uninstall, with APKs built and signed at test time.

use std::fs;
use std::os::windows::io::AsHandle;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{
    Client, CompileStatus, Endpoint, ErrorCode, InstallProgress, InstallStage, PipeListener,
    PipeSecurity, Request, Response,
};
use andruna_pkg::testkit::apk::{ActivitySpec, ApkSpec};
use andruna_pkg::testkit::disk::HeldFile;
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};
use andruna_sysd::appcontainer::{self, ContainedProcess, Launch, Salt};
use andruna_sysd::apps::HostConfig;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::{Activity, Context, Layout, Server, Supervisor};

mod common;

struct Fixture {
    endpoint: Endpoint,
    root: PathBuf,
    ctx: Arc<Context>,
    server: Option<Server>,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let instance = format!("p{}-{name}", std::process::id());
        let root = andruna_sysd::appcontainer::ledger::test_data_dir(&format!("sysd-{name}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let endpoint = Endpoint::for_current_user(&instance).unwrap();
        let listener =
            PipeListener::bind(&endpoint, &PipeSecurity::current_user_only(&endpoint)).unwrap();
        let layout = Layout::new(root.clone());
        let activity = Arc::new(Activity::new(Duration::from_secs(3600)));
        let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
        // The real app host when it is built (no ART root is needed: an
        // APK's framework entry is refused before the runtime starts).
        let config = match common::app_exe_quiet() {
            Some(exe) => {
                let install = root.join("install");
                fs::create_dir_all(&install).unwrap();
                let copy = install.join("andruna-app.exe");
                fs::copy(&exe, &copy).unwrap();
                HostConfig {
                    exe: copy,
                    art_root: root.join("no-art"),
                    map_boot_image: false,
                    runtime_options: vec![],
                    environment: vec![],
                }
            }
            None => HostConfig::beside(&root.join("missing")),
        };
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
            ctx,
            server: Some(server),
        }
    }

    fn client(&self) -> Client {
        Client::connect(&self.endpoint, Duration::from_secs(5)).unwrap()
    }

    fn apk(&self, name: &str, spec: &ApkSpec, key: &TestKey) -> String {
        let p = self.root.join(name);
        fs::write(&p, spec.build(&SignConfig::new(key.clone()))).unwrap();
        p.display().to_string()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.ctx.supervisor.shutdown();
        if let Some(s) = self.server.take() {
            s.stop();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Shortcuts in the test root's Start menu folder.
fn links(f: &Fixture) -> usize {
    fs::read_dir(f.root.join("start-menu"))
        .map(|d| {
            d.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "lnk"))
                .count()
        })
        .unwrap_or(0)
}

fn code(r: Response) -> ErrorCode {
    match r {
        Response::Error { code, .. } => code,
        r => panic!("expected an error, got {r:?}"),
    }
}

#[test]
fn install_list_start_uninstall() {
    let f = Fixture::new("flow");
    let key = TestKey::generate(KeyKind::P256, "sysd test");
    let mut spec = ApkSpec::new("org.example.sysd");
    spec.activities = vec![
        ActivitySpec::launcher(".Main"),
        ActivitySpec::launcher(".Second"),
    ];
    spec.native_abis = vec!["arm64-v8a".into()];
    spec.dex = Some(b"dex\n035\0".to_vec());
    let apk = f.apk("app.apk", &spec, &key);
    let mut c = f.client();

    // Inspect: details without installing.
    match c
        .request(&Request::InspectPackage {
            paths: vec![apk.clone()],
            locale: "he-IL".into(),
        })
        .unwrap()
    {
        Response::PackageDetails(d) => {
            assert_eq!(d.package, "org.example.sysd");
            assert_eq!(d.version_code, 1);
            assert!(d.label.starts_with('\u{05d9}'), "{}", d.label);
            assert_eq!(d.signer_sha256, key.cert_sha256());
            assert_eq!(d.signature_scheme, 3);
            assert_eq!(d.permissions, ["android.permission.INTERNET"]);
            assert_eq!(d.native_abis, ["arm64-v8a"]);
            assert_eq!(d.installed_version_code, 0);
            assert!(PathBuf::from(&d.icon_png).is_file());
        }
        r => panic!("{r:?}"),
    }
    assert_eq!(
        c.request(&Request::ListPackages).unwrap(),
        Response::Packages { packages: vec![] }
    );

    // Install.
    match c
        .request(&Request::InstallPackage {
            paths: vec![apk.clone()],
        })
        .unwrap()
    {
        Response::Installed(o) => {
            assert_eq!(o.package, "org.example.sysd");
            assert!(!o.updated);
            // No andruna-app next to the test executable: reported, not
            // faked.
            assert_eq!(o.compile, CompileStatus::Unavailable);
            assert!(!o.compile_message.is_empty());
            assert_eq!(o.shortcuts, 2);
        }
        r => panic!("{r:?}"),
    }
    assert_eq!(
        c.request(&Request::ListPackages).unwrap(),
        Response::Packages {
            packages: vec!["org.example.sysd".into()]
        }
    );
    match c
        .request(&Request::ListPackageInfo {
            locale: "en".into(),
        })
        .unwrap()
    {
        Response::PackageInfos { packages } => {
            assert_eq!(packages.len(), 1);
            let p = &packages[0];
            assert_eq!(p.label, "Test App");
            assert_eq!(
                p.launcher_activities,
                ["org.example.sysd.Main", "org.example.sysd.Second"]
            );
            assert_eq!(p.app_user_model_id, "Andruna.App.org.example.sysd");
            assert!(PathBuf::from(&p.icon_ico).is_file());
            assert!(p.size_bytes > 0);
        }
        r => panic!("{r:?}"),
    }
    // Shortcuts of a test root go to <root>\start-menu.
    // Named in the Windows UI language; one per launcher activity.
    assert_eq!(links(&f), 2);

    // Start a launcher activity: the package comes from the database and
    // its AppContainer from the install; an APK starts through the
    // framework entry, which the host refuses honestly until the framework
    // is part of the runtime (or the host is not built).
    let r = c
        .request(&Request::StartActivity {
            package: "org.example.sysd".into(),
            activity: "org.example.sysd.Second".into(),
        })
        .unwrap();
    match r {
        Response::Error {
            code: ErrorCode::HostStartFailed,
            message,
        } => assert!(
            message.contains("framework") || message.contains("andruna-app.exe"),
            "{message}"
        ),
        r => panic!("{r:?}"),
    }
    let t = Instant::now();
    while f.ctx.supervisor.host_pid("org.example.sysd").is_some() {
        assert!(t.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(20));
    }
    let uninstall = Request::UninstallPackage {
        package: "org.example.sysd".into(),
        keep_data: false,
    };
    assert_eq!(c.request(&uninstall).unwrap(), Response::Uninstalled);
    assert_eq!(
        c.request(&Request::ListPackages).unwrap(),
        Response::Packages { packages: vec![] }
    );
    assert_eq!(links(&f), 0);
    assert_eq!(
        code(c.request(&uninstall).unwrap()),
        ErrorCode::NotInstalled
    );
}

/// The disk does not answer while an update is recorded: other apps start
/// and the lists open; the app that is updated starts after its update.
#[test]
fn a_start_waits_only_for_the_update_of_its_own_app() {
    let f = Fixture::new("slowdisk");
    let key = TestKey::generate(KeyKind::P256, "sysd test");
    let (first, second) = ("org.example.first", "org.example.second");
    let apk = |package: &str, version: u32, file: &str| {
        let mut spec = ApkSpec::new(package);
        spec.version_code = version;
        spec.activities = vec![ActivitySpec::launcher(".Main")];
        f.apk(file, &spec, &key)
    };
    let install = |path: String| {
        let r = f
            .client()
            .request(&Request::InstallPackage { paths: vec![path] });
        match r.unwrap() {
            Response::Installed(o) => o.version_code,
            r => panic!("{r:?}"),
        }
    };
    // No app runs without the framework: each start that is tried ends with
    // the same answer as in `install_list_start_uninstall`.
    let start = |package: &str| {
        let r = f.client().request(&Request::StartPackage {
            package: package.into(),
        });
        assert_eq!(code(r.unwrap()), ErrorCode::HostStartFailed);
    };
    install(apk(first, 1, "first.apk"));
    install(apk(second, 1, "second.apk"));
    let update = apk(second, 2, "second2.apk");
    let held = HeldFile::hold(&f.root.join("system").join("packages.json")).unwrap();
    std::thread::scope(|s| {
        let updating = s.spawn(|| install(update));
        assert!(held.wait_asked(Duration::from_secs(60)));
        let t = Instant::now();
        let list = f.client().request(&Request::ListPackages).unwrap();
        assert!(matches!(list, Response::Packages { packages } if packages.len() == 2));
        let waiting = s.spawn(|| start(second));
        std::thread::sleep(Duration::from_millis(200));
        start(first);
        assert!(t.elapsed() < Duration::from_secs(10));
        assert!(!waiting.is_finished() && !updating.is_finished());
        drop(held);
        assert_eq!(updating.join().unwrap(), 2);
    });
}

#[test]
fn refusals_map_to_error_codes() {
    let f = Fixture::new("refuse");
    let key = TestKey::generate(KeyKind::P256, "sysd refusals");
    let mut c = f.client();
    let install =
        |c: &mut Client, paths: Vec<String>| c.request(&Request::InstallPackage { paths }).unwrap();

    let mut arm32 = ApkSpec::new("org.example.arm");
    arm32.native_abis = vec!["armeabi-v7a".into()];
    let p = f.apk("arm.apk", &arm32, &key);
    assert_eq!(code(install(&mut c, vec![p])), ErrorCode::IncompatibleAbi);

    let junk = f.root.join("junk.apk");
    fs::write(&junk, b"junk").unwrap();
    assert_eq!(
        code(install(&mut c, vec![junk.display().to_string()])),
        ErrorCode::InvalidPackage
    );

    let mut cfg = SignConfig::new(key.clone());
    cfg.v2 = false;
    cfg.v3 = false;
    let unsigned = f.root.join("unsigned.apk");
    fs::write(&unsigned, ApkSpec::new("org.example.u").build(&cfg)).unwrap();
    assert_eq!(
        code(install(&mut c, vec![unsigned.display().to_string()])),
        ErrorCode::InvalidSignature
    );

    assert_eq!(
        code(install(&mut c, vec!["relative.apk".into()])),
        ErrorCode::Malformed
    );
    assert_eq!(code(install(&mut c, vec![])), ErrorCode::InvalidSplits);

    let base = ApkSpec::new("org.example.ok");
    let ok = f.apk("ok.apk", &base, &key);
    assert!(matches!(install(&mut c, vec![ok]), Response::Installed(_)));
    let other = TestKey::generate(KeyKind::P256, "other");
    let mut v2 = base.clone();
    v2.version_code = 2;
    let foreign = f.apk("foreign.apk", &v2, &other);
    assert_eq!(
        code(install(&mut c, vec![foreign])),
        ErrorCode::SignerMismatch
    );
    let mut old = base.clone();
    old.version_code = 0;
    let older = f.apk("older.apk", &old, &key);
    assert_eq!(code(install(&mut c, vec![older])), ErrorCode::Downgrade);
    // The connection stays usable after refusals.
    assert!(matches!(
        c.request(&Request::Ping).unwrap(),
        Response::Pong { .. }
    ));
    // Uninstall also deletes the AppContainer profile created at install.
    let r = c
        .request(&Request::UninstallPackage {
            package: "org.example.ok".into(),
            keep_data: false,
        })
        .unwrap();
    assert_eq!(r, Response::Uninstalled);
}

#[test]
fn clear_cache_and_clear_data() {
    let f = Fixture::new("clear");
    let key = TestKey::generate(KeyKind::P256, "sysd clear");
    let mut c = f.client();
    let pkg = "org.example.clear";
    let p = f.apk("clear.apk", &ApkSpec::new(pkg), &key);
    assert!(matches!(
        c.request(&Request::InstallPackage { paths: vec![p] })
            .unwrap(),
        Response::Installed(_)
    ));
    // What an app leaves in its data directory (the guest's `/`).
    let data = f.ctx.store.data_dir(pkg);
    let app = data.join(r"data\user\0").join(pkg);
    let write = |rel: &str, len: usize| {
        let p = app.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![7u8; len]).unwrap();
    };
    write(r"cache\a.tmp", 1000);
    write(r"cache\deep\b.tmp", 24);
    write(r"code_cache\c.bin", 100);
    write(r"files\keep.txt", 5);
    write(r"shared_prefs\prefs.xml", 7);
    let de_cache = data.join(r"data\user_de\0").join(pkg).join("cache");
    fs::create_dir_all(&de_cache).unwrap();
    fs::write(de_cache.join("d.tmp"), [1u8; 10]).unwrap();

    let clear = |c: &mut Client, cache_only: bool| {
        c.request(&Request::ClearPackageData {
            package: pkg.into(),
            cache_only,
        })
        .unwrap()
    };
    // The cache: its contents go, the directories and the rest stay.
    assert_eq!(
        clear(&mut c, true),
        Response::DataCleared { freed_bytes: 1134 }
    );
    assert!(app.join("cache").is_dir());
    assert_eq!(fs::read_dir(app.join("cache")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(app.join("code_cache")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&de_cache).unwrap().count(), 0);
    assert!(app.join(r"files\keep.txt").is_file());
    assert_eq!(
        clear(&mut c, true),
        Response::DataCleared { freed_bytes: 0 }
    );

    // Everything: the data directory is emptied, not removed.
    assert_eq!(
        clear(&mut c, false),
        Response::DataCleared { freed_bytes: 12 }
    );
    assert!(data.is_dir());
    assert_eq!(fs::read_dir(&data).unwrap().count(), 0);

    let other = |c: &mut Client, package: &str| {
        code(
            c.request(&Request::ClearPackageData {
                package: package.into(),
                cache_only: false,
            })
            .unwrap(),
        )
    };
    assert_eq!(other(&mut c, "org.example.none"), ErrorCode::NotInstalled);
    assert_eq!(
        other(&mut c, "not a package"),
        ErrorCode::InvalidPackageName
    );
}

/// Ends with the test, also with one that fails.
struct Holder(ContainedProcess);

impl Drop for Holder {
    fn drop(&mut self) {
        self.0.kill();
        let _ = self.0.wait(Duration::from_secs(5));
    }
}

/// A process in the container of `pkg`, in no job of its app, as a browser
/// that outlives it: it keeps `files\\held.txt` open and shares it with
/// nobody who wants to delete it.
fn holds_a_file(f: &Fixture, pkg: &str) -> Holder {
    let salt = f.ctx.store.get(pkg).expect("installed").install_salt;
    let salt = Salt::parse(&salt).unwrap();
    let data = f.ctx.store.data_dir(pkg);
    let dir = data.join(r"data\user\0").join(pkg).join("files");
    fs::create_dir_all(&dir).unwrap();
    let cmd = PathBuf::from(std::env::var("SystemRoot").unwrap()).join(r"System32\cmd.exe");
    let args = "/d /c (for /l %i in (0,0,1) do @set x=1 ) > held.txt".split(' ');
    // cmd keeps its own output aside while it writes to the file.
    let nul = fs::File::options()
        .read(true)
        .write(true)
        .open("NUL")
        .unwrap();
    let p = appcontainer::launch(&Launch {
        sandbox: &appcontainer::sandbox(pkg, &salt).unwrap(),
        capabilities: &[],
        exe: &cmd,
        args: &args.map(String::from).collect::<Vec<_>>(),
        stdio: [Some(nul.as_handle()); 3],
        inherit: &[],
        job: None,
        environment: Some(&appcontainer::container_environment(&dir)),
        handle_env: None,
        current_dir: Some(&dir),
        suspended: false,
        less_privileged: None,
    })
    .unwrap();
    let p = Holder(p);
    let held = dir.join("held.txt");
    let end = Instant::now() + Duration::from_secs(20);
    while !held.exists() {
        assert_eq!(p.0.wait(Duration::from_millis(20)).unwrap(), None);
        assert!(Instant::now() < end, "it opens no file");
    }
    assert!(fs::remove_file(&held).is_err(), "it does not hold the file");
    p
}

fn runs(p: &Holder) -> bool {
    p.0.wait(Duration::ZERO).unwrap().is_none()
}

/// A process of an app that still ends when its data is deleted does not
/// keep any of it; another app's goes on with its own.
#[test]
fn what_still_runs_of_an_app_keeps_none_of_its_data() {
    let f = Fixture::new("held");
    let key = TestKey::generate(KeyKind::P256, "sysd held");
    let mut c = f.client();
    let (pkg, other) = ("org.example.holds", "org.example.beside");
    let mut install = |name: &str| {
        let p = f.apk(&format!("{name}.apk"), &ApkSpec::new(name), &key);
        let r = c.request(&Request::InstallPackage { paths: vec![p] });
        assert!(matches!(r, Ok(Response::Installed(_))), "{r:?}");
    };
    install(pkg);
    install(other);
    let data = f.ctx.store.data_dir(pkg);
    let beside = holds_a_file(&f, other);

    let p = holds_a_file(&f, pkg);
    let r = andruna_sysd::pkg::clear_data(&f.ctx, pkg, false);
    assert!(matches!(r, Response::DataCleared { .. }), "{r:?}");
    assert_eq!(fs::read_dir(&data).unwrap().count(), 0);
    assert!(!runs(&p));

    // The cache alone leaves it, as it leaves the app.
    let p = holds_a_file(&f, pkg);
    let r = andruna_sysd::pkg::clear_data(&f.ctx, pkg, true);
    assert!(matches!(r, Response::DataCleared { .. }), "{r:?}");
    assert!(runs(&p));

    // Uninstalled, and installed again: nothing of the first.
    let r = andruna_sysd::pkg::uninstall(&f.ctx, pkg, false);
    assert_eq!(r, Response::Uninstalled);
    assert!(!data.exists(), "its data stays");
    assert!(!runs(&p));
    install(pkg);

    // Kept data stays whole.
    let p = holds_a_file(&f, pkg);
    let r = andruna_sysd::pkg::uninstall(&f.ctx, pkg, true);
    assert_eq!(r, Response::Uninstalled);
    assert!(!runs(&p));
    let held = |pkg: &str| {
        let dir = f.ctx.store.data_dir(pkg).join(r"data\user\0").join(pkg);
        dir.join(r"files\held.txt")
    };
    assert!(held(pkg).is_file());

    assert!(runs(&beside), "another app's process was ended");
    assert!(held(other).is_file());
}

/// What a program outside Andruna holds of an app's data is said to be
/// left, and the next request deletes it.
#[test]
fn data_that_cannot_be_cleared_is_not_said_to_be() {
    let f = Fixture::new("unclear");
    let key = TestKey::generate(KeyKind::P256, "sysd unclear");
    let pkg = "org.example.unclear";
    let p = f.apk("unclear.apk", &ApkSpec::new(pkg), &key);
    let r = f
        .client()
        .request(&Request::InstallPackage { paths: vec![p] });
    assert!(matches!(r, Ok(Response::Installed(_))), "{r:?}");
    let data = f.ctx.store.data_dir(pkg);
    fs::write(data.join("held.txt"), b"held").unwrap();
    let hold = || {
        use std::os::windows::fs::OpenOptionsExt;
        let mut o = fs::OpenOptions::new();
        o.read(true)
            .share_mode(1)
            .open(data.join("held.txt"))
            .unwrap()
    };
    let held = hold();
    let r = andruna_sysd::pkg::clear_data(&f.ctx, pkg, false);
    assert_eq!(code(r), ErrorCode::Internal);
    assert!(data.join("held.txt").is_file());
    drop(held);

    // One that lets go soon (a virus scanner) is waited for.
    let held = hold();
    std::thread::scope(|s| {
        s.spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            drop(held);
        });
        let r = andruna_sysd::pkg::clear_data(&f.ctx, pkg, false);
        assert_eq!(r, Response::DataCleared { freed_bytes: 4 });
    });
    assert_eq!(fs::read_dir(&data).unwrap().count(), 0);
}

/// The choice, version code and signers of an InstallerSource answer.
fn installer_source(r: Response) -> (u8, u64, String) {
    match r {
        Response::InstallerSource {
            choice,
            listed,
            version_code,
            signers,
        } => {
            assert!(!listed, "the curated list starts empty");
            (choice, version_code, signers)
        }
        r => panic!("not an installer source: {r:?}"),
    }
}

/// The "installed from Google Play" setting (ADR 0174): kept per package
/// across sysd's requests and its file, answered with the package's
/// version code and signer digests, and forgotten on uninstall.
#[test]
fn installer_source_is_kept_and_forgotten_on_uninstall() {
    use andruna_ipc::proto::{INSTALLER_DEFAULT, INSTALLER_OFF, INSTALLER_ON};
    let f = Fixture::new("installer");
    let key = TestKey::generate(KeyKind::P256, "sysd installer");
    let mut c = f.client();
    let pkg = "org.example.installer";
    let p = f.apk("installer.apk", &ApkSpec::new(pkg), &key);
    let installed = c.request(&Request::InstallPackage { paths: vec![p] });
    let Ok(Response::Installed(installed)) = installed else {
        panic!("not installed");
    };
    let get = |c: &mut Client| {
        c.request(&Request::GetInstallerSource {
            package: pkg.into(),
        })
        .unwrap()
    };
    let set = |c: &mut Client, choice: u8| {
        c.request(&Request::SetInstallerSource {
            package: pkg.into(),
            choice,
        })
        .unwrap()
    };
    let (choice, version_code, signers) = installer_source(get(&mut c));
    assert_eq!(choice, INSTALLER_DEFAULT);
    assert_eq!(version_code, installed.version_code);
    assert_eq!(signers.len(), 64, "one SHA-256 digest: {signers}");
    assert!(signers.bytes().all(|b| b.is_ascii_hexdigit()));

    assert_eq!(installer_source(set(&mut c, INSTALLER_ON)).0, INSTALLER_ON);
    let file = f.ctx.layout.root.join(r"system\installer-sources.txt");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        format!("andruna-installer-sources 1\n{pkg} on\n")
    );
    assert_eq!(
        installer_source(set(&mut c, INSTALLER_OFF)).0,
        INSTALLER_OFF
    );
    assert_eq!(code(set(&mut c, 9)), ErrorCode::InvalidChoice);
    assert_eq!(
        installer_source(get(&mut c)).0,
        INSTALLER_OFF,
        "an invalid choice changes nothing"
    );

    let r = c
        .request(&Request::UninstallPackage {
            package: pkg.into(),
            keep_data: true,
        })
        .unwrap();
    assert_eq!(r, Response::Uninstalled);
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "andruna-installer-sources 1\n",
        "forgotten on uninstall, also when the data is kept"
    );
    assert_eq!(code(get(&mut c)), ErrorCode::NotInstalled);
    let bad = c
        .request(&Request::GetInstallerSource {
            package: "not a package".into(),
        })
        .unwrap();
    assert_eq!(code(bad), ErrorCode::InvalidPackageName);
}

/// The shortcut on the desktop (ADR 0243) through sysd's requests.
#[test]
fn a_desktop_shortcut_is_asked_for_and_removed() {
    let f = Fixture::new("desktop");
    let key = TestKey::generate(KeyKind::P256, "sysd desktop");
    let mut c = f.client();
    let pkg = "org.example.desktop";
    let p = f.apk("desktop.apk", &ApkSpec::new(pkg), &key);
    let r = c.request(&Request::InstallPackage { paths: vec![p] });
    assert!(matches!(r, Ok(Response::Installed(_))), "{r:?}");
    let get = |package: &str| Request::GetDesktopShortcut {
        package: package.into(),
    };
    let set = |on: bool| Request::SetDesktopShortcut {
        package: pkg.into(),
        on,
    };
    let state = |present: bool| Response::DesktopShortcut {
        available: true,
        present,
    };
    let files = || {
        fs::read_dir(f.ctx.layout.root.join("desktop"))
            .map(|d| d.count())
            .unwrap_or(0)
    };
    assert_eq!(c.request(&get(pkg)).unwrap(), state(false));
    assert_eq!(files(), 0);
    assert_eq!(c.request(&set(true)).unwrap(), state(true));
    assert_eq!(files(), 1);
    assert_eq!(c.request(&get(pkg)).unwrap(), state(true));
    assert_eq!(c.request(&set(false)).unwrap(), state(false));
    assert_eq!(files(), 0);
    assert_eq!(
        code(c.request(&get("org.example.none")).unwrap()),
        ErrorCode::NotInstalled
    );
    assert_eq!(
        code(c.request(&get("not a package")).unwrap()),
        ErrorCode::InvalidPackageName
    );
}

/// An APK whose copy takes several chunks (8 MB of stored asset).
fn big_spec(package: &str) -> ApkSpec {
    let mut spec = ApkSpec::new(package);
    spec.native_abis = vec!["x86_64".into(), "arm64-v8a".into()];
    spec.dex = Some(b"dex\n035\0".to_vec());
    spec.extra = vec![andruna_pkg::testkit::zipw::ZipEntry::stored(
        "assets/big.bin",
        vec![0x5a; 8 << 20],
    )];
    spec
}

/// Follows install `id` with WaitInstall until it ends; the progress
/// reports seen and the final answer.
fn follow(c: &mut Client, id: u64) -> (Vec<InstallProgress>, Response) {
    let mut seen: Vec<InstallProgress> = Vec::new();
    let mut after = 0;
    let until = Instant::now() + Duration::from_secs(120);
    loop {
        assert!(Instant::now() < until, "the install did not end: {seen:?}");
        match c
            .request(&Request::WaitInstall {
                install: id,
                after,
                timeout_ms: 2000,
            })
            .unwrap()
        {
            Response::InstallProgress(p) => {
                after = p.seq;
                if seen.last() != Some(&p) {
                    seen.push(p);
                }
            }
            r => return (seen, r),
        }
    }
}

/// Issue 218, as the manager does it: the details say what data was kept,
/// the plain install is refused, and the other one deletes the data.
#[test]
fn an_older_version_is_installed_over_kept_data_only_without_it() {
    let f = Fixture::new("kept-newer");
    let key = TestKey::generate(KeyKind::P256, "sysd kept");
    let package = "org.example.keptdata";
    let apk = |v: u32| {
        let mut s = ApkSpec::new(package);
        s.version_code = v;
        f.apk(&format!("v{v}.apk"), &s, &key)
    };
    let mut c = f.client();
    let begin = |c: &mut Client, r: Request| match c.request(&r).unwrap() {
        Response::InstallBegun { install } => follow(c, install).1,
        r => panic!("{r:?}"),
    };
    let r = begin(
        &mut c,
        Request::BeginInstall {
            paths: vec![apk(5)],
        },
    );
    assert!(matches!(r, Response::Installed(_)), "{r:?}");
    let data = f.root.join("data").join(package);
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("notes.db"), b"5").unwrap();
    let r = c
        .request(&Request::UninstallPackage {
            package: package.into(),
            keep_data: true,
        })
        .unwrap();
    assert_eq!(r, Response::Uninstalled);

    let old = apk(4);
    let paths = vec![old.clone()];
    match c
        .request(&Request::InspectPackage {
            paths: paths.clone(),
            locale: "en".into(),
        })
        .unwrap()
    {
        Response::PackageDetails(d) => {
            assert_eq!(
                (d.installed_version_code, d.newer_data_version_code),
                (0, 5)
            );
        }
        r => panic!("{r:?}"),
    }
    let refused = |r: Response| {
        assert!(
            matches!(
                r,
                Response::Error {
                    code: ErrorCode::KeptDataNewer,
                    ..
                }
            ),
            "{r:?}"
        );
        assert!(data.join("notes.db").is_file());
    };
    refused(begin(
        &mut c,
        Request::BeginInstall {
            paths: paths.clone(),
        },
    ));
    refused(
        c.request(&Request::InstallPackage {
            paths: paths.clone(),
        })
        .unwrap(),
    );
    let deleting = |v| Request::BeginInstallDeletingData {
        paths: paths.clone(),
        data_version_code: v,
    };
    refused(begin(&mut c, deleting(4)));
    match begin(&mut c, deleting(5)) {
        Response::Installed(o) => assert_eq!((o.version_code, o.updated), (4, false)),
        r => panic!("{r:?}"),
    }
    assert!(!data.join("notes.db").exists());
}

#[test]
fn begin_install_reports_progress_in_order_and_ends_installed() {
    let f = Fixture::new("progress");
    let key = TestKey::generate(KeyKind::P256, "sysd progress");
    let apk = f.apk("big.apk", &big_spec("org.example.progress"), &key);
    let mut c = f.client();
    let id = match c
        .request(&Request::BeginInstall {
            paths: vec![apk.clone()],
        })
        .unwrap()
    {
        Response::InstallBegun { install } => install,
        r => panic!("{r:?}"),
    };
    let (seen, end) = follow(&mut c, id);
    match end {
        Response::Installed(o) => {
            assert_eq!(o.package, "org.example.progress");
            assert_eq!(o.compile, CompileStatus::Unavailable);
        }
        r => panic!("{r:?} after {seen:?}"),
    }
    assert!(!seen.is_empty());
    // Stages never go back; within a stage the count never goes back nor
    // past its total; the sequence numbers increase.
    for w in seen.windows(2) {
        assert!(w[0].seq < w[1].seq, "{seen:?}");
        let (a, b) = (w[0].stage.to_u8(), w[1].stage.to_u8());
        assert!(a <= b, "{seen:?}");
        if a == b {
            assert!(w[0].done <= w[1].done, "{seen:?}");
        }
    }
    assert!(seen.iter().all(|p| p.total == 0 || p.done <= p.total));
    // Once registering, a cancel no longer works.
    assert!(
        seen.iter()
            .filter(|p| p.stage.to_u8() >= InstallStage::Registering.to_u8())
            .all(|p| !p.cancellable)
    );
    assert!(
        seen.iter()
            .filter(|p| p.stage.to_u8() < InstallStage::Registering.to_u8())
            .all(|p| p.cancellable)
    );
    // The answer was given: the handle is gone, and a cancel says so.
    assert_eq!(
        code(
            c.request(&Request::WaitInstall {
                install: id,
                after: 0,
                timeout_ms: 0,
            })
            .unwrap()
        ),
        ErrorCode::UnknownInstall
    );
    assert_eq!(
        code(c.request(&Request::CancelInstall { install: id }).unwrap()),
        ErrorCode::UnknownInstall
    );
    assert_eq!(
        c.request(&Request::ListPackages).unwrap(),
        Response::Packages {
            packages: vec!["org.example.progress".into()]
        }
    );
}

#[test]
fn cancel_install_stops_it_and_leaves_nothing() {
    let f = Fixture::new("cancel");
    let key = TestKey::generate(KeyKind::P256, "sysd cancel");
    let apk = f.apk("big.apk", &big_spec("org.example.cancelled"), &key);
    let mut c = f.client();
    let id = match c
        .request(&Request::BeginInstall { paths: vec![apk] })
        .unwrap()
    {
        Response::InstallBegun { install } => install,
        r => panic!("{r:?}"),
    };
    // Another process can neither follow nor cancel it.
    let other = std::process::id() + 1;
    assert_eq!(
        code(f.ctx.installs.cancel(other, id)),
        ErrorCode::UnknownInstall
    );
    assert_eq!(
        code(f.ctx.installs.wait(other, id, 0, 0)),
        ErrorCode::UnknownInstall
    );
    assert_eq!(
        c.request(&Request::CancelInstall { install: id }).unwrap(),
        Response::InstallCancelNoted { cancelling: true }
    );
    let (seen, end) = follow(&mut c, id);
    assert_eq!(code(end), ErrorCode::Cancelled, "{seen:?}");
    assert!(seen.iter().all(|p| p.stage != InstallStage::Finished));
    // No package record, no files of it, no shortcut.
    assert_eq!(
        c.request(&Request::ListPackages).unwrap(),
        Response::Packages { packages: vec![] }
    );
    assert!(f.ctx.store.get("org.example.cancelled").is_none());
    let left: Vec<_> = fs::read_dir(f.ctx.store.app_root())
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");
    assert!(!f.ctx.store.data_dir("org.example.cancelled").exists());
    assert_eq!(links(&f), 0);

    // An install from a relative path is refused before it begins.
    assert_eq!(
        code(
            c.request(&Request::BeginInstall {
                paths: vec!["app.apk".into()],
            })
            .unwrap()
        ),
        ErrorCode::Malformed
    );
}
