//! The install flow end to end on real files: APKs built and signed at
//! test time, a store in a temporary directory, shortcuts in a temporary
//! folder and uninstall entries under a test registry key (removed at the
//! end).

use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use andruna_pkg::Code;
use andruna_pkg::db::PackageRecord;
use andruna_pkg::desktop::{Desktop, JumpItem, JumpLists, app_user_model_id};
use andruna_pkg::hooks::{InstallHooks, InstalledPackage};
use andruna_pkg::store::{Store, StoreConfig};
use andruna_pkg::sys;
use andruna_pkg::testkit::apk::{ActivitySpec, ApkSpec, IconSpec};
use andruna_pkg::testkit::disk::HeldFile;
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};
use andruna_pkg::testkit::zipw::{ZipEntry, ZipWriter};

fn key() -> &'static TestKey {
    static K: OnceLock<TestKey> = OnceLock::new();
    K.get_or_init(|| TestKey::generate(KeyKind::P256, "Install test"))
}

fn other_key() -> &'static TestKey {
    static K: OnceLock<TestKey> = OnceLock::new();
    K.get_or_init(|| TestKey::generate(KeyKind::P256, "Other"))
}

struct Env {
    dir: PathBuf,
    reg: String,
    store: Store,
}

impl Env {
    fn new(name: &str) -> Self {
        Self::with_hooks(name, Arc::new(andruna_pkg::hooks::NoHooks))
    }

    fn with_hooks(name: &str, hooks: Arc<dyn InstallHooks>) -> Self {
        let dir =
            std::env::temp_dir().join(format!("andruna-pkg-install-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let reg = format!(r"Software\Andruna\Tests\pkg-{}-{name}", std::process::id());
        let mut cfg = StoreConfig::new(dir.join("root"));
        cfg.desktop = Some(Desktop {
            shortcuts_dir: dir.join("Programs"),
            desktop_dir: Some(dir.join("Desktop")),
            uninstall_root: Some(reg.clone()),
            launch_exe: PathBuf::from(r"C:\Program Files\Andruna\andruna-launch.exe"),
            jump_lists: JumpLists::Links,
        });
        cfg.ui_locale = "en-US".into();
        cfg.hooks = hooks;
        cfg.abis = vec!["x86_64".into(), "arm64-v8a".into()];
        cfg.held_files_wait = Duration::from_secs(1);
        Self {
            store: Store::open(cfg).unwrap(),
            dir,
            reg,
        }
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn apk(&self, name: &str, spec: &ApkSpec, key: &TestKey) -> PathBuf {
        self.write(name, &spec.build(&SignConfig::new(key.clone())))
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = sys::delete_user_key(&self.reg);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn files(dir: &Path) -> Vec<String> {
    let mut v = Vec::new();
    fn walk(base: &Path, d: &Path, v: &mut Vec<String>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(base, &p, v);
            } else {
                v.push(
                    p.strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    walk(dir, dir, &mut v);
    v.sort();
    v
}

#[test]
fn install_update_uninstall() {
    let env = Env::new("full");
    let mut spec = ApkSpec::new("org.example.full");
    spec.native_abis = vec!["x86_64".into(), "arm64-v8a".into()];
    spec.dex = Some(b"dex\n035\0not a real dex".to_vec());
    let apk = env.apk("full.apk", &spec, key());

    let r = env.store.install(std::slice::from_ref(&apk)).unwrap();
    assert!(!r.updated);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert_eq!(
        r.compile.as_str(),
        "unavailable",
        "no andruna-app configured"
    );
    let rec = &r.record;
    assert_eq!(rec.package, "org.example.full");
    assert_eq!(rec.abi.as_deref(), Some("x86_64"));
    assert_eq!(rec.uid, 10_000);
    assert_eq!(rec.signing.signers, vec![key().cert_sha256()]);
    assert!(rec.labels.contains(&("".into(), "Test App".into())));
    assert!(rec.labels.iter().any(|(l, _)| l == "he"));
    assert_eq!(rec.launchers[0].activity, "org.example.full.MainActivity");
    let app = env.store.app_dir("org.example.full");
    assert_eq!(
        files(&app),
        [
            "base.apk",
            "icon.ico",
            "icon.png",
            "lib/x86_64/libtest.so",
            "starting-window.txt"
        ]
    );
    assert!(env.store.data_dir("org.example.full").is_dir());
    assert_eq!(
        std::fs::read(app.join("base.apk")).unwrap(),
        std::fs::read(&apk).unwrap()
    );

    // The shortcut, read back through the shell.
    let link = rec.launchers[0].shortcut.clone().unwrap();
    assert_eq!(link, env.dir.join("Programs").join("Test App.lnk"));
    let s = sys::read_shortcut(&link).unwrap();
    assert_eq!(
        s.target,
        PathBuf::from(r"C:\Program Files\Andruna\andruna-launch.exe")
    );
    assert_eq!(s.arguments, "org.example.full");
    assert_eq!(s.app_user_model_id, "Andruna.App.org.example.full");
    assert_eq!(s.icon.as_deref(), Some(app.join("icon.ico").as_path()));
    // The uninstall entry.
    let key_path = rec.uninstall_key.clone().unwrap();
    assert_eq!(
        sys::read_user_string(&key_path, "DisplayName").unwrap(),
        "Test App"
    );
    assert_eq!(
        sys::read_user_string(&key_path, "UninstallString").unwrap(),
        r#""C:\Program Files\Andruna\andruna-launch.exe" --uninstall org.example.full"#
    );

    // Same version again, then a newer one: an update keeps uid, salt and
    // install time.
    let r2 = env.store.install(std::slice::from_ref(&apk)).unwrap();
    assert!(r2.updated);
    spec.version_code = 2;
    spec.version_name = "2.0".into();
    spec.labels = vec![("".into(), "Renamed".into())];
    let v2 = env.apk("v2.apk", &spec, key());
    let r3 = env.store.install(&[v2]).unwrap();
    assert!(r3.updated);
    assert_eq!(r3.record.uid, rec.uid);
    assert_eq!(r3.record.install_salt, rec.install_salt);
    assert_eq!(r3.record.installed_ms, rec.installed_ms);
    assert_eq!(r3.record.version_code, 2);
    assert!(!link.exists(), "the old shortcut is replaced");
    assert!(env.dir.join("Programs").join("Renamed.lnk").exists());
    assert_eq!(env.store.list().len(), 1);

    // Downgrade and another signer are refused; nothing changes.
    let e = env.store.install(std::slice::from_ref(&apk)).unwrap_err();
    assert_eq!(e.code, Code::Downgrade);
    spec.version_code = 3;
    let foreign = env.apk("foreign.apk", &spec, other_key());
    assert_eq!(
        env.store.install(&[foreign]).unwrap_err().code,
        Code::SignerMismatch
    );
    assert_eq!(env.store.get("org.example.full").unwrap().version_code, 2);
    assert!(app.join("base.apk").is_file());

    // A database reopened from disk has the same record.
    let reopened = Store::open(StoreConfig::new(env.dir.join("root"))).unwrap();
    assert_eq!(
        reopened.get("org.example.full"),
        env.store.get("org.example.full")
    );
    drop(reopened);

    // Uninstall with keep_data, then the data stays.
    std::fs::write(
        env.store.data_dir("org.example.full").join("prefs.xml"),
        b"x",
    )
    .unwrap();
    env.store.uninstall("org.example.full", true).unwrap();
    assert!(!app.exists());
    assert!(
        env.store
            .data_dir("org.example.full")
            .join("prefs.xml")
            .exists()
    );
    assert!(!env.dir.join("Programs").join("Renamed.lnk").exists());
    assert!(sys::read_user_string(&key_path, "DisplayName").is_err());
    assert!(env.store.list().is_empty());
    assert_eq!(
        env.store
            .uninstall("org.example.full", false)
            .unwrap_err()
            .code,
        Code::NotInstalled
    );
    // No staging or trash directories remain.
    let left: Vec<_> = std::fs::read_dir(env.store.app_root())
        .unwrap()
        .flatten()
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn uninstall_without_keep_data_removes_data() {
    let env = Env::new("nodata");
    let apk = env.apk("a.apk", &ApkSpec::new("org.example.nodata"), key());
    env.store.install(&[apk]).unwrap();
    env.store.uninstall("org.example.nodata", false).unwrap();
    assert!(!env.store.data_dir("org.example.nodata").exists());
}

/// The app's own shortcuts follow what it shows and go with it.
#[test]
fn a_jump_list_belongs_to_an_installed_app() {
    let env = Env::new("jump");
    let package = "org.example.jump";
    let item = |id: &str| JumpItem {
        id: id.into(),
        label: format!("Open {id}"),
        icon: None,
    };
    let dir = env
        .dir
        .join(r"Programs\.jump-lists")
        .join(app_user_model_id(package));
    let shown = || {
        (0..)
            .map_while(|i| sys::read_shortcut(&dir.join(format!("{i}.lnk"))).ok())
            .map(|s| (s.arguments, s.icon.is_some()))
            .collect::<Vec<_>>()
    };
    // Not of an app that is not there.
    env.store.set_jump_list(package, &[item("a")]).unwrap();
    assert_eq!(shown(), []);
    let mut spec = ApkSpec::new(package);
    spec.icon = IconSpec::Png(0xFF00_FF00);
    env.store
        .install(&[env.apk("a.apk", &spec, key())])
        .unwrap();
    env.store
        .set_jump_list(package, &[item("a"), item("b")])
        .unwrap();
    // Without an icon of its own a shortcut has the app's.
    assert_eq!(
        shown(),
        [
            (format!("--shortcut 61 {package}"), true),
            (format!("--shortcut 62 {package}"), true)
        ]
    );
    env.store.set_jump_list(package, &[item("b")]).unwrap();
    assert_eq!(shown(), [(format!("--shortcut 62 {package}"), true)]);
    env.store.uninstall(package, true).unwrap();
    assert_eq!(shown(), []);
}

#[test]
fn splits_are_selected_and_checked() {
    let env = Env::new("splits");
    let base = ApkSpec::new("org.example.split");
    let mk = |name: &str, abi: Option<&str>| {
        let mut s = ApkSpec::split_of(&base, name);
        if let Some(a) = abi {
            s.native_abis = vec![a.into()];
        }
        s
    };
    let paths = vec![
        env.apk("base.apk", &base, key()),
        env.apk("x64.apk", &mk("config.x86_64", Some("x86_64")), key()),
        env.apk("arm.apk", &mk("config.arm64_v8a", Some("arm64-v8a")), key()),
        env.apk("he.apk", &mk("config.he", None), key()),
        env.apk("xx.apk", &mk("config.xxhdpi", None), key()),
        env.apk("m.apk", &mk("config.mdpi", None), key()),
    ];
    let r = env.store.install(&paths).unwrap();
    assert_eq!(
        r.record.splits,
        ["config.he", "config.mdpi", "config.x86_64", "config.xxhdpi"]
    );
    assert_eq!(r.record.abi.as_deref(), Some("x86_64"));
    let app = env.store.app_dir("org.example.split");
    assert_eq!(
        files(&app),
        [
            "base.apk",
            "icon.ico",
            "icon.png",
            "lib/x86_64/libtest.so",
            "split_config.he.apk",
            "split_config.mdpi.apk",
            "split_config.x86_64.apk",
            "split_config.xxhdpi.apk",
            "starting-window.txt"
        ]
    );

    // The same set as one .apks bundle.
    let mut bundle = ZipWriter::new();
    for (i, p) in paths.iter().enumerate() {
        bundle.add(ZipEntry::stored(
            &format!("splits/{i}.apk"),
            std::fs::read(p).unwrap(),
        ));
    }
    let apks = env.write("bundle.apks", &bundle.finish());
    assert!(env.store.install(&[apks]).unwrap().updated);

    // Errors.
    let two_bases = vec![paths[0].clone(), env.apk("b2.apk", &base, key())];
    assert_eq!(
        env.store.install(&two_bases).unwrap_err().code,
        Code::InvalidSplits
    );
    let mut wrong_version = mk("config.fr", None);
    wrong_version.version_code = 9;
    let set = vec![paths[0].clone(), env.apk("wv.apk", &wrong_version, key())];
    assert_eq!(
        env.store.install(&set).unwrap_err().code,
        Code::InvalidSplits
    );
    let set = vec![
        paths[0].clone(),
        env.apk("ws.apk", &mk("config.fr", None), other_key()),
    ];
    assert_eq!(
        env.store.install(&set).unwrap_err().code,
        Code::MixedSigners
    );
    let only_split = vec![paths[3].clone()];
    assert_eq!(
        env.store.install(&only_split).unwrap_err().code,
        Code::MissingBase
    );
}

#[test]
fn a_base_that_requires_splits_is_refused_without_them() {
    let env = Env::new("required");
    // isSplitRequired, or the app bundle's meta-data: the base alone is
    // only part of the app.
    for (i, meta) in [false, true].into_iter().enumerate() {
        let mut base = ApkSpec::new(&format!("org.example.required{i}"));
        if meta {
            base.splits_required_meta = true;
        } else {
            base.is_split_required = true;
        }
        let parsed =
            andruna_pkg::apk::parse_file(&env.apk(&format!("r{i}.apk"), &base, key())).unwrap();
        assert!(parsed.manifest.split_required);
        let alone = vec![env.apk(&format!("r{i}.apk"), &base, key())];
        let e = env.store.install(&alone).unwrap_err();
        assert_eq!(e.code, Code::MissingSplits, "{e}");
        assert_eq!(e.code.as_str(), "missing_splits");
        // With a split it installs.
        let set = vec![
            alone[0].clone(),
            env.apk(
                &format!("r{i}-he.apk"),
                &ApkSpec::split_of(&base, "config.he"),
                key(),
            ),
        ];
        env.store.install(&set).unwrap();
    }

    // requiredSplitTypes: the splits given must provide every type.
    let mut base = ApkSpec::new("org.example.types");
    base.required_split_types = vec!["base__abi".into(), "base__density".into()];
    let mut abi = ApkSpec::split_of(&base, "config.x86_64");
    abi.split_types = vec!["base__abi".into()];
    let mut density = ApkSpec::split_of(&base, "config.xxhdpi");
    density.split_types = vec!["base__density".into()];
    let parsed = andruna_pkg::apk::parse_file(&env.apk("t.apk", &base, key())).unwrap();
    assert_eq!(
        parsed.manifest.required_split_types,
        ["base__abi", "base__density"]
    );
    let base_path = env.apk("t.apk", &base, key());
    let abi_path = env.apk("t-abi.apk", &abi, key());
    let density_path = env.apk("t-density.apk", &density, key());
    for set in [
        vec![base_path.clone()],
        vec![base_path.clone(), abi_path.clone()],
    ] {
        let e = env.store.install(&set).unwrap_err();
        assert_eq!(e.code, Code::MissingSplits, "{e}");
    }
    env.store
        .install(&[base_path, abi_path, density_path])
        .unwrap();
}

#[test]
fn a_base_an_earlier_release_installed_alone_is_recognized() {
    let env = Env::new("incomplete");
    let mut base = ApkSpec::new("org.example.incomplete");
    let whole = env.apk("whole.apk", &base, key());
    env.store.install(&[whole]).unwrap();
    assert!(!env.store.lacks_required_splits(&base.package));
    // The same app's base APK of a bundle, as releases that did not check
    // left it installed.
    base.is_split_required = true;
    let part = env.apk("part.apk", &base, key());
    let installed = env.store.app_dir(&base.package).join("base.apk");
    std::fs::copy(&part, &installed).unwrap();
    assert!(env.store.lacks_required_splits(&base.package));
    // The whole set over it.
    let split = ApkSpec::split_of(&base, "config.x86_64");
    env.store
        .install(&[part, env.apk("split.apk", &split, key())])
        .unwrap();
    assert!(!env.store.lacks_required_splits(&base.package));
    assert!(!env.store.lacks_required_splits("org.example.absent"));
}

#[test]
fn rejections_have_clear_codes() {
    let env = Env::new("reject");
    let mut arm32 = ApkSpec::new("org.example.arm32");
    arm32.native_abis = vec!["armeabi-v7a".into()];
    let e = env
        .store
        .install(&[env.apk("a.apk", &arm32, key())])
        .unwrap_err();
    assert_eq!(e.code, Code::IncompatibleAbi);
    assert!(e.message.contains("armeabi-v7a"), "{e}");

    let mut new_sdk = ApkSpec::new("org.example.newsdk");
    new_sdk.min_sdk = 99;
    assert_eq!(
        env.store
            .install(&[env.apk("b.apk", &new_sdk, key())])
            .unwrap_err()
            .code,
        Code::SdkTooNew
    );

    let mut compressed = ApkSpec::new("org.example.arsc");
    compressed.compress_resources = true;
    let path = env.apk("c.apk", &compressed, key());
    assert_eq!(
        env.store
            .install(std::slice::from_ref(&path))
            .unwrap_err()
            .code,
        Code::Alignment
    );
    // Below API 30 Android accepts it.
    compressed.target_sdk = 29;
    env.store
        .install(&[env.apk("c2.apk", &compressed, key())])
        .unwrap();

    let mut cfg = SignConfig::new(key().clone());
    cfg.v2 = false;
    cfg.v3 = false;
    let unsigned = env.write("u.apk", &ApkSpec::new("org.example.unsigned").build(&cfg));
    assert_eq!(
        env.store.install(&[unsigned]).unwrap_err().code,
        Code::NoSignature
    );

    // v1 only is refused from target API 30.
    cfg.v1 = true;
    let v1 = env.write("v1.apk", &ApkSpec::new("org.example.v1").build(&cfg));
    assert_eq!(
        env.store.install(&[v1]).unwrap_err().code,
        Code::InvalidSignature
    );

    let mut tampered = ApkSpec::new("org.example.tamper").build(&SignConfig::new(key().clone()));
    let n = tampered.len();
    tampered[n / 3] ^= 0x01;
    let e = env
        .store
        .install(&[env.write("t.apk", &tampered)])
        .unwrap_err();
    assert!(
        matches!(
            e.code,
            Code::InvalidSignature | Code::InvalidArchive | Code::InvalidManifest
        ),
        "{e}"
    );

    let e = env
        .store
        .install(&[env.write("junk.apk", b"not a zip")])
        .unwrap_err();
    assert_eq!(e.code, Code::InvalidArchive);
    let e = env
        .store
        .install(&[env.dir.join("missing.apk")])
        .unwrap_err();
    assert_eq!(e.code, Code::Io);
    assert_eq!(env.store.list().len(), 1);
}

#[test]
fn several_launchers_get_one_shortcut_each() {
    let env = Env::new("multi");
    let mut spec = ApkSpec::new("org.example.multi");
    spec.activities = vec![
        ActivitySpec::launcher(".Main"),
        ActivitySpec::plain(".Settings"),
        ActivitySpec::launcher(".Notes"),
    ];
    spec.icon = IconSpec::Png(0xFF00AA00);
    let r = env
        .store
        .install(&[env.apk("m.apk", &spec, key())])
        .unwrap();
    assert_eq!(r.shortcuts, 2);
    let second = r.record.launchers[1].shortcut.clone().unwrap();
    assert_eq!(second.file_name().unwrap(), "Test App (Notes).lnk");
    let s = sys::read_shortcut(&second).unwrap();
    assert_eq!(s.arguments, "org.example.multi/org.example.multi.Notes");
    assert_eq!(s.app_user_model_id, app_user_model_id("org.example.multi"));
}

/// The shortcut on the desktop (ADR 0243): only when asked for, kept by an
/// update, not made again when the user deleted it, gone with the app.
#[test]
fn a_desktop_shortcut_is_made_on_request_only() {
    let env = Env::new("on-desktop");
    let on_desktop = || -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(env.dir.join("Desktop"))
            .map(|d| {
                d.map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    };
    let (a, b) = ("org.example.desk.a", "org.example.desk.b");
    let mut spec = ApkSpec::new(a);
    spec.icon = IconSpec::Png(0xFF00AA00);
    env.store
        .install(&[env.apk("a1.apk", &spec, key())])
        .unwrap();
    env.store
        .install(&[env.apk("b1.apk", &ApkSpec::new(b), key())])
        .unwrap();
    assert!(on_desktop().is_empty(), "nothing without a request");
    assert_eq!(env.store.desktop_shortcut(a).unwrap(), Some(false));

    // Two apps of one name; asking twice makes one.
    for _ in 0..2 {
        assert_eq!(env.store.set_desktop_shortcut(a, true).unwrap(), Some(true));
    }
    assert_eq!(env.store.set_desktop_shortcut(b, true).unwrap(), Some(true));
    assert_eq!(on_desktop(), ["Test App (Android).lnk", "Test App.lnk"]);
    let link = env.dir.join("Desktop").join("Test App.lnk");
    let s = sys::read_shortcut(&link).unwrap();
    assert_eq!(s.arguments, a);
    assert_eq!(s.app_user_model_id, app_user_model_id(a));
    assert_eq!(s.icon, Some(env.store.app_dir(a).join("icon.ico")));

    // An update keeps it.
    spec.version_code = 2;
    env.store
        .install(&[env.apk("a2.apk", &spec, key())])
        .unwrap();
    assert_eq!(env.store.desktop_shortcut(a).unwrap(), Some(true));

    // Another file the user put in its place is not Andruna's to remove,
    // and an update does not make the shortcut again.
    std::fs::write(&link, b"the user's").unwrap();
    assert_eq!(env.store.desktop_shortcut(a).unwrap(), Some(false));
    spec.version_code = 3;
    env.store
        .install(&[env.apk("a3.apk", &spec, key())])
        .unwrap();
    assert_eq!(
        env.store.set_desktop_shortcut(a, false).unwrap(),
        Some(false)
    );
    assert_eq!(std::fs::read(&link).unwrap(), b"the user's");
    assert_eq!(env.store.set_desktop_shortcut(a, true).unwrap(), Some(true));
    assert_eq!(on_desktop().len(), 3, "a free name is taken");

    // An uninstall takes its own, also when the data is kept.
    env.store.uninstall(a, true).unwrap();
    assert_eq!(on_desktop(), ["Test App (Android).lnk", "Test App.lnk"]);
    env.store.uninstall(b, false).unwrap();
    assert_eq!(on_desktop(), ["Test App.lnk"]);
    assert_eq!(
        env.store.set_desktop_shortcut(a, true).unwrap_err().code,
        Code::NotInstalled
    );
}

/// An update without a launcher takes the shortcut away; an app without one
/// can have none.
#[test]
fn an_app_without_a_launcher_has_no_desktop_shortcut() {
    let env = Env::new("no-desktop");
    let pkg = "org.example.nodesk";
    let mut spec = ApkSpec::new(pkg);
    env.store
        .install(&[env.apk("1.apk", &spec, key())])
        .unwrap();
    env.store.set_desktop_shortcut(pkg, true).unwrap();
    let link = env.dir.join("Desktop").join("Test App.lnk");
    assert!(link.exists());
    spec.version_code = 2;
    spec.activities = vec![ActivitySpec::plain(".Settings")];
    let r = env
        .store
        .install(&[env.apk("2.apk", &spec, key())])
        .unwrap();
    assert_eq!(r.record.desktop_shortcut, None);
    assert!(!link.exists());
    assert_eq!(env.store.set_desktop_shortcut(pkg, true).unwrap(), None);
    assert!(!link.exists());
}

#[test]
fn shortcut_names_do_not_overwrite_other_files() {
    let env = Env::new("collide");
    std::fs::create_dir_all(env.dir.join("Programs")).unwrap();
    std::fs::write(
        env.dir.join("Programs").join("Test App.lnk"),
        b"someone else's",
    )
    .unwrap();
    let r = env
        .store
        .install(&[env.apk("a.apk", &ApkSpec::new("org.example.collide"), key())])
        .unwrap();
    assert_eq!(
        r.record.launchers[0]
            .shortcut
            .as_ref()
            .unwrap()
            .file_name()
            .unwrap(),
        "Test App (Android).lnk"
    );
    assert_eq!(
        std::fs::read(env.dir.join("Programs").join("Test App.lnk")).unwrap(),
        b"someone else's"
    );
}

#[derive(Default)]
struct Recorder {
    fail: bool,
    events: Mutex<Vec<String>>,
}

impl InstallHooks for Recorder {
    fn installed(&self, p: &InstalledPackage<'_>) -> Result<(), String> {
        assert!(p.app_dir.join("base.apk").is_file());
        assert!(p.data_dir.is_dir());
        self.events.lock().unwrap().push(format!(
            "installed {} update={}",
            p.record.package, p.update
        ));
        if self.fail {
            Err("profile creation failed".into())
        } else {
            Ok(())
        }
    }
    fn removed(&self, r: &PackageRecord, keep: bool) {
        self.events
            .lock()
            .unwrap()
            .push(format!("removed {} keep={keep}", r.package));
    }
}

#[test]
fn hooks_run_and_a_failing_hook_rolls_back() {
    let rec = Arc::new(Recorder::default());
    let env = Env::with_hooks("hooks", rec.clone());
    let spec = ApkSpec::new("org.example.hook");
    env.store
        .install(&[env.apk("a.apk", &spec, key())])
        .unwrap();
    env.store.uninstall("org.example.hook", false).unwrap();
    assert_eq!(
        *rec.events.lock().unwrap(),
        [
            "installed org.example.hook update=false",
            "removed org.example.hook keep=false"
        ]
    );

    let failing = Arc::new(Recorder {
        fail: true,
        ..Default::default()
    });
    let env = Env::with_hooks("hookfail", failing);
    let e = env
        .store
        .install(&[env.apk("a.apk", &spec, key())])
        .unwrap_err();
    assert!(e.message.contains("profile creation failed"), "{e}");
    assert!(env.store.list().is_empty());
    assert!(!env.store.app_dir("org.example.hook").exists());
    assert!(
        std::fs::read_dir(env.dir.join("Programs"))
            .map(|d| d.count())
            .unwrap_or(0)
            == 0
    );
}

/// The data directory of the package is aside, as a restore that was cut off
/// leaves it, until the hook puts it back; or the hook cannot.
struct Aside {
    data: PathBuf,
    can: AtomicBool,
    fail: AtomicBool,
}

impl InstallHooks for Aside {
    fn before_change(&self, package: &str) -> Result<(), String> {
        assert_eq!(package, "org.example.aside");
        if !self.can.load(Ordering::SeqCst) {
            return Err("cannot be ended now".into());
        }
        let aside = self.data.join("aside");
        if aside.exists() {
            std::fs::rename(aside, self.data.join(package)).unwrap();
        }
        Ok(())
    }
    fn installed(&self, _: &InstalledPackage<'_>) -> Result<(), String> {
        match self.fail.load(Ordering::SeqCst) {
            true => Err("no profile".into()),
            false => Ok(()),
        }
    }
}

#[test]
fn data_that_is_aside_comes_back_before_an_install_looks_at_it() {
    let package = "org.example.aside";
    // Where `with_hooks` puts it.
    let data = std::env::temp_dir()
        .join(format!("andruna-pkg-install-{}-aside", std::process::id()))
        .join("root")
        .join("data");
    let hooks = Arc::new(Aside {
        data: data.clone(),
        can: AtomicBool::new(true),
        fail: AtomicBool::new(false),
    });
    let env = Env::with_hooks("aside", hooks.clone());
    assert_eq!(env.store.data_dir(package), data.join(package));
    let v1 = env.apk("v1.apk", &ApkSpec::new(package), key());
    let mut spec = ApkSpec::new(package);
    spec.version_code = 2;
    let v2 = env.apk("v2.apk", &spec, key());
    env.store.install(std::slice::from_ref(&v1)).unwrap();
    let mine = data.join(package).join("mine");
    std::fs::write(&mine, b"mine").unwrap();
    let put_aside = || std::fs::rename(data.join(package), data.join("aside")).unwrap();

    // An update that fails keeps the data.
    put_aside();
    hooks.fail.store(true, Ordering::SeqCst);
    env.store.install(std::slice::from_ref(&v2)).unwrap_err();
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
    hooks.fail.store(false, Ordering::SeqCst);

    // While it cannot come back nothing changes.
    put_aside();
    hooks.can.store(false, Ordering::SeqCst);
    let app = files(&env.store.app_dir(package));
    let refused = |r: andruna_pkg::Result<()>| {
        assert_eq!(r.unwrap_err().code, Code::DataNotSettled);
        assert_eq!(files(&env.store.app_dir(package)), app);
        assert_eq!(env.store.get(package).unwrap().version_code, 1);
        assert!(data.join("aside").join("mine").exists());
        assert!(!data.join(package).exists());
        assert!(
            !env.store
                .app_dir(package)
                .with_file_name(".transaction.json")
                .exists()
        );
    };
    refused(env.store.install(std::slice::from_ref(&v2)).map(|_| ()));
    refused(env.store.uninstall(package, false).map(|_| ()));
    refused(env.store.uninstall(package, true).map(|_| ()));

    // Then an update, and an uninstall that keeps the data, find it.
    hooks.can.store(true, Ordering::SeqCst);
    env.store.install(std::slice::from_ref(&v2)).unwrap();
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
    put_aside();
    env.store.uninstall(package, true).unwrap();
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");

    // An older version is refused when what comes back is of a newer one.
    put_aside();
    let e = env.store.install(std::slice::from_ref(&v1)).unwrap_err();
    assert_eq!(e.code, Code::KeptDataNewer);
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");

    // Kept data, and an install anew that fails.
    put_aside();
    hooks.fail.store(true, Ordering::SeqCst);
    env.store.install(std::slice::from_ref(&v2)).unwrap_err();
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
    hooks.fail.store(false, Ordering::SeqCst);

    // An uninstall leaves none of it.
    env.store.install(&[v2]).unwrap();
    put_aside();
    env.store.uninstall(package, false).unwrap();
    assert!(!data.join("aside").exists() && !data.join(package).exists());
}

/// Fails every update, accepts first installs.
struct FailUpdates;

impl InstallHooks for FailUpdates {
    fn installed(&self, p: &InstalledPackage<'_>) -> Result<(), String> {
        if p.update {
            Err("update refused by the hook".into())
        } else {
            Ok(())
        }
    }
}

#[test]
fn a_failed_or_refused_update_keeps_the_previous_files() {
    let env = Env::with_hooks("rollback", Arc::new(FailUpdates));
    let mut spec = ApkSpec::new("org.example.rollback");
    spec.native_abis = vec!["x86_64".into()];
    let v1 = env.apk("v1.apk", &spec, key());
    env.store.install(std::slice::from_ref(&v1)).unwrap();
    let app = env.store.app_dir("org.example.rollback");
    let before = files(&app);
    assert!(
        before.iter().any(|f| f.starts_with("lib/x86_64/")),
        "{before:?}"
    );
    let base = std::fs::read(app.join("base.apk")).unwrap();
    assert_eq!(base, std::fs::read(&v1).unwrap());

    spec.version_code = 2;
    spec.native_abis = vec![];
    let v2 = env.apk("v2.apk", &spec, key());
    // The hook fails: every file of version 1 is back in place.
    let e = env.store.install(std::slice::from_ref(&v2)).unwrap_err();
    assert!(e.message.contains("update refused by the hook"), "{e}");
    assert_eq!(files(&app), before);
    assert_eq!(std::fs::read(app.join("base.apk")).unwrap(), base);
    assert_eq!(
        env.store.get("org.example.rollback").unwrap().version_code,
        1
    );

    // A running app is not replaced, and nothing is touched.
    let e = env
        .store
        .install_unless_running(std::slice::from_ref(&v2), &|p| p == "org.example.rollback")
        .unwrap_err();
    assert_eq!(e.code, Code::Io);
    assert!(e.message.contains("is the app running?"), "{e}");
    assert_eq!(files(&app), before);

    // No staging, old or trash directories remain.
    let left: Vec<String> = std::fs::read_dir(env.store.app_root())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["org.example.rollback"]);
}

/// An app with arm64 code only installs on x64 with its ABI recorded (for
/// translation, ADR 0112) and its libraries in `lib/arm64`, Android's
/// instruction set directory; extractNativeLibs="false" leaves them in
/// the APK, except for a translated ABI, whose libraries are extracted
/// all the same (issue 111: SoLoader looks in the APK under x86_64 only).
#[test]
fn native_libraries_go_to_the_instruction_set_directory() {
    let env = Env::new("isa");
    let mut spec = ApkSpec::new("org.example.arm");
    spec.native_abis = vec!["arm64-v8a".into()];
    let r = env
        .store
        .install(&[env.apk("arm.apk", &spec, key())])
        .unwrap();
    assert_eq!(r.record.abi.as_deref(), Some("arm64-v8a"));
    let app = env.store.app_dir("org.example.arm");
    assert!(
        files(&app).contains(&"lib/arm64/libtest.so".to_string()),
        "{:?}",
        files(&app)
    );

    let mut mapped = ApkSpec::new("org.example.mapped");
    mapped.native_abis = vec!["x86_64".into()];
    mapped.extract_native_libs = false;
    let r = env
        .store
        .install(&[env.apk("mapped.apk", &mapped, key())])
        .unwrap();
    assert_eq!(r.record.abi.as_deref(), Some("x86_64"));
    let app = env.store.app_dir("org.example.mapped");
    assert!(
        !files(&app).iter().any(|f| f.starts_with("lib/")),
        "{:?}",
        files(&app)
    );

    // arm64 code kept in the APK, as React Native apps ship it: extracted
    // to nativeLibraryDir, since loaders that read the APK look under the
    // machine's first ABI.
    let mut translated = ApkSpec::new("org.example.mappedarm");
    translated.native_abis = vec!["arm64-v8a".into()];
    translated.extract_native_libs = false;
    let r = env
        .store
        .install(&[env.apk("mappedarm.apk", &translated, key())])
        .unwrap();
    assert_eq!(r.record.abi.as_deref(), Some("arm64-v8a"));
    let app = env.store.app_dir("org.example.mappedarm");
    let got = files(&app);
    assert!(got.contains(&"lib/arm64/libtest.so".to_string()), "{got:?}");
    let apk = std::fs::read(app.join("base.apk")).unwrap();
    let lib = std::fs::read(app.join("lib/arm64/libtest.so")).unwrap();
    assert!(
        apk.windows(lib.len()).any(|w| w == lib.as_slice()),
        "the extracted library is the APK's, byte for byte"
    );
}

/// An arm64 app with extractNativeLibs="false" installed by an Andruna up
/// to 0.1.0-alpha.4 has no `lib/arm64` (its libraries stayed in the APK).
/// The store extracts them when it opens after the update, so the fix of
/// issue 111 reaches apps installed before it; a second open changes
/// nothing, and a package without such libraries gets no directory.
#[test]
fn libraries_of_a_translated_abi_are_extracted_after_an_update() {
    let env = Env::new("isaupgrade");
    let mut spec = ApkSpec::new("org.example.oldarm");
    spec.native_abis = vec!["arm64-v8a".into()];
    spec.extract_native_libs = false;
    let r = env
        .store
        .install(&[env.apk("oldarm.apk", &spec, key())])
        .unwrap();
    let plain = ApkSpec::new("org.example.nolibs");
    env.store
        .install(&[env.apk("nolibs.apk", &plain, key())])
        .unwrap();
    // What alpha.4 left: the APK, no extracted libraries.
    let app = env.store.app_dir("org.example.oldarm");
    let lib = std::fs::read(app.join("lib/arm64/libtest.so")).unwrap();
    std::fs::remove_dir_all(app.join("lib")).unwrap();
    let size_before = r.record.size_bytes - lib.len() as u64;
    let root = env.dir.join("root");
    let db = root.join("system").join("packages.json");
    let text = std::fs::read_to_string(&db).unwrap();
    let text = text.replace(
        &format!("\"size_bytes\": {}", r.record.size_bytes),
        &format!("\"size_bytes\": {size_before}"),
    );
    std::fs::write(&db, text).unwrap();

    let open = || {
        let mut cfg = StoreConfig::new(root.clone());
        cfg.abis = vec!["x86_64".into(), "arm64-v8a".into()];
        Store::open(cfg).unwrap()
    };
    let reopened = open();
    assert_eq!(
        std::fs::read(app.join("lib/arm64/libtest.so")).unwrap(),
        lib,
        "extracted from the installed APK"
    );
    let rec = reopened.get("org.example.oldarm").unwrap();
    assert_eq!(rec.size_bytes, r.record.size_bytes);
    assert!(!app.join("lib/arm64.partial").exists());
    assert!(!env.store.app_dir("org.example.nolibs").join("lib").exists());
    drop(reopened);
    let again = open();
    assert_eq!(
        again.get("org.example.oldarm").unwrap().size_bytes,
        r.record.size_bytes
    );
}

/// An arm64 app in a base APK and an ABI config split with
/// extractNativeLibs="false" (the split layout of issues 104 and 111): the
/// split's libraries are extracted to `lib/arm64`.
#[test]
fn translated_libraries_of_a_config_split_are_extracted() {
    let env = Env::new("isasplit");
    let mut base = ApkSpec::new("org.example.splitarm");
    base.extract_native_libs = false;
    let mut split = ApkSpec::split_of(&base, "config.arm64_v8a");
    split.native_abis = vec!["arm64-v8a".into()];
    split.extract_native_libs = false;
    let r = env
        .store
        .install(&[
            env.apk("base.apk", &base, key()),
            env.apk("split.apk", &split, key()),
        ])
        .unwrap();
    assert_eq!(r.record.abi.as_deref(), Some("arm64-v8a"));
    let got = files(&env.store.app_dir("org.example.splitarm"));
    assert!(got.contains(&"lib/arm64/libtest.so".to_string()), "{got:?}");
}

/// The install choice follows the order of `ro.product.cpu.abilist`
/// (andruna-lx's `properties::cpu_abis`, ADR 0223): on x64 x86_64 first,
/// then arm64-v8a (translated); so an app with both gets x86_64 and an
/// arm64-only app arm64-v8a, the ABI `Build.SUPPORTED_ABIS` names for it.
#[test]
fn abi_choice_follows_the_abi_list_order() {
    let supported = andruna_pkg::apk::supported_abis();
    if cfg!(target_arch = "x86_64") {
        assert_eq!(supported.join(","), "x86_64,arm64-v8a");
    } else {
        assert_eq!(supported.join(","), "arm64-v8a");
    }

    let env = Env::new("abilist");
    let mut both = ApkSpec::new("org.example.both");
    both.native_abis = vec!["arm64-v8a".into(), "x86_64".into()];
    let r = env
        .store
        .install(&[env.apk("both.apk", &both, key())])
        .unwrap();
    assert_eq!(r.record.abi.as_deref(), Some("x86_64"));

    let mut arm = ApkSpec::new("org.example.armonly");
    arm.native_abis = vec!["arm64-v8a".into()];
    let r = env
        .store
        .install(&[env.apk("armonly.apk", &arm, key())])
        .unwrap();
    assert_eq!(r.record.abi.as_deref(), Some("arm64-v8a"));
}

#[test]
fn inspect_reports_without_installing() {
    let env = Env::new("inspect");
    let mut spec = ApkSpec::new("org.example.inspect");
    spec.native_abis = vec!["arm64-v8a".into()];
    let p = env.apk("i.apk", &spec, key());
    let i = env
        .store
        .inspect(std::slice::from_ref(&p), "he-IL")
        .unwrap();
    assert_eq!(i.set.package(), "org.example.inspect");
    assert_eq!(
        i.label,
        "\u{05d9}\u{05d9}\u{05e9}\u{05d5}\u{05dd} \u{05d1}\u{05d3}\u{05d9}\u{05e7}\u{05d4}"
    );
    assert_eq!(i.set.abi.as_deref(), Some("arm64-v8a"));
    assert!(i.icon_png.as_ref().unwrap().is_file());
    assert_eq!(i.installed_version_code, None);
    assert!(env.store.list().is_empty());
    assert_eq!(env.store.inspect(&[p], "fr").unwrap().label, "Test App");
}

/// Records an install's progress; cancels once it sees `cancel_at`.
#[derive(Default)]
struct Watch {
    seen: Mutex<Vec<andruna_pkg::progress::Progress>>,
    cancel_at: Option<andruna_pkg::progress::Step>,
    flag: andruna_pkg::progress::CancelFlag,
}

impl andruna_pkg::progress::InstallObserver for Watch {
    fn progress(&self, p: andruna_pkg::progress::Progress) {
        if Some(p.step) == self.cancel_at {
            self.flag.cancel();
        }
        self.seen.lock().unwrap().push(p);
    }

    fn cancelled(&self) -> bool {
        self.flag.is_set()
    }
}

fn spec_with_everything(package: &str) -> ApkSpec {
    let mut spec = ApkSpec::new(package);
    spec.native_abis = vec!["x86_64".into(), "arm64-v8a".into()];
    spec.dex = Some(b"dex\n035\0not a real dex".to_vec());
    spec
}

#[test]
fn progress_arrives_in_order_and_ends_at_completion() {
    use andruna_pkg::progress::Step;
    let env = Env::new("progress");
    let apk = env.apk(
        "p.apk",
        &spec_with_everything("org.example.progress"),
        key(),
    );
    let size = std::fs::metadata(&apk).unwrap().len();
    let w = Watch::default();
    let r = env
        .store
        .install_observed(std::slice::from_ref(&apk), &|_| false, &w)
        .unwrap();
    assert_eq!(r.record.package, "org.example.progress");
    let seen = w.seen.lock().unwrap().clone();
    let steps: Vec<Step> = seen.iter().map(|p| p.step).collect();
    let mut distinct = steps.clone();
    distinct.dedup();
    assert_eq!(
        distinct,
        [
            Step::Copying,
            Step::Verifying,
            Step::ExtractingLibraries,
            Step::Compiling,
            Step::Registering,
            Step::Finished
        ],
        "{seen:?}"
    );
    // Within a step the count never goes back nor past the total.
    for pair in seen.windows(2) {
        if pair[0].step == pair[1].step {
            assert!(pair[0].done <= pair[1].done, "{seen:?}");
        }
    }
    assert!(seen.iter().all(|p| p.done <= p.total || p.total == 0));
    let last_of = |s: Step| *seen.iter().rfind(|p| p.step == s).unwrap();
    // Copying counts the given file's bytes, to the end.
    let c = last_of(Step::Copying);
    assert_eq!((c.done, c.total), (size, size));
    // One APK: its signature check reports no fraction.
    assert_eq!(last_of(Step::Verifying).total, 0);
    // The x86_64 libraries' bytes, to the end.
    let l = last_of(Step::ExtractingLibraries);
    assert!(l.total > 0 && l.done == l.total, "{l:?}");
    // dex2oat and the registration report no fraction.
    assert_eq!(last_of(Step::Compiling).total, 0);
    assert_eq!(last_of(Step::Registering).total, 0);
    assert_eq!(seen.last().unwrap().step, Step::Finished);

    // Several APKs: their check reports bytes.
    let mut base = ApkSpec::new("org.example.progress.split");
    base.version_code = 3;
    let mut split = ApkSpec::new("org.example.progress.split");
    split.version_code = 3;
    split.split = Some("config.xxhdpi".into());
    let paths = [
        env.apk("b.apk", &base, key()),
        env.apk("s.apk", &split, key()),
    ];
    let w = Watch::default();
    env.store.install_observed(&paths, &|_| false, &w).unwrap();
    let seen = w.seen.lock().unwrap().clone();
    let v = *seen.iter().rfind(|p| p.step == Step::Verifying).unwrap();
    assert!(v.total > 0 && v.done == v.total, "{seen:?}");
}

#[test]
fn a_cancelled_install_leaves_no_files_and_no_record() {
    use andruna_pkg::progress::Step;
    for (i, step) in [
        Step::Copying,
        Step::Verifying,
        Step::ExtractingLibraries,
        Step::Compiling,
    ]
    .into_iter()
    .enumerate()
    {
        let env = Env::new(&format!("cancel-{i}"));
        let apk = env.apk("c.apk", &spec_with_everything("org.example.cancel"), key());
        let w = Watch {
            cancel_at: Some(step),
            ..Default::default()
        };
        let e = env
            .store
            .install_observed(std::slice::from_ref(&apk), &|_| false, &w)
            .unwrap_err();
        assert_eq!(e.code, Code::Cancelled, "cancel at {step:?}: {e}");
        let seen = w.seen.lock().unwrap().clone();
        assert_eq!(seen.last().unwrap().step, step, "{seen:?}");
        assert!(env.store.get("org.example.cancel").is_none());
        let root = env.dir.join("root");
        // Nothing in the app directories (staging included) nor in the data
        // directories; no shortcut, no uninstall entry.
        assert_eq!(files(&root.join("app")), Vec::<String>::new());
        assert_eq!(
            std::fs::read_dir(root.join("app")).unwrap().count(),
            0,
            "cancel at {step:?}"
        );
        assert!(
            !root.join("data").exists()
                || std::fs::read_dir(root.join("data")).unwrap().count() == 0
        );
        assert!(!env.dir.join("Programs").exists() || files(&env.dir.join("Programs")).is_empty());
        // The database on disk has no record either.
        let reopened = Store::open(StoreConfig::new(root)).unwrap();
        assert!(reopened.list().is_empty());
    }
}

#[test]
fn a_cancelled_update_keeps_the_installed_version() {
    use andruna_pkg::progress::Step;
    let env = Env::new("cancel-update");
    let mut v1 = spec_with_everything("org.example.cupdate");
    v1.version_code = 1;
    env.store.install(&[env.apk("v1.apk", &v1, key())]).unwrap();
    let app = env.store.app_dir("org.example.cupdate");
    let before = files(&app);
    let base_before = std::fs::read(app.join("base.apk")).unwrap();

    let mut v2 = spec_with_everything("org.example.cupdate");
    v2.version_code = 2;
    let v2 = env.apk("v2.apk", &v2, key());
    let w = Watch {
        cancel_at: Some(Step::ExtractingLibraries),
        ..Default::default()
    };
    let e = env
        .store
        .install_observed(std::slice::from_ref(&v2), &|_| false, &w)
        .unwrap_err();
    assert_eq!(e.code, Code::Cancelled);
    assert_eq!(files(&app), before);
    assert_eq!(std::fs::read(app.join("base.apk")).unwrap(), base_before);
    assert_eq!(
        env.store.get("org.example.cupdate").unwrap().version_code,
        1
    );

    // A cancel that comes with the registration report is still honored
    // (the store asks once more after it); the installed version stays.
    let w = Watch {
        cancel_at: Some(Step::Registering),
        ..Default::default()
    };
    let e = env
        .store
        .install_observed(std::slice::from_ref(&v2), &|_| false, &w)
        .unwrap_err();
    assert_eq!(e.code, Code::Cancelled);
    assert_eq!(files(&app), before);
    assert_eq!(
        env.store.get("org.example.cupdate").unwrap().version_code,
        1
    );

    // Without a cancel the update goes through.
    let r = env
        .store
        .install_observed(std::slice::from_ref(&v2), &|_| false, &Watch::default())
        .unwrap();
    assert_eq!(r.record.version_code, 2);
}

/// A system package Andruna ships (microG, ADR 0178): no shortcut and no
/// uninstall entry, also when it replaces an install by the user, and an
/// update by the user keeps it a system package. Another key is refused as
/// for any package.
#[test]
fn a_system_package_is_not_on_the_desktop() {
    let env = Env::new("system");
    let mut spec = ApkSpec::new("org.example.system");
    let v1 = env.apk("v1.apk", &spec, key());
    // First installed by the user: a shortcut and an uninstall entry.
    let user = env.store.install(std::slice::from_ref(&v1)).unwrap();
    assert!(!user.record.system);
    let link = user.record.launchers[0].shortcut.clone().unwrap();
    let key_path = user.record.uninstall_key.clone().unwrap();
    assert!(link.exists());

    spec.version_code = 2;
    let v2 = env.apk("v2.apk", &spec, key());
    let r = env.store.install_system(&[v2], &|_| false).unwrap();
    assert!(r.updated);
    assert!(r.record.system);
    assert_eq!(r.shortcuts, 0);
    assert!(r.record.launchers.iter().all(|l| l.shortcut.is_none()));
    assert_eq!(r.record.uninstall_key, None);
    assert!(!link.exists(), "the user's shortcut is removed");
    assert!(sys::read_user_string(&key_path, "DisplayName").is_err());
    assert_eq!(r.record.uid, user.record.uid);

    // An update through the ordinary install keeps it a system package.
    spec.version_code = 3;
    let v3 = env.apk("v3.apk", &spec, key());
    let r3 = env.store.install(&[v3]).unwrap();
    assert!(r3.record.system);
    assert_eq!(r3.shortcuts, 0);
    assert!(!env.dir.join("Programs").join("Test App.lnk").exists());
    assert!(env.store.get("org.example.system").unwrap().system);

    // Another key: refused, nothing changes.
    spec.version_code = 4;
    let foreign = env.apk("foreign.apk", &spec, other_key());
    assert_eq!(
        env.store
            .install_system(&[foreign], &|_| false)
            .unwrap_err()
            .code,
        Code::SignerMismatch
    );
    assert_eq!(env.store.get("org.example.system").unwrap().version_code, 3);
}

#[test]
fn links_of_earlier_installs_are_read_from_their_apk() {
    let env = Env::new("links");
    let mut spec = ApkSpec::new("org.example.links");
    spec.activities = vec![
        ActivitySpec::launcher(".Main"),
        ActivitySpec::links(".Back", &["org.example.links", "https"]),
    ];
    let apk = env.apk("links.apk", &spec, key());
    let seen = env
        .store
        .inspect(std::slice::from_ref(&apk), "en")
        .unwrap()
        .links;
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].activity, "org.example.links.Back");
    let rec = env
        .store
        .install(std::slice::from_ref(&apk))
        .unwrap()
        .record;
    assert_eq!(rec.links.as_ref(), Some(&seen));
    assert_eq!(env.store.write_missing_links(), 0);

    // A database an earlier release wrote has no links.
    let db = env.dir.join("root").join("system").join("packages.json");
    let mut doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&db).unwrap()).unwrap();
    fn drop_links(v: &mut serde_json::Value) -> usize {
        match v {
            serde_json::Value::Object(o) => {
                let here = usize::from(o.remove("links").is_some());
                here + o.values_mut().map(drop_links).sum::<usize>()
            }
            serde_json::Value::Array(a) => a.iter_mut().map(drop_links).sum(),
            _ => 0,
        }
    }
    assert_eq!(drop_links(&mut doc), 1);
    std::fs::write(&db, serde_json::to_vec(&doc).unwrap()).unwrap();
    let store = Store::open(StoreConfig::new(env.dir.join("root"))).unwrap();
    assert_eq!(store.get("org.example.links").unwrap().links, None);
    assert_eq!(store.write_missing_links(), 1);
    assert_eq!(store.get("org.example.links").unwrap().links, Some(seen));
}

#[test]
fn account_services_are_recorded_and_read_for_earlier_installs() {
    use andruna_pkg::testkit::apk::ServiceSpec;
    let env = Env::new("offers");
    let mut spec = ApkSpec::new("org.example.auth");
    spec.services = vec![
        ServiceSpec::authenticator(".Auth", "org.example.account"),
        ServiceSpec::sync_adapter(".Sync", "org.example.account", "org.example.data"),
    ];
    let apk = env.apk("auth.apk", &spec, key());
    let rec = env.store.install(&[apk]).unwrap().record;
    let offers = rec.accounts.clone().unwrap();
    assert_eq!(offers.authenticators.len(), 1);
    assert_eq!(offers.sync_adapters.len(), 1);
    let since = offers.authenticators[0].since;
    assert!(since >= rec.installed_ms);
    // An update keeps its place among those that declare the type.
    spec.version_code = 2;
    let apk = env.apk("auth2.apk", &spec, key());
    let rec = env.store.install(&[apk]).unwrap().record;
    assert_eq!(rec.accounts.as_ref(), Some(&offers));

    // A database an earlier release wrote does not say.
    let db = env.dir.join("root").join("system").join("packages.json");
    let mut doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&db).unwrap()).unwrap();
    fn drop_offers(v: &mut serde_json::Value) -> usize {
        match v {
            serde_json::Value::Object(o) => {
                let here = usize::from(o.remove("accounts").is_some());
                here + o.values_mut().map(drop_offers).sum::<usize>()
            }
            serde_json::Value::Array(a) => a.iter_mut().map(drop_offers).sum(),
            _ => 0,
        }
    }
    assert_eq!(drop_offers(&mut doc), 1);
    std::fs::write(&db, serde_json::to_vec(&doc).unwrap()).unwrap();
    let store = Store::open(StoreConfig::new(env.dir.join("root"))).unwrap();
    assert_eq!(store.get("org.example.auth").unwrap().accounts, None);
    assert_eq!(store.write_missing_links(), 1);
    let now = store.get("org.example.auth").unwrap().accounts.unwrap();
    assert_eq!(now.sync_adapters, offers.sync_adapters);
    assert_eq!(now.authenticators[0].since, rec.installed_ms);
}

#[test]
fn reading_the_packages_and_other_apps_starts_do_not_wait_for_an_install() {
    let env = Env::new("slowdisk");
    let (a, b) = ("org.example.first", "org.example.second");
    let apk = |name: &str, version: u32, file: &str| {
        let mut spec = ApkSpec::new(name);
        spec.version_code = version;
        env.apk(file, &spec, key())
    };
    let install = |p: PathBuf| env.store.install(&[p]).unwrap().record;
    install(apk(a, 1, "a1.apk"));
    let before = install(apk(b, 1, "b1.apk"));
    let update = apk(b, 2, "b2.apk");

    let db = env.dir.join("root").join("system").join("packages.json");
    let held = HeldFile::hold(&db).unwrap();
    std::thread::scope(|s| {
        // The update waits in the rename of the database.
        let updating = s.spawn(|| install(update));
        assert!(held.wait_asked(Duration::from_secs(60)));
        let t = Instant::now();
        assert_eq!(env.store.get(b).as_ref(), Some(&before));
        assert_eq!(env.store.list().len(), 2);
        env.store.granted(a);
        env.store.refused(a);
        // Another app starts; the one that is updated waits for its files.
        env.store.wait_settled(a);
        assert!(t.elapsed() < Duration::from_secs(5));
        assert!(env.store.is_changing(b) && !env.store.is_changing(a));
        let starting = s.spawn(|| {
            env.store.wait_settled(b);
            env.store.get(b).unwrap()
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!starting.is_finished() && !updating.is_finished());
        drop(held);
        assert_eq!(starting.join().unwrap().version_code, 2);
        assert_eq!(updating.join().unwrap().version_code, 2);
    });
    assert!(!env.store.is_changing(b));

    // An uninstall that cannot write the database puts the files back.
    const FILE_SHARE_READ: u32 = 1;
    let open = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&db)
        .unwrap();
    assert!(env.store.uninstall(b, false).is_err());
    assert!(env.store.get(b).is_some() && !env.store.is_changing(b));
    assert!(env.store.app_dir(b).join("base.apk").is_file());
    drop(open);
    env.store.uninstall(b, false).unwrap();
    assert!(env.store.get(b).is_none());
}

/// Opens `path` as an outside reader does (a virus scanner, a preview in
/// Explorer): read sharing only, no FILE_SHARE_DELETE, so the file can be
/// neither renamed nor deleted while it is open.
fn hold_without_delete_sharing(path: &Path) -> std::fs::File {
    const FILE_SHARE_READ: u32 = 1;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .unwrap()
}

#[test]
fn a_held_package_starts_when_every_change_of_it_ended() {
    let env = Env::new("held-starts");
    let p = "org.example.cleared";
    let (one, two) = (env.store.hold_starts(p), env.store.hold_starts(p));
    assert!(env.store.is_changing(p) && !env.store.is_changing("org.example.b"));
    drop(one);
    assert!(env.store.is_changing(p), "the other one still holds it");
    std::thread::scope(|s| {
        let waits = s.spawn(|| env.store.wait_settled(p));
        std::thread::sleep(Duration::from_millis(100));
        assert!(!waits.is_finished());
        drop(two);
    });
    assert!(!env.store.is_changing(p));
}

#[test]
fn uninstall_succeeds_while_another_program_holds_the_apk() {
    let env = Env::new("heldapk");
    let p = "org.example.held";
    let apk = env.apk("held.apk", &ApkSpec::new(p), key());
    env.store.install(std::slice::from_ref(&apk)).unwrap();
    std::fs::write(env.store.data_dir(p).join("prefs.xml"), b"x").unwrap();
    let app = env.store.app_dir(p);
    let open = hold_without_delete_sharing(&app.join("base.apk"));

    // The package, its data and its desktop entries go at once; the held
    // file stays behind a marker.
    let rec = env.store.uninstall(p, false).unwrap();
    assert!(env.store.get(p).is_none());
    assert!(!env.store.data_dir(p).exists());
    assert!(!env.dir.join("Programs").join("Test App.lnk").exists());
    assert!(sys::read_user_string(rec.uninstall_key.as_ref().unwrap(), "DisplayName").is_err());
    assert_eq!(files(&app), [".removed", "base.apk"]);

    // The name is reserved while the file is held: an install is refused
    // and says why, and nothing is installed.
    let e = env.store.install(std::slice::from_ref(&apk)).unwrap_err();
    assert_eq!(e.code, Code::Io);
    assert!(e.message.contains(andruna_pkg::store::HELD_FILES), "{e}");
    assert!(env.store.get(p).is_none());
    assert_eq!(env.store.finish_removals(), [p.to_string()]);

    // Once the program lets go, the next start removes the directory.
    drop(open);
    let reopened = Store::open(StoreConfig::new(env.dir.join("root"))).unwrap();
    drop(reopened);
    assert!(!app.exists());
    let left: Vec<_> = std::fs::read_dir(env.store.app_root())
        .unwrap()
        .flatten()
        .collect();
    assert!(left.is_empty(), "{left:?}");
    env.store.install(&[apk]).unwrap();
    assert!(env.store.get(p).is_some());
}

/// Data that another program holds at an uninstall goes later, and never
/// to the next app of that name.
#[test]
fn held_data_of_an_uninstalled_app_goes_before_the_next_install() {
    let env = Env::new("helddata");
    let p = "org.example.helddata";
    let apk = env.apk("data.apk", &ApkSpec::new(p), key());
    env.store.install(std::slice::from_ref(&apk)).unwrap();
    let data = env.store.data_dir(p);
    std::fs::create_dir_all(data.join("a")).unwrap();
    std::fs::write(data.join(r"a\held.txt"), b"x").unwrap();
    std::fs::write(data.join(r"a\zfree.txt"), b"x").unwrap();
    let open = hold_without_delete_sharing(&data.join(r"a\held.txt"));
    env.store.uninstall(p, false).unwrap();
    assert!(env.store.get(p).is_none());
    assert_eq!(files(&data), ["a/held.txt"], "what is free goes at once");

    let e = env.store.install(std::slice::from_ref(&apk)).unwrap_err();
    assert_eq!(e.code, Code::Io);
    assert!(e.message.contains(andruna_pkg::store::HELD_FILES), "{e}");
    assert_eq!(env.store.finish_removals(), [p.to_string()]);
    drop(open);
    env.store.install(std::slice::from_ref(&apk)).unwrap();
    assert!(
        !data.join("a").exists(),
        "the new app has the old one's data"
    );

    // Or at the next start. An installed app's data is never taken for it.
    std::fs::write(data.join("own.txt"), b"x").unwrap();
    let marker = data.with_file_name(format!(".removed-{p}"));
    std::fs::write(&marker, b"").unwrap();
    drop(Store::open(StoreConfig::new(env.dir.join("root"))).unwrap());
    assert!(data.join("own.txt").is_file());
    assert!(!marker.exists());
    // Nor is data that is kept.
    std::fs::write(&marker, b"").unwrap();
    env.store.uninstall(p, true).unwrap();
    assert!(env.store.finish_removals().is_empty());
    env.store.install(std::slice::from_ref(&apk)).unwrap();
    let open = hold_without_delete_sharing(&data.join("own.txt"));
    env.store.uninstall(p, false).unwrap();
    assert!(data.join("own.txt").is_file());
    drop(open);
    drop(Store::open(StoreConfig::new(env.dir.join("root"))).unwrap());
    assert!(!data.exists() && !marker.exists());
}

#[test]
fn a_version_older_than_the_kept_data_needs_it_deleted() {
    use andruna_pkg::progress::{InstallObserver, NoObserver};
    use andruna_pkg::store::InstallPart;
    let env = Env::new("kept-newer");
    let p = "org.example.kept";
    let apk = |v: u32| {
        let mut s = ApkSpec::new(p);
        s.version_code = v;
        env.apk(&format!("v{v}.apk"), &s, key())
    };
    let data = env.store.data_dir(p);
    let file = data.join("notes.db");
    let write = |t: &str| {
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(&file, t).unwrap();
    };
    let install = |v: u32, delete_data_of: Option<u64>, o: &dyn InstallObserver| {
        let part = InstallPart {
            delete_data_of,
            ..InstallPart::full(&[apk(v)])
        };
        env.store
            .install_parts_observed(&[part], &|_| false, None, o)
            .map(|r| r[0].record.version_code)
            .map_err(|e| e.code)
    };
    let newer = |v: u32| {
        let i = env.store.inspect(&[apk(v)], "en").unwrap();
        i.newer_data.map(|k| k.version_code)
    };
    install(5, None, &NoObserver).unwrap();
    write("5");
    // Installed: an older version is an ordinary downgrade.
    assert_eq!(newer(4), None);
    assert_eq!(install(4, Some(5), &NoObserver), Err(Code::Downgrade));
    env.store.uninstall(p, true).unwrap();

    // Refused, also after a restart and when another version's data was
    // agreed on, and nothing is lost.
    let again = Store::open(StoreConfig::new(env.dir.join("root"))).unwrap();
    assert_eq!(
        again.newer_data(p, 4).unwrap().map(|k| k.version_code),
        Some(5)
    );
    drop(again);
    assert_eq!((newer(4), newer(5), newer(6)), (Some(5), None, None));
    assert_eq!(install(4, None, &NoObserver), Err(Code::KeptDataNewer));
    assert_eq!(install(4, Some(6), &NoObserver), Err(Code::KeptDataNewer));
    assert_eq!(std::fs::read(&file).unwrap(), b"5");

    // Agreed, but the install fails or is cancelled before its end.
    struct Cancels;
    impl InstallObserver for Cancels {
        fn cancelled(&self) -> bool {
            true
        }
        fn data_deleted(&self, _: &str) {
            panic!("the data of a cancelled install is deleted");
        }
    }
    assert_eq!(install(4, Some(5), &Cancels), Err(Code::Cancelled));
    let broken = InstallPart {
        delete_data_of: Some(5),
        ..InstallPart::full(&[env.write("broken.apk", b"no apk")])
    };
    env.store
        .install_parts(&[broken], &|_| false, None)
        .unwrap_err();
    assert_eq!(std::fs::read(&file).unwrap(), b"5");

    // The same and a newer version find the data; so it is of the newer
    // one then.
    assert_eq!(install(5, None, &NoObserver), Ok(5));
    env.store.uninstall(p, true).unwrap();
    assert_eq!(install(7, None, &NoObserver), Ok(7));
    assert_eq!(std::fs::read(&file).unwrap(), b"5");
    env.store.uninstall(p, true).unwrap();
    assert_eq!(newer(6), Some(7));

    // A note that cannot be read is not one that is not there.
    let note = data.with_file_name(format!(".kept-{p}"));
    let text = std::fs::read(&note).unwrap();
    std::fs::remove_file(&note).unwrap();
    std::fs::create_dir(&note).unwrap();
    assert_eq!(install(4, None, &NoObserver), Err(Code::Io));
    std::fs::remove_dir(&note).unwrap();
    std::fs::write(&note, text).unwrap();

    // A file another program holds: an error, and never the new app's.
    // What belongs to the data went, and what is written to it meanwhile
    // stays, and is still known to be of the newer version.
    #[derive(Default)]
    struct Told(std::sync::Mutex<Vec<String>>);
    impl InstallObserver for Told {
        fn data_deleted(&self, package: &str) {
            self.0.lock().unwrap().push(package.into());
        }
    }
    let told = Told::default();
    let held = hold_without_delete_sharing(&file);
    assert_eq!(install(4, Some(7), &told), Err(Code::Io));
    assert_eq!(*told.0.lock().unwrap(), [p]);
    assert!(env.store.get(p).is_none());
    drop(held);
    write("written since");
    assert_eq!(install(4, None, &NoObserver), Err(Code::KeptDataNewer));
    assert_eq!(std::fs::read(&file).unwrap(), b"written since");
    assert_eq!(install(4, Some(7), &NoObserver), Ok(4));
    assert!(!file.exists() && !note.exists());

    // Nothing is said of data that is gone, and an older Andruna said
    // nothing of what it kept.
    write("4");
    env.store.uninstall(p, false).unwrap();
    assert_eq!(newer(3), None);
    assert_eq!(install(3, None, &NoObserver), Ok(3));
    write("3");
    env.store.uninstall(p, true).unwrap();
    std::fs::remove_file(data.with_file_name(format!(".kept-{p}"))).unwrap();
    assert_eq!(install(2, None, &NoObserver), Ok(2));
    assert_eq!(std::fs::read(&file).unwrap(), b"3");

    // Andruna's own packages are put there whatever was kept.
    env.store.uninstall(p, true).unwrap();
    assert_eq!(newer(1), Some(2));
    env.store.install_system(&[apk(1)], &|_| false).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"3");
}

/// Holds a directory as a terminal does whose current directory it is.
fn hold_directory(path: &Path) -> std::fs::File {
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3) // no FILE_SHARE_DELETE
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .unwrap()
}

/// The store waits for held files once, not for each of them, and not at
/// all when it opens.
#[test]
fn many_held_files_are_waited_for_together() {
    let env = Env::new("heldmany");
    let p = "org.example.heldmany";
    let apk = env.apk("many.apk", &ApkSpec::new(p), key());
    env.store.install(std::slice::from_ref(&apk)).unwrap();
    let data = env.store.data_dir(p);
    let open: Vec<_> = (0..4)
        .map(|i| {
            let f = data.join(format!("{i}.txt"));
            std::fs::write(&f, b"x").unwrap();
            hold_without_delete_sharing(&f)
        })
        .collect();
    let apk_open = hold_without_delete_sharing(&env.store.app_dir(p).join("base.apk"));
    let start = Instant::now();
    env.store.uninstall(p, false).unwrap();
    let took = start.elapsed();
    assert!(took < Duration::from_secs(8), "the uninstall took {took:?}");
    assert_eq!(files(&data).len(), 4);

    let start = Instant::now();
    drop(Store::open(StoreConfig::new(env.dir.join("root"))).unwrap());
    let took = start.elapsed();
    assert!(took < Duration::from_secs(2), "the start took {took:?}");
    drop((open, apk_open));
    drop(Store::open(StoreConfig::new(env.dir.join("root"))).unwrap());
    assert!(!data.exists() && !env.store.app_dir(p).exists());
}

/// Without a marker the next app of that name would get data that is held:
/// then nothing is removed.
#[test]
fn an_uninstall_that_cannot_mark_the_data_changes_nothing() {
    let env = Env::new("heldunmarked");
    let p = "org.example.unmarked";
    let apk = env.apk("unmarked.apk", &ApkSpec::new(p), key());
    env.store.install(std::slice::from_ref(&apk)).unwrap();
    let data = env.store.data_dir(p);
    std::fs::write(data.join("own.txt"), b"x").unwrap();
    let before = files(&env.store.app_dir(p));
    // A directory in its place: it cannot be written.
    let marker = data.with_file_name(format!(".removed-{p}"));
    std::fs::create_dir(&marker).unwrap();
    let e = env.store.uninstall(p, false).unwrap_err();
    assert_eq!(e.code, Code::Io);
    assert!(env.store.get(p).is_some());
    assert_eq!(files(&env.store.app_dir(p)), before);
    assert_eq!(files(&data), ["own.txt"]);
    let left: Vec<_> = std::fs::read_dir(env.store.app_root())
        .unwrap()
        .chain(std::fs::read_dir(data.parent().unwrap()).unwrap())
        .flatten()
        .map(|e| e.file_name())
        .filter(|n| n.to_string_lossy().starts_with(".trash-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    std::fs::remove_dir(&marker).unwrap();
    env.store.uninstall(p, false).unwrap();
    assert!(!data.exists() && !marker.exists());
}

/// A terminal in a folder of the app keeps the folder, but nothing of the
/// app is in it.
#[test]
fn a_held_empty_folder_does_not_stop_a_reinstall() {
    let env = Env::new("heldfolder");
    let p = "org.example.heldfolder";
    let apk = env.apk("folder.apk", &ApkSpec::new(p), key());
    env.store.install(std::slice::from_ref(&apk)).unwrap();
    let (data, app) = (env.store.data_dir(p), env.store.app_dir(p));
    std::fs::create_dir_all(data.join("a")).unwrap();
    std::fs::write(data.join(r"a\own.txt"), b"x").unwrap();
    let open = [hold_directory(&data.join("a")), hold_directory(&app)];
    env.store.uninstall(p, false).unwrap();
    assert!(files(&data).is_empty());
    // A directory without a marker counts as an installed package's.
    assert_eq!(files(&app), [".removed"]);
    assert!(env.store.finish_removals().is_empty());
    assert_eq!(files(&app), [".removed"]);
    env.store.install(std::slice::from_ref(&apk)).unwrap();
    assert!(app.join("base.apk").is_file());
    assert!(!app.join(".removed").exists());
    assert!(files(&data).is_empty());
    drop(open);
}

/// An older Andruna does not know the marker: an app installed again there
/// gets the held data, and what the user keeps of it is not deleted when
/// this one runs again.
#[test]
fn data_that_was_used_after_the_uninstall_is_kept() {
    for (name, change) in [
        ("heldnew", "new.txt"),
        ("heldchanged", "held.txt"),
        ("helddeep", r"a\b\new.txt"),
    ] {
        let env = Env::new(name);
        let p = "org.example.heldkept";
        let apk = env.apk("kept.apk", &ApkSpec::new(p), key());
        env.store.install(std::slice::from_ref(&apk)).unwrap();
        let data = env.store.data_dir(p);
        std::fs::write(data.join("held.txt"), b"old").unwrap();
        let open = hold_without_delete_sharing(&data.join("held.txt"));
        env.store.uninstall(p, false).unwrap();
        drop(open);
        let marker = data.with_file_name(format!(".removed-{p}"));
        assert!(marker.is_file());
        // The older one's app writes, and its uninstall keeps the data.
        std::fs::create_dir_all(data.join(r"a\b")).unwrap();
        std::fs::write(data.join(change), b"NEW").unwrap();
        let kept = files(&data);
        drop(Store::open(StoreConfig::new(env.dir.join("root"))).unwrap());
        assert_eq!(files(&data), kept, "{name}");
        assert!(!marker.exists());
        env.store.install(std::slice::from_ref(&apk)).unwrap();
        assert_eq!(std::fs::read(data.join(change)).unwrap(), b"NEW");
    }
}

#[test]
fn a_reinstall_finishes_the_removal_itself() {
    let env = Env::new("heldreinstall");
    let p = "org.example.heldagain";
    let apk = env.apk("again.apk", &ApkSpec::new(p), key());
    env.store.install(std::slice::from_ref(&apk)).unwrap();
    let open = hold_without_delete_sharing(&env.store.app_dir(p).join("base.apk"));
    env.store.uninstall(p, false).unwrap();
    drop(open);
    // No restart: the install removes what is left first.
    let r = env.store.install(&[apk]).unwrap();
    assert!(!r.updated);
    assert!(
        !env.store
            .app_dir(p)
            .join(andruna_pkg::store::REMOVED_MARKER)
            .exists()
    );
    assert!(env.store.app_dir(p).join("base.apk").is_file());
}

#[test]
fn an_update_waits_for_a_held_apk_and_says_who_holds_it() {
    let env = Env::new("heldupdate");
    let p = "org.example.heldupdate";
    let mut spec = ApkSpec::new(p);
    let v1 = env.apk("v1.apk", &spec, key());
    env.store.install(std::slice::from_ref(&v1)).unwrap();
    let app = env.store.app_dir(p);
    let before = files(&app);
    spec.version_code = 2;
    let v2 = env.apk("v2.apk", &spec, key());

    // Held for longer than the update waits: refused, version 1 intact.
    let open = hold_without_delete_sharing(&app.join("base.apk"));
    let e = env.store.install(std::slice::from_ref(&v2)).unwrap_err();
    assert_eq!(e.code, Code::Io);
    assert!(e.message.contains(andruna_pkg::store::HELD_FILES), "{e}");
    assert!(e.message.contains("base.apk"), "{e}");
    assert_eq!(env.store.get(p).unwrap().version_code, 1);
    assert_eq!(files(&app), before);

    // Let go during the wait: the update goes on.
    std::thread::scope(|s| {
        let updating = s.spawn(|| env.store.install(std::slice::from_ref(&v2)));
        std::thread::sleep(Duration::from_millis(300));
        drop(open);
        assert_eq!(updating.join().unwrap().unwrap().record.version_code, 2);
    });
    assert_eq!(
        std::fs::read(app.join("base.apk")).unwrap(),
        std::fs::read(&v2).unwrap()
    );
}

#[test]
fn a_held_package_is_not_changed_and_others_are() {
    let env = Env::new("hold");
    let a = env.apk("a.apk", &ApkSpec::new("org.example.held"), key());
    let b = env.apk("b.apk", &ApkSpec::new("org.example.other"), key());
    let install = |p: &PathBuf| env.store.install(std::slice::from_ref(p));
    assert_eq!(
        env.store.hold("org.example.held").err().unwrap().code,
        Code::NotInstalled
    );
    install(&a).unwrap();
    let hold = env.store.hold("org.example.held").unwrap();
    assert_eq!(hold.record.package, "org.example.held");
    assert!(env.store.is_changing("org.example.held"));
    // Neither a second holder nor an update nor an uninstall.
    let busy = |e: andruna_pkg::Error| assert_eq!(e.code, Code::Busy, "{e}");
    busy(env.store.hold("org.example.held").err().unwrap());
    busy(install(&a).unwrap_err());
    busy(env.store.uninstall("org.example.held", false).unwrap_err());
    assert!(env.store.remove_code("org.example.held").is_err());
    install(&b).unwrap();
    env.store.uninstall("org.example.other", false).unwrap();
    drop(hold);
    assert!(!env.store.is_changing("org.example.held"));
    install(&a).unwrap();
    env.store.uninstall("org.example.held", false).unwrap();
}
