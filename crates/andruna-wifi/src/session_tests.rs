//! The way back, on a PC played by [`Pc`]: no test here touches Windows'
//! Wi-Fi.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use crate::ie::describe;
use crate::ie::tests::rsn;
use crate::radio::{Adapter, Listener, Result as RadioResult};

/// A directory of this test in the target directory.
pub(crate) fn scratch(name: &str) -> std::path::PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .join("wifi-tests")
        .join(format!(
            "{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
    let _ = std::fs::remove_dir_all(&d);
    d
}

const A: &str = "{A}";

/// What Windows and the air around it have; outlives sysd.
pub(crate) struct Air {
    pub(crate) adapters: Vec<Adapter>,
    /// The network of each adapter.
    on: Vec<(String, Connection)>,
    stored: Vec<String>,
    heard: Vec<AccessPoint>,
    /// The password of protected networks.
    password: String,
    in_range: Vec<String>,
    pub(crate) denied: bool,
    /// Every connection made, in order: profile names.
    joined: Vec<String>,
    /// Windows keeps the temporary profile, which it should not.
    keeps_temporary: bool,
    /// Joining takes this many looks at the adapter; meanwhile it is on no
    /// network, or still on the old one.
    slow: usize,
    lags: bool,
    /// The network being joined, and the looks until then.
    coming: Option<(String, Connection, usize)>,
    /// Windows' service answers nothing.
    broken: bool,
    pub(crate) listeners: Vec<Listener>,
}

#[derive(Clone)]
pub(crate) struct Pc(Arc<Mutex<Air>>);

fn ap(ssid: &[u8], n: u8, ies: &[u8], rssi: i32) -> AccessPoint {
    let (security, capabilities) = describe(ies, !ies.is_empty());
    AccessPoint {
        ssid: ssid.to_vec(),
        bssid: [2, 0, 0, 0, 0, n],
        rssi,
        frequency_mhz: 2437,
        age_ms: 0,
        security,
        capabilities,
        elements: ies.to_vec(),
    }
}

fn home() -> Connection {
    Connection {
        profile: "Home".into(),
        stored: true,
        ssid: b"HomeNet".to_vec(),
        bssid: [2, 0, 0, 0, 0, 1],
        rssi: -50,
        rx_kbps: 1000,
        tx_kbps: 1000,
        kind: Some(Kind::Wpa2),
    }
}

impl Pc {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(Air {
            adapters: vec![Adapter {
                id: A.into(),
                radio_on: true,
                connected: true,
            }],
            on: vec![(A.into(), home())],
            stored: vec!["Home".into(), "Work".into()],
            heard: vec![
                ap(b"HomeNet", 1, &rsn(&[2]), -50),
                ap(b"Lamp", 2, &[], -60),
                ap(b"Lamp", 3, &[], -40),
                ap(b"Vacuum", 4, &rsn(&[2]), -70),
                ap(b"Plug", 5, &rsn(&[8]), -30),
            ],
            password: "12345678".into(),
            in_range: vec!["Home".into(), "Work".into()],
            denied: false,
            joined: vec![],
            keeps_temporary: false,
            slow: 0,
            lags: false,
            coming: None,
            broken: false,
            listeners: vec![],
        })))
    }

    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut Air) -> R) -> R {
        f(&mut lock(&self.0))
    }

    pub(crate) fn network(&self) -> Option<String> {
        self.with(|a| a.on.first().map(|(_, c)| c.profile.clone()))
    }

    /// The user or the air changes the adapter's network.
    pub(crate) fn put_on(&self, c: Option<Connection>) {
        let l = self.with(|a| {
            a.on.clear();
            a.on.extend(c.map(|c| (A.to_string(), c)));
            a.listeners.clone()
        });
        for l in l {
            l(Notice::Changed);
        }
    }

    /// Nothing of an app's network is left, and the user's profiles are
    /// what they were.
    pub(crate) fn assert_clean(&self) {
        self.with(|a| {
            assert_eq!(a.stored, ["Home", "Work"]);
            assert!(a.on.iter().all(|(_, c)| c.stored), "{:?}", a.on);
        });
    }
}

/// One sysd's (or watcher's) use of the PC. After `left` calls that process
/// is dead: no call of it has an effect any more.
pub(crate) struct Process {
    pc: Pc,
    left: AtomicUsize,
}

impl Process {
    pub(crate) fn new(pc: &Pc, calls: usize) -> Arc<Self> {
        Arc::new(Self {
            pc: pc.clone(),
            left: AtomicUsize::new(calls),
        })
    }

    fn step(&self) -> RadioResult<()> {
        if self.pc.with(|a| a.broken) {
            return Err(Error::Other(1722));
        }
        self.left
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .map(drop)
            .map_err(|_| Error::Other(9999))
    }

    fn allowed(&self) -> RadioResult<()> {
        self.step()?;
        if self.pc.with(|a| a.denied) {
            return Err(Error::Denied);
        }
        Ok(())
    }
}

fn between<'a>(x: &'a str, from: &str, to: &str) -> &'a str {
    x.split_once(from)
        .and_then(|(_, r)| r.split_once(to))
        .map_or("", |(v, _)| v)
}

impl Radio for Process {
    fn adapters(&self) -> RadioResult<Vec<Adapter>> {
        self.step()?;
        Ok(self.pc.with(|a| {
            let on = a.on.clone();
            a.adapters
                .iter()
                .map(|d| Adapter {
                    connected: on.iter().any(|(id, _)| *id == d.id),
                    ..d.clone()
                })
                .collect()
        }))
    }

    fn consent(&self) -> bool {
        self.pc.with(|a| !a.denied)
    }

    fn current(&self, id: &AdapterId) -> RadioResult<Option<Connection>> {
        self.allowed()?;
        self.pc.with(|a| {
            if let Some((i, c, left)) = a.coming.take() {
                if left == 0 {
                    a.on.retain(|(j, _)| *j != i);
                    a.on.push((i, c));
                } else {
                    a.coming = Some((i, c, left - 1));
                }
            }
        });
        Ok(self
            .pc
            .with(|a| a.on.iter().find(|(i, _)| i == id).map(|(_, c)| c.clone())))
    }

    fn scan(&self, _: &AdapterId) -> RadioResult<()> {
        self.allowed()
    }

    fn access_points(&self, _: &AdapterId) -> RadioResult<Vec<AccessPoint>> {
        self.allowed()?;
        Ok(self.pc.with(|a| a.heard.clone()))
    }

    fn has_profile(&self, _: &AdapterId, name: &str) -> RadioResult<bool> {
        self.step()?;
        Ok(self.pc.with(|a| a.stored.iter().any(|p| p == name)))
    }

    fn own_profiles(&self, _: &AdapterId) -> RadioResult<Vec<String>> {
        self.step()?;
        Ok(self.pc.with(|a| {
            let own = a.stored.iter().filter(|p| profile::is_ours(p));
            own.cloned().collect()
        }))
    }

    fn watch(&self, listener: Listener) -> RadioResult<Box<dyn Send>> {
        self.pc.with(|a| a.listeners.push(listener));
        Ok(Box::new(()))
    }

    fn join(&self, id: &AdapterId, join: &Join) -> RadioResult<()> {
        self.step()?;
        let x = join.profile_xml;
        let name = between(x, "<name>", "</name>").to_string();
        assert!(profile::is_ours(&name));
        self.pc.with(|a| {
            // As Windows: the old connection is dropped.
            if !a.lags {
                a.on.retain(|(i, _)| i != id);
            }
            a.joined.push(name.clone());
            if a.keeps_temporary {
                a.stored.push(name.clone());
            }
            let key = between(x, "<keyMaterial>", "</keyMaterial>");
            let ap = a.heard.iter().find(|p| {
                p.ssid == join.ssid && (join.bssids.is_empty() || join.bssids.contains(&p.bssid))
            });
            if let Some(ap) = ap
                && (ap.security.is_open() || key == a.password)
            {
                let c = Connection {
                    profile: name,
                    stored: false,
                    ssid: join.ssid.to_vec(),
                    bssid: ap.bssid,
                    ..home()
                };
                if a.slow > 0 {
                    a.coming = Some((id.clone(), c, a.slow));
                } else {
                    a.on.push((id.clone(), c));
                }
            }
        });
        Ok(())
    }

    fn rejoin(&self, id: &AdapterId, profile: &str) -> RadioResult<()> {
        self.step()?;
        self.pc.with(|a| {
            assert!(a.stored.iter().any(|p| p == profile));
            a.coming = None;
            a.on.retain(|(i, _)| i != id);
            a.joined.push(profile.to_string());
            if a.in_range.iter().any(|p| p == profile) {
                let c = Connection {
                    profile: profile.to_string(),
                    ..home()
                };
                a.on.push((id.clone(), c));
            }
        });
        Ok(())
    }

    fn leave(&self, id: &AdapterId) -> RadioResult<()> {
        self.step()?;
        self.pc.with(|a| {
            a.coming = None;
            a.on.retain(|(i, c)| i != id || c.stored);
        });
        Ok(())
    }

    fn delete_own_profile(&self, _: &AdapterId, name: &str) -> RadioResult<()> {
        self.step()?;
        assert!(profile::is_ours(name));
        self.pc.with(|a| a.stored.retain(|p| p != name));
        Ok(())
    }
}

#[derive(Default)]
struct Told {
    held: Vec<Option<Held>>,
    ended: Vec<(u32, End)>,
    watchers: usize,
}

#[derive(Default)]
struct TestHost {
    told: Mutex<Told>,
    no_watcher: AtomicBool,
}

impl Host for TestHost {
    fn watcher(&self) -> std::io::Result<()> {
        if self.no_watcher.load(Ordering::SeqCst) {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        lock(&self.told).watchers += 1;
        Ok(())
    }
    fn held(&self, held: Option<&Held>) {
        lock(&self.told).held.push(held.cloned());
    }
    fn ended(&self, id: u32, end: End) {
        lock(&self.told).ended.push((id, end));
    }
    fn log(&self, what: &str) {
        for secret in ["Home", "Lamp", "12345678", "Vacuum"] {
            assert!(!what.contains(secret), "{what}");
        }
    }
}

pub(crate) fn quick() -> Timing {
    Timing {
        join: Duration::from_millis(60),
        back: Duration::from_millis(40),
        pause: Duration::from_millis(2),
        tries: 2,
        poll: Duration::from_millis(2),
        lost: Duration::from_millis(20),
        lock: Duration::from_secs(10),
        settle: Duration::from_millis(4),
        again: Duration::from_millis(5),
    }
}

struct Sysd {
    sessions: Arc<Sessions>,
    host: Arc<TestHost>,
}

fn sysd(pc: &Pc, dir: &std::path::Path, calls: usize) -> Sysd {
    let host = Arc::new(TestHost::default());
    Sysd {
        sessions: Sessions::new(
            Process::new(pc, calls),
            Journal::new(dir),
            host.clone(),
            quick(),
        ),
        host,
    }
}

fn request(id: u32, ssid: &[u8], wanted: Wanted, key: &str) -> Request {
    Request {
        id,
        package: format!("com.example.app{id}"),
        networks: vec![(ssid.to_vec(), vec![])],
        wanted,
        key: Passphrase::new(key),
        hidden: false,
        shared: false,
        only_idle: false,
    }
}

fn lamp(id: u32) -> Request {
    request(id, b"Lamp", Wanted::Open, "")
}

impl Sysd {
    fn join(&self, r: &Request) -> Result<Offer, Fail> {
        self.sessions.join(r, &|| true, &|_, _| Some(0))
    }
}

/// Waits for what another thread does.
pub(crate) fn until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

const ALIVE: usize = usize::MAX;

#[test]
fn there_and_back() {
    let (pc, dir) = (Pc::new(), scratch("back"));
    let s = sysd(&pc, &dir, ALIVE);
    let asked = Mutex::new(vec![]);
    let o = s
        .sessions
        .join(&lamp(1), &|| true, &|o, leaves| {
            // Nothing happened yet.
            assert_eq!(pc.network().as_deref(), Some("Home"));
            assert!(!Journal::new(&dir).exists());
            asked.lock().unwrap().push((o.to_vec(), leaves));
            Some(0)
        })
        .unwrap();
    assert_eq!((o.ssid.as_slice(), o.rssi), (&b"Lamp"[..], Some(-40)));
    let asked = asked.into_inner().unwrap();
    assert_eq!((asked.len(), asked[0].0.len(), asked[0].1), (1, 1, true));
    assert!(profile::is_ours(&pc.network().unwrap()));
    assert_eq!(s.sessions.held().unwrap().package, "com.example.app1");
    assert!(Journal::new(&dir).exists());
    assert_eq!(lock(&s.host.told).watchers, 1);
    // Another id ends nothing.
    s.sessions.leave(7);
    assert!(s.sessions.held().is_some());
    s.sessions.leave(1);
    s.sessions.leave(1);
    assert_eq!(pc.network().as_deref(), Some("Home"));
    assert!(!Journal::new(&dir).exists());
    pc.assert_clean();
    let t = lock(&s.host.told);
    assert!(t.ended.is_empty(), "the app let go itself");
    let held: Vec<_> = t.held.iter().map(|h| h.as_ref().map(|h| h.ready)).collect();
    assert_eq!(held, [Some(false), Some(true), Some(false), None]);
}

#[test]
fn passwords_and_kinds() {
    for (ssid, wanted, key, want) in [
        (&b"Vacuum"[..], Wanted::Wpa2, "12345678", Ok(Kind::Wpa2)),
        (b"Vacuum", Wanted::Wpa2, "87654321", Err(Fail::Failed)),
        (b"Vacuum", Wanted::Wpa2, "short", Err(Fail::Invalid)),
        (b"Vacuum", Wanted::Open, "", Err(Fail::NotFound)),
        (b"Vacuum", Wanted::Wpa3, "12345678", Err(Fail::NotFound)),
        (b"Plug", Wanted::Wpa3, "12345678", Ok(Kind::Wpa3)),
        (b"Plug", Wanted::Wpa2, "12345678", Ok(Kind::Wpa3)),
        (b"Lamp", Wanted::Open, "", Ok(Kind::Open)),
        (b"Lamp", Wanted::Wpa2, "12345678", Err(Fail::NotFound)),
        (b"Nowhere", Wanted::Open, "", Err(Fail::NotFound)),
        (b"", Wanted::Open, "", Err(Fail::Invalid)),
    ] {
        let pc = Pc::new();
        let s = sysd(&pc, &scratch("kinds"), ALIVE);
        let r = s.join(&request(1, ssid, wanted, key)).map(|o| o.kind);
        assert_eq!(r, want, "{ssid:?} {wanted:?} {key}");
        s.sessions.leave(1);
        assert_eq!(pc.network().as_deref(), Some("Home"));
        pc.assert_clean();
    }
}

#[test]
fn a_hidden_network_and_chosen_access_points() {
    let pc = Pc::new();
    let s = sysd(&pc, &scratch("hidden"), ALIVE);
    let mut r = request(1, b"Quiet", Wanted::Open, "");
    r.hidden = true;
    // Offered without having been heard; it is not there.
    let offered = Mutex::new(None);
    let got = s.sessions.join(&r, &|| true, &|o, _| {
        *offered.lock().unwrap() = Some(o[0].rssi);
        Some(0)
    });
    assert_eq!(
        (got, *offered.lock().unwrap()),
        (Err(Fail::Failed), Some(None))
    );
    let mut r = lamp(2);
    r.networks[0].1 = vec![[2, 0, 0, 0, 0, 2]];
    assert_eq!(s.join(&r).unwrap().rssi, Some(-60));
    assert_eq!(pc.with(|a| a.on[0].1.bssid[5]), 2);
    s.sessions.stop();
    pc.assert_clean();
    r.networks[0].1 = vec![[9; 6]];
    let s = sysd(&pc, &scratch("hidden"), ALIVE);
    assert_eq!(s.join(&r), Err(Fail::NotFound));
}

#[test]
fn nothing_moves_without_the_user() {
    let pc = Pc::new();
    let s = sysd(&pc, &scratch("refused"), ALIVE);
    let r = |answer| s.sessions.join(&lamp(1), &|| true, &|_, _| answer);
    assert_eq!(r(None), Err(Fail::Refused));
    assert_eq!(r(Some(5)), Err(Fail::Refused));
    // The app let go while the question was open.
    let gone = AtomicBool::new(false);
    let got = s
        .sessions
        .join(&lamp(1), &|| !gone.load(Ordering::SeqCst), &|_, _| {
            gone.store(true, Ordering::SeqCst);
            Some(0)
        });
    assert_eq!(got, Err(Fail::Withdrawn));
    assert!(pc.with(|a| a.joined.is_empty()));
}

#[test]
fn adapters_radios_and_consent() {
    let pc = Pc::new();
    let s = sysd(&pc, &scratch("adapters"), ALIVE);
    pc.with(|a| a.denied = true);
    assert_eq!(s.join(&lamp(1)), Err(Fail::Denied));
    pc.with(|a| {
        a.denied = false;
        a.adapters[0].radio_on = false;
    });
    assert_eq!(s.join(&lamp(1)), Err(Fail::RadioOff));
    // A second adapter that is on no network is used, and the first stays.
    pc.with(|a| {
        a.adapters[0].radio_on = true;
        a.adapters.push(Adapter {
            id: "{B}".into(),
            radio_on: true,
            connected: false,
        });
    });
    let leaves = Mutex::new(None);
    s.sessions
        .join(&lamp(1), &|| true, &|_, l| {
            *leaves.lock().unwrap() = Some(l);
            Some(0)
        })
        .unwrap();
    assert_eq!(*leaves.lock().unwrap(), Some(false));
    assert_eq!(pc.with(|a| a.on.len()), 2);
    s.sessions.leave(1);
    assert_eq!(pc.with(|a| a.on.len()), 1, "it is on no network again");
    assert_eq!(pc.network().as_deref(), Some("Home"));
    pc.with(|a| a.adapters.clear());
    assert_eq!(s.join(&lamp(1)), Err(Fail::NoAdapter));
}

#[test]
fn without_a_way_back_nothing_is_joined() {
    let pc = Pc::new();
    // The PC is on a network that Windows has no stored profile of.
    pc.put_on(Some(Connection {
        stored: false,
        ..home()
    }));
    let s = sysd(&pc, &scratch("noway"), ALIVE);
    assert_eq!(s.join(&lamp(1)), Err(Fail::NoWayBack));
    pc.put_on(Some(home()));
    s.host.no_watcher.store(true, Ordering::SeqCst);
    assert_eq!(s.join(&lamp(1)), Err(Fail::NotSafe));
    // The journal cannot be written: its directory is a file.
    let dir = scratch("nofile");
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::fs::write(&dir, b"").unwrap();
    assert_eq!(sysd(&pc, &dir, ALIVE).join(&lamp(1)), Err(Fail::NotSafe));
    assert!(pc.with(|a| a.joined.is_empty()));
}

#[test]
fn a_second_app_takes_over_and_the_way_back_stays() {
    let (pc, dir) = (Pc::new(), scratch("two"));
    let s = sysd(&pc, &dir, ALIVE);
    s.join(&lamp(1)).unwrap();
    s.join(&request(2, b"Vacuum", Wanted::Wpa2, "12345678"))
        .unwrap();
    assert_eq!(lock(&s.host.told).ended, [(1, End::Replaced)]);
    assert_eq!(lock(&s.host.told).watchers, 1);
    // The first one lets go late: the second one's network stays.
    s.sessions.leave(1);
    assert_eq!(s.sessions.held().unwrap().id, 2);
    assert_eq!(pc.with(|a| a.on[0].1.ssid.clone()), b"Vacuum");
    s.sessions.leave(2);
    assert_eq!(pc.network().as_deref(), Some("Home"));
    pc.assert_clean();
    // The second one fails: back to the PC's network, not to the first's.
    s.join(&lamp(3)).unwrap();
    let bad = request(4, b"Vacuum", Wanted::Wpa2, "wrong-password");
    assert_eq!(s.join(&bad), Err(Fail::Failed));
    assert!(s.sessions.held().is_none());
    assert_eq!(pc.network().as_deref(), Some("Home"));
    assert!(!Journal::new(&dir).exists());
}

#[test]
fn two_apps_at_the_same_moment() {
    for _ in 0..30 {
        let (pc, dir) = (Pc::new(), scratch("race"));
        let s = sysd(&pc, &dir, ALIVE);
        std::thread::scope(|t| {
            for id in 1..=4 {
                let s = &s;
                t.spawn(move || {
                    s.join(&lamp(id)).unwrap();
                    s.sessions.leave(id);
                });
            }
        });
        assert!(s.sessions.held().is_none());
        assert_eq!(pc.network().as_deref(), Some("Home"));
        assert!(!Journal::new(&dir).exists());
        pc.assert_clean();
    }
}

#[test]
fn a_network_that_goes_away_or_is_left_by_the_user() {
    let (pc, dir) = (Pc::new(), scratch("lost"));
    let s = sysd(&pc, &dir, ALIVE);
    s.join(&lamp(1)).unwrap();
    // The device restarts: its network is gone.
    pc.put_on(None);
    until("back", || {
        s.sessions.held().is_none() && !Journal::new(&dir).exists()
    });
    assert_eq!(pc.network().as_deref(), Some("Home"));
    assert_eq!(lock(&s.host.told).ended, [(1, End::Lost)]);
    // The user chooses another network in Windows: it stays.
    s.join(&lamp(2)).unwrap();
    pc.put_on(Some(Connection {
        profile: "Work".into(),
        ..home()
    }));
    until("ended", || {
        s.sessions.held().is_none() && !Journal::new(&dir).exists()
    });
    assert_eq!(pc.network().as_deref(), Some("Work"));
    pc.assert_clean();
}

#[test]
fn on_no_network_before_and_out_of_range_after() {
    let (pc, dir) = (Pc::new(), scratch("range"));
    let s = sysd(&pc, &dir, ALIVE);
    pc.put_on(None);
    s.join(&lamp(1)).unwrap();
    s.sessions.leave(1);
    assert_eq!(pc.network(), None);
    // The home network went out of range meanwhile: off the app's network
    // all the same.
    pc.put_on(Some(home()));
    s.join(&lamp(2)).unwrap();
    pc.with(|a| a.in_range.clear());
    s.sessions.leave(2);
    assert_eq!(pc.network(), None);
    assert!(!Journal::new(&dir).exists());
    pc.assert_clean();
}

#[test]
fn a_profile_windows_kept_is_deleted_and_no_other() {
    let pc = Pc::new();
    pc.with(|a| a.keeps_temporary = true);
    let s = sysd(&pc, &scratch("kept"), ALIVE);
    s.join(&lamp(1)).unwrap();
    assert_eq!(pc.with(|a| a.stored.len()), 3);
    s.sessions.leave(1);
    pc.assert_clean();
}

/// sysd dies at any of its calls, while joining, joined or on the way back;
/// then the watcher, which may die too, and at last the next sysd. The PC
/// ends on its own network every time.
#[test]
fn whoever_dies_when_ever() {
    let mut died = 0;
    for first in 0..40 {
        for watcher in [0, 1, 3, 6, ALIVE] {
            let (pc, dir) = (Pc::new(), scratch("crash"));
            pc.with(|a| a.keeps_temporary = first % 2 == 0);
            {
                let s = sysd(&pc, &dir, first);
                let r = s.join(&lamp(1));
                let r = r.and_then(|_| s.join(&request(2, b"Vacuum", Wanted::Wpa2, "12345678")));
                if r.is_ok() {
                    s.sessions.leave(2);
                }
                if Journal::new(&dir).exists() {
                    died += 1;
                }
            }
            let j = Journal::new(&dir);
            let _ = put_back_alone(&*Process::new(&pc, watcher), &j, &quick());
            if watcher == ALIVE {
                assert!(!j.exists(), "{first}: the watcher alone is enough");
            }
            let next = sysd(&pc, &dir, ALIVE);
            next.sessions.recover();
            assert!(!j.exists(), "{first} {watcher}");
            assert_eq!(pc.network().as_deref(), Some("Home"), "{first} {watcher}");
            pc.assert_clean();
        }
    }
    assert!(died > 20, "{died}: the test cuts in between");
}

/// The next sysd waits while the watcher works.
#[test]
fn the_watcher_and_the_next_sysd_do_not_meet() {
    let (pc, dir) = (Pc::new(), scratch("meet"));
    let name = profile::new_name().unwrap();
    pc.put_on(Some(Connection {
        profile: name.clone(),
        stored: false,
        ssid: b"Lamp".to_vec(),
        ..home()
    }));
    let j = Journal::new(&dir);
    let e = Entry {
        adapter: A.into(),
        back_to: Some("Home".into()),
        temporary: vec![(name, b"Lamp".to_vec())],
    };
    j.write(&e).unwrap();
    let watcher = j.lock().unwrap().unwrap();
    let next = sysd(&pc, &dir, ALIVE);
    std::thread::scope(|t| {
        let r = t.spawn(|| next.sessions.recover());
        std::thread::sleep(Duration::from_millis(50));
        assert!(pc.with(|a| a.joined.is_empty()));
        drop(watcher);
        r.join().unwrap();
    });
    assert_eq!(pc.with(|a| a.joined.clone()), ["Home"]);
}

#[test]
fn a_damaged_journal_takes_the_pc_off_the_temporary_network_only() {
    let (pc, dir) = (Pc::new(), scratch("damaged"));
    let j = Journal::new(&dir);
    let damage = || {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("wifi-return.txt"), b"andruna").unwrap();
    };
    damage();
    sysd(&pc, &dir, ALIVE).sessions.recover();
    assert_eq!(pc.network().as_deref(), Some("Home"));
    assert!(!j.exists());
    damage();
    pc.put_on(Some(Connection {
        profile: profile::new_name().unwrap(),
        stored: false,
        ..home()
    }));
    sysd(&pc, &dir, ALIVE).sessions.recover();
    assert_eq!(pc.network(), None);
    assert!(!j.exists());
}

/// The consent is taken back while the PC is on an app's network.
#[test]
fn the_way_back_needs_no_consent() {
    let (pc, dir) = (Pc::new(), scratch("consent"));
    let s = sysd(&pc, &dir, ALIVE);
    s.join(&lamp(1)).unwrap();
    pc.with(|a| a.denied = true);
    s.sessions.leave(1);
    assert_eq!(pc.network().as_deref(), Some("Home"));
    assert!(!Journal::new(&dir).exists());
    pc.assert_clean();
}

/// Given up while Windows still joins: it must not end up on the app's
/// network after the journal is gone.
#[test]
fn joining_that_is_still_under_way() {
    for (before, lags) in [(None, false), (Some(home()), false), (Some(home()), true)] {
        let (pc, dir) = (Pc::new(), scratch("slow"));
        pc.put_on(before.clone());
        // Windows names the old network for a moment only.
        pc.with(|a| (a.slow, a.lags) = (if lags { 2 } else { 6 }, lags));
        let s = sysd(&pc, &dir, ALIVE);
        // The app lets go right after Windows was told to join.
        let got = s
            .sessions
            .join(&lamp(1), &|| pc.with(|a| a.joined.is_empty()), &|_, _| {
                Some(0)
            });
        assert_eq!(got, Err(Fail::Withdrawn));
        for _ in 0..20 {
            let _ = Process::new(&pc, ALIVE).current(&A.to_string());
        }
        assert_eq!(pc.network(), before.map(|c| c.profile), "{lags}");
        assert!(!Journal::new(&dir).exists());
        pc.assert_clean();
        // sysd dies at that moment instead, and the watcher looks.
        let name = profile::new_name().unwrap();
        let j = Journal::new(&dir);
        drop(s);
        let back_to = pc.network();
        j.write(&Entry {
            adapter: A.into(),
            back_to: back_to.clone(),
            temporary: vec![(name.clone(), b"Lamp".to_vec())],
        })
        .unwrap();
        pc.with(|a| {
            if !lags {
                a.on.clear();
            }
            let c = Connection {
                profile: name,
                stored: false,
                ..home()
            };
            a.coming = Some((A.into(), c, 1));
        });
        put_back_alone(&*Process::new(&pc, ALIVE), &j, &quick()).unwrap();
        for _ in 0..20 {
            let _ = Process::new(&pc, ALIVE).current(&A.to_string());
        }
        assert_eq!(pc.network(), back_to);
        pc.assert_clean();
    }
}

#[test]
fn a_way_back_that_fails_is_tried_again() {
    let (pc, dir) = (Pc::new(), scratch("again"));
    let s = sysd(&pc, &dir, ALIVE);
    s.join(&lamp(1)).unwrap();
    pc.with(|a| a.broken = true);
    s.sessions.leave(1);
    std::thread::sleep(Duration::from_millis(30));
    assert!(Journal::new(&dir).exists());
    // The watcher stays, and nobody takes the network for the PC's own.
    let last = lock(&s.host.told).held.last().cloned().unwrap();
    assert!(last.is_some_and(|h| !h.ready));
    pc.with(|a| a.broken = false);
    until("back", || !Journal::new(&dir).exists());
    until("told", || lock(&s.host.told).held.last() == Some(&None));
    assert_eq!(pc.network().as_deref(), Some("Home"));
    pc.assert_clean();
    // And the next one works as ever.
    s.join(&lamp(2)).unwrap();
    s.sessions.leave(2);
    assert_eq!(pc.network().as_deref(), Some("Home"));
}

#[test]
fn the_users_choice_stands_while_going_back() {
    let (pc, dir) = (Pc::new(), scratch("choice"));
    let s = sysd(&pc, &dir, ALIVE);
    s.join(&lamp(1)).unwrap();
    // Home is out of range; the user takes another network meanwhile.
    pc.with(|a| a.in_range.clear());
    std::thread::scope(|t| {
        t.spawn(|| s.sessions.leave(1));
        until("a first try", || {
            pc.with(|a| a.joined.last().is_some_and(|p| p == "Home"))
        });
        pc.put_on(Some(Connection {
            profile: "Work".into(),
            ..home()
        }));
    });
    assert_eq!(pc.network().as_deref(), Some("Work"));
    assert_eq!(pc.with(|a| a.joined.len()), 2, "no second try");
    pc.assert_clean();
}

#[test]
fn an_answer_that_no_longer_fits() {
    let (pc, dir) = (Pc::new(), scratch("stale"));
    pc.put_on(None);
    let s = sysd(&pc, &dir, ALIVE);
    let asked = Mutex::new(vec![]);
    let ask = |_: &[Offer], leaves| {
        lock(&asked).push(leaves);
        // Windows finds the PC's own network while the question is open.
        pc.put_on(Some(home()));
        Some(0)
    };
    s.sessions.join(&lamp(1), &|| true, &ask).unwrap();
    assert_eq!(
        *lock(&asked),
        [false, true],
        "asked anew, with what it costs"
    );
    s.sessions.leave(1);
    assert_eq!(pc.network().as_deref(), Some("Home"));
    // A suggestion does not take the PC off its network at all.
    pc.put_on(None);
    let mut r = lamp(2);
    r.only_idle = true;
    assert_eq!(s.sessions.join(&r, &|| true, &ask), Err(Fail::Withdrawn));
    assert_eq!(pc.network().as_deref(), Some("Home"));
    assert_eq!(s.join(&r), Err(Fail::Withdrawn));
}
