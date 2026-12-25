//! The system services apps ask for by name (ADR 0139), end to end from
//! an app (`tests/services-app`): each manager is non-null and answers as
//! a PC without the hardware where that applies (no vibrator, sensors
//! or telephony), and with the PC's own state where Andruna has
//! it (the battery, Windows' dark theme and languages). The app also makes
//! system server calls apps make that took the unsupported path before
//! (its own services bound, component states, orientation, task
//! description, process state and exit reasons of ADR 0142) and reports
//! their answers. Last, it opens all files access settings: this test
//! allows it in sysd's dialog as the manager would, and a new process of
//! the app sees the answer kept (ADR 0146). In between it starts implicit
//! intents no installed app handles: they reach sysd's handoff to
//! Windows' handlers (ADR 0160), which this test observes instead of
//! starting a browser. It also reads platform values whose absence ended
//! apps: ANDROID_ID, the package installer, the network interfaces (ADR
//! 0185) and the restrictions manager, and it catches the
//! StackOverflowError of endless recursion in compiled code (ADR 0205).
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, choice};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const ACCOUNT: &str = "user@example.org";
const PACKAGE: &str = "org.andruna.services";
const ALL_FILES: &str = "android.permission.MANAGE_EXTERNAL_STORAGE";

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

/// The app's "services: " reports in sysd's log, after byte `from`.
fn reports(log: &Path, from: usize) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let text = text.get(from..).unwrap_or_default();
    let pkg = format!("package={PACKAGE} ");
    text.lines()
        .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
        .filter_map(|l| {
            let i = l.find("): services: ")? + "): services: ".len();
            let v = &l[i..];
            Some(v.strip_suffix('"').unwrap_or(v).to_string())
        })
        .collect()
}

/// Runs the services app to its "done" report and returns its reports,
/// with andruna_inputd beside servicemanager (when it is built) or without
/// it, so the system server's own `input` answers (ADR 0154). None when
/// skipped. sysd's log is one per process, so the runs share the first
/// run's log and each reads the part written after it started.
fn run_app(with_inputd: bool) -> Option<Vec<String>> {
    let (art, _) = common::guest()?;
    let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return None;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return None;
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
        return None;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "andruna-sysd-system-services-{}-{}",
        std::process::id(),
        if with_inputd { "inputd" } else { "no-inputd" }
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    static LOG: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let log = LOG
        .get_or_init(|| {
            let _ = andruna_sysd::log::init(&root, "sysd");
            root.join("sysd.log")
        })
        .clone();
    let from = std::fs::read_to_string(&log).map_or(0, |t| t.len());
    eprintln!("log: {} (from byte {from})", log.display());
    let layout = Layout::new(root.clone());
    let config = common::host_config(&root, &art, true)?;
    common::stage_graphics(&system, &config.exe);
    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.system-services.{}.{with_inputd}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    let inputd = with_inputd
        .then(|| InputConfig::beside(&sm_cfg))
        .flatten()
        .map(|cfg| {
            InputServices::start(
                &binder,
                &cfg,
                &root.join("inputd-root"),
                &InputSetup::current(),
            )
            .expect("andruna_inputd starts")
        });
    // The user's Google account, made up: apps see it once it was chosen.
    andruna_sysd::gms::store::AccountStore::new(&root.join("system"))
        .with(|a| {
            a.clear();
            a.insert(
                andruna_ipc::account::Account::new(ACCOUNT, "com.google"),
                Default::default(),
            );
            ((), true)
        })
        .expect("the account is kept");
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
    // The URIs sysd hands to Windows, seen here instead of opened.
    let opened = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    {
        let opened = opened.clone();
        supervisor
            .uri_handoff()
            .set_opener(Arc::new(move |uri: &str| {
                opened.lock().unwrap().push(uri.to_string());
                Ok(())
            }));
    }
    // Andruna's own answers to settings intents, seen here instead of
    // shown: a sign-in that takes a while and adds an account.
    let told = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    {
        let (a, b) = (told.clone(), told.clone());
        supervisor
            .uri_handoff()
            .set_screens(andruna_sysd::uri::Screens {
                can_add_account: Box::new(|| true),
                add_account: Box::new(move |package| {
                    std::thread::sleep(Duration::from_millis(1500));
                    a.lock().unwrap().push(format!("{package} signed in"));
                    true
                }),
                notice: Box::new(move |package, key| {
                    b.lock().unwrap().push(format!("{package} {key}"));
                }),
            });
    }
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\services-app\services.apk");
    store.install(&[apk]).expect("install");

    let (pid, _) = supervisor.start(PACKAGE).expect("start");
    let end = Instant::now() + Duration::from_secs(180);
    let me = std::process::id();
    let mut dialogs = 0;
    let mut account_dialogs = 0;
    let r = loop {
        // The all files access dialog, answered as the manager would.
        let (_, claimed) = supervisor.dialogs().wait(me, Duration::from_millis(50));
        if let Some(c) = claimed {
            assert_eq!(c.package, PACKAGE);
            if let DialogBody::Accounts(a) = &c.body {
                assert_eq!(a.names, [ACCOUNT]);
                // Closed the first time, chosen the second.
                let answer = if account_dialogs == 0 {
                    choice::DISMISSED
                } else {
                    choice::account(0)
                };
                account_dialogs += 1;
                supervisor.dialogs().shown(me, c.id).unwrap();
                supervisor.dialogs().finish(me, c.id, answer).unwrap();
                continue;
            }
            let DialogBody::Permission(p) = &c.body else {
                panic!("not a permission dialog: {:?}", c.body);
            };
            assert_eq!(p.group, ALL_FILES);
            assert_eq!(p.permissions, vec![ALL_FILES.to_string()]);
            assert!(!p.one_time);
            supervisor.dialogs().shown(me, c.id).unwrap();
            supervisor
                .dialogs()
                .finish(me, c.id, choice::ALLOW)
                .unwrap();
            dialogs += 1;
        }
        let r = reports(&log, from);
        if r.iter().any(|l| l == "done") {
            break r;
        }
        assert!(Instant::now() < end, "the app did not finish: {r:?}");
    };
    assert_eq!(dialogs, 1, "one all files access dialog");
    for l in &r {
        println!("  {l}");
    }
    let accounts: Vec<_> = r
        .iter()
        .filter(|l| l.starts_with("choose_account "))
        .collect();
    assert_eq!(
        accounts,
        [
            "choose_account resolve=android sees=0",
            "choose_account code=0 name=null type=null sees=0",
            "choose_account resolve=android sees=0",
            &format!("choose_account code=-1 name={ACCOUNT} type=com.google sees=1"),
        ]
    );
    uri_handoff(&r, &opened);
    // Which sites and addresses an app opens is not in the log.
    let text = std::fs::read_to_string(&log).unwrap();
    let handed: Vec<&str> = text[from..]
        .lines()
        .filter(|l| l.contains("event=uri_handoff "))
        .collect();
    assert_eq!(handed.is_empty(), opened.lock().unwrap().is_empty());
    for l in handed {
        assert!(
            !l.contains("example.org") && !l.contains("google.com"),
            "{l}"
        );
    }
    assert_eq!(
        *told.lock().unwrap(),
        ["settings_usage_access", "settings_battery", "signed in"]
            .map(|t| format!("{PACKAGE} {t}"))
    );
    // The answer is kept with the package and announced to a new process.
    let rec = store.get(PACKAGE).expect("installed");
    assert_eq!(
        rec.runtime.allowed_ops,
        vec!["android:manage_external_storage".to_string()]
    );
    assert!(!rec.runtime.granted.iter().any(|p| p == ALL_FILES));
    supervisor.stop(PACKAGE).expect("stop");
    assert!(
        supervisor
            .wait_exit(PACKAGE, pid, Duration::from_secs(30))
            .is_some(),
        "the app did not end"
    );
    supervisor
        .start_activity(PACKAGE, "org.andruna.services.AllFilesCheckActivity")
        .expect("start the check activity");
    let end = Instant::now() + Duration::from_secs(120);
    let checked = loop {
        let r = reports(&log, from);
        if r.iter().any(|l| l == "check_done") {
            break r;
        }
        assert!(Instant::now() < end, "the check did not finish: {r:?}");
        std::thread::sleep(Duration::from_millis(50));
    };
    // MODE_ALLOWED.
    assert!(
        checked
            .iter()
            .any(|l| l == "all_files_check mode=0 manager=true"),
        "{checked:?}"
    );
    // The locales the first process set are kept: the new process starts
    // with them (ADR 0139).
    assert!(
        checked
            .iter()
            .any(|l| l == "locale_check process=he-IL activity=he-IL"),
        "{checked:?}"
    );
    // The file the app moved to Download is where the user finds it.
    let downloads = supervisor.user_folders().folder_of(PACKAGE, "Download");
    let kept = downloads.unwrap().join("andruna-kept.txt");
    assert_eq!(std::fs::read(&kept).unwrap(), b"kept");
    supervisor.shutdown();
    drop(inputd);
    drop(sm);
    Some(r)
}

#[test]
fn every_service_apps_ask_for_by_name_answers() {
    let Some(r) = run_app(true) else {
        return;
    };
    with_inputd(&r);
    // Without andruna_inputd the system server's own `input` answers, as
    // Android always has one: no devices, the default velocity tracker
    // strategy, and `VelocityTracker.obtain()` does not throw (ADR 0154).
    // One test, as the runs share sysd's log.
    let r = run_app(false).expect("the second run is not skipped");
    for want in ["input devices=false", "velocity_tracker moving_right=true"] {
        assert!(r.iter().any(|l| l == want), "{want:?} missing in {r:?}");
    }
}

/// The app's implicit intents (ADR 0160): what it saw and what sysd
/// would have opened, against Windows' handlers on this PC.
fn uri_handoff(r: &[String], opened: &std::sync::Mutex<Vec<String>>) {
    const HANDLER: &str = "org.andruna.windowshandlers";
    const ANF: &str = "android.content.ActivityNotFoundException";
    let https = andruna_sysd::uri::windows_handler("https").is_some();
    let mailto = andruna_sysd::uri::windows_handler("mailto").is_some();
    let calendar = andruna_sysd::uri::windows_handler(".ics").is_some();
    let seen = |has: bool| if has { (HANDLER, "ok") } else { ("null", ANF) };
    let (event_resolve, event_start) = seen(calendar);
    let (web_resolve, web_start) = seen(https);
    let (mail_resolve, mail_start) = seen(mailto);
    for want in [
        format!(
            "uri_view resolve={web_resolve} query={} labeled={https} start={web_start}",
            u8::from(https)
        ),
        format!("uri_custom_tabs services=0 bound=false start={web_start}"),
        format!("uri_market resolve={web_resolve} start={web_start}"),
        format!("uri_mailto resolve={mail_resolve} start={mail_start}"),
        // An event for Windows' calendar.
        format!("uri_event resolve={event_resolve} start={event_start}"),
        // Windows Settings' page (ADR 0186), and what has none.
        format!("uri_settings resolve={HANDLER} start=ok"),
        format!("uri_settings_none resolve=null start={ANF}"),
        format!("uri_settings_access USAGE_ACCESS_SETTINGS resolve={HANDLER} start=ok"),
        format!("uri_settings_access MANAGE_UNKNOWN_APP_SOURCES resolve={HANDLER} start=ok"),
        format!(
            "uri_settings_access REQUEST_IGNORE_BATTERY_OPTIMIZATIONS resolve={HANDLER} start=ok"
        ),
        format!("uri_settings_own resolve=null start={ANF}"),
        // Never a call without the user; never Android's own or denied
        // schemes; an unknown scheme as on a phone without an app for it.
        format!("uri_call resolve=null start={ANF}"),
        // A file: URI leaving the app fails in the app first (StrictMode of
        // apps targeting API 24 and later), before any resolution.
        "uri_file resolve=null start=android.os.FileUriExposedException".to_string(),
        format!("uri_denied resolve=null start={ANF}"),
        format!("uri_none resolve=null query=0 start={ANF}"),
    ] {
        assert!(r.contains(&want), "{want:?} missing in {r:?}");
    }
    // An unknown page, and an account of a type nobody adds.
    let none = r.iter().filter(|l| l.starts_with("uri_settings_none "));
    assert!(none.clone().count() == 2 && none.clone().all(|l| l.contains("resolve=null")));
    let mut expected = Vec::new();
    if https {
        expected.extend([
            "https://example.org/andruna-test?q=a%20b",
            "https://example.org/custom-tab",
            "https://play.google.com/store/apps/details?id=org.andruna.services",
        ]);
    }
    if mailto {
        expected.push("mailto:a@example.org?subject=Hi%20there");
    }
    expected.push("ms-settings:bluetooth");
    expected.sort();
    // sysd opens on a thread of its own: wait for it.
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let (events, mut got): (Vec<String>, Vec<String>) = opened
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .partition(|u| u.ends_with(".ics"));
        got.sort();
        if (got == expected && events.len() == usize::from(calendar)) || Instant::now() > end {
            assert_eq!(got, expected, "the URIs sysd would have opened");
            assert_eq!(events.len(), usize::from(calendar), "{events:?}");
            for file in events {
                let text = std::fs::read_to_string(file).expect("the event's file");
                for line in [
                    "DTSTART:20261224T090000Z\r\n",
                    "DTEND:20261224T100000Z\r\n",
                    "SUMMARY:\u{5e4}\u{5d2}\u{5d9}\u{5e9}\u{5d4}\r\n",
                ] {
                    assert!(text.contains(line), "{line:?} missing in {text}");
                }
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Windows Hello as the app sees it (ADR 0169), against what Windows
/// reports on this PC: the device is secure with a Windows Hello PIN; its
/// face or fingerprint is BIOMETRIC_WEAK, never STRONG; a key bound to the
/// user's authentication is refused until a verification (none happens
/// here: no prompt is shown), and a key for a strong biometric alone
/// cannot be made.
fn windows_hello(r: &[String]) {
    use andruna_ipc::broker::hello;
    use andruna_sysd::hello::{Verifier, WindowsVerifier};
    let line = |p: &str| {
        r.iter()
            .find(|l| l.starts_with(p))
            .unwrap_or_else(|| panic!("no {p:?} in {r:?}"))
            .clone()
    };
    let v = WindowsVerifier;
    let available = v.availability() == hello::AVAILABLE;
    let (sensors, enrolled) = v.biometrics();
    eprintln!("Windows Hello available={available} sensors={sensors} enrolled={enrolled}");
    assert_eq!(
        line("keyguard "),
        format!("keyguard locked=false secure={available}")
    );
    let bio = line("biometric ");
    let key = line("auth_key ");
    eprintln!("{bio}\n{key}");
    if available {
        let weak = if enrolled != 0 {
            0
        } else if sensors != 0 {
            11
        } else {
            12
        };
        assert_eq!(
            bio,
            format!("biometric weak={weak} strong=12 credential=0 strong_or_credential=0")
        );
        assert!(
            key.starts_with("auth_key timed=init:UserNotAuthenticatedException per_use=use:"),
            "{key}"
        );
        assert!(
            key.contains("/KeyStoreException biometric_only=")
                && key.ends_with("/IllegalStateException"),
            "{key}"
        );
    } else {
        assert!(bio.contains(" strong=12 credential="), "{bio}");
        assert!(!bio.contains(" credential=0"), "{bio}");
        // As on a device without a secure lock screen: the key's parameters
        // are refused.
        let refused = "setup:InvalidAlgorithmParameterException/IllegalStateException";
        assert_eq!(
            key,
            format!("auth_key timed={refused} per_use={refused} biometric_only={refused}")
        );
    }
}

fn with_inputd(r: &[String]) {
    let line = |name: &str| -> &str {
        r.iter()
            .find(|l| l.starts_with(&format!("{name} ")))
            .unwrap_or_else(|| panic!("no {name} in {r:?}"))
    };
    // The app runs with its own locales at once: its process and its
    // activity get them, with the layout direction of Hebrew, and
    // ACTION_LOCALE_CHANGED. Whether the activity's onConfigurationChanged
    // ran ("changed=") is not checked yet (docs/plan/quality-debt.md).
    let locale = r
        .iter()
        .find(|l| l.starts_with("locale "))
        .unwrap_or_else(|| panic!("no locale in {r:?}"));
    assert!(
        locale.starts_with(
            "locale system=set app_before=[] app_after=[he-IL] process=he-IL activity=he-IL rtl=true "
        ) && locale.ends_with(" broadcast=true"),
        "{locale:?}"
    );
    // The sensor service lists the sensors Windows reports on this PC
    // (ADR 0167), through sysd's broker channel.
    let present: Vec<i32> = andruna_sensors::host::present()
        .iter()
        .map(|p| p.info.kind)
        .collect();
    let accel = present.contains(&andruna_sensors::event::TYPE_ACCELEROMETER);
    let want = format!("sensor sensors={} accelerometer={accel}", present.len());
    assert!(r.contains(&want), "{want:?} missing in {r:?}");
    // Stack overflows of compiled code, through Windows' exception
    // dispatch in ART's gap (ADR 0205).
    let overflow = line("stack_overflow");
    assert!(
        overflow.starts_with("stack_overflow compiled=5 "),
        "{overflow:?}"
    );
    let interfaces = line("interfaces");
    assert!(
        interfaces.starts_with("interfaces lo=true named=true others="),
        "{interfaces:?}"
    );
    // Public APIs made of generated or library sources (FrameworkApis.java):
    // what a device without the hardware or the service answers, and the
    // parts that need neither work.
    for want in [
        "api_open_connection 200 hello",
        "api_battery_constants [2, 5, 2, 7]",
        "api_stats_log true/true/true",
        "api_media_parser android.media.mediaparser.WavParser audio/raw@8000 bytes=16000",
        "api_media_cas supported=false plugins=0",
        "api_media_cas_new threw android.media.MediaCasException$UnsupportedCasException: Unsupported casSystemId 63192",
        "api_media_descrambler_new threw android.media.MediaCasException$UnsupportedCasException: Unsupported CA_system_id 63192",
        "api_appsearch_parcel ns [a, b]",
        "api_mediastore_open threw java.io.FileNotFoundException: no media item content://media/external/file/2147483000",
        "api_fingerprint null",
        "api_identity_credential null",
        "api_secure_element called=false connected=false",
        "api_profiling null",
        "api_temperatures null",
        "api_sip null",
        // The contacts (ADR 0231) without the user's permission, which is
        // not held from install: refused, but for a MIME type.
        "contacts query=SecurityException contactables=SecurityException lookup=SecurityException status=SecurityException type=vnd.android.cursor.dir/phone_v2 legacy=SecurityException insert=SecurityException batch=SecurityException unknown=IllegalArgumentException",
    ] {
        assert!(r.iter().any(|l| l == want), "{want:?} missing in {r:?}");
    }
    assert!(
        !r.iter().any(|l| l.contains("Andruna: not built")),
        "a method that is not built was called: {r:?}"
    );
    // An app's install session (ADR 0211): created, its own, with a
    // random id.
    assert!(
        r.iter()
            .any(|l| l.starts_with("package_installer all=1 mine=1 create=session ")),
        "no install session: {r:?}"
    );
    for want in [
        "stdin open=true",
        "android_id valid=true stable=true",
        "restrictions empty=true provider=false",
        "accessibility enabled=false touch=false services=0 listener=true",
        "layout_inflater ok=true",
        "print jobs=0",
        // No spell checker: off, none listed, no session.
        "textservices enabled=false current=null checkers=0 session=null/null",
        "legacy_permission LegacyPermissionManager",
        "vibrator has=false",
        "vibrator_manager ids=0 default=false",
        // PHONE_TYPE_NONE, SIM_STATE_ABSENT.
        "phone type=0 sim=1 operator=[] country=[]",
        "captioning enabled=false scale=1.0",
        // No media.metrics service: the manager stays null, which media
        // libraries check for.
        "media_metrics null",
        // The download is the app's until it removes it (ADR 0220).
        "download enqueued=true known=true removed=1 left=0",
        // The default route only.
        "media_router routes=1",
        "role home_available=false browser_held=false",
        // The primary volume, in the app's own data (ADR 0146).
        "storage volumes=1 primary=mounted",
        "usagestats stats=0 inactive=false",
        // telephony.registry (ADR 0147): registrations accepted, and with
        // no modem no listener is called, not even with an initial state.
        "telephony_callback registered=true calls=0 legacy=0",
        // Precise phone state needs READ_PRECISE_PHONE_STATE.
        "telephony_precise threw java.lang.SecurityException",
        // No isub service: no subscriptions, nothing throws. Android
        // builds no CarrierConfigManager or ImsManager without the
        // telephony subscription and IMS features.
        "isub active=0 count=0 default_data=-1 changed=0",
        "carrier_config null",
        "telephony_ims null",
        // org.apache.http.legacy declared not required: on the class path.
        "apache_http loaded host=http://example.org:80 files=1",
        // netstats (ADR 0155): Windows' totals, no per-app counters
        // (UNSUPPORTED), no mobile interface, no recorded history.
        "netstats total_counted=true uid_rx=-1 mobile_rx=0",
        "netstats_device rx=0 tx=0",
    ] {
        assert!(r.iter().any(|l| l == want), "{want:?} missing in {r:?}");
    }
    windows_hello(r);
    // Camera2 lists the PC's cameras (ADR 0156): none on a PC without
    // one; a PC camera is offered as a back and a front camera (ADR 0151).
    let cameras = r
        .iter()
        .find_map(|l| l.strip_prefix("camera cameras="))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("no camera line in {r:?}"));
    if andruna_media::camera::panels().is_empty() {
        assert_eq!(cameras, 0, "{r:?}");
        assert!(
            r.iter().any(|l| l
                == "image_capture resolve=null start=android.content.ActivityNotFoundException"),
            "{r:?}"
        );
    } else {
        assert!(cameras >= 2, "{r:?}");
        // The camera app, which refuses an app that declares the camera
        // permission and does not have it.
        assert!(
            r.iter()
                .any(|l| l == "image_capture resolve=android start=java.lang.SecurityException"),
            "{r:?}"
        );
    }
    // The system server calls apps make that used to take the unsupported
    // path (java/services, ADR 0142).
    for want in [
        // IMPORTANCE_FOREGROUND while its activity is resumed.
        "memory importance=100 own=true",
        // The caller's own process only, as Android answers an app.
        "running count=1 own=true importance=100",
        // The PC's memory from sysinfo (GlobalMemoryStatusEx).
        "meminfo sane=true",
        // Debug.getMemoryInfo, from /proc/self/smaps.
        "debug_memory heaps=true total=true code=true grows=true held=1",
        // RESTRICT_BACKGROUND_STATUS_DISABLED.
        "data_saver status=1",
        "user_serial same=true other=null",
        // A manifest receiver, from the parsed package.
        "receiver_info name=org.andruna.services.ProbeReceiver exported=false",
        // Installed by Andruna, not by an installer app: null.
        "installer name=null",
        // A fresh install: no process of the package ended yet.
        "exit_reasons count=0",
        // SCREEN_ORIENTATION_UNSPECIFIED, then LANDSCAPE as asked.
        "orientation before=-1 set=0 after=-1",
        "task_description ok",
        // Two connections (two intents, each bound and unbound once) share
        // one instance; the first unbind keeps it, the last destroys it.
        "bind bound=true/true connected=true same=true created=1 alive_after_one=true unbinds=2 destroyed=true",
        // The manifest-disabled activity is found only while enabled; a
        // disabled service is not bound; an unknown class is refused.
        "component extra=0/1/0 state=0/1 disabled_service_bind=false unknown=IllegalArgumentException",
        "providers count=1",
        // A location permission comes first, as on Android.
        "location_extra threw java.lang.SecurityException",
        // The app makes its external files directory itself, in its own
        // data.
        "external_files dir",
        // The cache directory is always the system's to make
        // (StorageManager.mkdirs, through sysd): also again after the app
        // deleted it.
        "external_dirs deleted=true ok ok ok ok ok",
        // SIGNATURE_MATCH with itself, SIGNATURE_NO_MATCH with the platform.
        "signatures count=1 info=true archive=true sha=true other=false self=0 platform=-3",
        "receivers own=1 none=0 instant=false",
        "process_memory records=2",
        "cancellation cursor=true",
        // The drive's sizes; a package's are not measured.
        "storage_stats sane=true own=IOException",
        // UserHandle.getCacheAppGid: 10000 above the app's uid.
        "kernel_files mem=true cpu=true stat=EACCES inode=8 cache_group=10000",
        // Shared storage is mounted with Android's standard directories
        // (ADR 0146), Download in the app's folder in the user's (ADR
        // 0236).
        concat!(
            "shared_storage state=mounted download=true wrote=true moved=true names=true",
            " listed=true path=/sdcard/Download/andruna-kept.txt"
        ),
        // The app requests MANAGE_EXTERNAL_STORAGE, a signature permission
        // it does not hold; the app op is MODE_DEFAULT until the user
        // allows it: no access (ADR 0146).
        "all_files mode=3 manager=false permission=-1",
        // Allowed in the dialog: the settings page sets no result, and the
        // app op is MODE_ALLOWED when the result arrives and on resume.
        "all_files_result code=0 data=false manager=true",
        "all_files_resumed manager=true",
        // The Google sign-in of "add an account" (ADR 0202): RESULT_OK once
        // it ended with an account.
        "add_account resolve=org.andruna.windowshandlers",
        "add_account_result code=-1 waited=true",
        // What Android's init gives every process (issue 54).
        "environment unset=[] external=true",
        "app_ops_start own=0 during=true after=false proxy=0 proxying=true ended=true \
         other=SecurityException",
        "network_callback ok",
        "rectangle ok=true",
        "dex_load ok=true",
        // The default strategy from the input service (ADR 0154).
        "velocity_tracker moving_right=true",
        // Calls that wait for the service's answer, or whose answer is
        // never null on Android (AnsweredCalls.java, ADR 0052).
        "geocoder from=0 name=0 at_once=true",
        "health_stats measured=false other=SecurityException",
        "keyguard_dismiss answer=error",
        "prepare_credential password=prepared passkey=TYPE_NOT_SUPPORTED_ERROR",
        "running_services pid=true process=true started=false foreground=false clients=1 \
         since=true own=true none=0 gone=true",
        "user_restrictions user=0 app=0 other=SecurityException",
        "audio_routing routed=true listed=true",
        "media_router2 routes=1 system=true named=true volume=true/15 released=false \
         discovered=true",
        "profiles own=true",
        "window_id same=true",
        // Managers of what this device has nothing of, never null on a
        // phone (EmptyManagers.java, ADR 0139).
        "cross_profile targets=0 can=false/false other=SecurityException",
        "sensor_privacy camera=false microphone=false",
        "usb devices=0 accessories=null",
        "vpn asks=true answer=0",
        "game mode=1",
        "grammar own=0",
        "dropbox enabled=false entry=null",
        "fs_verity supported=false",
        // What an app sets for a call (CallAudio.java, ADR 0273); a phone
        // call's mode is not an app's to set.
        "call_mode modes=0,1,3,3,0 heard=[1, 3, 0]",
        "call_microphone muted=false,true,false heard=[true, false]",
        "call_device listed=true accepted=true speakerphone=true off=true",
        "call_bluetooth states=[2, 0] on=false",
    ] {
        assert!(r.iter().any(|l| l == want), "{want:?} missing in {r:?}");
    }
    // UI_MODE_TYPE_NORMAL; MODE_NIGHT_YES (2) exactly when the
    // configuration is night (Windows' dark app theme).
    let ui = line("uimode");
    assert!(ui.starts_with("uimode type=1 night="), "{ui}");
    assert_eq!(
        ui.contains("night=2"),
        ui.ends_with("config_night=true"),
        "{ui}"
    );
    // The system locales are the user's Windows languages, as sysd lists
    // them (ADR 0139): the configuration, the default locale list, Java's
    // and ICU's default locale, the layout direction and the resources the
    // app gets (its only translation is values-iw, Hebrew).
    let locales = andruna_sysd::locales::current();
    let first = &locales[0];
    let lang = andruna_sysd::locales::language(first);
    let rtl = matches!(
        lang.as_str(),
        "he" | "ar" | "fa" | "ur" | "yi" | "ps" | "sd" | "ug" | "dv" | "ckb"
    );
    let want = format!(
        "locales config=[{list}] default=[{list}] java={first} icu={first} dir={dir} string={string}",
        list = locales.join(","),
        dir = if rtl { "rtl" } else { "ltr" },
        string = if lang == "he" { "hebrew" } else { "default" },
    );
    assert_eq!(line("locales"), want);
    // The PC's battery (sysd's power line), or none on AC.
    let battery = line("batterymanager");
    assert!(battery.contains("sticky=true"), "{battery}");
    assert!(
        battery.contains("present=true") || battery.contains("level=100 scale=100 present=false"),
        "{battery}"
    );
}
