//! Credential provider services through the real guest (ADR 0282).
//! org.andruna.credentials.provider (tests/credentials-app) is one: the test
//! gives it the permission that only microG gets outside of tests. An
//! impostor has the same service without that permission. The client asks for
//! credentials in every way there is, and says what it gets; another app
//! asks at the same time and gets its own. No network, no account and no
//! dialog of Windows: the passkey is refused before those.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, choice};
use andruna_sysd::apps::store::{
    DatabaseStore, InstalledPackage, PackageStore, Presentation, RecordStore, RuntimeInfo,
    RuntimeState,
};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor, microg};

mod common;

const PROVIDER: &str = "org.andruna.credentials.provider";
const IMPOSTOR: &str = "org.andruna.credentials.impostor";
const CLIENT: &str = "org.andruna.credentials.client";
const OTHER: &str = "org.andruna.credentials.other";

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

/// The installed packages; the provider holds the permission of one.
struct Granting(DatabaseStore);

fn granting(p: io::Result<Option<InstalledPackage>>) -> io::Result<Option<InstalledPackage>> {
    Ok(p?.map(|mut p| {
        if p.name == PROVIDER {
            p.permissions
                .push("android.permission.PROVIDE_DEFAULT_ENABLED_CREDENTIAL_SERVICE".into());
        }
        p
    }))
}

impl PackageStore for Granting {
    fn get(&self, package: &str) -> io::Result<Option<InstalledPackage>> {
        granting(self.0.get(package))
    }
    fn get_installed(&self, package: &str) -> io::Result<Option<InstalledPackage>> {
        granting(self.0.get_installed(package))
    }
    fn processes(&self, package: &str) -> io::Result<Arc<andruna_pkg::process::Processes>> {
        self.0.processes(package)
    }
    fn wait_settled(&self, package: &str) {
        self.0.wait_settled(package);
    }
    fn is_changing(&self, package: &str) -> bool {
        self.0.is_changing(package)
    }
    fn microg(&self) -> Option<Arc<microg::Visibility>> {
        self.0.microg()
    }
    fn names(&self) -> Vec<String> {
        self.0.names()
    }
    fn presentation(&self, pkg: &InstalledPackage) -> Presentation {
        self.0.presentation(pkg)
    }
    fn runtime(&self, package: &str) -> Option<RuntimeInfo> {
        self.0.runtime(package)
    }
    fn signers(&self, package: &str) -> Vec<String> {
        self.0.signers(package)
    }
    fn update_runtime(
        &self,
        package: &str,
        f: &mut dyn FnMut(&mut RuntimeState) -> bool,
    ) -> io::Result<()> {
        self.0.update_runtime(package, f)
    }
}

/// What each question offers, and the answer to it.
const CHOICES: [(&[(&str, &str)], u16); 4] = [
    (&THREE, 2),
    (&THREE, choice::DISMISSED),
    (&WITH_PASSKEY, 1),
    (&WITH_PASSKEY, 2),
];
const THREE: [(&str, &str); 3] = [
    ("account 0", PROVIDER),
    ("account 1", PROVIDER),
    ("account 2", PROVIDER),
];
const WITH_PASSKEY: [(&str, &str); 2] = [("account 0", PROVIDER), ("", "")];

struct Run {
    sup: Arc<Supervisor>,
    log: PathBuf,
}

impl Run {
    /// What was logged with `tag` ("W/<tag>(<pid>): <text>").
    fn lines(&self, tag: &str) -> Vec<String> {
        let tag = format!("/{tag}(");
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("event=app_output"))
            .filter_map(|l| {
                let text = l.split_once(&tag)?.1.split_once("): ")?.1;
                Some(text.trim_end_matches('"').to_string())
            })
            .collect()
    }

    fn said(&self, package: &str) -> Vec<String> {
        self.lines("credentials-client")
            .iter()
            .filter_map(|l| Some(l.strip_prefix(package)?.strip_prefix(' ')?.to_string()))
            .collect()
    }

    /// How often the provider said `what`.
    fn provider(&self, what: &str) -> usize {
        self.lines("credentials-provider")
            .iter()
            .filter(|l| *l == what)
            .count()
    }

    /// Waits until `package` said `last`; `answer` gets the app and the
    /// labels and packages of each question.
    fn until(
        &self,
        package: &str,
        last: &str,
        mut answer: impl FnMut(&str, &[(&str, &str)]) -> u16,
    ) {
        let me = std::process::id();
        let t = Instant::now();
        while !self.said(package).iter().any(|l| l == last) {
            if let (_, Some(c)) = self.sup.dialogs().wait(me, Duration::from_millis(200)) {
                if let DialogBody::Crash(_) = &c.body {
                    // The provider that ends its own process.
                    assert_eq!(c.package, PROVIDER);
                    self.sup.dialogs().shown(me, c.id).unwrap();
                    let closed = choice::CRASH_CLOSE;
                    self.sup.dialogs().finish(me, c.id, closed).unwrap();
                    continue;
                }
                let DialogBody::Chooser(d) = &c.body else {
                    panic!("not the chooser: {:?}", c.body);
                };
                assert!(!d.offer_always, "an answer is not kept");
                assert!(!d.title.is_empty());
                let labels: Vec<(&str, &str)> = d
                    .targets
                    .iter()
                    .map(|t| (t.label.as_str(), t.package.as_str()))
                    .collect();
                let n = answer(&c.package, &labels);
                self.sup.dialogs().shown(me, c.id).unwrap();
                self.sup.dialogs().finish(me, c.id, n).unwrap();
            }
            assert!(
                t.elapsed() < Duration::from_secs(400),
                "{package}: no {last:?}; said {:#?}; log {}",
                self.said(package),
                self.log.display()
            );
        }
    }
}

#[test]
fn apps_get_the_credentials_of_a_provider_the_user_chose() {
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
        .join(format!("andruna-sysd-credentials-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.credentials.{}",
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
    let supervisor = Arc::new(
        Supervisor::with(
            config,
            layout.clone(),
            Box::new(Granting(DatabaseStore::new(
                store.clone(),
                RecordStore::new(layout.clone()),
            ))),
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

    let apks = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\credentials-app");
    for (apk, package) in [
        ("impostor.apk", IMPOSTOR),
        ("provider.apk", PROVIDER),
        ("client.apk", CLIENT),
        ("other.apk", OTHER),
    ] {
        let report = store.install(&[apks.join(apk)]).expect("install");
        assert_eq!(report.record.package, package);
    }
    let run = Run {
        sup: supervisor.clone(),
        log: root.join("sysd.log"),
    };

    run.sup.start(CLIENT).expect("start");
    let mut choices = CHOICES.iter();
    run.until(CLIENT, "done", |package, labels| {
        assert_eq!(package, CLIENT);
        let (want, answer) = choices.next().expect("one question too many");
        assert_eq!(labels, *want);
        *answer
    });
    assert_eq!(choices.next(), None, "a question that was not asked");
    let said = run.said(CLIENT);
    let want: Vec<String> = [
        "one: token n1 0",
        "again: token n2 0",
        "no entry: android.credentials.GetCredentialException.TYPE_NO_CREDENTIAL",
        "unknown type: android.credentials.GetCredentialException.TYPE_NO_CREDENTIAL",
        "begin fails: android.credentials.GetCredentialException.TYPE_NO_CREDENTIAL",
        "begin dies: android.credentials.GetCredentialException.TYPE_NO_CREDENTIAL",
        "after its death: token n7 0",
        "screen canceled: android.credentials.GetCredentialException.TYPE_USER_CANCELED",
        "screen fails: org.andruna.example.TYPE_SCREEN",
        "screen says nothing: android.credentials.GetCredentialException.TYPE_NO_CREDENTIAL",
        "several, second: token n11 1",
        "several, closed: android.credentials.GetCredentialException.TYPE_USER_CANCELED",
        "with a passkey, entry: token n13 0",
        "with a passkey, passkey: androidx.credentials.TYPE_GET_PUBLIC_KEY_CREDENTIAL_DOM_EXCEPTION/androidx.credentials.TYPE_SECURITY_ERROR",
        "with a passkey, no entry: androidx.credentials.TYPE_GET_PUBLIC_KEY_CREDENTIAL_DOM_EXCEPTION/androidx.credentials.TYPE_SECURITY_ERROR",
        "canceled by the app: none",
        "canceled at once: none",
        "after that: token n22 0",
        "begin never: android.credentials.GetCredentialException.TYPE_NO_CREDENTIAL",
        "after that: token n24 0",
        "the app's own screen: open",
        "the other request: none",
        "two at once: token n17 0, token n18 0",
        "prepared: android.credentials.GetCredentialException.TYPE_UNKNOWN",
        "prepared, unknown type: a response",
        "screen dies: android.credentials.GetCredentialException.TYPE_USER_CANCELED",
        "not visible: android.credentials.GetCredentialException.TYPE_INTERRUPTED",
        "done",
    ]
    .map(String::from)
    .into();
    assert_eq!(said, want, "log {}", run.log.display());
    // The screens the app canceled were open, and closed.
    assert_eq!(run.provider("screen wait"), 4);

    // A screen that finishes while the provider is asked: the provider's
    // does not open on what is still there of it.
    let opened = run.provider("screen ok");
    run.sup
        .start_activity(OTHER, "org.andruna.credentials.client.LeavingActivity")
        .expect("start");
    run.until(OTHER, "done", |_, l| panic!("a question: {l:?}"));
    assert_eq!(
        run.said(OTHER),
        [
            "before: token l1 0",
            "leaving: android.credentials.GetCredentialException.TYPE_INTERRUPTED",
            "done",
        ]
    );
    assert_eq!(run.provider("screen ok"), opened + 1);

    // Two apps at once: each gets what the provider made for it.
    for package in [CLIENT, OTHER] {
        run.sup
            .start_activity(package, "org.andruna.credentials.client.TogetherActivity")
            .expect("start");
    }
    for package in [CLIENT, OTHER] {
        run.until(package, "together", |_, l| panic!("a question: {l:?}"));
    }

    // The app goes while the provider's screen is open: that closes too.
    let gone = run.provider("screen gone");
    run.sup
        .start_activity(OTHER, "org.andruna.credentials.client.GoneActivity")
        .expect("start");
    run.until(OTHER, "goes", |_, l| panic!("a question: {l:?}"));
    let t = Instant::now();
    while run.provider("screen gone") == gone {
        assert!(t.elapsed() < Duration::from_secs(30), "the screen stays");
        std::thread::sleep(Duration::from_millis(100));
    }

    // Only the service that demands the permission, of the app that holds
    // the provider's, was asked; and nothing failed.
    let text = std::fs::read_to_string(&run.log).unwrap();
    assert!(text.contains(&format!("{PROVIDER} provider asked by {OTHER}")));
    assert!(!text.contains(&format!("{IMPOSTOR} provider asked")));
    assert!(!text.contains(" open asked by"));
    let failed: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("credentials-") && l.contains("FAILED"))
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");

    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
    let _ = std::fs::remove_dir_all(&root);
}
