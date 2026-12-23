//! Who holds a permission another package declares (ADR 0196), through real
//! installs of APKs built and signed at test time.

use std::path::PathBuf;
use std::sync::OnceLock;

use andruna_pkg::Code;
use andruna_pkg::store::{Store, StoreConfig};
use andruna_pkg::testkit::apk::ApkSpec;
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};

const PRIVATE: &str = "org.example.owner.PRIVATE";
const MIC: &str = "android.permission.RECORD_AUDIO";

const SIGNATURE: u32 = 2;
const SIGNATURE_OR_KNOWN_SIGNER: u32 = 0x0800_0002;

fn key() -> &'static TestKey {
    static K: OnceLock<TestKey> = OnceLock::new();
    K.get_or_init(|| TestKey::generate(KeyKind::P256, "Owner"))
}

fn other_key() -> &'static TestKey {
    static K: OnceLock<TestKey> = OnceLock::new();
    K.get_or_init(|| TestKey::generate(KeyKind::P256, "Stranger"))
}

struct Env {
    dir: PathBuf,
    store: Store,
}

impl Env {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "andruna-pkg-permissions-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            store: Store::open(StoreConfig::new(dir.join("root"))).unwrap(),
            dir,
        }
    }

    fn apk(&self, spec: &ApkSpec, key: &TestKey) -> PathBuf {
        let p = self
            .dir
            .join(format!("{}-{}.apk", spec.package, spec.version_code));
        std::fs::write(&p, spec.build(&SignConfig::new(key.clone()))).unwrap();
        p
    }

    fn install(&self, spec: &ApkSpec, key: &TestKey) {
        self.store.install(&[self.apk(spec, key)]).unwrap();
    }

    fn held(&self, package: &str) -> bool {
        self.store.granted(package) == [PRIVATE]
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// An app that requests `PRIVATE`.
fn requester(package: &str) -> ApkSpec {
    let mut s = ApkSpec::new(package);
    s.permissions = vec![PRIVATE.into()];
    s
}

/// An app that requests and declares it.
fn declarer(package: &str, level: u32, known: &[String]) -> ApkSpec {
    let mut s = requester(package);
    s.declared = vec![(PRIVATE.into(), level, known.to_vec())];
    s
}

/// Only packages of the declarer's certificate hold it, whatever the order
/// of the installs, and it follows the declarer's updates and uninstall.
#[test]
fn signature_permissions_follow_the_declaring_package() {
    let env = Env::new("signature");
    env.install(&requester("org.example.friend"), key());
    env.install(&requester("org.example.stranger"), other_key());
    // The declarer is not installed yet.
    assert!(!env.held("org.example.friend") && !env.held("org.example.stranger"));
    assert_eq!(env.store.refused("org.example.friend"), [PRIVATE]);

    env.install(&declarer("org.example.owner", SIGNATURE, &[]), key());
    assert!(env.held("org.example.owner") && env.held("org.example.friend"));
    assert!(!env.held("org.example.stranger"));
    assert!(env.store.refused("org.example.friend").is_empty());

    // An update that lists the stranger's certificate, in a string array.
    let mut owner = declarer(
        "org.example.owner",
        SIGNATURE_OR_KNOWN_SIGNER,
        &[other_key().cert_sha256().to_uppercase()],
    );
    owner.version_code = 2;
    env.install(&owner, key());
    assert!(env.held("org.example.friend") && env.held("org.example.stranger"));

    // An update to `dangerous` does not open it.
    let mut owner = declarer("org.example.owner", 1, &[]);
    owner.version_code = 3;
    env.install(&owner, key());
    assert!(env.held("org.example.friend"));

    env.store.uninstall("org.example.owner", false).unwrap();
    assert!(!env.held("org.example.friend") && !env.held("org.example.stranger"));
}

/// A permission the declarer calls `dangerous` waits for the user's answer,
/// which outlives an update of the app and is worth nothing without the
/// declarer.
#[test]
fn a_dangerous_permission_of_another_package_waits_for_the_user() {
    let env = Env::new("dangerous");
    env.install(&declarer("org.example.owner", 1, &[]), key());
    let mut app = requester("org.example.app");
    env.install(&app, other_key());
    assert!(!env.held("org.example.app"));
    assert!(env.store.refused("org.example.app").is_empty());
    assert_eq!(env.store.declared_dangerous("org.example.app"), [PRIVATE]);
    env.store
        .update_runtime("org.example.app", |s| {
            s.grant(PRIVATE, false);
            true
        })
        .unwrap();
    assert!(env.held("org.example.app"));
    app.version_code = 2;
    env.install(&app, other_key());
    assert!(env.held("org.example.app"));
    env.store.uninstall("org.example.owner", false).unwrap();
    assert!(!env.held("org.example.app"));
    assert!(env.store.declared_dangerous("org.example.app").is_empty());

    // Another package that declares the name later is another permission:
    // the user is asked again.
    env.install(&declarer("org.example.taker", 1, &[]), other_key());
    assert_eq!(env.store.declared_dangerous("org.example.app"), [PRIVATE]);
    assert!(!env.held("org.example.app"));
}

/// The answer stays while a package still declares the permission, and goes
/// with an update that does not declare it any more.
#[test]
fn an_answer_goes_with_the_last_declaration() {
    let env = Env::new("undeclared");
    env.install(&declarer("org.example.owner", 1, &[]), key());
    env.install(&declarer("org.example.second", 1, &[]), key());
    env.install(&requester("org.example.app"), other_key());
    env.store
        .update_runtime("org.example.app", |s| {
            s.grant(PRIVATE, false);
            s.grant(MIC, false);
            true
        })
        .unwrap();
    env.store.uninstall("org.example.owner", false).unwrap();
    assert!(env.held("org.example.app"));
    let mut second = ApkSpec::new("org.example.second");
    second.version_code = 2;
    env.install(&second, key());
    let state = env.store.get("org.example.app").unwrap().runtime;
    assert!(!state.is_granted(PRIVATE));
    assert!(state.is_granted(MIC), "a platform permission stays");
}

/// Another signer's declaration of an installed package's permission is
/// refused (Android's INSTALL_FAILED_DUPLICATE_PERMISSION) and leaves
/// nothing; a system package takes the name over.
#[test]
fn a_duplicate_permission_is_refused() {
    let env = Env::new("duplicate");
    env.install(&declarer("org.example.owner", SIGNATURE, &[]), key());
    let squatter = declarer("org.example.squatter", 0, &[]);
    let apk = env.apk(&squatter, other_key());
    let e = env.store.install(std::slice::from_ref(&apk)).unwrap_err();
    assert_eq!(e.code, Code::DuplicatePermission, "{e}");
    assert!(env.store.get("org.example.squatter").is_none());
    assert!(!env.store.app_dir("org.example.squatter").exists());

    // The same signer may declare it too; the first stays the owner.
    env.install(&declarer("org.example.second", 0, &[]), key());
    env.install(&requester("org.example.stranger"), other_key());
    assert!(!env.held("org.example.stranger"));

    // A system package owns what it declares.
    env.store.install_system(&[apk], &|_| false).unwrap();
    assert!(env.held("org.example.squatter") && env.held("org.example.stranger"));
}

/// Records of before ADR 0196 have no declared permissions: they are read
/// from the installed APKs at the next start, and the user's answers stay.
#[test]
fn records_without_declared_permissions_are_migrated() {
    let env = Env::new("migrate");
    let mut owner = declarer("org.example.owner", SIGNATURE, &[]);
    owner.permissions.push(MIC.into());
    env.install(&owner, key());
    env.install(&requester("org.example.stranger"), other_key());
    env.store
        .update_runtime("org.example.owner", |s| {
            s.grant(MIC, false);
            true
        })
        .unwrap();
    let before = env.store.list();

    // As an earlier release wrote them.
    let path = env.dir.join("root").join("system").join("packages.json");
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for r in doc["packages"].as_object_mut().unwrap().values_mut() {
        assert!(r.as_object_mut().unwrap().remove("declared").is_some());
    }
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();

    let again = Store::open(StoreConfig::new(env.dir.join("root"))).unwrap();
    assert_eq!(again.list(), before);
    assert_eq!(again.granted("org.example.owner"), [PRIVATE, MIC]);
    assert!(again.granted("org.example.stranger").is_empty());
}

/// A declared permission whose name would mislead in a question is not held
/// by an app that has to ask.
#[test]
fn a_dangerous_permission_nobody_can_be_asked_about_is_refused() {
    const BARE: &str = "READ_SECRET";
    let env = Env::new("unshowable");
    let mut owner = ApkSpec::new("org.example.owner");
    owner.declared = vec![(BARE.into(), 1, Vec::new())];
    env.install(&owner, key());
    let mut app = ApkSpec::new("org.example.app");
    app.permissions = vec![BARE.into()];
    env.install(&app, other_key());
    assert!(env.store.granted("org.example.app").is_empty());
    assert!(env.store.declared_dangerous("org.example.app").is_empty());
    assert_eq!(env.store.refused("org.example.app"), [BARE]);
}

/// A version from before Android asked would hold every permission: refused
/// in place of one that asks, not as a new install.
#[test]
fn an_update_from_before_runtime_permissions_is_refused() {
    let env = Env::new("model");
    let mut app = ApkSpec::new("org.example.app");
    app.permissions = vec![MIC.into()];
    app.min_sdk = 16;
    app.target_sdk = 23;
    env.install(&app, key());
    app.version_code = 2;
    app.target_sdk = 22;
    let e = env.store.install(&[env.apk(&app, key())]).unwrap_err();
    assert_eq!(e.code, Code::PermissionDowngrade, "{e}");
    assert_eq!(env.store.get("org.example.app").unwrap().version_code, 1);
    let mic = || {
        env.store
            .granted("org.example.app")
            .iter()
            .any(|p| p == MIC)
    };
    assert!(!mic());
    env.store.uninstall("org.example.app", false).unwrap();
    env.install(&app, key());
    assert!(mic());
    // Between two of them, and forward, an update goes through.
    app.version_code = 3;
    env.install(&app, key());
    app.version_code = 4;
    app.target_sdk = 34;
    env.install(&app, key());
    assert!(!mic());
}

/// `maxSdkVersion`: a permission for earlier Android versions only is not
/// requested; what an earlier Andruna recorded is corrected.
#[test]
fn a_permission_for_earlier_versions_is_not_requested() {
    const WRITE: &str = "android.permission.WRITE_EXTERNAL_STORAGE";
    const READ: &str = "android.permission.READ_EXTERNAL_STORAGE";
    let env = Env::new("maxsdk");
    let mut app = ApkSpec::new("org.example.app");
    app.permissions = vec![MIC.into()];
    app.permissions_until = vec![
        (WRITE.into(), 28),
        (READ.into(), 36),
        (READ.into(), 37),
        (MIC.into(), 22),
    ];
    env.install(&app, key());
    let requested = |s: &Store| s.get("org.example.app").unwrap().permissions;
    assert_eq!(requested(&env.store), [MIC, READ]);
    assert_eq!(env.store.write_missing_links(), 0);

    let db = env.dir.join("root").join("system").join("packages.json");
    let mut doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&db).unwrap()).unwrap();
    fn older(v: &mut serde_json::Value) -> usize {
        match v {
            serde_json::Value::Object(o) if o.contains_key("rules") => {
                o.insert("rules".into(), 1.into());
                o.insert("permissions".into(), serde_json::json!([MIC, WRITE, READ]));
                1
            }
            serde_json::Value::Object(o) => o.values_mut().map(older).sum(),
            serde_json::Value::Array(a) => a.iter_mut().map(older).sum(),
            _ => 0,
        }
    }
    assert_eq!(older(&mut doc), 1);
    std::fs::write(&db, serde_json::to_vec(&doc).unwrap()).unwrap();
    let store = Store::open(StoreConfig::new(env.dir.join("root"))).unwrap();
    assert_eq!(requested(&store), [MIC, WRITE, READ]);
    assert_eq!(store.write_missing_links(), 1);
    assert_eq!(requested(&store), [MIC, READ]);
    assert_eq!(store.write_missing_links(), 0);
}
