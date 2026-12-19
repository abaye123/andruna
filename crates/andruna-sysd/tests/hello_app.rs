//! Windows Hello for apps, end to end (ADR 0169): `tests/hello-app` in an
//! app process, the framework's BiometricPrompt, KeyguardManager and
//! AndroidKeyStore, the system server's `auth`, `trust`, `window`,
//! gatekeeper and keystore services, sysd's Windows Hello service and
//! keystore.
//!
//! Without a person (`MainActivity`): the keyguard is secure as Windows
//! Hello says; keys for every use (a Cipher, a Signature, a Mac) and a key
//! with a 30 s timeout and AUTH_DEVICE_CREDENTIAL are made; each is refused
//! before a verification; a BiometricPrompt with a CryptoObject shows
//! Windows Hello's dialog over the app's window, and the app cancels it
//! (`ERROR_CANCELED`). On a PC without a Windows Hello PIN the keys are
//! refused instead.
//!
//! With `ANDRUNA_HELLO_HUMAN=1` and a person at the PC (`PersonActivity`):
//! three prompts the person verifies, each unlocking its CryptoObject; the
//! timed key works after them; `createConfirmDeviceCredentialIntent`
//! returns RESULT_OK after the person verifies once more.
//!
//! The keys use the software provider (`ANDRUNA_KEYSTORE=software`). Needs
//! what crates/andruna-sysd/tests/headless.rs needs; skipped without it
//! unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::broker::hello;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::hello::{Verifier, WindowsVerifier};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::passkey::AssetLinks;
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.hello";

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

/// The "hello: " reports of the app in sysd's log (its app output).
fn reports(log: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let pkg = format!("package={PACKAGE} ");
    text.lines()
        .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
        .filter_map(|l| {
            let i = l.find("): hello: ")? + "): hello: ".len();
            let v = &l[i..];
            Some(v.strip_suffix('"').unwrap_or(v).to_string())
        })
        .collect()
}

/// sysd's `hello_verification` outcomes for the app, in order.
fn outcomes(log: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let pkg = format!("package={PACKAGE}");
    text.lines()
        .filter(|l| l.contains("event=hello_verification") && l.contains(&pkg))
        .filter_map(|l| {
            let i = l.find("outcome=")? + "outcome=".len();
            Some(l[i..].split_whitespace().next()?.to_string())
        })
        .collect()
}

/// Starts `activity` and waits until it reports "done"; its reports of
/// this run.
fn run(supervisor: &Arc<Supervisor>, log: &Path, activity: &str, limit: Duration) -> Vec<String> {
    let before = reports(log).len();
    if supervisor.host_pid(PACKAGE).is_some() {
        supervisor.stop(PACKAGE).unwrap();
        let t = Instant::now();
        while supervisor.host_pid(PACKAGE).is_some() {
            assert!(t.elapsed() < Duration::from_secs(10), "did not stop");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    supervisor.start_activity(PACKAGE, activity).unwrap();
    let end = Instant::now() + limit;
    loop {
        let r: Vec<String> = reports(log).into_iter().skip(before).collect();
        if let Some(f) = r.iter().find(|l| l.starts_with("failed")) {
            panic!("{activity}: {f} (reports: {r:?})");
        }
        if r.iter().any(|l| l == "done") {
            return r;
        }
        assert!(Instant::now() < end, "{activity} did not finish: {r:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The test relying party's asset links, as its site would serve them;
/// any other relying party cannot be read. No site is ever asked.
struct TestLinks {
    body: String,
}

impl AssetLinks for TestLinks {
    fn fetch(&self, rp_id: &str) -> Result<String, String> {
        if rp_id == "passkeys.andruna.test" {
            Ok(self.body.clone())
        } else {
            Err("not the test relying party".into())
        }
    }
}

/// Asset links naming `package` signed by `signer` (lowercase hex).
fn links_for(package: &str, signer: &str) -> String {
    let fp: Vec<String> = signer
        .as_bytes()
        .chunks(2)
        .map(|c| String::from_utf8_lossy(c).to_ascii_uppercase())
        .collect();
    format!(
        r#"[{{"relation":["delegate_permission/common.get_login_creds"],"target":{{"namespace":"android_app","package_name":"{package}","sha256_cert_fingerprints":["{}"]}}}}]"#,
        fp.join(":")
    )
}

fn has(r: &[String], want: &str) {
    assert!(
        r.iter()
            .any(|l| l == want || l.starts_with(&format!("{want} "))),
        "{want:?} missing in {r:?}"
    );
}

#[test]
fn apps_use_windows_hello_for_prompts_keys_and_the_keyguard() {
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
    // SAFETY: set before any other thread of this test reads the
    // environment (the supervisor is not made yet).
    unsafe { std::env::set_var("ANDRUNA_KEYSTORE", "software") };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-hello-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    let log = root.join("sysd.log");
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    let Some(config) = common::host_config(&root, &art, true) else {
        return;
    };
    common::stage_graphics(&system, &config.exe);

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.hello.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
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
    let supervisor = Arc::new(
        Supervisor::with(
            config,
            layout.clone(),
            Box::new(DatabaseStore::new(
                store.clone(),
                RecordStore::new(layout.clone()),
            )),
            Arc::new(Activity::new(Duration::from_secs(3600))),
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
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\hello-app\hello.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);

    // What Windows says on this PC decides what the app must see.
    let available = WindowsVerifier.availability() == hello::AVAILABLE;
    eprintln!("Windows Hello available: {available}");

    let r = run(
        &supervisor,
        &log,
        "org.andruna.hello.MainActivity",
        Duration::from_secs(180),
    );
    println!("hello app: {r:?}");
    has(
        &r,
        &format!("keyguard secure={available} keyguardSecure={available}"),
    );
    if !available {
        has(&r, "no credential, generation refused");
        eprintln!("no Windows Hello PIN on this PC: prompts not checked");
    } else {
        has(&r, "can strong_or_credential=0");
        has(&r, "keys made");
        has(&r, "timed refused UserNotAuthenticatedException");
        has(&r, "cipher before prompt refused");
        has(&r, "signature before prompt refused");
        has(&r, "mac before prompt refused");
        has(&r, "prompt shown");
        // BiometricPrompt.BIOMETRIC_ERROR_CANCELED, after sysd showed
        // Windows Hello's dialog over the app's window and the app's
        // cancel closed it (not an app without a window).
        has(&r, "prompt canceled by app 5");
        let o = outcomes(&log);
        assert_eq!(
            o.last().map(String::as_str),
            Some(hello::CANCELED.to_string().as_str()),
            "sysd's outcomes: {o:?}"
        );
    }

    if available && std::env::var("ANDRUNA_HELLO_HUMAN").as_deref() == Ok("1") {
        eprintln!("verify each Windows Hello dialog (four of them)");
        let p = run(
            &supervisor,
            &log,
            "org.andruna.hello.PersonActivity",
            Duration::from_secs(600),
        );
        println!("hello app, person: {p:?}");
        has(&p, "cipher ok");
        has(&p, "signature ok verified=true");
        has(&p, "mac ok 32");
        has(&p, "timed ok");
        has(&p, "confirm intent true");
        // Activity.RESULT_OK.
        has(&p, "confirm result -1");
    } else {
        eprintln!("prompts for a person skipped: set ANDRUNA_HELLO_HUMAN=1 at the PC");
    }

    // Passkeys (ADR 0177): the test relying party's asset links name this
    // app; no site is asked (any other relying party is unreadable).
    let signers = supervisor.signers(PACKAGE);
    assert!(!signers.is_empty(), "the test app is signed");
    supervisor.passkeys().set_links(Arc::new(TestLinks {
        body: links_for(PACKAGE, &signers[0]),
    }));
    let webauthn = andruna_sysd::passkey::api_version();
    eprintln!(
        "WebAuthn API version {webauthn}, platform authenticator {}",
        andruna_sysd::passkey::platform_available()
    );
    let k = run(
        &supervisor,
        &log,
        "org.andruna.hello.PasskeyActivity",
        Duration::from_secs(180),
    );
    println!("hello app, passkeys: {k:?}");
    has(&k, "passkey service true");
    has(
        &k,
        "create unlinked error androidx.credentials.TYPE_CREATE_PUBLIC_KEY_CREDENTIAL_DOM_EXCEPTION/androidx.credentials.TYPE_SECURITY_ERROR",
    );
    has(&k, "create linked asked");
    // Windows' dialog showed over the app's window and the app canceled:
    // it is answered whether or not Windows closes the dialog.
    has(
        &k,
        "create linked error androidx.credentials.TYPE_CREATE_PUBLIC_KEY_CREDENTIAL_DOM_EXCEPTION/androidx.credentials.TYPE_ABORT_ERROR",
    );

    if std::env::var("ANDRUNA_HELLO_HUMAN").as_deref() == Ok("1") && webauthn > 0 {
        eprintln!("make the passkey, then sign in with it, in Windows' dialogs");
        let p = run(
            &supervisor,
            &log,
            "org.andruna.hello.PersonPasskeyActivity",
            Duration::from_secs(600),
        );
        println!("hello app, passkeys with a person: {p:?}");
        has(
            &p,
            &format!(
                "created {} alg -7 attachment platform origin true package {PACKAGE}",
                "passkeys.andruna.test"
            ),
        );
        has(&p, "signed in same id true signature true");
    }

    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
}
