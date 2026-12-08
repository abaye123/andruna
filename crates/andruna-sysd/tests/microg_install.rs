//! microG's system packages (ADR 0178) through sysd's store: the pinned
//! files installed as system packages, visible by default and hidden from
//! the supervisor while the user turned Google services off (tier 0, ADR
//! 0182), and refused when the package name or the signer is not the
//! pin's. The APKs are built and signed at test time with the package
//! names microG uses; the pin names the test key as microG's signer.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use andruna_pkg::store::Store;
use andruna_pkg::testkit::apk::ApkSpec;
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};
use andruna_sysd::Layout;
use andruna_sysd::apps::store::{DatabaseStore, PackageStore, RecordStore};
use andruna_sysd::microg::{self, GMS, Outcome, Pin, PinnedPackage, VENDING};

struct Env {
    root: PathBuf,
    files: PathBuf,
    layout: Layout,
    store: Arc<Store>,
}

impl Env {
    fn new(name: &str) -> Self {
        // Nothing in these tests may reach the user's real data.
        andruna_sysd::Layout::forbid_current_user();
        let root = andruna_sysd::appcontainer::ledger::test_data_dir(&format!("microg-{name}"));
        let _ = fs::remove_dir_all(&root);
        let files = root.join("microg");
        fs::create_dir_all(&files).unwrap();
        let layout = Layout::new(root.join("data"));
        let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
        Self {
            root,
            files,
            layout,
            store,
        }
    }

    /// An APK of `package` at `version`, signed by `key`, as `file`.
    fn apk(&self, file: &str, package: &str, version: u32, key: &TestKey) -> PathBuf {
        let mut spec = ApkSpec::new(package);
        spec.version_code = version;
        let p = self.files.join(file);
        fs::write(&p, spec.build(&SignConfig::new(key.clone()))).unwrap();
        p
    }

    /// What the supervisor sees.
    fn view(&self) -> DatabaseStore {
        DatabaseStore::new(self.store.clone(), RecordStore::new(self.layout.clone()))
    }

    fn install(&self, pin: &Pin) -> Vec<(String, Outcome)> {
        microg::install_bundled(&self.store, &self.files, pin, &|_| false)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        for r in self.store.list() {
            let _ = self.store.uninstall(&r.package, false);
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn pinned(name: &str, version: u64) -> PinnedPackage {
    PinnedPackage {
        name: name.into(),
        file: format!("{name}-{version}.apk"),
        version_code: version,
        sha256: "0".repeat(64),
        size: 1,
    }
}

fn pin(signer: &TestKey, packages: Vec<PinnedPackage>) -> Pin {
    Pin {
        version: "0.0.0".into(),
        release: "https://example.invalid/".into(),
        signer: signer.cert_sha256(),
        packages,
    }
}

fn installed(version_code: u64, updated: bool) -> Outcome {
    Outcome::Installed {
        version_code,
        updated,
    }
}

#[test]
fn pinned_packages_install_as_system_packages_shown_by_default() {
    let env = Env::new("install");
    let key = TestKey::generate(KeyKind::P256, "microG test");
    env.apk("com.google.android.gms-2.apk", GMS, 2, &key);
    env.apk("com.android.vending-5.apk", VENDING, 5, &key);
    let p = pin(&key, vec![pinned(GMS, 2), pinned(VENDING, 5)]);

    let out = env.install(&p);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0], (GMS.to_string(), installed(2, false)));
    assert_eq!(out[1], (VENDING.to_string(), installed(5, false)));
    let gms = env.store.get(GMS).unwrap();
    assert!(gms.system);
    assert_eq!(gms.uninstall_key, None);
    assert!(gms.launchers.iter().all(|l| l.shortcut.is_none()));

    // No choice kept (a fresh install): microG is on by default (ADR
    // 0182), so the supervisor sees both packages and the system server
    // learns them at its start.
    let view = env.view();
    let mut names = view.names();
    names.sort();
    assert_eq!(names, [VENDING, GMS]);
    assert!(view.get(GMS).unwrap().is_some());
    // Not among the user's apps in the manager.
    match andruna_sysd::pkg::list_info(&env.store, "en") {
        andruna_ipc::Response::PackageInfos { packages } => assert!(packages.is_empty()),
        r => panic!("{r:?}"),
    }

    // The user turns Google services off: installed, but neither started
    // nor announced to the framework (GoogleApiAvailability finds no
    // services). Identity checks still find them.
    microg::set_enabled(&env.layout.root, false).unwrap();
    assert!(view.names().is_empty(), "{:?}", view.names());
    assert_eq!(view.get(GMS).unwrap(), None);
    assert!(view.get_installed(GMS).unwrap().is_some());
    // On again: visible.
    microg::set_enabled(&env.layout.root, true).unwrap();
    assert_eq!(view.names().len(), 2);

    // A second start: nothing to do.
    for (name, o) in env.install(&p) {
        assert!(matches!(o, Outcome::Current { .. }), "{name}: {o:?}");
    }

    // An Andruna update with a newer microG updates it.
    env.apk("com.google.android.gms-3.apk", GMS, 3, &key);
    let newer = pin(&key, vec![pinned(GMS, 3), pinned(VENDING, 5)]);
    let up = env.install(&newer);
    assert_eq!(up[0].1, installed(3, true));
    assert!(env.store.get(GMS).unwrap().system);
}

#[test]
fn another_key_or_another_package_is_refused() {
    let env = Env::new("refused");
    let key = TestKey::generate(KeyKind::P256, "microG test");
    let other = TestKey::generate(KeyKind::P256, "Someone else");
    // microG's name, another key.
    env.apk("com.google.android.gms-2.apk", GMS, 2, &other);
    // microG's key, another package under the pinned file name.
    env.apk("com.android.vending-5.apk", "org.example.other", 5, &key);
    let p = pin(&key, vec![pinned(GMS, 2), pinned(VENDING, 5)]);
    for (name, o) in env.install(&p) {
        assert!(matches!(o, Outcome::Refused(_)), "{name}: {o:?}");
    }
    assert!(env.store.list().is_empty());

    // A missing file is reported, not an error.
    let empty = Env::new("missing");
    for (name, o) in empty.install(&p) {
        assert_eq!(o, Outcome::Missing, "{name}");
    }
}

#[test]
fn a_package_the_user_installed_with_another_key_is_not_replaced() {
    let env = Env::new("user-copy");
    let key = TestKey::generate(KeyKind::P256, "microG test");
    let other = TestKey::generate(KeyKind::P256, "Someone else");
    let theirs = env.apk("theirs.apk", GMS, 9, &other);
    env.store.install(&[theirs]).unwrap();
    env.apk("com.google.android.gms-2.apk", GMS, 2, &key);
    let out = env.install(&pin(&key, vec![pinned(GMS, 2)]));
    assert!(matches!(out[0].1, Outcome::Refused(_)), "{out:?}");
    let r = env.store.get(GMS).unwrap();
    assert!(!r.system);
    assert_eq!(r.version_code, 9);
    assert_eq!(r.signing.signers, [other.cert_sha256()]);
}
