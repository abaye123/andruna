//! microG on by default (ADR 0182), with the real pinned microG: the files
//! `cargo xtask fetch-microg` puts in `out/microg` are installed into a
//! fresh root the way sysd installs them at its start, and with no Google
//! account and no tier file the supervisor sees both packages, announces
//! them to the system server, and a sign-in finds microG. Then the user
//! turns Google services off and on through the management app's request:
//! the packages hide and show, and a sign-in still finds microG while
//! they are hidden.
//!
//! The control lines go to a pipe this test reads in place of a running
//! system server (the production `SystemServer` and the supervisor's own
//! announcement); no app host is started, so the sign-in screen cannot
//! open and the sign-in ends as failed for that reason, not as
//! unavailable.
//!
//! Skipped without `out/microg` unless `ANDRUNA_REQUIRE_MICROG=1`.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use andruna_ipc::proto::google::tier;
use andruna_ipc::proto::{GoogleAccountState, SignInOutcome, SignInState};
use andruna_ipc::{ErrorCode, Request, Response};
use andruna_pkg::testkit::apk::ApkSpec;
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};
use andruna_sysd::apps::HostConfig;
use andruna_sysd::apps::store::{DatabaseStore, PackageStore, RecordStore};
use andruna_sysd::framework::SystemServer;
use andruna_sysd::microg::{self, GMS, Outcome, VENDING};
use andruna_sysd::{Activity, Context, Layout, Supervisor};

mod common;

/// sysd without an app host.
fn context(layout: &Layout, store: &Arc<andruna_pkg::store::Store>, root: &Path) -> Context {
    let activity = Arc::new(Activity::new(Duration::from_secs(3600)));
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
    Context {
        layout: layout.clone(),
        activity,
        supervisor,
        store: store.clone(),
        started: Instant::now(),
        test_dialogs: false,
        test_automation: false,
        installs: Default::default(),
    }
}

/// `out/microg` of this checkout, holding the pinned files.
fn bundled() -> Option<PathBuf> {
    let out = common::repo().join("out");
    let pin = microg::pin();
    let complete = pin
        .packages
        .iter()
        .all(|p| out.join(microg::BUNDLED_DIR).join(&p.file).is_file());
    if complete {
        return Some(out);
    }
    if std::env::var_os("ANDRUNA_REQUIRE_MICROG").is_some() {
        panic!("out/microg is missing; run `cargo xtask fetch-microg`");
    }
    eprintln!("skipped: out/microg is missing (cargo xtask fetch-microg)");
    None
}

struct Root(PathBuf, Arc<andruna_pkg::store::Store>);

impl Drop for Root {
    fn drop(&mut self) {
        for r in self.1.list() {
            let _ = self.1.uninstall(&r.package, false);
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn state(r: Response) -> GoogleAccountState {
    match r {
        Response::GoogleAccount(s) => s,
        r => panic!("{r:?}"),
    }
}

/// Lines the "system server" reads, until one starts with `prefix`.
fn read_until(lines: &mpsc::Receiver<String>, prefix: &str) -> Vec<String> {
    let until = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        match lines.recv_timeout(left) {
            Ok(l) => {
                let done = l.starts_with(prefix);
                seen.push(l);
                if done {
                    return seen;
                }
            }
            Err(_) => break,
        }
    }
    panic!("no line starting with {prefix:?} in {seen:?}");
}

/// Waits until the sign-in that `begin` answered has ended.
fn ended(ctx: &Context, begin: GoogleAccountState) -> GoogleAccountState {
    let mut s = begin;
    let until = Instant::now() + Duration::from_secs(60);
    while s.sign_in == SignInState::Running && Instant::now() < until {
        s = state(ctx.handle(Request::WaitGoogleAccount {
            after: s.seq,
            timeout_ms: 5_000,
        }));
    }
    s
}

#[test]
fn microg_is_on_without_an_account_and_a_sign_in_finds_it() {
    let Some(out) = bundled() else {
        return;
    };
    Layout::forbid_current_user();
    let root = andruna_sysd::appcontainer::ledger::test_data_dir("microg-default");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let layout = Layout::new(root.join("data"));
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
    let _root = Root(root.clone(), store.clone());

    // SAFETY: set before the test starts a thread.
    unsafe { std::env::set_var(microg::DIR_ENV, out.join(microg::BUNDLED_DIR)) };

    // Google's own services, or another build, that the user installed
    // before: sysd's start leaves it alone.
    let mut other = ApkSpec::new(GMS);
    other.version_code = 9;
    let theirs = root.join("theirs.apk");
    let key = TestKey::generate(KeyKind::P256, "Someone else");
    fs::write(&theirs, other.build(&SignConfig::new(key))).unwrap();
    store.install(&[theirs]).unwrap();

    // sysd's start: the pinned files, from the install folder's microg\.
    assert!(microg::install_at_start(&store, &out, &|_| false));
    let pin = microg::pin();
    assert!(!store.get(GMS).unwrap().system);
    let ctx = context(&layout, &store, &root);
    let r = ctx.handle(Request::UninstallPackage {
        package: GMS.into(),
        keep_data: false,
    });
    assert!(matches!(r, Response::Uninstalled), "{r:?}");
    // Removed: microG takes its place without a restart.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !store.get(GMS).is_some_and(|r| r.system) {
        assert!(Instant::now() < deadline, "microG did not follow");
        std::thread::sleep(Duration::from_millis(50));
    }
    for p in &pin.packages {
        let r = store.get(&p.name).expect("installed");
        assert!(r.system, "{} is a system package", p.name);
        assert_eq!(r.version_code, p.version_code);
        assert_eq!(r.signing.signers, [pin.signer.as_str()]);
    }
    let again = microg::install_bundled(&store, &out.join(microg::BUNDLED_DIR), &pin, &|_| false);
    assert!(
        again
            .iter()
            .all(|(_, o)| matches!(o, Outcome::Current { .. })),
        "{again:?}"
    );

    // No account and no tier file: a fresh install, or an upgrade.
    let tier_file = layout.root.join("system").join("google-tier.txt");
    assert!(!tier_file.exists());
    let supervisor = ctx.supervisor.clone();
    let s = state(ctx.handle(Request::GetGoogleAccount));
    assert_eq!(s.tier, tier::MICROG);
    assert!(s.email.is_empty());

    // Visible to the supervisor: the system server learns both at its
    // start.
    assert!(supervisor.sees(GMS));
    assert!(supervisor.sees(VENDING));
    let names = supervisor.package_names();
    assert!(names.iter().any(|n| n == GMS), "{names:?}");
    assert!(names.iter().any(|n| n == VENDING), "{names:?}");

    // What the system server reads when it learns them: uid, permissions
    // and microG's certificate (ADR 0179 presents Google's for it).
    let (r, w) = std::io::pipe().unwrap();
    let server = SystemServer::new(
        fs::File::from(std::os::windows::io::OwnedHandle::from(w)),
        Arc::new(|_: &str, _: &[(String, u64)]| {}),
    )
    .unwrap();
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(r).lines().map_while(Result::ok) {
            if tx.send(l).is_err() {
                return;
            }
        }
    });
    for p in [GMS, VENDING] {
        assert!(supervisor.announce_new_package(&server, p).unwrap());
        let seen = read_until(&lines, &format!("package-signers {p} "));
        let uid = store.get(p).unwrap().uid;
        assert!(
            seen.iter()
                .any(|l| l.starts_with(&format!("package {p} {uid} "))),
            "{seen:?}"
        );
        assert!(seen.last().unwrap().contains(&pin.signer), "{seen:?}");
    }

    // A sign-in finds microG: no "microG is not installed". Without an
    // app host its screen cannot start here, so it fails for that reason.
    let begin = state(ctx.handle(Request::BeginGoogleSignIn));
    assert_ne!(
        begin.outcome,
        SignInOutcome::Unavailable,
        "{}",
        begin.message
    );
    let s = ended(&ctx, begin);
    assert_eq!(s.outcome, SignInOutcome::Failed, "{}", s.message);
    assert!(
        s.message
            .starts_with("microG's sign-in screen did not start"),
        "{}",
        s.message
    );
    assert_eq!(s.tier, tier::MICROG);

    // The user turns Google services off: hidden at once, and kept.
    let s = state(ctx.handle(Request::SetGoogleTier { tier: tier::NONE }));
    assert_eq!(s.tier, tier::NONE);
    assert!(tier_file.exists());
    // Part of Andruna, hidden or not: not uninstalled.
    for p in [GMS, VENDING] {
        match ctx.handle(Request::UninstallPackage {
            package: p.into(),
            keep_data: false,
        }) {
            Response::Error { code, .. } => assert_eq!(code, ErrorCode::SystemPackage),
            other => panic!("{other:?}"),
        }
        assert!(store.get(p).is_some());
    }
    assert!(!supervisor.sees(GMS));
    assert!(!supervisor.sees(VENDING));
    assert!(supervisor.package_names().is_empty());
    assert!(!supervisor.announce_new_package(&server, GMS).unwrap());
    // A sign-in still finds microG, hidden as it is: signing in turns it
    // on. Its screen cannot start here, so it ends and microG hides again.
    let begin = state(ctx.handle(Request::BeginGoogleSignIn));
    assert_ne!(
        begin.outcome,
        SignInOutcome::Unavailable,
        "{}",
        begin.message
    );
    let s = ended(&ctx, begin);
    assert_eq!(s.outcome, SignInOutcome::Failed, "{}", s.message);
    assert_eq!(s.tier, tier::NONE);
    assert!(!supervisor.sees(GMS));

    // On again: visible at once.
    let s = state(ctx.handle(Request::SetGoogleTier { tier: tier::MICROG }));
    assert_eq!(s.tier, tier::MICROG);
    assert!(supervisor.sees(GMS));
    assert!(supervisor.sees(VENDING));
    // A sysd started later keeps the choice.
    let view = DatabaseStore::new(store.clone(), RecordStore::new(layout.clone()));
    assert_eq!(view.names().len(), 2);
    assert!(Path::new(&tier_file).exists());
}
