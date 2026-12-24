//! Live connectivity, end to end (ADR 0188): a change of the PC's network
//! goes from sysd's monitor through the system server to an app's network
//! callbacks, its CONNECTIVITY_ACTION receiver, its queries and its job
//! (`tests/connectivity-app`), and the Wi-Fi adapter to its WifiManager: the
//! PC played here starts without one, and one is plugged in and removed
//! (ADR 0124, ADR 0267). Only the source of the state and the radio are this
//! test's: they play the changes Windows would report, so the PC's own
//! network is never touched and its adapter not even read. What Windows really reports is read by the unit tests of
//! `network::win`.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::network::{Level, Link, Signal, Snapshot, Source, Transport};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::wifi;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;
use common::wifi::{Air, PlayedRadio};

const PACKAGE: &str = "org.andruna.connectivity";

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

/// The PC's network as the test says it is.
#[derive(Default)]
struct Script {
    state: Mutex<Snapshot>,
    changed: Mutex<Option<Arc<Signal>>>,
    radio: PlayedRadio,
}

impl Source for Script {
    fn read(&self) -> Snapshot {
        self.state.lock().unwrap().clone()
    }

    fn watch(&self, changed: Arc<Signal>) -> std::io::Result<Box<dyn Send>> {
        *self.changed.lock().unwrap() = Some(changed);
        Ok(Box::new(()))
    }
}

impl Script {
    /// The networks are `links` (the default one first), with `beside`
    /// still connected; one notification.
    fn set(&self, links: &[&Link], beside: &[&Link]) {
        {
            let mut s = self.state.lock().unwrap();
            s.links = links.iter().map(|l| (*l).clone()).collect();
            s.connected = links.iter().chain(beside).map(|l| l.adapter).collect();
        }
        self.raise();
    }

    /// The Wi-Fi adapter is on no network and its radio is `air`: both
    /// ways the state takes, Windows' interface table and its Wi-Fi service.
    fn set_wifi(&self, air: Air) {
        self.state.lock().unwrap().wifi = wifi::WifiState {
            link: match air {
                Air::NoAdapter => wifi::Link::Absent,
                _ => wifi::Link::Disconnected,
            },
            ipv4: None,
        };
        self.radio.set(air);
        self.raise();
    }

    /// The Wi-Fi adapter connects to `link`, the only network.
    fn connect_wifi(&self, link: &Link) {
        let ipv4 = link.addresses.iter().find_map(|(a, _)| match a {
            IpAddr::V4(a) => Some(*a),
            IpAddr::V6(_) => None,
        });
        self.state.lock().unwrap().wifi = wifi::WifiState {
            link: wifi::Link::Connected,
            ipv4,
        };
        self.radio.set(Air::Connected);
        self.set(&[link], &[]);
    }

    fn raise(&self) {
        if let Some(s) = &*self.changed.lock().unwrap() {
            s.raise();
        }
    }
}

fn link(adapter: u64, transport: Transport, interface: &str, address: &str) -> Link {
    Link {
        adapter,
        level: Level::Internet,
        metered: false,
        roaming: false,
        transport,
        interface: interface.into(),
        mtu: 1500,
        addresses: vec![(address.parse().unwrap(), 24)],
        gateways: vec!["192.168.1.1".parse().unwrap()],
        dns: vec!["192.168.1.1".parse().unwrap()],
        domain: String::new(),
        id: Default::default(),
    }
}

/// The app's reports by stream, and where each was read up to.
struct Reports {
    log: PathBuf,
    read: std::collections::HashMap<&'static str, usize>,
}

impl Reports {
    fn all(&self, stream: &str) -> Vec<String> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let (pkg, mark) = (format!("package={PACKAGE} "), format!("conn: {stream} "));
        text.lines()
            .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
            .filter_map(|l| {
                let v = &l[l.find(&mark)? + mark.len()..];
                Some(v.strip_suffix('"').unwrap_or(v).to_string())
            })
            .collect()
    }

    /// The stream's next reports are exactly `want`, in this order; for
    /// the callbacks (`cb`) in this order for each callback: each has its
    /// own Messenger, and binder orders one-way calls to one object only.
    fn expect(&mut self, stream: &'static str, want: &[&str]) {
        let from = self.read.get(stream).copied().unwrap_or(0);
        let end = Instant::now() + Duration::from_secs(60);
        let next = || self.all(stream)[from..].to_vec();
        while next().len() < want.len() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Long enough for one too many to arrive.
        std::thread::sleep(Duration::from_millis(400));
        let mut got = next();
        let mut want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
        if stream == "cb" {
            let name = |s: &String| s.split(' ').next().unwrap_or_default().to_string();
            got.sort_by_key(name);
            want.sort_by_key(name);
        }
        assert_eq!(got, want, "stream {stream}");
        self.read.insert(stream, from + want.len());
    }

    /// The stream's last report comes to be `want`.
    fn last(&self, stream: &str, want: &str) {
        let end = Instant::now() + Duration::from_secs(30);
        while self.all(stream).last().is_none_or(|s| s != want) {
            assert!(
                Instant::now() < end,
                "want {want:?}, got {:?}",
                self.all(stream)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The queries come to answer `want`.
    fn state(&self, want: &str) {
        self.last("state", want);
    }

    /// WifiManager comes to answer `state` (WIFI_STATE_*) and `ip`. The
    /// feature is the one at the system server's start (none here), and
    /// the app has no location permission: name and access point are
    /// redacted as Android does, with a network and without.
    fn wifi(&self, state: i32, ip: &str) {
        self.last(
            "wifi",
            &format!(
                "feature=false state={state} enabled={} ip={ip} dhcp=true ssid=<unknown ssid> \
                 bssid=02:00:00:00:00:00 id=-1 scans=0",
                state == 3
            ),
        );
    }
}

#[test]
fn network_changes_reach_apps() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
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
    Layout::forbid_current_user();
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "andruna-sysd-live-connectivity-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    let log = root.join("sysd.log");
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    let Some(mut config) = common::host_config(&root, &art, true) else {
        return;
    };
    // The service's count of callbacks is in an informational record.
    config.environment.push("ANDRUNA_LOG_PRIORITY=I".into());
    common::stage_graphics(&system, &config.exe);
    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.live-connectivity.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    let inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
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
    let pc = Arc::new(Script::default());
    supervisor.set_wifi(pc.radio.parts());
    supervisor.set_network_source(pc.clone());
    let apk = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(r"..\..\tests\connectivity-app\connectivity.apk");
    store.install(&[apk]).expect("install");
    supervisor.start(PACKAGE).expect("start");
    let mut app = Reports {
        log: log.clone(),
        read: Default::default(),
    };

    // No network: nothing but the request that gives up.
    app.state("null [null] null null metered=true all=0 bind=false,false");
    app.expect("cb", &["cellular unavailable"]);
    app.expect("sent", &[]);
    app.expect("job", &[]);

    // No Wi-Fi adapter: WifiManager exists and Wi-Fi is disabled; nothing
    // can be turned on or scanned and no network added. Suggestions are
    // kept for when there is one (ADR 0267), as with Wi-Fi switched off.
    app.wifi(1, "0.0.0.0");
    app.expect(
        "ops",
        &[
            "enable=false scan=false add=-1 suggest=0 suggested=1 unsuggest=0 5ghz=false",
            "p2p=null,false aware=null,false rtt=null,false",
            "hotspot failed 2",
        ],
    );
    // An adapter is plugged in, not connected: Wi-Fi is enabled as its radio
    // is on, and disabled when the user turns that off. Only when Windows'
    // Wi-Fi service does not answer is the state unknown. No network
    // changes.
    pc.set_wifi(Air::On);
    app.wifi(3, "0.0.0.0");
    pc.set_wifi(Air::Off);
    app.wifi(1, "0.0.0.0");
    pc.set_wifi(Air::Silent);
    app.wifi(4, "0.0.0.0");
    pc.set_wifi(Air::On);
    app.wifi(3, "0.0.0.0");
    app.expect("cb", &[]);

    // Wi-Fi connects, before Windows' internet check. The request for it
    // was made before it existed; "once" unregisters itself.
    let mut wifi = link(1, Transport::Wifi, "wlan0", "192.168.1.7");
    wifi.level = Level::Local;
    pc.connect_wifi(&wifi);
    let t = Instant::now();
    app.expect(
        "cb",
        &[
            "default available 100",
            "default caps 100 wifi",
            "default link 100 wlan0 [192.168.1.7/24]",
            "wifi available 100",
            "wifi caps 100 wifi",
            "wifi link 100 wlan0 [192.168.1.7/24]",
            "any available 100",
            "any caps 100 wifi",
            "any link 100 wlan0 [192.168.1.7/24]",
            "once available 100",
            "once caps 100 wifi",
            "once link 100 wlan0 [192.168.1.7/24]",
        ],
    );
    println!("connected: all callbacks within {:?}", t.elapsed());
    app.wifi(3, "192.168.1.7");
    // Its Wi-Fi service stops: a connected adapter is an enabled one.
    pc.radio.set(Air::Silent);
    std::thread::sleep(Duration::from_millis(300));
    app.wifi(3, "192.168.1.7");
    pc.radio.set(Air::Connected);
    app.expect("sent", &["WIFI CONNECTED none=false"]);
    app.state("100 [wifi] wlan0 2 WIFI CONNECTED metered=false all=1 bind=false,false");
    app.expect("job", &[]);

    // The internet check passes: capabilities only, and the job starts.
    wifi.level = Level::Internet;
    pc.set(&[&wifi], &[]);
    app.expect(
        "cb",
        &[
            "default caps 100 wifi validated",
            "wifi caps 100 wifi validated",
            "any caps 100 wifi validated",
        ],
    );
    app.expect("job", &["start 100"]);

    // A burst of changes that ends metered is one change; the job for an
    // unmetered network stops (STOP_REASON_CONSTRAINT_CONNECTIVITY, 7).
    for i in 0..21 {
        wifi.metered = i % 2 == 0;
        pc.set(&[&wifi], &[]);
        std::thread::sleep(Duration::from_millis(5));
    }
    app.expect(
        "cb",
        &[
            "default caps 100 wifi validated metered",
            "wifi caps 100 wifi validated metered",
            "any caps 100 wifi validated metered",
        ],
    );
    app.expect("job", &["stop 7"]);
    app.state(
        "100 [wifi validated metered] wlan0 2 WIFI CONNECTED metered=true all=1 bind=false,false",
    );

    // A notification without a change, and another address: one the PC has,
    // so that there is an adapter to bind the process to (ADR 0250).
    pc.set(&[&wifi], &[]);
    app.expect("cb", &[]);
    wifi.addresses = vec![("127.0.0.1".parse().unwrap(), 24)];
    pc.set(&[&wifi], &[]);
    app.expect(
        "cb",
        &[
            "default link 100 wlan0 [127.0.0.1/24]",
            "wifi link 100 wlan0 [127.0.0.1/24]",
            "any link 100 wlan0 [127.0.0.1/24]",
        ],
    );
    app.expect("sent", &[]);
    app.state(
        "100 [wifi validated metered] wlan0 2 WIFI CONNECTED metered=true all=1 bind=true,false",
    );

    // A cable beside Wi-Fi: the new network first, then the old one goes.
    let cable = link(2, Transport::Ethernet, "eth0", "10.0.0.7");
    pc.set(&[&cable], &[&wifi]);
    app.expect(
        "cb",
        &[
            "default available 101",
            "default caps 101 ethernet validated",
            "default link 101 eth0 [10.0.0.7/24]",
            "any available 101",
            "any caps 101 ethernet validated",
            "any link 101 eth0 [10.0.0.7/24]",
            "wifi lost 100",
            "any lost 100",
        ],
    );
    app.expect(
        "sent",
        &[
            "WIFI DISCONNECTED none=false",
            "ETHERNET CONNECTED none=false",
        ],
    );
    app.expect("job", &["start 101"]);

    // A VPN over the cable: the default network is the VPN; a listen for
    // ordinary networks does not see it, and the running job moves to it.
    let mut vpn = link(3, Transport::Vpn, "tun0", "10.9.0.2");
    vpn.gateways.clear();
    pc.set(&[&vpn, &cable], &[]);
    app.expect(
        "cb",
        &[
            "default available 102",
            "default caps 102 ethernet+vpn validated",
            "default link 102 tun0 [10.9.0.2/24]",
        ],
    );
    app.expect("sent", &["VPN CONNECTED none=false"]);
    app.state(
        "102 [ethernet+vpn validated] tun0 2 ETHERNET CONNECTED metered=false all=2 bind=false,false",
    );

    // Everything goes.
    pc.set(&[], &[]);
    app.expect("cb", &["default lost 102", "any lost 101"]);
    app.expect(
        "sent",
        &[
            "VPN DISCONNECTED none=false",
            "ETHERNET DISCONNECTED none=true",
        ],
    );
    app.state("null [null] null null metered=true all=0 bind=false,false");
    // The Wi-Fi adapter too.
    pc.set_wifi(Air::On);
    app.wifi(3, "0.0.0.0");
    pc.set_wifi(Air::NoAdapter);
    app.wifi(1, "0.0.0.0");

    // Wi-Fi comes back as another network.
    wifi.metered = false;
    pc.connect_wifi(&wifi);
    app.expect(
        "cb",
        &[
            "default available 103",
            "default caps 103 wifi validated",
            "default link 103 wlan0 [127.0.0.1/24]",
            "wifi available 103",
            "wifi caps 103 wifi validated",
            "wifi link 103 wlan0 [127.0.0.1/24]",
            "any available 103",
            "any caps 103 wifi validated",
            "any link 103 wlan0 [127.0.0.1/24]",
        ],
    );
    app.expect("sent", &["WIFI CONNECTED none=false"]);
    // A job that went on under a VPN may be told the VPN, or have been
    // between two runs; it ends on the new network.
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let jobs = app.all("job");
        if jobs.last().is_some_and(|l| l == "start 103") {
            break;
        }
        assert!(Instant::now() < end, "{jobs:?}");
        std::thread::sleep(Duration::from_millis(50));
    }

    // The app's process ends: its callbacks go with it.
    let callbacks = || {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        text.lines()
            .filter(|l| l.contains("AndrunaConnectivity") && l.contains(" callback(s)"))
            .filter_map(|l| {
                l.split(" callback(s)")
                    .next()?
                    .rsplit(' ')
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
            .collect::<Vec<_>>()
    };
    let before = callbacks();
    let with_app = *before.last().expect("the service logs its callbacks");
    supervisor.stop(PACKAGE).expect("stop");
    std::thread::sleep(Duration::from_secs(1));
    pc.set(&[&cable], &[]);
    let end = Instant::now() + Duration::from_secs(30);
    while callbacks().len() == before.len() {
        assert!(Instant::now() < end, "the change did not arrive");
        std::thread::sleep(Duration::from_millis(50));
    }
    // default, wifi and any; "once" and "cellular" were gone before.
    assert_eq!(callbacks()[before.len()], with_app - 3, "{:?}", callbacks());

    supervisor.shutdown();
    drop(inputd);
    drop(sm);
}
