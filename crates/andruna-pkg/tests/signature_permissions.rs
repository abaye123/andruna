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
