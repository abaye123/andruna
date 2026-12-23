//! The data root an Andruna 0.1.0-alpha.4 left, read by the current code
//! (tests/upgrade/README.md). `fixtures/upgrade-alpha4/system` is what
//! alpha.4's sysd wrote (`tests/upgrade/run.ps1 -CaptureFixture`, the
//! Start menu paths made neutral): its package database with the four test
//! packages and microG, a location permission the user allowed and an
//! "installed from Google Play" choice turned off. The APKs are the
//! repository's copies of the same packages.
//!
//! An update must keep every package listed, what the user decided, and
//! bring an older install up to what an install now writes (the arm64
//! app's extracted libraries, issue 111). A format change that breaks
//! this fails here, without an installer.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use andruna_ipc::PermissionState;
use andruna_sysd::Layout;
use andruna_sysd::apps::store::{DatabaseStore, PackageStore, RecordStore};
use andruna_sysd::installer_source::InstallerSources;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..")
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(r"tests\fixtures\upgrade-alpha4")
}

/// A private root holding the alpha.4 data root, with each package's
/// installed `base.apk`.
fn alpha4_root(tag: &str) -> PathBuf {
    Layout::forbid_current_user();
    let root = andruna_sysd::appcontainer::ledger::test_data_dir(tag);
    let _ = std::fs::remove_dir_all(&root);
    let system = root.join("system");
    std::fs::create_dir_all(&system).unwrap();
    for f in ["packages.json", "installer-sources.txt"] {
        std::fs::copy(fixture().join("system").join(f), system.join(f)).unwrap();
    }
    let repo = repo();
    for (package, apk) in [
        ("org.andruna.e2e", r"tests\upgrade\fixtures\apks\e2e.apk"),
        (
            "org.andruna.location",
            r"tests\upgrade\fixtures\apks\location.apk",
        ),
        (
            "org.andruna.nativeapp.arm64.mapped",
            r"tests\upgrade\fixtures\apks\native-arm64-mapped.apk",
        ),
        (
            "org.andruna.headless",
            r"tests\headless-activity\headless.apk",
        ),
    ] {
        let app = root.join("app").join(package);
        std::fs::create_dir_all(&app).unwrap();
        std::fs::copy(repo.join(apk), app.join("base.apk")).unwrap();
    }
    root
}

#[test]
fn an_alpha4_data_root_keeps_its_packages_and_decisions() {
    let root = alpha4_root("upgrade-alpha4");
    let layout = Layout::new(root.clone());
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());

    let names: Vec<String> = store.list().into_iter().map(|r| r.package).collect();
    assert_eq!(
        names,
        [
            "com.android.vending",
            "com.google.android.gms",
            "org.andruna.e2e",
            "org.andruna.headless",
            "org.andruna.location",
            "org.andruna.nativeapp.arm64.mapped",
        ]
    );
    // uids and salts stay what alpha.4 gave: the AppContainer profiles
    // and the data folders' access are derived from them.
    let loc = store.get("org.andruna.location").unwrap();
    assert!(loc.uid >= andruna_pkg::db::FIRST_APP_UID);
    assert_eq!(loc.install_salt.len(), 32);

    let packages = DatabaseStore::new(store.clone(), RecordStore::new(layout.clone()));
    let info = packages.runtime("org.andruna.location").unwrap();
    let location = andruna_sysd::permissions::settings(&info)
        .into_iter()
        .find(|s| s.name == "android.permission-group.LOCATION")
        .expect("the location group");
    assert_eq!(location.state, PermissionState::On);
    // Notifications were given at install; they stay on (ADR 0134).
    let vending = packages.runtime("com.android.vending").unwrap();
    let notifications = andruna_sysd::permissions::settings(&vending)
        .into_iter()
        .find(|s| s.name == "android.permission-group.NOTIFICATIONS")
        .expect("the notifications group");
    assert_eq!(notifications.state, PermissionState::On);

    let sources = InstallerSources::new(&root.join("system"));
    assert_eq!(sources.get("org.andruna.e2e"), 2, "turned off in alpha.4");

    // alpha.4 left this arm64 app's libraries in the APK; on x64 the
    // store extracts them when it opens (issue 111).
    let lib = root.join(r"app\org.andruna.nativeapp.arm64.mapped\lib\arm64");
    if cfg!(target_arch = "x86_64") {
        let n = std::fs::read_dir(&lib).map(|d| d.count()).unwrap_or(0);
        assert!(n > 0, "no libraries in {}", lib.display());
        let rec = store.get("org.andruna.nativeapp.arm64.mapped").unwrap();
        assert!(rec.size_bytes > 189_419, "size counts the libraries");
    } else {
        assert!(!lib.exists(), "arm64 maps its own ABI from the APK");
    }

    // The database is still the format alpha.4 reads, so going back to it
    // does not lose the apps.
    drop(packages);
    drop(store);
    let text = std::fs::read_to_string(root.join(r"system\packages.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["version"], 1);
    let _ = std::fs::remove_dir_all(&root);
}
