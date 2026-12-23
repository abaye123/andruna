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
const EXTRA: &str = "org.andruna.installextra";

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

/// Answers the question about the target and the extra app together.
fn answer_set(sup: &Supervisor, package: &str) {
    let (id, body) = next_dialog(sup, package);
    let DialogBody::InstallSet(d) = &body else {
        panic!("not a question about several apps: {body:?}");
    };
    let mut apps: Vec<_> = d
        .apps
        .iter()
        .map(|a| (a.package.as_str(), a.version_code, a.installed_version_code))
        .collect();
    apps.sort_unstable();
    assert_eq!(apps, [(EXTRA, 1, 0), (TARGET, 3, 2)]);
    finish(sup, id, choice::INSTALL);
}

/// A supervisor of `world` whose apps may ask for installs.
fn start(world: &World) -> Arc<Supervisor> {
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
    supervisor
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
    let old = package == "org.andruna.oldinstalls";
    let supervisor = start(&world);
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
    // 8. A split is added to version 2, then removed.
    answer_install(&supervisor, package, 2, 2, choice::INSTALL);
    answer_install(&supervisor, package, 2, 2, choice::INSTALL);
    // 9. Two apps together.
    answer_set(&supervisor, package);
    // 10. The old app's own file; that of the system asks nobody.
    if old {
        answer_install(&supervisor, package, 3, 3, choice::INSTALL);
    }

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
        "session 0 1 org.andruna.installtarget 2",
        "splits [extra]",
        "splits null",
        "children 2 mine=1",
        // Several packages have no one name.
        "session 0 1 null 3",
        "extra 1",
    ] {
        assert!(
            all.iter().any(|l| l == want),
            "{want:?} missing in {all:#?}"
        );
    }
    // The op of a permission it does not hold is ignored, but not that of
    // one that Android gives an app for an earlier version with BLUETOOTH.
    let scan = u32::from(!old);
    let ops = format!("ops scan={scan} camera=1");
    assert!(all.contains(&ops), "{ops:?} missing in {all:#?}");
    let files = if old {
        // Its own file is installed; the system's gives RESULT_FIRST_USER
        // with INSTALL_FAILED_INVALID_URI.
        ["result 6 -1 1 3", "result 7 1 -3 3"]
    } else {
        [
            "file 6 FileUriExposedException",
            "file 7 FileUriExposedException",
        ]
    };
    for want in files {
        assert!(
            all.iter().any(|l| l == want),
            "{want:?} missing in {all:#?}"
        );
    }
    let version = |p: &str| world.store.get(p).map(|r| r.version_code);
    assert_eq!((version(TARGET), version(EXTRA)), (Some(3), Some(1)));

    // 11. The session with half a file goes on after the system server and
    // sysd's part started again.
    let staged = world.root.join("system").join("app-installs");
    assert_eq!(walk(&staged).len(), 1, "{:?}", walk(&staged));
    supervisor.shutdown();
    drop(supervisor);
    let supervisor = start(&world);
    supervisor.start(package).expect("start again");
    answer_install(&supervisor, package, 3, 3, choice::INSTALL);
    let again = world.wait_ready(package, "installs", all.len());
    eprintln!("{again:#?}");
    for want in [
        "kept mine=1 org.andruna.installtarget Kept",
        "kept names base.apk",
        "session 0 1 org.andruna.installtarget 3",
    ] {
        assert!(
            again.iter().any(|l| l == want),
            "{want:?} missing in {again:#?}"
        );
    }
    supervisor.shutdown();
    // Nothing is left staged.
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
