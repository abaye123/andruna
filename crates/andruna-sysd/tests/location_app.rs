//! The `location` service and the location runtime permissions through the
//! real guest (ADR 0136): the test APK (tests/location-app, targetSdk 36)
//! starts without the permissions, so the service refuses it; it asks with
//! `requestPermissions`, and this test answers sysd's permission dialog as
//! the manager would.
//!
//! 1. Don't allow: every position call throws SecurityException.
//! 2. Approximate location only (`CoarseActivity`), with a location chosen
//!    by hand for the app in the dialog (the manager's "choose a location"),
//!    allowed only this time: the listener, `getCurrentLocation` and a
//!    pending intent get that location, marked as mock, coarsened to about
//!    2 km. The grant ends with the process.
//! 3. Allow, no manual location: Windows' position when Windows has one on
//!    this PC (marked not mock), else no position.
//! 4. A location chosen for all apps: the precise point, with no question.
//!    Then a location chosen for the app while it listens with a ten-minute
//!    interval reaches the listener at once (ADR 0153).
//!
//! In every run the `gps` provider exists (ADR 0210). On a PC without a
//! GNSS device it serves what the others serve (the permission, the
//! coarsening and the chosen locations apply), its properties say so and
//! `android.hardware.location.gps` stays undeclared; with precise location,
//! satellite status and NMEA listeners are taken and never called, and a
//! location foreground service that asks `gps` before `startForeground`
//! (as a common tracking plugin does) gets into the foreground with a
//! position instead of timing out. With a GNSS device `gps` serves
//! satellite fixes only, as before.
//!
//! Needs what crates/andruna-sysd/tests/audio_app.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, ManualLocation, WindowsLocation, choice};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.location";
const FINE: &str = "android.permission.ACCESS_FINE_LOCATION";
const COARSE: &str = "android.permission.ACCESS_COARSE_LOCATION";

fn framework_missing(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The app's events in sysd's log: "location-app: <event> at <ms> ms".
fn events(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| {
            let s = l.split("location-app: ").nth(1)?;
            Some(s.rsplit_once(" at ")?.0.to_string())
        })
        .collect()
}

/// How a run's permission dialog is answered.
enum Answer {
    /// No dialog is expected.
    None,
    /// `choice`; with a location, the manager saved it for the app first
    /// (the dialog's "choose a location").
    Choice(u16, Option<ManualLocation>, &'static [&'static str]),
}

/// Starts `activity` (the launcher activity when None), answers its
/// permission dialog, waits for "done" and stops it; returns the run's
/// events and the dialog's note on Windows' position. With `push`, that
/// location is chosen for the app by hand once its long-interval listener
/// has its first update.
fn run(
    sup: &Arc<Supervisor>,
    log_file: &Path,
    activity: Option<&str>,
    answer: Answer,
    push: Option<&ManualLocation>,
) -> (Vec<String>, Option<WindowsLocation>) {
    let mut pushed = push.is_none();
    let before = events(&std::fs::read_to_string(log_file).unwrap_or_default()).len();
    let (pid, _) = match activity {
        Some(a) => sup.start_activity(PACKAGE, a),
        None => sup.start(PACKAGE),
    }
    .expect("start");
    let me = std::process::id();
    let t = Instant::now();
    let mut note = None;
    let mut answered = matches!(answer, Answer::None);
    let mut seen = Vec::new();
    while t.elapsed() < Duration::from_secs(360) {
        if !answered {
            let (_, claimed) = sup.dialogs().wait(me, Duration::from_millis(200));
            if let Some(c) = claimed {
                let Answer::Choice(ch, manual, perms) = &answer else {
                    unreachable!()
                };
                assert_eq!(c.package, PACKAGE);
                let DialogBody::Permission(p) = &c.body else {
                    panic!("not a permission dialog: {:?}", c.body);
                };
                assert_eq!(p.group, "android.permission-group.LOCATION");
                assert_eq!(p.permissions, perms.to_vec());
                assert!(p.one_time, "location offers \"only this time\"");
                note = Some(p.windows_location);
                sup.dialogs().shown(me, c.id).unwrap();
                if let Some(m) = manual {
                    sup.location().set_manual(PACKAGE, Some(m.clone())).unwrap();
                }
                sup.dialogs().finish(me, c.id, *ch).unwrap();
                answered = true;
            }
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
        let log = std::fs::read_to_string(log_file).unwrap_or_default();
        assert!(
            !log.contains(&format!("event=app_crashed package={PACKAGE}")),
            "the app crashed:\n{log}"
        );
        seen = events(&log).split_off(before);
        if !pushed && seen.iter().any(|e| e.starts_with("push first ")) {
            sup.location().set_manual(PACKAGE, push.cloned()).unwrap();
            pushed = true;
        }
        if seen.iter().any(|e| e == "done") {
            break;
        }
    }
    for e in &seen {
        println!("  {e}");
    }
    assert!(answered, "no permission dialog; seen {seen:?}");
    assert!(seen.iter().any(|e| e == "done"), "no `done`; seen {seen:?}");
    sup.stop(PACKAGE).expect("stop");
    assert!(
        sup.wait_exit(PACKAGE, pid, Duration::from_secs(30))
            .is_some(),
        "the app did not end"
    );
    (seen, note)
}

fn find<'a>(seen: &'a [String], prefix: &str) -> &'a str {
    seen.iter()
        // "last " is not "last before ".
        .find(|e| e.starts_with(prefix) && (prefix != "last " || !e.starts_with("last before")))
        .unwrap_or_else(|| panic!("no `{prefix}`; seen {seen:?}"))
}

/// The value after `key=` in `line`.
fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split(' ')
        .find_map(|w| w.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("no {key}= in `{line}`"))
}

/// What the `gps` provider says on start: whether it exists, the feature
/// and its properties (ADR 0210).
fn gps_on_start(seen: &[String], gnss: bool) {
    let want = if gnss {
        "gps exists=true feature=true accuracy=1 power=3 satellite=true network=false \
         altitude=true speed=true bearing=true"
    } else {
        "gps exists=true feature=false accuracy=2 power=1 satellite=false network=true \
         altitude=false speed=false bearing=false"
    };
    assert_eq!(find(seen, "gps exists="), want);
}

/// The tracking foreground service got into the foreground (type
/// location) and stopped; returns what its first `gps` update was.
fn tracker(seen: &[String]) -> &str {
    let l = find(seen, "fgs ");
    l.strip_prefix("fgs foreground type 8; update ")
        .unwrap_or_else(|| panic!("the location service did not get into the foreground: {l}"))
}

fn num(line: &str, key: &str) -> f64 {
    field(line, key).parse().unwrap()
}

/// Meters between a reported position and `m`.
fn meters_from(line: &str, m: &ManualLocation) -> f64 {
    let (lat, lon) = (num(line, "lat"), num(line, "lon"));
    let x = (lon - m.longitude()).to_radians() * ((lat + m.latitude()) / 2.0).to_radians().cos();
    let y = (lat - m.latitude()).to_radians();
    (x * x + y * y).sqrt() * 6_371_000.0
}

#[test]
fn location_is_asked_for_and_served_through_sysd() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system: PathBuf = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return;
    };
    let Some(sm_cfg) = ServiceManagerConfig::in_system_root(
        std::env::var_os("ANDRUNA_ELF")
            .map(PathBuf::from)
            .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
        &system,
    )
    .filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-location-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.location.{}",
        std::process::id()
    ))
    .unwrap();
    let _sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    assert!(binder.servicemanager_ready());
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
    let sup = Arc::new(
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
    sup.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\location-app\location.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    let log_file = root.join("sysd.log");
    // What Windows tells on this PC decides what run 3 can expect.
    let windows = sup
        .location()
        .windows_location(andruna_sysd::location::PROBE_TIMEOUT);
    println!("Windows' location on this PC: {windows:?}");
    let windows_has_position =
        matches!(windows, WindowsLocation::Available | WindowsLocation::Rough);
    let gnss = andruna_sysd::location::gnss_present();
    println!("GNSS device on this PC: {gnss}");

    // 1. Denied: the service refuses every position.
    println!("first run (Don't allow):");
    let (seen, note) = run(
        &sup,
        &log_file,
        None,
        Answer::Choice(choice::DENY, None, &[FINE, COARSE]),
        None,
    );
    // The dialog tells what Windows has (a later look may differ in kind
    // of position, not in whether a manual choice is offered).
    assert_eq!(
        note.map(WindowsLocation::offers_manual),
        Some(windows.offers_manual()),
        "{note:?}"
    );
    assert_eq!(
        find(&seen, "permission fine="),
        "permission fine=denied coarse=denied"
    );
    let providers = find(&seen, "providers ");
    assert!(
        providers.starts_with("providers [passive, gps, network, fused]"),
        "{providers}"
    );
    assert!(providers.ends_with("feature=true"), "{providers}");
    gps_on_start(&seen, gnss);
    assert_eq!(
        find(&seen, "gps update "),
        "gps update threw SecurityException"
    );
    assert_eq!(
        find(&seen, "last before "),
        "last before threw SecurityException"
    );
    assert_eq!(
        find(&seen, "result "),
        format!("result 9 {FINE}=denied {COARSE}=denied")
    );
    assert_eq!(find(&seen, "last "), "last threw SecurityException");
    assert_eq!(find(&seen, "update "), "update threw SecurityException");
    assert_eq!(find(&seen, "current "), "current threw SecurityException");
    assert_eq!(find(&seen, "pending "), "pending threw SecurityException");

    // 2. Approximate only, a location chosen by hand, only this time.
    println!("second run (approximate, a chosen location, Only this time):");
    let haifa = ManualLocation::from_degrees(32.7940, 34.9896, 3_000, "Haifa, Israel").unwrap();
    let (seen, _) = run(
        &sup,
        &log_file,
        Some("org.andruna.location.CoarseActivity"),
        Answer::Choice(choice::ALLOW_ONCE, Some(haifa.clone()), &[COARSE]),
        None,
    );
    assert_eq!(find(&seen, "result "), format!("result 9 {COARSE}=granted"));
    // Without a change the long-interval listener gets nothing more.
    assert_eq!(find(&seen, "push second "), "push second timeout");
    assert_eq!(
        find(&seen, "permission after "),
        "permission after fine=denied coarse=granted"
    );
    // Asked before the dialog, with no location chosen yet: as Windows'
    // switch is.
    let on = (windows != WindowsLocation::Off).to_string();
    let providers = find(&seen, "providers ");
    assert_eq!(field(providers, "location"), on, "{providers}");
    assert_eq!(field(providers, "network"), on, "{providers}");
    for what in ["update ", "current ", "pending "] {
        let l = find(&seen, what);
        assert_eq!(field(l, "mock"), "true", "{l}");
        assert!(num(l, "acc") >= 3_000.0, "{l}");
        let d = meters_from(l, &haifa);
        // Coarsened: a 2 km grid and a random offset, not the point itself.
        assert!(d > 0.5 && d < 8_000.0, "{d} m: {l}");
    }
    assert_eq!(field(find(&seen, "update "), "provider"), "network");
    assert_eq!(field(find(&seen, "current "), "provider"), "fused");
    // gps without satellites: the same coarsened chosen location.
    let l = find(&seen, "gps update ");
    if gnss {
        assert!(!l.contains("mock=true"), "{l}");
    } else {
        assert_eq!(field(l, "provider"), "gps", "{l}");
        assert_eq!(field(l, "mock"), "true", "{l}");
        assert!(num(l, "acc") >= 3_000.0, "{l}");
        let d = meters_from(l, &haifa);
        assert!(d > 0.5 && d < 8_000.0, "{d} m: {l}");
    }
    // Only with precise location.
    assert!(!seen.iter().any(|e| e.starts_with("fgs ")), "{seen:?}");
    let rec = store.get(PACKAGE).unwrap();
    assert!(
        !rec.runtime.is_granted(COARSE),
        "the grant ended with the process"
    );
    sup.location().set_manual(PACKAGE, None).unwrap();

    // 3. Allowed, Windows' own position.
    println!("third run (Allow, Windows' position):");
    let (seen, note) = run(
        &sup,
        &log_file,
        None,
        Answer::Choice(choice::ALLOW, None, &[FINE, COARSE]),
        None,
    );
    assert_eq!(
        note.map(WindowsLocation::offers_manual),
        Some(windows.offers_manual())
    );
    assert_eq!(
        find(&seen, "result "),
        format!("result 9 {FINE}=granted {COARSE}=granted")
    );
    gps_on_start(&seen, gnss);
    assert_eq!(find(&seen, "gnss "), "gnss status=true nmea=true calls=0");
    let fgs = tracker(&seen).to_string();
    let mut what = vec!["update ", "current "];
    if !gnss {
        what.push("gps update ");
    }
    for what in what {
        let l = find(&seen, what);
        if windows_has_position {
            assert_eq!(field(l, "mock"), "false", "{l}");
            assert!(num(l, "acc") > 0.0, "{l}");
        } else {
            assert!(l.ends_with("none") || l.ends_with("timeout"), "{l}");
        }
    }
    // Windows may take longer than the service waits.
    if !gnss && windows_has_position && fgs != "none" {
        assert_eq!(field(&fgs, "provider"), "gps", "{fgs}");
        assert_eq!(field(&fgs, "mock"), "false", "{fgs}");
    }

    // 4. A location for all apps: the precise point, no question.
    println!("fourth run (a location for all apps):");
    let tlv = ManualLocation::from_degrees(32.0853, 34.7818, 500, "Tel Aviv-Yafo, Israel").unwrap();
    sup.location().set_manual("", Some(tlv.clone())).unwrap();
    // Then, while a listener with a ten-minute interval waits, a location
    // chosen for the app alone (ADR 0153).
    let jerusalem =
        ManualLocation::from_degrees(31.7683, 35.2137, 800, "Jerusalem, Israel").unwrap();
    let (seen, note) = run(&sup, &log_file, None, Answer::None, Some(&jerusalem));
    assert_eq!(note, None);
    assert_eq!(
        find(&seen, "permission fine="),
        "permission fine=granted coarse=granted"
    );
    // A chosen location turns the providers on, also with Windows' off.
    let providers = find(&seen, "providers ");
    assert_eq!(field(providers, "location"), "true", "{providers}");
    assert_eq!(field(providers, "network"), "true", "{providers}");
    assert!(find(&seen, "last ").contains("mock=true"));
    let mut what = vec!["update ", "current ", "pending "];
    if !gnss {
        what.push("gps update ");
    }
    for what in what {
        let l = find(&seen, what);
        assert_eq!(field(l, "mock"), "true", "{l}");
        assert_eq!(num(l, "acc"), 500.0, "{l}");
        assert!(meters_from(l, &tlv) < 0.1, "{l}");
    }
    // The tracking service: in the foreground, and on a PC without GNSS
    // its gps listener gets the chosen point with its own accuracy.
    let fgs = tracker(&seen);
    if !gnss {
        assert_eq!(field(fgs, "provider"), "gps", "{fgs}");
        assert_eq!(num(fgs, "acc"), 500.0, "{fgs}");
        assert!(meters_from(fgs, &tlv) < 0.1, "{fgs}");
    }
    assert_eq!(find(&seen, "gnss "), "gnss status=true nmea=true calls=0");
    // The listener had the all-apps point first, then the app's own at
    // once, not after its ten-minute interval.
    let l = find(&seen, "push first ");
    assert!(meters_from(l, &tlv) < 0.1, "{l}");
    let l = find(&seen, "push second ");
    assert!(
        !l.ends_with("timeout"),
        "the chosen location did not reach the listener: {l}"
    );
    assert_eq!(field(l, "mock"), "true", "{l}");
    assert!(meters_from(l, &jerusalem) < 0.1, "{l}");
    sup.location().set_manual(PACKAGE, None).unwrap();
    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(log.contains("event=location_served package=org.andruna.location access=Coarse"));
    assert!(log.contains("event=location_served package=org.andruna.location access=Fine"));
}
