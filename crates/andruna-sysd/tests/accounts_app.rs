//! Accounts of a type an app defines through the real guest (ADR 0245), and
//! their sync (ADR 0246). org.andruna.accounts.owner (tests/accounts-app)
//! has the authenticator, org.andruna.accounts.sister has its certificate,
//! org.andruna.accounts.stranger another one, and declares the same type
//! and authority. The owner adds accounts on every way there is, asks its
//! authenticator for what only that knows, and syncs one; the sister does
//! what the owner may; the stranger sees the one account it was shown and
//! gets a token when the user says so, nothing else. Last, the accounts
//! are there for a new process, and gone with the owner's app.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::DialogBody;
use andruna_ipc::choice;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Context, Layout, Supervisor};

mod common;

const OWNER: &str = "org.andruna.accounts.owner";
const SISTER: &str = "org.andruna.accounts.sister";
const STRANGER: &str = "org.andruna.accounts.stranger";

fn framework_missing(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
}

fn system_root() -> PathBuf {
    std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"))
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What an app said after `prefix` in sysd's log.
fn said(log: &str, prefix: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| Some(l.split(prefix).nth(1)?.trim_end_matches('"').to_string()))
        .collect()
}

/// Starts `package` and waits until it said `last`; answers each question
/// about a token as `answers` says, in order. Nothing it said is a failure.
fn run(sup: &Arc<Supervisor>, log: &Path, package: &str, last: &str, answers: &[u16]) {
    let prefix = format!("accounts-{}: ", package.rsplit('.').next().unwrap());
    let count = |all: &str| said(all, &prefix).iter().filter(|l| *l == last).count();
    let read = || std::fs::read_to_string(log).unwrap_or_default();
    let before = count(&read());
    sup.start(package).expect("start");
    let me = std::process::id();
    let mut answers = answers.iter();
    let t = Instant::now();
    loop {
        if let (_, Some(c)) = sup.dialogs().wait(me, Duration::from_millis(200)) {
            let DialogBody::AccountAccess(d) = &c.body else {
                panic!("not the question about an account: {:?}", c.body);
            };
            assert_eq!(c.package, package);
            assert_eq!(
                (d.account.as_str(), d.app.as_str()),
                ("noa", "Accounts owner")
            );
            let answer = answers.next().expect("one question too many");
            sup.dialogs().shown(me, c.id).unwrap();
            sup.dialogs().finish(me, c.id, *answer).unwrap();
        }
        let all = read();
        if count(&all) > before {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(240),
            "{prefix}no {last:?} within 240 s; said {:#?}; log {}",
            said(&all, &prefix),
            log.display()
        );
    }
    let all = read();
    let got = said(&all, &prefix);
    eprintln!("{prefix}{got:#?}");
    let failed: Vec<_> = got.iter().filter(|s| s.starts_with("FAILED")).collect();
    assert!(failed.is_empty(), "{prefix}{failed:#?}");
    assert_eq!(answers.next(), None, "a question that was not asked");
}

#[test]
fn accounts_of_an_app_are_its_own_and_its_sisters() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system = system_root();
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return;
    };
    let sm_cfg = match std::env::var_os("ANDRUNA_SERVICEMANAGER") {
        Some(_) => ServiceManagerConfig::locate(app.parent().unwrap()),
        None => ServiceManagerConfig::in_system_root(
            std::env::var_os("ANDRUNA_ELF")
                .map(PathBuf::from)
                .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
            &system,
        ),
    };
    let Some(sm_cfg) = sm_cfg.filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return;
    };
    // Inside the build tree, never outside the repository.
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-accounts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    eprintln!("log: {}", root.join("sysd.log").display());
    let layout = Layout::new(root.clone());
    let Some(config) = common::host_config(&root, &art, true) else {
        return;
    };
    common::stage_graphics(&system, &config.exe);

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.accounts.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    assert!(binder.servicemanager_ready());
    let _inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
        InputServices::start(
            &binder,
            &cfg,
            &root.join("inputd-root"),
            &InputSetup::current(),
        )
        .expect("andruna_inputd starts")
    });
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
    let activity = Arc::new(Activity::new(Duration::from_secs(3600)));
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
    supervisor.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));

    let ctx = Context {
        layout: layout.clone(),
        activity,
        supervisor: supervisor.clone(),
        store: store.clone(),
        started: Instant::now(),
        test_dialogs: false,
        test_automation: false,
        installs: Default::default(),
    };

    let apks = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\accounts-app");
    for (apk, package) in [
        ("owner.apk", OWNER),
        ("stranger.apk", STRANGER),
        ("sister.apk", SISTER),
    ] {
        let report = store.install(&[apks.join(apk)]).expect("install");
        assert_eq!(report.record.package, package);
    }

    let log = root.join("sysd.log");
    run(&supervisor, &log, OWNER, "done", &[]);
    run(&supervisor, &log, SISTER, "done", &[]);
    run(
        &supervisor,
        &log,
        STRANGER,
        "done",
        &[choice::ALLOW, choice::DENY],
    );
    // No password and no token in the log or in the file.
    let kept = std::fs::read(root.join(r"system\app-accounts.dat")).expect("the accounts file");
    for secret in ["read token", "login2"] {
        assert!(
            !kept.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "{secret:?} is in the file as it is"
        );
    }
    let own = std::fs::read_to_string(&log).unwrap();
    for line in own.lines().filter(|l| l.contains(" token ")) {
        assert!(
            line.contains("accounts-") && line.contains(": ok "),
            "a token in the log: {line}"
        );
    }

    // A new process of the owner finds them.
    if let Some(pid) = supervisor.host_pid(OWNER) {
        supervisor.stop(OWNER).expect("stop");
        assert!(
            supervisor
                .wait_exit(OWNER, pid, Duration::from_secs(15))
                .is_some()
        );
    }
    run(&supervisor, &log, OWNER, "later done", &[]);

    // Uninstalled: the stranger, whose type it is now, gets none of them.
    assert_eq!(
        andruna_sysd::pkg::uninstall(&ctx, OWNER, true),
        andruna_ipc::Response::Uninstalled
    );
    assert_eq!(supervisor.accounts().listed().len(), 0);
    run(&supervisor, &log, STRANGER, "later done", &[]);

    drop(ctx);
    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
    let _ = std::fs::remove_dir_all(&root);
}
