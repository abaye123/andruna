//! Installs apps ask for (ADR 0211): splits added to, replaced in and
//! removed from an installed app, and several apps in one install, all or
//! nothing, also when the process ends in the middle.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use andruna_pkg::Code;
use andruna_pkg::db::PackageRecord;
use andruna_pkg::desktop::{Desktop, JumpLists};
use andruna_pkg::hooks::{InstallHooks, InstalledPackage, NoHooks};
use andruna_pkg::store::{InstallPart, Store, StoreConfig};
use andruna_pkg::testkit::apk::ApkSpec;
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};

const APP: &str = "org.example.app";

fn key(n: usize) -> &'static TestKey {
    static K: OnceLock<[TestKey; 2]> = OnceLock::new();
    &K.get_or_init(|| ["One", "Two"].map(|n| TestKey::generate(KeyKind::P256, n)))[n]
}

struct Env {
    dir: PathBuf,
    store: Store,
}

fn open(dir: &Path, hooks: Arc<dyn InstallHooks>) -> Store {
    let mut cfg = StoreConfig::new(dir.join("root"));
    cfg.desktop = Some(Desktop {
        shortcuts_dir: dir.join("Programs"),
        desktop_dir: None,
        uninstall_root: None,
        launch_exe: PathBuf::from(r"C:\Program Files\Andruna\andruna-launch.exe"),
        jump_lists: JumpLists::Links,
    });
    cfg.hooks = hooks;
    cfg.abis = vec!["x86_64".into(), "arm64-v8a".into()];
    cfg.held_files_wait = Duration::from_secs(1);
    Store::open(cfg).unwrap()
}

impl Env {
    fn new(name: &str, hooks: Arc<dyn InstallHooks>) -> Self {
        let dir =
            std::env::temp_dir().join(format!("andruna-pkg-parts-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            store: open(&dir, hooks),
            dir,
        }
    }

    fn apk(&self, name: &str, spec: &ApkSpec, k: usize) -> PathBuf {
        let p = self.dir.join(name);
        std::fs::write(&p, spec.build(&SignConfig::new(key(k).clone()))).unwrap();
        p
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn partial(&self, paths: &[PathBuf], remove: &[&str]) -> InstallPart {
        InstallPart {
            paths: paths.to_vec(),
            package: Some(APP.into()),
            inherit: true,
            remove: remove.iter().map(|s| s.to_string()).collect(),
            delete_data_of: None,
        }
    }

    fn install(&self, parts: &[InstallPart]) -> andruna_pkg::Result<Vec<String>> {
        self.store
            .install_parts(parts, &|_| false, Some("org.example.store"))
            .map(|r| r.into_iter().map(|r| r.record.package).collect())
    }

    fn splits(&self) -> Vec<String> {
        self.store.get(APP).unwrap().splits
    }

    /// Every file of the installed packages and what is in it.
    fn installed(&self) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for r in self.store.list() {
            let dir = self.store.app_dir(&r.package);
            for f in files(&dir) {
                let bytes = std::fs::read(dir.join(&f)).unwrap();
                out.push((format!("{}/{}", r.package, f.display()), bytes));
            }
        }
        out
    }

    /// What is next to the packages' directories.
    fn leftovers(&self) -> Vec<String> {
        let names = |d: PathBuf| {
            std::fs::read_dir(d)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with('.'))
                .collect::<Vec<_>>()
        };
        let mut v = names(self.store.app_root());
        v.extend(names(self.dir.join("root").join("data")));
        v
    }

    fn shortcuts(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.dir.join("Programs"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn files(dir: &Path) -> Vec<PathBuf> {
    andruna_pkg::tree::files(dir).unwrap()
}

fn app() -> ApkSpec {
    let mut a = ApkSpec::new(APP);
    a.version_code = 5;
    a
}

#[test]
fn a_partial_install_adds_replaces_and_removes_splits() {
    let env = Env::new("partial", Arc::new(NoHooks));
    let base = app();
    let (a, b) = (ApkSpec::split_of(&base, "a"), ApkSpec::split_of(&base, "b"));
    let base_apk = env.apk("base.apk", &base, 0);
    env.store
        .install(&[base_apk.clone(), env.apk("a.apk", &a, 0)])
        .unwrap();
    let installed_base = std::fs::read(env.store.app_dir(APP).join("base.apk")).unwrap();
    let record = env.store.get(APP).unwrap();

    // One is added; the base and the other stay as they were.
    let add = env.partial(&[env.apk("b.apk", &b, 0)], &[]);
    let seen = env.store.inspect_part(&add, "en").unwrap();
    assert_eq!(seen.set.all().count(), 3);
    env.install(std::slice::from_ref(&add)).unwrap();
    assert_eq!(env.splits(), ["a", "b"]);
    let app_dir = env.store.app_dir(APP);
    assert_eq!(
        std::fs::read(app_dir.join("base.apk")).unwrap(),
        installed_base
    );
    let now = env.store.get(APP).unwrap();
    assert_eq!((now.uid, now.version_code), (record.uid, 5));
    assert_eq!(now.installer.as_deref(), Some("org.example.store"));

    // One is replaced and one removed at once.
    let mut a2 = a.clone();
    a2.native_abis = vec!["x86_64".into()];
    let a2_apk = env.apk("a2.apk", &a2, 0);
    env.install(&[env.partial(std::slice::from_ref(&a2_apk), &["b"])])
        .unwrap();
    assert_eq!(env.splits(), ["a"]);
    assert_eq!(
        std::fs::read(app_dir.join("split_a.apk")).unwrap(),
        std::fs::read(&a2_apk).unwrap()
    );
    assert!(!app_dir.join("split_b.apk").exists());

    // Which app it is for need not be said when a file says it.
    let mut unnamed = env.partial(&[env.path("b.apk")], &[]);
    unnamed.package = None;
    env.install(&[unnamed]).unwrap();
    assert_eq!(env.splits(), ["a", "b"]);
    env.install(&[env.partial(&[], &["b"])]).unwrap();

    // Only a removal; then nothing is left to remove.
    env.install(&[env.partial(&[], &["a"])]).unwrap();
    assert!(env.splits().is_empty());
    let before = env.installed();
    let e = env.install(&[env.partial(&[], &["a"])]).unwrap_err();
    assert_eq!(e.code, Code::InvalidSplits, "{e}");
    let e = env.install(&[env.partial(&[], &[])]).unwrap_err();
    assert_eq!(e.code, Code::InvalidSplits, "{e}");
    assert_eq!(env.installed(), before);
    assert!(env.leftovers().is_empty(), "{:?}", env.leftovers());
}

#[test]
fn a_partial_install_is_of_the_installed_version_and_signer() {
    let env = Env::new("same", Arc::new(NoHooks));
    let base = app();
    let split = ApkSpec::split_of(&base, "a");
    let apk = env.apk("a.apk", &split, 0);
    // Nothing is installed to add to.
    let e = env
        .install(&[env.partial(std::slice::from_ref(&apk), &[])])
        .unwrap_err();
    assert_eq!(e.code, Code::MissingBase, "{e}");
    env.store.install(&[env.apk("base.apk", &base, 0)]).unwrap();
    let before = env.installed();

    let refused = |paths: &[PathBuf], code: Code| {
        let e = env.install(&[env.partial(paths, &[])]).unwrap_err();
        assert_eq!(e.code, code, "{e}");
        assert_eq!(env.installed(), before);
    };
    let mut newer = base.clone();
    newer.version_code = 6;
    let newer_split = env.apk("n.apk", &ApkSpec::split_of(&newer, "a"), 0);
    refused(std::slice::from_ref(&newer_split), Code::InvalidSplits);
    // Also with a base of its own: that is a full install.
    refused(
        &[env.apk("nb.apk", &newer, 0), newer_split],
        Code::InvalidSplits,
    );
    refused(&[env.apk("k.apk", &split, 1)], Code::MixedSigners);
    refused(
        &[env.apk("kb.apk", &base, 1), env.apk("ks.apk", &split, 1)],
        Code::MixedSigners,
    );
    let other = ApkSpec::split_of(&ApkSpec::new("org.example.other"), "a");
    refused(&[env.apk("o.apk", &other, 0)], Code::MixedPackages);

    // An installed file someone changed is not carried over.
    let installed = env.store.app_dir(APP).join("base.apk");
    let good = std::fs::read(&installed).unwrap();
    let mut bad = good.clone();
    let at = bad.len() / 3;
    bad[at] ^= 0x55;
    std::fs::write(&installed, &bad).unwrap();
    assert!(
        env.install(&[env.partial(std::slice::from_ref(&apk), &[])])
            .is_err()
    );
    assert!(env.splits().is_empty());
    std::fs::write(&installed, good).unwrap();
    env.install(&[env.partial(&[apk], &[])]).unwrap();
    assert_eq!(env.splits(), ["a"]);

    // A full install for another package than the one named.
    let mut full = InstallPart::full(&[env.apk("f.apk", &ApkSpec::new("org.example.other"), 0)]);
    full.package = Some(APP.into());
    assert_eq!(env.install(&[full]).unwrap_err().code, Code::MixedPackages);
}

#[test]
fn a_split_the_base_requires_cannot_be_removed() {
    let env = Env::new("required", Arc::new(NoHooks));
    let mut base = app();
    base.is_split_required = true;
    let split = ApkSpec::split_of(&base, "a");
    env.store
        .install(&[env.apk("base.apk", &base, 0), env.apk("a.apk", &split, 0)])
        .unwrap();
    let before = env.installed();
    let e = env.install(&[env.partial(&[], &["a"])]).unwrap_err();
    assert_eq!(e.code, Code::MissingSplits, "{e}");
    assert_eq!(env.installed(), before);
}

/// Three packages: one installed at version 5, two new.
fn set(env: &Env) -> Vec<InstallPart> {
    env.store.install(&[env.apk("v5.apk", &app(), 0)]).unwrap();
    let mut update = app();
    update.version_code = 6;
    update.native_abis = vec!["x86_64".into()];
    let one = |name: &str, spec: &ApkSpec, k| InstallPart::full(&[env.apk(name, spec, k)]);
    vec![
        one("v6.apk", &update, 0),
        one("b.apk", &ApkSpec::new("org.example.b"), 1),
        one("c.apk", &ApkSpec::new("org.example.c"), 1),
    ]
}

#[test]
fn several_apps_are_installed_together_or_not_at_all() {
    let env = Env::new("set", Arc::new(NoHooks));
    let parts = set(&env);
    let before = env.installed();
    let links = env.shortcuts();

    // The last one is refused: nothing of the others happens.
    let mut stranger = app();
    stranger.version_code = 7;
    let bad = InstallPart::full(&[env.apk("s.apk", &stranger, 1)]);
    let e = env
        .install(&[parts[1].clone(), parts[2].clone(), bad])
        .unwrap_err();
    assert_eq!(e.code, Code::SignerMismatch, "{e}");
    // The same package twice.
    let e = env
        .install(&[parts[1].clone(), parts[1].clone()])
        .unwrap_err();
    assert_eq!(e.code, Code::InvalidSplits, "{e}");
    assert_eq!(env.installed(), before);
    assert_eq!(env.shortcuts(), links);
    assert!(env.leftovers().is_empty(), "{:?}", env.leftovers());

    let names = env.install(&parts).unwrap();
    assert_eq!(names, [APP, "org.example.b", "org.example.c"]);
    let uids: std::collections::BTreeSet<u32> = env.store.list().iter().map(|r| r.uid).collect();
    assert_eq!(uids.len(), 3, "each app has its own uid");
    assert_eq!(env.store.get(APP).unwrap().version_code, 6);
    assert!(env.store.list().iter().all(|r| {
        r.launchers[0]
            .shortcut
            .as_ref()
            .is_some_and(|p| p.is_file())
    }));
    assert_eq!(env.shortcuts().len(), 3);
    assert!(env.leftovers().is_empty(), "{:?}", env.leftovers());
    assert!(env.install(&[]).unwrap().is_empty());
}

/// Does `what` at the `at`th package.
struct At {
    seen: Mutex<Vec<String>>,
    at: usize,
    what: fn() -> Result<(), String>,
}

impl At {
    fn new(at: usize, what: fn() -> Result<(), String>) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::default(),
            at,
            what,
        })
    }
}

impl InstallHooks for At {
    fn installed(&self, p: &InstalledPackage<'_>) -> Result<(), String> {
        let n = {
            let mut s = self.seen.lock().unwrap();
            s.push(format!("+{}", p.record.package));
            s.iter().filter(|e| e.starts_with('+')).count()
        };
        // The first is the install of version 5.
        if n == self.at + 1 {
            (self.what)()
        } else {
            Ok(())
        }
    }
    fn removed(&self, r: &PackageRecord, _keep: bool) {
        self.seen.lock().unwrap().push(format!("-{}", r.package));
    }
}

#[test]
fn a_failure_at_any_app_puts_all_of_them_back() {
    for at in 1..=3 {
        let hooks = At::new(at, || Err("no profile".into()));
        let env = Env::new(&format!("fail{at}"), hooks.clone());
        let parts = set(&env);
        let (before, links) = (env.installed(), env.shortcuts());
        let e = env.install(&parts).unwrap_err();
        assert!(e.message.contains("no profile"), "{e}");
        assert_eq!(env.installed(), before);
        assert_eq!(env.shortcuts(), links);
        assert_eq!(env.store.list().len(), 1);
        assert!(!env.store.data_dir("org.example.b").exists());
        assert!(env.leftovers().is_empty(), "{:?}", env.leftovers());
        let seen = hooks.seen.lock().unwrap().join(" ");
        assert!(seen.ends_with("-org.example.c -org.example.b"), "{seen}");
    }
}

#[test]
fn an_install_the_process_died_in_is_undone_at_the_next_start() {
    for at in 1..=3 {
        // A panic runs no undo, as the end of the process does not.
        let env = Env::new(
            &format!("died{at}"),
            At::new(at, || panic!("sysd ends here")),
        );
        let parts = set(&env);
        let (before, links) = (env.installed(), env.shortcuts());
        let died = std::panic::catch_unwind(AssertUnwindSafe(|| env.install(&parts)));
        assert!(died.is_err());
        assert!(!env.leftovers().is_empty());
        assert_ne!(env.installed(), before, "the update's files were in place");

        let env2 = Env {
            dir: env.dir.clone(),
            store: open(&env.dir, Arc::new(NoHooks)),
        };
        assert_eq!(env2.installed(), before);
        assert_eq!(env2.shortcuts(), links);
        assert_eq!(env2.store.list().len(), 1);
        assert!(!env2.store.app_dir("org.example.b").exists());
        assert!(env2.leftovers().is_empty(), "{:?}", env2.leftovers());
        // And the same install works then.
        assert_eq!(env2.install(&parts).unwrap().len(), 3);
        std::mem::forget(env2);
    }
}

/// Keeps the journal as it is while the install goes on.
#[derive(Default)]
struct Copy(Mutex<Option<(PathBuf, Vec<u8>)>>);

impl InstallHooks for Copy {
    fn installed(&self, p: &InstalledPackage<'_>) -> Result<(), String> {
        let at = p.app_dir.with_file_name(".transaction.json");
        let bytes = std::fs::read(&at).map_err(|e| e.to_string())?;
        *self.0.lock().unwrap() = Some((at, bytes));
        Ok(())
    }
}

#[test]
fn an_install_that_was_recorded_stays_and_gets_its_shortcuts() {
    let copy = Arc::new(Copy::default());
    let env = Env::new("recorded", copy.clone());
    let parts = set(&env);
    env.install(&parts).unwrap();
    let after = env.installed();
    // The process ended after the record and before the rest.
    let (at, bytes) = copy.0.lock().unwrap().take().unwrap();
    std::fs::write(&at, bytes).unwrap();
    for f in env.shortcuts() {
        std::fs::remove_file(env.dir.join("Programs").join(f)).unwrap();
    }
    let store = open(&env.dir, Arc::new(NoHooks));
    assert_eq!(store.list().len(), 3);
    assert_eq!(env.installed(), after);
    assert_eq!(env.shortcuts().len(), 3);
    assert!(env.leftovers().is_empty(), "{:?}", env.leftovers());
}

#[test]
fn a_damaged_journal_does_not_stop_the_store() {
    let env = Env::new("damaged", Arc::new(NoHooks));
    let parts = set(&env);
    std::fs::write(env.store.app_root().join(".transaction.json"), b"{ no").unwrap();
    // Nothing changes while it is there: whose files are where is unknown.
    assert_eq!(env.install(&parts).unwrap_err().code, Code::Database);
    let store = open(&env.dir, Arc::new(NoHooks));
    assert_eq!(store.list().len(), 1);
    assert_eq!(
        store.install_parts(&parts, &|_| false, None).unwrap().len(),
        3
    );
}
