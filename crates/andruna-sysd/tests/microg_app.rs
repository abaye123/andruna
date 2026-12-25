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
use andruna_sysd::framework::SystemServer;
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor, microg};

mod common;

const PACKAGE: &str = "org.andruna.gms";
/// The same app under another name, which asks only for the location.
const SECOND: &str = "org.andruna.gms.second";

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
    /// The "gms: " reports of `package` in sysd's log.
    fn reports_of(&self, package: &str) -> Vec<String> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let pkg = format!("package={package} ");
        text.lines()
            .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
            .filter_map(|l| {
                let i = l.find("): gms: ")? + "): gms: ".len();
                let v = &l[i..];
                Some(v.strip_suffix('"').unwrap_or(v).to_string())
            })
            .collect()
    }

    /// What framework.jar's fused location wrapper said in the apps
    /// (ADR 0209): whether it wrapped microG's service, and why not.
    fn wrapper(&self) -> Vec<String> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        text.lines()
            .filter(|l| l.contains("AndrunaFusedLocation"))
            .map(str::to_string)
            .collect()
    }

    /// The lines of sysd's log with `event` for `package`.
    fn events(&self, event: &str, package: &str) -> Vec<String> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let e = format!("event={event} ");
        let pkg = format!("package={package} ");
        text.lines()
            .filter(|l| l.contains(&e) && l.contains(&pkg))
            .map(str::to_string)
            .collect()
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
        self.wait_report_of(PACKAGE, what, timeout)
    }

    fn wait_report_of(&self, package: &str, what: &str, timeout: Duration) -> Vec<String> {
        let end = Instant::now() + timeout;
        loop {
            let r = self.reports_of(package);
            if r.iter().any(|l| l == what) {
                return r;
            }
            assert!(
                Instant::now() < end,
                "no report {what:?} of {package}: {r:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Waits until `package` reported `n` location updates; returns them.
    fn wait_updates(&self, package: &str, n: usize, timeout: Duration) -> Vec<String> {
        let end = Instant::now() + timeout;
        loop {
            let u: Vec<String> = self
                .reports_of(package)
                .into_iter()
                .filter(|l| l.starts_with("location update "))
                .collect();
            if u.len() >= n {
                return u;
            }
            assert!(
                Instant::now() < end,
                "{package}: {} updates: {u:?}",
                u.len()
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// `(lat, lon)` of a "location ... lat=<x> lon=<y> ..." report.
fn position(report: &str) -> (f64, f64) {
    let field = |k: &str| -> f64 {
        let i = report.find(k).unwrap_or_else(|| panic!("{k} in {report}")) + k.len();
        report[i..].split(' ').next().unwrap().parse().unwrap()
    };
    (field("lat="), field("lon="))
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
    credential_manager_opens_microgs_sign_in(&env);
    a_sign_in_without_a_network_ends(&env);
    the_account_is_chosen_for_the_app_that_gets_it(&env);
    microgs_push_and_attestation_have_processes_of_their_own(&env);
}

/// Credential Manager's "Sign in with Google" (ADR 0282) finds microG's
/// provider service, which without an account offers its sign-in: that opens
/// on the app, and closes when the app cancels. The older ways to sign in
/// are microG's too.
fn credential_manager_opens_microgs_sign_in(env: &Setup) {
    env.supervisor
        .start_activity(PACKAGE, "org.andruna.gms.CredentialActivity")
        .expect("start");
    let said = env.wait_report("credential in front again", Duration::from_secs(150));
    let said: Vec<&str> = said
        .iter()
        .filter_map(|l| l.strip_prefix("credential "))
        .collect();
    assert_eq!(
        said,
        [
            "older activity org.microg.gms.auth.signin.AuthSignInActivity",
            "older service org.microg.gms.auth.credentials.identity.IdentitySignInService",
            "covered",
            "in front again",
        ]
    );
    assert!(
        env.events("host_started", microg::GMS)
            .iter()
            .any(|l| l
                .contains("activity=org.microg.gms.auth.credentials.provider.SignInProxyActivity")),
        "microG's screen did not open"
    );
    let _ = env.supervisor.stop(PACKAGE);
}

/// microG's services for push messages and for attestation run in the
/// processes its manifest names (ADR 0262), and stay up there; the sign-in
/// before this one ran in the main one.
fn microgs_push_and_attestation_have_processes_of_their_own(env: &Setup) {
    const WANT: [&str; 2] = [
        "com.google.android.gms.unstable",
        "com.google.android.gms:persistent",
    ];
    let running = || -> Vec<(String, u32)> {
        let mut all = env.supervisor.process_ids(microg::GMS);
        all.retain(|(n, _)| WANT.contains(&n.as_str()));
        all.sort();
        all
    };
    env.supervisor
        .start_activity(PACKAGE, "org.andruna.gms.ProcessesActivity")
        .expect("start");
    let end = Instant::now() + Duration::from_secs(120);
    while running().len() < WANT.len() {
        assert!(
            Instant::now() < end,
            "microG runs {:?}; the app says {:?}; ends: {:?}",
            env.supervisor.process_ids(microg::GMS),
            env.reports_of(PACKAGE),
            env.events("host_exited", microg::GMS)
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let first = running();
    let connected = || {
        let r = env.reports_of(PACKAGE);
        r.iter().any(|l| l.starts_with("processes connected "))
    };
    while !connected() {
        assert!(Instant::now() < end, "{:?}", env.reports_of(PACKAGE));
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(
        running(),
        first,
        "one ended: {:?}",
        env.events("host_exited", microg::GMS)
    );
    let crashes = env.events("app_crashed", microg::GMS);
    assert!(crashes.is_empty(), "{crashes:?}");
    let _ = env.supervisor.stop(PACKAGE);
}

/// An app that names microG's account activity is the one the user is asked
/// about, and the only one that sees the account then (ADR 0238).
fn the_account_is_chosen_for_the_app_that_gets_it(env: &Setup) {
    use andruna_ipc::account::{Account, Request, Response};
    use andruna_ipc::broker::{Caller, Reply};
    use andruna_ipc::{DialogBody, choice};
    let google = env.supervisor.google().clone();
    let uid = env.store.get(microg::GMS).expect("microG's record").uid;
    let list = |package: &str, uid: u32, r: Request| {
        let caller = Caller {
            uid,
            package: package.into(),
            pid: 0,
        };
        match google.call(&caller, &r.encode()) {
            Reply::Account(b) => Response::decode(b.expose()).expect("an answer"),
            other => panic!("{other:?}"),
        }
    };
    let account = Account::new("user@example.org", "com.google");
    let add = Request::Add {
        account: account.clone(),
        password: "made-up".into(),
        user_data: vec![],
    };
    assert_eq!(list(microg::GMS, uid, add), Response::Done);
    env.supervisor
        .start_activity(PACKAGE, "org.andruna.gms.AccountActivity")
        .expect("start");
    let me = std::process::id();
    let end = Instant::now() + Duration::from_secs(120);
    loop {
        assert!(
            Instant::now() < end,
            "no question: {:?}",
            env.reports_of(PACKAGE)
        );
        let (_, claimed) = env
            .supervisor
            .dialogs()
            .wait(me, Duration::from_millis(200));
        if let Some(c) = claimed {
            assert_eq!(c.package, PACKAGE);
            let DialogBody::Accounts(a) = &c.body else {
                panic!("not the accounts: {:?}", c.body);
            };
            assert_eq!(a.names, std::slice::from_ref(&account.name));
            env.supervisor.dialogs().shown(me, c.id).unwrap();
            env.supervisor
                .dialogs()
                .finish(me, c.id, choice::account(0))
                .unwrap();
            break;
        }
    }
    let r = env.wait_report(
        "account code=-1 name=user@example.org sees=1",
        Duration::from_secs(60),
    );
    assert!(r.iter().any(|l| l == "account asked sees=0"), "{r:?}");
    let second = env.store.get(SECOND).expect("the second app");
    assert_eq!(
        list(SECOND, second.uid, Request::List),
        Response::Accounts(vec![])
    );
    let _ = env.supervisor.stop(PACKAGE);
}

fn an_app_reads_microgs_settings_and_shows_its_map(env: &Setup) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\gms-app");
    env.store.install(&[dir.join("gms.apk")]).expect("install");
    env.store
        .install(&[dir.join("gms-second.apk")])
        .expect("install the second app");
    // The location is chosen by hand: one place for each app, another one
    // for all apps. The first app may have the precise location, the second
    // only the approximate one.
    for (package, kinds) in [
        (PACKAGE, &["COARSE", "FINE"][..]),
        (SECOND, &["COARSE"][..]),
        (microg::GMS, &["COARSE", "FINE", "BACKGROUND"][..]),
    ] {
        env.store
            .update_runtime(package, |s| {
                for p in kinds {
                    s.grant(&format!("android.permission.ACCESS_{p}_LOCATION"), false);
                }
                true
            })
            .expect("grant the location");
    }
    let location = env.supervisor.location();
    for (package, latitude) in [(PACKAGE, 10.0), (SECOND, 40.0), ("", 20.0)] {
        location
            .set_manual(
                package,
                ManualLocation::from_degrees(latitude, 30.0, 10, "a test"),
            )
            .expect("choose a place");
    }
    env.supervisor.start(PACKAGE).expect("start");
    env.supervisor.start(SECOND).expect("start the second app");
    let window = env
        .supervisor
        .windows()
        .window_of(PACKAGE)
        .expect("a task window");
    assert!(env.supervisor.windows().window_of(SECOND).is_some());
    env.wait_report("done", Duration::from_secs(240));
    let r = env.wait_report("map 5 s", Duration::from_secs(60));
    if let Ok(img) = env.supervisor.windows().screenshot(window) {
        write_png(&env.root.join("map.png"), &img);
        eprintln!("screenshot: {}", env.root.join("map.png").display());
    }
    println!("reports: {r:?}");
    for l in env.wrapper() {
        println!("wrapper: {l}");
    }
    let w = env.wrapper();
    for said in [
        format!("microG's location service is wrapped for {PACKAGE}"),
        ": microG's location service is wrapped".to_string(),
    ] {
        assert!(
            w.iter().any(|l| l.contains(&said)),
            "{said:?} missing in {w:?}"
        );
    }
    for want in [
        "code com.google.android.gms apk true",
        "code written false",
        "map ready true",
        "device gl 3.0 keyboard 2",
        "extensions true",
        "service true",
        "settings refused",
        "billing answered 3",
        // What the app asks of microG's location service is answered by
        // Andruna as the app's own request (ADR 0209): its own place.
        "location last lat=10.000 lon=30.000 mock=true",
        "location requested",
    ] {
        assert!(r.iter().any(|l| l == want), "{want:?} missing in {r:?}");
    }
    assert!(r.iter().any(|l| l.starts_with("map view ")), "{r:?}");
    assert!(!r.iter().any(|l| l.contains(" failed ")), "{r:?}");
    // Updates keep coming without a GNSS device, each at the app's place.
    for u in env.wait_updates(PACKAGE, 3, Duration::from_secs(60)) {
        assert_eq!(u, "location update lat=10.000 lon=30.000 mock=true");
    }
    // The second app, at the same time: its own place, approximate (a grid
    // of about 2 km and an offset, so within a few hundredths of a degree).
    let r2 = env.wait_report_of(SECOND, "done", Duration::from_secs(120));
    println!("second app: {r2:?}");
    assert!(r2.iter().any(|l| l == "location requested"), "{r2:?}");
    let last = r2
        .iter()
        .find(|l| l.starts_with("location last lat="))
        .unwrap_or_else(|| panic!("no last location: {r2:?}"));
    let near = |(lat, lon): (f64, f64)| (lat - 40.0).abs() < 0.1 && (lon - 30.0).abs() < 0.1;
    assert!(near(position(last)), "{last}");
    for u in env.wait_updates(SECOND, 3, Duration::from_secs(60)) {
        assert!(near(position(&u)), "{u}");
    }
    // sysd decided both as direct requests: the access of each, the
    // indicator on each window (ADR 0145) and what the picker says.
    let served = |p: &str| env.events("location_served", p);
    assert!(served(PACKAGE).iter().all(|l| l.contains("access=Fine")));
    assert!(!served(SECOND).is_empty());
    assert!(served(SECOND).iter().all(|l| l.contains("access=Coarse")));
    assert!(env.events("location_served_by_other", PACKAGE).is_empty());
    assert!(env.events("location_served_by_other", SECOND).is_empty());
    assert_eq!(location.uses(PACKAGE), LocationUses::DIRECT);
    assert_eq!(location.uses(SECOND), LocationUses::DIRECT);
    // While the updates last sysd is asked again for each app, which keeps
    // its indicator on, and no longer after the app's end.
    for p in [PACKAGE, SECOND] {
        let before = served(p).len();
        let end = Instant::now() + Duration::from_secs(60);
        while served(p).len() < before + 2 {
            assert!(Instant::now() < end, "{p} served {} times", served(p).len());
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    let _ = env.supervisor.stop(PACKAGE);
    let _ = env.supervisor.stop(SECOND);
    std::thread::sleep(Duration::from_secs(10));
    let after = (served(PACKAGE).len(), served(SECOND).len());
    std::thread::sleep(Duration::from_secs(12));
    assert_eq!(
        (served(PACKAGE).len(), served(SECOND).len()),
        after,
        "served after the end"
    );
    // Without the location permission (taken back as on the app's page in
    // the manager) the request is refused as microG refuses it, and nothing
    // is served.
    env.supervisor
        .set_permission(SECOND, "android.permission-group.LOCATION", false)
        .expect("take the location back");
    let seen = env.reports_of(SECOND).len();
    let before = served(SECOND).len();
    env.supervisor
        .start(SECOND)
        .expect("start the second app again");
    let end = Instant::now() + Duration::from_secs(120);
    let failed = loop {
        let r = env.reports_of(SECOND);
        if let Some(l) = r[seen..].iter().find(|l| l.starts_with("location failed ")) {
            break l.clone();
        }
        assert!(Instant::now() < end, "no refusal: {:?}", &r[seen..]);
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(failed.contains("SecurityException"), "{failed}");
    assert_eq!(served(SECOND).len(), before);
    let _ = env.supervisor.stop(SECOND);
}

/// The id of the view with the focus in `package`'s windows.
fn focused_id(server: &SystemServer, package: &str) -> Option<String> {
    let views = server.dump_views(package, Duration::from_secs(10)).ok()?;
    let views = String::from_utf8_lossy(&views);
    let view = views.lines().find(|l| l.contains(":isFocused()=4,true"))?;
    let id = &view[view.find("mID=")? + 4..];
    let id = &id[id.find(',')? + 1..];
    Some(id[..id.find(' ')?].to_string())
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
    let server = env.supervisor.system_server().expect("the system server");
    while !env.steps()[before..].iter().any(|s| s == "CookiesClearing") {
        assert!(
            Instant::now() < end,
            "the button was not pressed; focused: {:?}",
            focused_id(&server, microg::GMS)
        );
        // The focus again each time: the app's window drops one it gets
        // before it is added. The first key only ends touch mode, and
        // another button may leave the screen: Enter goes to this one only.
        let on_it = focused_id(&server, microg::GMS).is_some_and(|id| id == "id/next_button");
        let key = Gesture::Key {
            code: if on_it { ENTER } else { TAB },
            modifiers: vec![],
        };
        for gesture in [Gesture::Focus(true), key] {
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
