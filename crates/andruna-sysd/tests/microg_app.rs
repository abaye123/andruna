//! Google services as an app and as a signing-in user meet them, with the
//! real microG (the pinned packages) and the framework, through the
//! production path: sysd's supervisor, the system server, each app in its
//! AppContainer.
//!
//! Nothing here reaches Google: every package starts without the internet
//! permission ([`Offline`]), so Windows refuses its connections.
//!
//! - `tests/gms-app` (`org.andruna.gms`) does what the client libraries
//!   do: it asks microG's Play Store package whether billing is supported,
//!   for which that package reads microG's settings provider (a permission
//!   check of a caller of another package, `permission_checker`; the app
//!   itself is refused), loads the Google Maps renderer from microG's
//!   package into its own process and shows a map (ADR 0192), and creates
//!   and destroys OpenGL ES contexts beside HWUI, as microG's check-in does.
//! - microG's sign-in screen: the page cannot load, and sysd ends the
//!   sign-in and says why (ADR 0191). The waits for a server that never
//!   answers are in `gms::signin`'s tests: they need a network, and a
//!   fallback past a test's proxy would reach Google.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs, plus
//! `out/microg` (`cargo xtask fetch-microg`); skipped without it unless
//! `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::drive::Gesture;
use andruna_compositor::sys::gfx::Image;
use andruna_ipc::proto::{SignInOutcome, SignInState};
use andruna_ipc::{LocationUses, ManualLocation};
use andruna_sysd::apps::store::{
    DatabaseStore, InstalledPackage, PackageStore, Presentation, RecordStore, RuntimeInfo,
    RuntimeState,
};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor, microg};

mod common;

const PACKAGE: &str = "org.andruna.gms";

fn framework_missing(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
}

/// The installed packages, none with the internet permission: their
/// AppContainers get no network capability.
struct Offline(DatabaseStore);

fn offline(p: io::Result<Option<InstalledPackage>>) -> io::Result<Option<InstalledPackage>> {
    Ok(p?.map(|mut p| {
        p.permissions.retain(|p| p != "android.permission.INTERNET");
        p
    }))
}

impl PackageStore for Offline {
    fn get(&self, package: &str) -> io::Result<Option<InstalledPackage>> {
        offline(self.0.get(package))
    }
    fn get_installed(&self, package: &str) -> io::Result<Option<InstalledPackage>> {
        offline(self.0.get_installed(package))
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

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write_png(path: &Path, img: &Image) {
    let f = std::fs::File::create(path).unwrap();
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), img.width, img.height);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    let mut w = e.write_header().unwrap();
    let rgb: Vec<u8> = img
        .bgra
        .chunks_exact(4)
        .flat_map(|p| [p[2], p[1], p[0]])
        .collect();
    w.write_image_data(&rgb).unwrap();
}

struct Setup {
    root: PathBuf,
    log: PathBuf,
    store: Arc<andruna_pkg::store::Store>,
    supervisor: Arc<Supervisor>,
    _inputd: Option<Arc<InputServices>>,
    _sm: KillOnDrop,
    _binder: Binder,
}

impl Drop for Setup {
    fn drop(&mut self) {
        self.supervisor.shutdown();
    }
}

impl Setup {
    /// The "gms: " reports of the test app in sysd's log.
    fn reports(&self) -> Vec<String> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let pkg = format!("package={PACKAGE} ");
        text.lines()
            .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
            .filter_map(|l| {
                let i = l.find("): gms: ")? + "): gms: ".len();
                let v = &l[i..];
                Some(v.strip_suffix('"').unwrap_or(v).to_string())
            })
            .collect()
    }

    /// How often sysd was told that microG gets the location for the app.
    fn served(&self) -> usize {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let pkg = format!("package={PACKAGE}");
        text.lines()
            .filter(|l| l.contains("event=location_served_by_other") && l.contains(&pkg))
            .count()
    }

    /// The steps of the sign-ins so far, in sysd's log.
    fn steps(&self) -> Vec<String> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        text.lines()
            .filter(|l| l.contains("event=google_sign_in_step"))
            .filter_map(|l| Some(l[l.find("step=")? + 5..].to_string()))
            .collect()
    }

    fn wait_report(&self, what: &str, timeout: Duration) -> Vec<String> {
        let end = Instant::now() + timeout;
        loop {
            let r = self.reports();
            if r.iter().any(|l| l == what) {
                return r;
            }
            assert!(Instant::now() < end, "no report {what:?}: {r:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// sysd with the framework and microG, offline; `None` (reported) when a
/// part is not built or staged.
fn setup(name: &str) -> Option<Setup> {
    let (art, _) = common::guest()?;
    let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return None;
    }
    let files = std::env::var_os("ANDRUNA_MICROG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\microg"));
    let pin = microg::pin();
    if !pin.packages.iter().all(|p| files.join(&p.file).is_file()) {
        framework_missing("microG's packages are missing (cargo xtask fetch-microg)");
        return None;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return None;
    };
    let sm_cfg = ServiceManagerConfig::in_system_root(
        std::env::var_os("ANDRUNA_ELF")
            .map(PathBuf::from)
            .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
        &system,
    );
    let Some(sm_cfg) = sm_cfg.filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return None;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    let log = root.join("sysd.log");
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    let config = common::host_config(&root, &art, true)?;
    common::stage_graphics(&system, &config.exe);
    let loader = app.with_file_name("WebView2Loader.dll");
    if loader.is_file() {
        std::fs::copy(&loader, config.exe.with_file_name("WebView2Loader.dll")).unwrap();
    }
    andruna_compositor::sys::win::init_thread();
    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.{name}.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    let inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
        Arc::new(
            InputServices::start(
                &binder,
                &cfg,
                &root.join("inputd-root"),
                &InputSetup::current(),
            )
            .expect("andruna_inputd starts"),
        )
    });
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
    for (name, outcome) in microg::install_bundled(&store, &files, &pin, &|_| false) {
        assert!(
            matches!(outcome, microg::Outcome::Installed { .. }),
            "{name}: {outcome:?}"
        );
    }
    let supervisor = Arc::new(
        Supervisor::with(
            config,
            layout.clone(),
            Box::new(Offline(DatabaseStore::new(
                store.clone(),
                RecordStore::new(layout.clone()),
            ))),
            Arc::new(Activity::new(Duration::from_secs(3600))),
        )
        .unwrap(),
    );
    supervisor.windows().set_input_services(inputd.clone());
    supervisor.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));
    Some(Setup {
        root,
        log,
        store,
        supervisor,
        _inputd: inputd,
        _sm: sm,
        _binder: binder,
    })
}

/// One test: sysd's log is set up once per process.
#[test]
fn apps_load_the_maps_renderer_and_a_sign_in_without_a_network_ends() {
    let Some(env) = setup("microg-app") else {
        return;
    };
    an_app_reads_microgs_settings_and_shows_its_map(&env);
    a_sign_in_without_a_network_ends(&env);
}

fn an_app_reads_microgs_settings_and_shows_its_map(env: &Setup) {
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\gms-app\gms.apk");
    env.store.install(&[apk]).expect("install");
    // The location is allowed for both, and chosen by hand: one place for
    // the app, another one for all apps.
    for package in [PACKAGE, microg::GMS] {
        env.store
            .update_runtime(package, |s| {
                for p in ["COARSE", "FINE", "BACKGROUND"] {
                    s.grant(&format!("android.permission.ACCESS_{p}_LOCATION"), false);
                }
                true
            })
            .expect("grant the location");
    }
    let location = env.supervisor.location();
    for (package, latitude) in [(PACKAGE, 10.0), ("", 20.0)] {
        location
            .set_manual(
                package,
                ManualLocation::from_degrees(latitude, 30.0, 10, "a test"),
            )
            .expect("choose a place");
    }
    env.supervisor.start(PACKAGE).expect("start");
    let window = env
        .supervisor
        .windows()
        .window_of(PACKAGE)
        .expect("a task window");
    env.wait_report("done", Duration::from_secs(240));
    let r = env.wait_report("map 5 s", Duration::from_secs(60));
    if let Ok(img) = env.supervisor.windows().screenshot(window) {
        write_png(&env.root.join("map.png"), &img);
        eprintln!("screenshot: {}", env.root.join("map.png").display());
    }
    println!("reports: {r:?}");
    for want in [
        "code com.google.android.gms apk true",
        "code written false",
        "map ready true",
        "device gl 3.0 keyboard 2",
        "extensions true",
        "service true",
        "settings refused",
        "billing answered 3",
        // What microG gives an app is asked for by microG: the place of all
        // apps, not the app's own (docs/plan/quality-debt.md).
        "location last lat=20.000 lon=30.000 mock=true",
        "location requested",
    ] {
        assert!(r.iter().any(|l| l == want), "{want:?} missing in {r:?}");
    }
    assert!(r.iter().any(|l| l.starts_with("map view ")), "{r:?}");
    assert!(!r.iter().any(|l| l.contains(" failed ")), "{r:?}");
    // While microG's op for the app is in progress sysd is told of it again
    // (the indicator on the app's window, ADR 0145), and no longer after the
    // app's end.
    let before = env.served();
    let end = Instant::now() + Duration::from_secs(60);
    while env.served() < before + 2 {
        assert!(Instant::now() < end, "served {} times", env.served());
        std::thread::sleep(Duration::from_millis(200));
    }
    // The picker can say that a place for this app alone does not reach it.
    assert_eq!(location.uses(PACKAGE), LocationUses::MICROG);
    let _ = env.supervisor.stop(PACKAGE);
    std::thread::sleep(Duration::from_secs(10));
    let after = env.served();
    std::thread::sleep(Duration::from_secs(12));
    assert_eq!(env.served(), after, "served after its end");
}

/// microG's sign-in screen without a network: its "Sign in" button is
/// pressed, it asks for Google's page (with its defaults there is no
/// check-in before), and the page cannot load.
fn a_sign_in_without_a_network_ends(env: &Setup) {
    let google = env.supervisor.google().clone();
    let windows = env.supervisor.windows();
    let before = env.steps().len();
    let s = google.begin_sign_in();
    assert_eq!(s.sign_in, SignInState::Running, "{}", s.message);
    let window = windows
        .window_of(microg::GMS)
        .expect("microG's task window");
    let end = Instant::now() + Duration::from_secs(120);
    const TAB: i32 = 61;
    const ENTER: i32 = 66;
    env.supervisor
        .wait_resumed(microg::GMS, Duration::from_secs(120))
        .expect("microG's screen");
    while !env.steps()[before..].iter().any(|s| s == "CookiesClearing") {
        assert!(Instant::now() < end, "the button was not pressed");
        // The focus again each time: the app's window drops one it gets
        // before it is added.
        let key = |code| Gesture::Key {
            code,
            modifiers: vec![],
        };
        for gesture in [Gesture::Focus(true), key(TAB), key(ENTER)] {
            if let Err(e) = windows.drive(window, &gesture) {
                println!("the driver's input: {e}");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    let pressed = Instant::now();
    let mut s = google.state();
    while s.sign_in == SignInState::Running && pressed.elapsed() < Duration::from_secs(150) {
        s = google.wait(s.seq, Duration::from_secs(5));
    }
    let took = pressed.elapsed();
    println!(
        "the sign-in ended {:.1} s after the press: {:?} ({}); steps {:?}",
        took.as_secs_f64(),
        s.outcome,
        s.message,
        &env.steps()[before..]
    );
    let profile = andruna_sysd::appcontainer::data_dir(&Layout::new(env.root.clone()), microg::GMS)
        .join(andruna_ipc::host::SIGN_IN_WEBVIEW_PROFILE);
    assert!(!profile.exists(), "the sign-in's profile is deleted");
    assert_eq!(s.outcome, SignInOutcome::PageNotLoaded, "{}", s.message);
    assert!(took < Duration::from_secs(30), "{took:?}");
}
