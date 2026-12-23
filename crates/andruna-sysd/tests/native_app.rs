//! Phase 5: app native libraries (ADR 0112, ADR 0113).
//!
//! `tests/native-app` builds two APKs with the same code: `native.apk`
//! (native libraries extracted at install) and `native-mapped.apk`
//! (`extractNativeLibs="false"`: the linker maps them from
//! `base.apk!/lib/x86_64`). Each is installed through sysd's store and
//! started; its MainActivity loads libnativetest.so with
//! System.loadLibrary through the class loader's linker namespace, which
//! needs libnativedep.so from the app and liblog.so from the system, and
//! reports JNI_OnLoad, RegisterNatives, a native method found by name, the
//! library's path, a public system library (opened) and a private one
//! (refused) from the library's namespace, and a missing library. Then the
//! NativeActivity (libnativeactivity.so) reads an asset, gets its window
//! (ANativeWindow), draws it with EGL and GLES 2 and attaches its input
//! queue to the main thread's looper. The test checks the events in sysd's
//! log and the window's color in a screenshot, and that a key reaches the
//! native input queue (`common::keyboard`: the background driver, or real
//! input with `ANDRUNA_TEST_DESKTOP_INPUT=1`).
//!
//! The same apps also run as an app bundle's APK set, made here from the
//! APKs: a base APK without native libraries and a config split for the ABI
//! that holds them, extracted at install or mapped from the split. One set
//! replaces its base APK alone, installed and started before, while the
//! system server runs: what it read from the old files must not stay.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_ipc::proto::Response;
use andruna_pkg::testkit::apk::ApkSpec;
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey, sign};
use andruna_pkg::testkit::zipw::ZipEntry;
use andruna_pkg::zip::{Archive, STORED};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

use common::keyboard::Keyboard;

/// jni/nativeactivity.c's clear color (0.75, 0.25, 0.5).
const COLOR: (u8, u8, u8) = (191, 64, 128);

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

/// The events of `package` in sysd's log ("native-app: ..." and
/// "native-activity: ..."), in order.
fn events(log: &str, package: &str) -> Vec<String> {
    let tag = format!(" package={package} ");
    log.lines()
        .filter(|l| l.contains(&tag))
        .filter_map(|l| {
            let i = l
                .find("native-app: ")
                .or_else(|| l.find("native-activity: "))?;
            let e = &l[i..];
            // A logfmt line quotes the message: drop the closing quote.
            Some(e.trim_end().trim_end_matches('"').to_string())
        })
        .collect()
}

fn near(a: (u8, u8, u8), b: (u8, u8, u8), tol: u8) -> bool {
    a.0.abs_diff(b.0) <= tol && a.1.abs_diff(b.1) <= tol && a.2.abs_diff(b.2) <= tol
}

struct Case {
    apk: &'static str,
    package: &'static str,
    /// What the library's path ends with.
    path: &'static str,
    /// Whether the libraries are in `lib/<isa>` (extracted at install).
    extracted: bool,
    /// The app's `extractNativeLibs` (ApplicationInfo.FLAG_EXTRACT_NATIVE_LIBS).
    extract_flag: bool,
    /// The installed ABI and its directory under lib/.
    abi: &'static str,
    isa: &'static str,
    set: Set,
}

/// How a case's APK is installed.
#[derive(Clone, Copy, PartialEq)]
enum Set {
    /// As it is.
    Whole,
    /// As a base APK and a config split with its native libraries.
    Split,
    /// The base APK alone first, then the whole set over it.
    SplitAfterBase,
}

impl Case {
    /// The case's name, for `ANDRUNA_NATIVE_APP_ONLY` and the output.
    fn name(&self) -> String {
        match self.set {
            Set::Whole => self.apk.to_string(),
            Set::Split => format!("{} split", self.apk),
            Set::SplitAfterBase => format!("{} split after base", self.apk),
        }
    }
}

/// Makes the APK set an app bundle gives for `apk`: `base.apk`, everything
/// but the native libraries, and `config.<abi>` with them, stored as they
/// were (page aligned when they are mapped). Both signed with one new key.
fn split_set(apk: &Path, package: &str, abi: &str, dir: &Path) -> Vec<PathBuf> {
    let bytes = std::fs::read(apk).unwrap();
    let archive = Archive::parse(&bytes).unwrap();
    let mut base = Vec::new();
    let mut libs = Vec::new();
    for e in archive.entries() {
        let data = archive.read(e).unwrap().into_owned();
        let lib = e.name.starts_with("lib/");
        let entry = if e.method == STORED {
            ZipEntry::stored(&e.name, data).align(if lib { 4096 } else { 4 })
        } else {
            ZipEntry::deflated(&e.name, data)
        };
        if lib { &mut libs } else { &mut base }.push(entry);
    }
    assert!(!libs.is_empty(), "{} has native libraries", apk.display());
    let mut of = ApkSpec::new(package);
    of.version_code = 1;
    of.target_sdk = 36;
    let mut split = ApkSpec::split_of(&of, &format!("config.{}", abi.replace('-', "_")));
    split.extra = libs;
    let key = SignConfig::new(TestKey::generate(KeyKind::P256, "native app split"));
    let files = [
        ("base.apk", sign(&base, &key)),
        ("split.apk", split.build(&key)),
    ];
    std::fs::create_dir_all(dir).unwrap();
    files
        .into_iter()
        .map(|(name, bytes)| {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        })
        .collect()
}

/// sysd's log from byte `from`: the lines of this run of a package.
fn log_since(file: &Path, from: usize) -> String {
    let log = std::fs::read(file).unwrap_or_default();
    String::from_utf8_lossy(log.get(from..).unwrap_or_default()).into_owned()
}

fn log_len(file: &Path) -> usize {
    std::fs::metadata(file).map_or(0, |m| m.len() as usize)
}

/// Installs `paths` as a client's `BeginInstall` does.
fn install_as_client(
    store: &Arc<andruna_pkg::store::Store>,
    supervisor: &Arc<Supervisor>,
    paths: &[PathBuf],
) {
    let installs = Arc::new(andruna_sysd::installs::Installs::default());
    let owner = std::process::id();
    let begun = installs.begin(
        owner,
        andruna_sysd::installs::Work {
            store: store.clone(),
            supervisor: supervisor.clone(),
            activity: Arc::new(Activity::new(Duration::from_secs(3600))),
            paths: paths.to_vec(),
        },
    );
    let Response::InstallBegun { install } = begun else {
        panic!("the install begins: {begun:?}");
    };
    let mut seen = 0;
    loop {
        match installs.wait(owner, install, seen, 1000) {
            Response::InstallProgress(p) => seen = p.seq,
            Response::Installed(_) => return,
            other => panic!("the install succeeds: {other:?}"),
        }
    }
}

/// How often the app is updated, each time to the whole set and back.
const UPDATES: usize = 10;

fn stop_and_wait(supervisor: &Arc<Supervisor>, package: &str) {
    let end = Instant::now() + Duration::from_secs(30);
    let _ = supervisor.stop(package);
    while supervisor.host_pid(package).is_some() {
        assert!(Instant::now() < end, "{package} does not stop");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Fails at once when the system server refused the app's start in `log`,
/// with its error and the access its code files have now.
fn assert_not_refused(log: &str, package: &str, store: &andruna_pkg::store::Store, what: &str) {
    let refused = format!("event=launch_failed package={package} ");
    if !log.contains(&refused) {
        return;
    }
    let dir = store.app_dir(package);
    println!("{what}: access of {}:", dir.display());
    let files = andruna_pkg::tree::files(&dir).unwrap_or_default();
    for f in std::iter::once(PathBuf::new()).chain(files) {
        match andruna_sysd::appcontainer::entry_security(&dir.join(&f)) {
            Ok(Some(e)) => {
                println!(
                    "  {} denied {} protected {}",
                    f.display(),
                    e.denied,
                    e.protected
                );
                for a in &e.allowed {
                    let (sid, mask) = (a.sid.to_string_sid(), a.mask);
                    println!("    {sid} {mask:#x} flags {:#x}", a.flags);
                }
            }
            Ok(None) => println!("  {} is gone", f.display()),
            Err(e) => println!("  {}: {e}", f.display()),
        }
    }
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| l.contains(&refused) || l.contains("Permission denied"))
        .collect();
    panic!("{what}: the start was refused: {lines:#?}");
}

#[test]
fn native_libraries_jni_and_native_activity() {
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
    let cases = [
        Case {
            apk: "native.apk",
            package: "org.andruna.nativeapp",
            path: "/data/app/org.andruna.nativeapp/lib/x86_64/libnativetest.so",
            extracted: true,
            extract_flag: true,
            abi: "x86_64",
            isa: "x86_64",
            set: Set::Whole,
        },
        Case {
            apk: "native-mapped.apk",
            package: "org.andruna.nativeapp.mapped",
            path: "/data/app/org.andruna.nativeapp.mapped/base.apk!/lib/x86_64/libnativetest.so",
            extracted: false,
            extract_flag: false,
            abi: "x86_64",
            isa: "x86_64",
            set: Set::Whole,
        },
        Case {
            apk: "native.apk",
            package: "org.andruna.nativeapp",
            path: "/data/app/org.andruna.nativeapp/lib/x86_64/libnativetest.so",
            extracted: true,
            extract_flag: true,
            abi: "x86_64",
            isa: "x86_64",
            set: Set::Split,
        },
        Case {
            apk: "native-mapped.apk",
            package: "org.andruna.nativeapp.mapped",
            path: "/data/app/org.andruna.nativeapp.mapped/split_config.x86_64.apk!/lib/x86_64/libnativetest.so",
            extracted: false,
            extract_flag: false,
            abi: "x86_64",
            isa: "x86_64",
            set: Set::Split,
        },
    ];
    // On x64 also the app with arm64 libraries only (lib/arm64-v8a): they
    // run through the arm64 translator (andruna-xlate, ADR 0118).
    let arm64 = [Set::Whole, Set::Split, Set::SplitAfterBase].map(|set| Case {
        apk: "native-arm64.apk",
        package: "org.andruna.nativeapp.arm64",
        path: "/data/app/org.andruna.nativeapp.arm64/lib/arm64/libnativetest.so",
        extracted: true,
        extract_flag: true,
        abi: "arm64-v8a",
        isa: "arm64",
        set,
    });
    // The same with extractNativeLibs="false" in the APK or its ABI split
    // (how a browser's or a React Native app's libraries come): a
    // translated ABI's libraries are extracted all the same, since loaders
    // that read the APK look under x86_64 only (andruna-pkg, issue 111).
    // The flag stays the app's.
    let arm64_mapped = [Set::Whole, Set::Split].map(|set| Case {
        apk: "native-arm64-mapped.apk",
        package: "org.andruna.nativeapp.arm64.mapped",
        path: "/data/app/org.andruna.nativeapp.arm64.mapped/lib/arm64/libnativetest.so",
        extracted: true,
        extract_flag: false,
        abi: "arm64-v8a",
        isa: "arm64",
        set,
    });
    let arm64 = arm64.iter().chain(&arm64_mapped);
    let cases: Vec<&Case> = cases
        .iter()
        .chain(arm64.filter(|_| cfg!(target_arch = "x86_64")))
        .filter(|c| std::env::var("ANDRUNA_NATIVE_APP_ONLY").map_or(true, |only| only == c.name()))
        .collect();
    // One log for the process (the logger is set up once); each case has
    // a root of its own and reads its package's lines.
    let logs = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-native-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&logs);
    std::fs::create_dir_all(&logs).unwrap();
    let _ = andruna_sysd::log::init(&logs, "sysd");
    let log_file = logs.join("sysd.log");
    eprintln!("log: {}", log_file.display());
    for case in cases {
        run_case(case, &art, &system, &sm_cfg, &log_file);
    }
    let _ = std::fs::remove_dir_all(&logs);
}

fn run_case(
    case: &Case,
    art: &Path,
    system: &Path,
    sm_cfg: &ServiceManagerConfig,
    log_file: &Path,
) {
    // Cases share packages: the directory and the pipe are the case's own.
    let tag = case.name().replace(' ', "-");
    // Inside the build tree, never outside the repository.
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-native-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let layout = Layout::new(root.clone());
    let Some(mut config) = common::host_config(&root, art, true) else {
        return;
    };
    common::stage_graphics(system, &config.exe);
    if let Ok(d) = std::env::var("ANDRUNA_GLES_DEVICE") {
        config.environment.push(format!("ANDRUNA_GLES_DEVICE={d}"));
    }

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.native.{tag}.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    let _inputd = InputConfig::beside(sm_cfg).map(|cfg| {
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
            .then(|| std::path::absolute(system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));

    let apk = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(r"..\..\tests\native-app")
        .join(case.apk);
    let apks = match case.set {
        Set::Whole => vec![apk],
        Set::Split | Set::SplitAfterBase => {
            split_set(&apk, case.package, case.abi, &root.join("apks"))
        }
    };
    let name = case.name();
    if case.set == Set::SplitAfterBase {
        // Part of the app only, as earlier releases installed it: its
        // library is not there. Then the whole set, over it.
        install_as_client(&store, &supervisor, &apks[..1]);
        assert_eq!(store.get(case.package).expect("installed").abi, None);
        // Each install over the last one is readable at once by the system
        // server that runs: the app's process attaches. In the background,
        // without a window.
        for round in 0..UPDATES {
            for set in [&apks[..], &apks[..1]] {
                install_as_client(&store, &supervisor, set);
                let from = log_len(log_file);
                supervisor
                    .start_background(case.package, "update")
                    .expect("background start");
                let end = Instant::now() + Duration::from_secs(60);
                loop {
                    let log = log_since(log_file, from);
                    assert_not_refused(
                        &log,
                        case.package,
                        &store,
                        &format!("{name}: update {round} with {} APKs", set.len()),
                    );
                    if log.contains(&format!("event=app_attached package={} ", case.package)) {
                        break;
                    }
                    assert!(Instant::now() < end, "update {round}: no process attached");
                    std::thread::sleep(Duration::from_millis(20));
                }
                stop_and_wait(&supervisor, case.package);
            }
        }
        let from = log_len(log_file);
        supervisor.start(case.package).expect("start");
        let end = Instant::now() + Duration::from_secs(180);
        let failed = || {
            events(&log_since(log_file, from), case.package)
                .iter()
                .any(|e| e.starts_with("native-app: load failed"))
        };
        while !failed() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(failed(), "the base APK alone has no native library");
        stop_and_wait(&supervisor, case.package);
    }
    let t_install = Instant::now();
    install_as_client(&store, &supervisor, &apks);
    println!(
        "{name}: installed in {:.0} ms",
        t_install.elapsed().as_secs_f64() * 1000.0
    );
    let record = store.get(case.package).expect("installed");
    assert_eq!(record.abi.as_deref(), Some(case.abi));
    assert_eq!(record.splits.len(), apks.len() - 1);
    let lib = store
        .app_dir(case.package)
        .join("lib")
        .join(case.isa)
        .join("libnativetest.so");
    assert_eq!(
        lib.is_file(),
        case.extracted,
        "{} extracted: {}",
        lib.display(),
        lib.is_file()
    );

    let t = Instant::now();
    let from = log_len(log_file);
    supervisor.start(case.package).expect("start");
    let descriptor = format!(
        "native-app: ndk dlopen_ext descriptor in apk {} value 7",
        i32::from(!case.extracted)
    );
    let want_exact = [
        "native-app: JNI_OnLoad",
        "native-app: loaded",
        "native-app: onload 1",
        "native-app: add 5",
        "native-app: dep 4242",
        "native-app: public ok",
        "native-app: absent refused",
        "native-app: onload again 1",
        "native-app: power interactive true partial supported true proximity supported false",
        "native-app: wake lock held true",
        "native-app: wake lock released",
        "native-app: wifi lock held true",
        "native-app: wifi lock released true",
        // A crash reporter's SIGSEGV handler (sigaction from the app's
        // library) comes after ART's fault handler: the implicit null
        // check stays a NullPointerException.
        "native-app: segv handler installed 0",
        "native-app: null check threw NullPointerException",
        // The NDK's media library (libmediandk.so, ADR 0198): the clip's 30
        // frames into memory and into an AImageReader, its tone in callback
        // mode, and Android's errors for what is not there.
        "native-app: ndk formats ok",
        "native-app: ndk extractor 0 tracks 2",
        "native-app: ndk video frames 30 right 30 size 160x120 end 1",
        "native-app: ndk images frames 30 right 30 size 160x120 end 1",
        "native-app: ndk images announced 30",
        "native-app: ndk audio callbacks 0 done 1 errors 0 formats 1 samples ok",
        "native-app: ndk data source closed 1",
        "native-app: ndk codec info 0 video/avc sizes ok",
        "native-app: ndk muxer 0 tracks 2 of 2 opened 0 samples ok",
        "native-app: ndk unavailable muxer 1 encoder 0 drm 0 session 1 crypto 0",
        // libandroid's shared memory, and its functions on services this
        // system does not have; libsync and libamidi.
        "native-app: ndk shared memory size 8192 prot 0 write 0 read 42 java 4096 file 0",
        "native-app: ndk thermal 0 listener 0 1 told 0 headroom unknown",
        "native-app: ndk hints manager 1 session 0 rate -1 cpu headroom 1",
        "native-app: ndk network bound 0 0 any 0 wrong -1 1 absent -1 1",
        "native-app: ndk obb 0 sync 0 midi 1",
        // android_dlopen_ext: from the library's file or the APK by
        // descriptor and offset, and into a reserved address range.
        descriptor.as_str(),
        "native-app: ndk dlopen_ext value 7 inside 1 relro 1",
        "native-app: checks done",
        "native-activity: asset hello from the assets (22 bytes)",
        "native-activity: onStart",
        "native-activity: onResume",
        "native-activity: input queue created",
    ];
    let want_prefix = [
        format!("native-app: path {}", case.path),
        format!("native-app: extract {}", case.extract_flag),
        "native-app: private refused: ".to_string(),
        "native-activity: onCreate sdk ".to_string(),
        "native-activity: window created ".to_string(),
        "native-activity: drawn ".to_string(),
        "native-app: bluetooth default adapter ".to_string(),
    ];
    let mut seen = Vec::new();
    let mut done = false;
    while t.elapsed() < Duration::from_secs(180) {
        let log = log_since(log_file, from);
        seen = events(&log, case.package);
        done = want_exact.iter().all(|w| seen.iter().any(|e| e == w))
            && want_prefix
                .iter()
                .all(|w| seen.iter().any(|e| e.starts_with(w.as_str())));
        if done {
            break;
        }
        assert_not_refused(&log, case.package, &store, &name);
        assert!(
            !log.contains(&format!("event=app_crashed package={}", case.package)),
            "the app crashed; events {seen:#?}"
        );
        // A failed load ends the wait once the NativeActivity (started
        // anyway) had its time.
        if seen
            .iter()
            .any(|e| e.starts_with("native-app: load failed"))
            && t.elapsed() > Duration::from_secs(45)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    for e in &seen {
        println!("  {e}");
    }
    // Bluetooth follows this PC's radio (ADR 0131 without one, 0135 with
    // one).
    if let Some(bt) = seen
        .iter()
        .find(|e| e.starts_with("native-app: bluetooth default adapter "))
    {
        match andruna_bluetooth::adapter().ok().flatten() {
            None => assert_eq!(
                bt,
                "native-app: bluetooth default adapter null manager true adapter null feature false le false"
            ),
            Some(a) => {
                assert!(!bt.contains("adapter null"), "{bt}");
                assert!(
                    bt.ends_with(&format!(" feature {} le {}", a.classic, a.low_energy)),
                    "{bt}"
                );
            }
        }
    }
    println!(
        "{name}: start to all events {:.0} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );
    // The NativeActivity's part first (it does not depend on the JNI
    // library), then its window and input; the JNI part at the end.
    let activity_done = want_exact
        .iter()
        .filter(|w| w.starts_with("native-activity"))
        .all(|w| seen.iter().any(|e| e == w))
        && want_prefix
            .iter()
            .filter(|w| w.starts_with("native-activity"))
            .all(|w| seen.iter().any(|e| e.starts_with(w.as_str())));
    assert!(
        activity_done,
        "{name}: missing NativeActivity events; seen {seen:#?}"
    );

    // The NativeActivity's window shows its clear color.
    let window = supervisor
        .windows()
        .window_of(case.package)
        .expect("a task window for the package");
    let end = Instant::now() + Duration::from_secs(20);
    let (c, img) = loop {
        let img = supervisor.windows().screenshot(window).expect("screenshot");
        let i = (((img.height / 2) * img.width + img.width / 2) * 4) as usize;
        let c = (img.bgra[i + 2], img.bgra[i + 1], img.bgra[i]);
        if near(c, COLOR, 12) || Instant::now() > end {
            break (c, img);
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        near(c, COLOR, 12),
        "window center is {c:?} ({}x{}), want {COLOR:?}",
        img.width,
        img.height
    );

    // A key reaches the native code through the AInputQueue on the main
    // thread's looper: the window gets the focus, then 'A' arrives as
    // AKEYCODE_A (29).
    let mut keyboard = Keyboard::new(&supervisor, window);
    let focused = || {
        events(&log_since(log_file, from), case.package)
            .iter()
            .any(|e| e == "native-activity: focus 1")
    };
    keyboard.focus();
    let end = Instant::now() + Duration::from_secs(20);
    while !focused() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(focused(), "the NativeActivity's window gets the focus");
    let t_key = Instant::now();
    keyboard.press(keycode::A);
    let end = Instant::now() + Duration::from_secs(20);
    let key_seen = loop {
        let seen = events(&log_since(log_file, from), case.package);
        if seen.iter().any(|e| e == "native-activity: key 29 down (1)") {
            break true;
        }
        if Instant::now() > end {
            break false;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(key_seen, "the key reached the native input queue");
    println!(
        "{name}: key to native code in {:.0} ms",
        t_key.elapsed().as_secs_f64() * 1000.0
    );

    // The JNI library's part.
    assert!(done, "{name}: missing events; seen {seen:#?}");
    // The wifi service answers with the PC's adapter (ADR 0124): enabled
    // (3) with its address when connected, unknown (4) when present but not
    // connected, disabled (1) without one.
    let wifi = andruna_sysd::wifi::state();
    let want_wifi = format!(
        "native-app: wifi state {} ip {}",
        match wifi.link {
            andruna_sysd::wifi::Link::Connected => 3,
            andruna_sysd::wifi::Link::Disconnected => 4,
            andruna_sysd::wifi::Link::Absent => 1,
        },
        wifi.ipv4.map_or("0.0.0.0".to_string(), |a| a.to_string())
    );
    assert!(
        seen.contains(&want_wifi),
        "{name}: no `{want_wifi}`; seen {seen:#?}"
    );
    // The app's partial wake lock kept the PC awake while it was held
    // (ADR 0123): sysd set the execution state, then cleared it.
    let log = log_since(log_file, from);
    let awake: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("event=power_awake"))
        .collect();
    assert!(
        awake.iter().any(|l| l.contains("wake=system"))
            && awake.iter().any(|l| l.contains("wake=none")),
        "power_awake events: {awake:#?}"
    );
    // The private library's error names it.
    let private = seen
        .iter()
        .find(|e| e.starts_with("native-app: private refused: "))
        .unwrap();
    assert!(private.contains("libart.so"), "{private}");

    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
    let _ = std::fs::remove_dir_all(&root);
}
