//! The run of crates/andruna-sysd/tests/app_installs.rs and
//! app_installs_old.rs, one requester per test binary: sysd's log is one
//! per process, and the reports are read from it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, choice};
use andruna_pkg::permissions::REQUEST_INSTALL_PACKAGES;
use andruna_sysd::Supervisor;
use andruna_sysd::app_installs::{AppInstalls, SupervisorHost};

use crate::common::app_world::World;

const TARGET: &str = "org.andruna.installtarget";

/// The next dialog for `package`; it is reported shown.
fn next_dialog(sup: &Supervisor, package: &str) -> (u64, DialogBody) {
    let me = std::process::id();
    let t = Instant::now();
    loop {
        if let (_, Some(c)) = sup.dialogs().wait(me, Duration::from_millis(500)) {
            assert_eq!(c.package, package, "{:?}", c.body);
            sup.dialogs().shown(me, c.id).unwrap();
            return (c.id, c.body);
        }
        assert!(t.elapsed() < Duration::from_secs(150), "no dialog came");
    }
}

fn finish(sup: &Supervisor, id: u64, with: u16) {
    sup.dialogs().finish(std::process::id(), id, with).unwrap();
}

/// Answers the install question, which must be for `version` of the target
/// (an update from `from`, 0 for none).
fn answer_install(sup: &Supervisor, package: &str, version: u64, from: u64, with: u16) {
    let (id, body) = next_dialog(sup, package);
    let DialogBody::Install(d) = &body else {
        panic!("not an install question: {body:?}");
    };
    assert_eq!(d.package, TARGET);
    assert_eq!(d.label, "Install target");
    assert_eq!(d.version_code, version);
    assert_eq!(d.installed_version_code, from);
    assert_eq!(d.is_update(), from != 0);
    assert!(
        d.permissions
            .iter()
            .any(|p| p == "android.permission.INTERNET")
    );
    assert!(d.new_permissions.is_empty(), "{:?}", d.new_permissions);
    finish(sup, id, with);
}

/// Runs `apk` (`package`) in a new guest named `name` and checks it.
pub fn run(name: &str, apk: &str, package: &str) {
    let Some(world) = World::new(name) else {
        return;
    };
    assert_eq!(
        world.install(&format!("install-requests-app/{apk}")),
        package
    );
    let supervisor = world.supervisor();
    supervisor.set_app_installs(Arc::new(AppInstalls::new(
        world.root.join("system").join("app-installs"),
        world.store.clone(),
        supervisor.dialogs().clone(),
        Box::new(SupervisorHost {
            supervisor: Arc::downgrade(&supervisor),
            store: world.store.clone(),
            root: world.root.clone(),
        }),
    )));

    supervisor.start(package).expect("start");
    // 1. The intent: first the access to install apps, then the install.
    let (id, body) = next_dialog(&supervisor, package);
    let DialogBody::Permission(p) = &body else {
        panic!("not the access question: {body:?}");
    };
    assert_eq!(p.group, REQUEST_INSTALL_PACKAGES);
    finish(&supervisor, id, choice::ALLOW);
    answer_install(&supervisor, package, 2, 0, choice::INSTALL);
    // 2. The session's update.
    answer_install(&supervisor, package, 3, 2, choice::INSTALL);
    // 3. The downgrade asks nobody; 4. the user cancels ACTION_VIEW.
    answer_install(&supervisor, package, 3, 3, choice::DISMISSED);
    // 5. The uninstall.
    let (id, body) = next_dialog(&supervisor, package);
    let DialogBody::Uninstall(u) = &body else {
        panic!("not an uninstall question: {body:?}");
    };
    assert_eq!(u.package, TARGET);
    assert_eq!(u.label, "Install target");
    finish(&supervisor, id, choice::UNINSTALL);
    // 6. The APK in the media store's Downloads.
    answer_install(&supervisor, package, 2, 0, choice::INSTALL);
    // 7. The download without a file: the user is told.
    let (id, body) = next_dialog(&supervisor, package);
    let DialogBody::InstallFailed(f) = &body else {
        panic!("not a failed install: {body:?}");
    };
    // STATUS_FAILURE_INVALID; the APK was never read.
    assert_eq!((f.package.as_str(), f.status), ("", 4));
    assert!(body.accepts(choice::DISMISSED) && !body.accepts(1));
    finish(&supervisor, id, choice::DISMISSED);

    let all = world.wait_ready(package, "installs", 0);
    let installer = format!("can=true installer={package}");
    eprintln!("{all:#?}");
    for want in [
        "start can=false -1",
        "resolves true",
        // RESULT_OK with INSTALL_SUCCEEDED; the installer of record.
        "result 1 -1 1 2",
        installer.as_str(),
        "names base.apk mine=1",
        "pending true true",
        // STATUS_SUCCESS.
        "session 0 1 org.andruna.installtarget 3",
        // STATUS_FAILURE_INVALID with INSTALL_FAILED_VERSION_DOWNGRADE, as
        // the framework's installStatusToPublicStatus maps it.
        "session 4 -25 org.andruna.installtarget 3",
        // RESULT_CANCELED with INSTALL_FAILED_ABORTED.
        "result 2 0 -115 3",
        // RESULT_OK with DELETE_SUCCEEDED.
        "result 3 -1 1 -1",
        "gone -1",
        "saved media",
        // RESULT_OK with INSTALL_SUCCEEDED, from the media store.
        "result 4 -1 1 2",
        // RESULT_FIRST_USER with INSTALL_FAILED_INVALID_APK, as Android's
        // installer ends a staging that failed, also without
        // EXTRA_RETURN_RESULT.
        "result 5 1 -2 2",
    ] {
        assert!(
            all.iter().any(|l| l == want),
            "{want:?} missing in {all:#?}"
        );
    }
    // The op of a permission it does not hold is ignored, but not that of
    // one that Android gives an app for an earlier version with BLUETOOTH.
    let scan = u32::from(package != "org.andruna.oldinstalls");
    let ops = format!("ops scan={scan} camera=1");
    assert!(all.contains(&ops), "{ops:?} missing in {all:#?}");
    assert_eq!(
        world.store.get(TARGET).map(|r| r.version_code),
        Some(2),
        "{TARGET} from the media store"
    );
    // Nothing is left staged.
    let staged = world.root.join("system").join("app-installs");
    let left: Vec<_> = walk(&staged);
    assert!(left.is_empty(), "staged files left: {left:?}");
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(d) = std::fs::read_dir(dir) {
        for e in d.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}
