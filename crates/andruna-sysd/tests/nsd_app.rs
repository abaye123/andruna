//! Network service discovery through the real guest (ADR 0212), on
//! Windows' own mDNS responder, with two apps and the PC:
//!
//! - the advertiser (`tests/nsd-app` as `org.andruna.nsd`) gets a non-null
//!   NsdManager, sees a type Android refuses and a subtype registration
//!   fail, holds a multicast lock and registers "Andruna NSD app" of type
//!   `_andrunansd._tcp`, port 4711, with three attributes;
//! - this test registers "Andruna host <pid>" of the same type on Windows
//!   directly (andruna-nsd, as a program on the PC or another device would
//!   be seen), and finds and resolves the advertiser's service the same
//!   way;
//! - the peer (the same app as `org.andruna.nsd.peer`) discovers the type,
//!   resolves both services and follows the advertiser's with a service
//!   info callback;
//! - the advertiser is stopped: its registration is withdrawn with its
//!   process, the peer's discovery and callback report it lost, and so
//!   does this test's browse.
//!
//! Windows answers the PC's own queries through loopback, so no second
//! machine is needed; nothing binds UDP port 5353 and Windows' firewall
//! is not involved (the DNS Client service sends and receives).
//!
//! Needs what crates/andruna-sysd/tests/audio_app.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_nsd::service::Service;
use andruna_nsd::wire::{Event, Request, Response};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const APP: &str = "org.andruna.nsd";
const PEER: &str = "org.andruna.nsd.peer";
const TYPE: &str = "_andrunansd._tcp";
const NAME: &str = "Andruna NSD app";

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

/// The events of `role` in sysd's log: "nsd-app: <role> <event> at <ms> ms".
fn events(log: &str, role: &str) -> Vec<String> {
    let prefix = format!("nsd-app: {role} ");
    log.lines()
        .filter_map(|l| {
            let s = l.split(&prefix).nth(1)?;
            Some(s.rsplit_once(" at ")?.0.to_string())
        })
        .collect()
}

/// Waits up to `secs` for an event of `role` that starts with `want`;
/// returns the role's events so far.
fn wait_for(log_file: &Path, role: &str, want: &str, secs: u64) -> Vec<String> {
    let t = Instant::now();
    loop {
        let log = std::fs::read_to_string(log_file).unwrap_or_default();
        for p in [APP, PEER] {
            assert!(
                !log.contains(&format!("event=app_crashed package={p} ")),
                "{p} crashed:\n{log}"
            );
        }
        let seen = events(&log, role);
        if seen.iter().any(|e| e.starts_with(want)) {
            return seen;
        }
        if t.elapsed() > Duration::from_secs(secs) {
            panic!("no `{want}` from the {role} within {secs} s; seen {seen:?}");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn find<'a>(seen: &'a [String], prefix: &str) -> &'a str {
    seen.iter()
        .find(|e| e.starts_with(prefix))
        .unwrap_or_else(|| panic!("no `{prefix}`; seen {seen:?}"))
}

/// Waits for an event of the host's browse about `name`.
fn host_event(rx: &Receiver<Event>, name: &str, found: bool) -> bool {
    let end = Instant::now() + Duration::from_secs(30);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(Event::Found { name: n, .. }) if found && n == name => return true,
            Ok(Event::Lost { name: n, .. }) if !found && n == name => return true,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    false
}

#[test]
fn apps_register_discover_and_resolve_on_windows_mdns() {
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
        .join(format!("andruna-sysd-nsd-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.nsd.{}",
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
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\nsd-app");
    for (apk, package) in [("nsd.apk", APP), ("nsd-peer.apk", PEER)] {
        let report = store.install(&[dir.join(apk)]).expect("install");
        assert_eq!(report.record.package, package);
    }
    let log_file = root.join("sysd.log");

    // The PC side: a service registered on Windows directly, and a browse.
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let host = Service::new(
        move |b| {
            let _ = tx.lock().unwrap().send(Event::decode(&b).unwrap());
        },
        None,
    );
    let host_name = format!("Andruna host {}", std::process::id());
    let r = host.answer(Request::Register {
        id: 1,
        name: host_name.clone(),
        service_type: TYPE.into(),
        port: 4800,
        txt: vec![("from".into(), Some(b"host".to_vec()))],
    });
    assert!(matches!(r, Response::Registered { .. }), "{r:?}");
    assert_eq!(
        host.answer(Request::Browse {
            id: 2,
            service_type: TYPE.into(),
            iface: 0,
        }),
        Response::Status(0)
    );

    // The advertiser.
    let (app_pid, _) = sup.start(APP).expect("start the advertiser");
    let seen = wait_for(&log_file, "advertiser", "registered app", 90);
    for e in &seen {
        println!("  advertiser: {e}");
    }
    assert_eq!(find(&seen, "manager "), "manager true");
    // FAILURE_INTERNAL_ERROR, as Android answers a type it refuses and as
    // Andruna answers what Windows cannot advertise.
    assert_eq!(find(&seen, "bad type "), "bad type failed 0");
    assert_eq!(
        find(&seen, "registration failed subtype"),
        "registration failed subtype 0"
    );
    assert_eq!(find(&seen, "multicast "), "multicast held=true");
    let registered = find(&seen, "registered app name=")
        .strip_prefix("registered app name=")
        .unwrap()
        .to_string();
    assert!(registered.starts_with(NAME), "{registered}");

    // The PC finds and resolves the app's service.
    assert!(
        host_event(&rx, &registered, true),
        "the PC finds {registered}"
    );
    let r = host.answer(Request::Resolve {
        id: 3,
        name: registered.clone(),
        service_type: TYPE.into(),
        iface: 0,
    });
    let Response::Resolved(info) = r else {
        panic!("resolve: {r:?}")
    };
    println!("the PC resolved {info:?}");
    assert_eq!(info.port, 4711);
    let mut txt = info.txt.clone();
    txt.sort();
    assert_eq!(
        txt,
        vec![
            ("flag".to_string(), None),
            ("heb".to_string(), Some("שלום".as_bytes().to_vec())),
            ("path".to_string(), Some(b"/nsd".to_vec())),
        ]
    );

    // The peer.
    let (peer_pid, _) = sup.start(PEER).expect("start the peer");
    let seen = wait_for(&log_file, "peer", "waiting for lost", 90);
    for e in &seen {
        println!("  peer: {e}");
    }
    assert_eq!(find(&seen, "manager "), "manager true");
    assert_eq!(
        find(&seen, &format!("found name={registered} ")),
        format!("found name={registered} type={TYPE}. network=true")
    );
    assert_eq!(
        find(&seen, &format!("found name={host_name} ")),
        format!("found name={host_name} type={TYPE}. network=true")
    );
    let app_resolved = find(&seen, &format!("resolved name={registered} "));
    assert!(
        app_resolved.starts_with(&format!(
            "resolved name={registered} type=.{TYPE} port=4711 attrs=flag:null,heb:שלום,path:/nsd addresses="
        )),
        "{app_resolved}"
    );
    assert!(app_resolved.ends_with(" host=true"), "{app_resolved}");
    assert!(!app_resolved.contains("addresses=0 "), "{app_resolved}");
    assert!(
        find(&seen, &format!("resolved name={host_name} ")).contains(" port=4800 attrs=from:host "),
        "{seen:?}"
    );

    // The advertiser ends: its registration goes with its process.
    sup.stop(APP).expect("stop the advertiser");
    assert!(
        sup.wait_exit(APP, app_pid, Duration::from_secs(30))
            .is_some(),
        "the advertiser did not end"
    );
    let seen = wait_for(&log_file, "peer", "done", 60);
    assert_eq!(
        find(&seen, "lost "),
        format!("lost name={registered} type={TYPE}.")
    );
    assert!(seen.iter().any(|e| e == "discovery stopped"), "{seen:?}");
    assert!(
        seen.iter()
            .any(|e| e.starts_with(&format!("updated name={registered} port=4711"))),
        "the service info callback had the service: {seen:?}"
    );
    wait_for(&log_file, "peer", "updated lost", 30);
    assert!(
        host_event(&rx, &registered, false),
        "the PC loses {registered}"
    );

    sup.stop(PEER).expect("stop the peer");
    let _ = sup.wait_exit(PEER, peer_pid, Duration::from_secs(30));
    host.reset();
}
