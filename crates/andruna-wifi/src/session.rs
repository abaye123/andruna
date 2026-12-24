//! A network joined for an app, one at a time, and the way back.
//!
//! Before the adapter leaves its network, what has to be put back is on
//! disk ([`Journal`]) and a watcher process runs that does it when sysd is
//! gone ([`Host::watcher`]). Every end goes through [`put_back`]: the app let
//! go, it ended, the network was lost, joining failed, sysd stops, the
//! watcher found sysd gone, or sysd found a journal at its start.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::Passphrase;
use crate::ie::Security;
use crate::journal::{Entry, Journal, Lock, Read};
use crate::profile::{self, Kind};
use crate::radio::{AccessPoint, AdapterId, Connection, Error, Join, Notice, Radio};

/// How long things may take.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// To be on the app's network.
    pub join: Duration,
    /// To be back on the network from before, for each try.
    pub back: Duration,
    /// Between two tries to go back.
    pub pause: Duration,
    pub tries: u32,
    /// Between two looks at the adapter.
    pub poll: Duration,
    /// A lost connection may come back by itself for this long.
    pub lost: Duration,
    /// For another process to let go of the journal.
    pub lock: Duration,
    /// What Windows says of the adapter is believed after this long.
    pub settle: Duration,
    /// Before a way back that failed is tried again; doubles up to a minute.
    pub again: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            join: Duration::from_secs(30),
            back: Duration::from_secs(20),
            pause: Duration::from_secs(3),
            tries: 4,
            poll: Duration::from_millis(250),
            lost: Duration::from_secs(3),
            lock: Duration::from_secs(120),
            settle: Duration::from_secs(2),
            again: Duration::from_secs(5),
        }
    }
}

/// The security an app asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    Open,
    Owe,
    Wpa2,
    Wpa3,
}

/// What an app wants to join.
#[derive(Clone, Debug)]
pub struct Request {
    pub id: u32,
    pub package: String,
    /// The networks it accepts, as the system server matched them: name and
    /// access points (none: any of the network).
    pub networks: Vec<(Vec<u8>, Vec<[u8; 6]>)>,
    pub wanted: Wanted,
    pub key: Passphrase,
    /// The one network may not announce its name.
    pub hidden: bool,
    /// Every app uses the network, as one joined with the old WifiManager
    /// calls; else only the one that asked.
    pub shared: bool,
    /// Only while the PC is on no Wi-Fi network (a suggestion).
    pub only_idle: bool,
}

/// A network the user can choose in the question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub ssid: Vec<u8>,
    pub bssids: Vec<[u8; 6]>,
    pub kind: Kind,
    /// The strongest access point's; `None` when it was not heard.
    pub rssi: Option<i32>,
}

/// Who has the adapter while a network is joined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub adapter: AdapterId,
    pub package: String,
    pub id: u32,
    pub shared: bool,
    /// The PC is on the app's network. Before that it is on its way there
    /// (or back), and the adapter's network is nobody's.
    pub ready: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    NoAdapter,
    RadioOff,
    /// Windows' location consent is missing.
    Denied,
    /// None of the networks is in range with the wanted security.
    NotFound,
    /// The name or the password cannot be used.
    Invalid,
    /// The user said no.
    Refused,
    /// The app let go meanwhile.
    Withdrawn,
    /// The PC could not get on the network (often a wrong password).
    Failed,
    /// The PC's network has no stored profile, so there would be no way
    /// back.
    NoWayBack,
    /// What has to be put back could not be written down, or the watcher
    /// could not be started.
    NotSafe,
}

/// Why a joined network ended without its app asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Another app's network took the adapter.
    Replaced,
    /// The network is gone, or the user chose another one in Windows.
    Lost,
}

pub trait Host: Send + Sync {
    /// Starts the process that puts the network back when this one is gone.
    fn watcher(&self) -> std::io::Result<()>;
    /// Who has the adapter now.
    fn held(&self, held: Option<&Held>);
    /// The network `id` ended.
    fn ended(&self, id: u32, end: End);
    /// Something for the log; names no network.
    fn log(&self, what: &str);
}

/// What [`put_back`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Back {
    /// There was nothing to put back.
    Nothing,
    /// The PC is on the network it was on (or on none, as before).
    Restored,
    /// The PC was on another network already, the user's choice; it stays.
    LeftAlone,
    /// The app's network is gone, but the one from before could not be
    /// joined (out of range). Windows joins by itself what it knows.
    NotInRange,
}

fn is_temporary(c: &Connection, e: &Entry) -> bool {
    e.temporary
        .iter()
        .any(|(name, ssid)| c.profile == *name || (!c.stored && c.ssid == *ssid))
}

/// Waits until the adapter is on a network that `is` says is right.
fn wait_for(
    radio: &dyn Radio,
    adapter: &AdapterId,
    long: Duration,
    poll: Duration,
    wanted: &dyn Fn() -> bool,
    is: &dyn Fn(&Connection) -> bool,
) -> Result<Option<Connection>, Error> {
    let end = Instant::now() + long;
    loop {
        if let Some(c) = radio.current(adapter)?
            && is(&c)
        {
            return Ok(Some(c));
        }
        if Instant::now() >= end || !wanted() {
            return Ok(None);
        }
        std::thread::sleep(poll);
    }
}

/// The network the adapter is on, when it is none of ours and stays so for
/// a moment: right after Windows was told to join, it still names the old
/// one.
fn settled_elsewhere(
    radio: &dyn Radio,
    e: &Entry,
    t: &Timing,
) -> Result<Option<Connection>, Error> {
    let end = Instant::now() + t.settle;
    loop {
        match radio.current(&e.adapter) {
            Ok(Some(c)) if !is_temporary(&c, e) => {
                if Instant::now() >= end {
                    return Ok(Some(c));
                }
            }
            // Without Windows' consent the current network is not known;
            // then the way back is taken all the same.
            Ok(_) | Err(Error::Denied) => return Ok(None),
            Err(e) => return Err(e),
        }
        std::thread::sleep(t.poll);
    }
}

/// Puts the PC back as the journal says, removes what is left of the
/// temporary networks and then the journal. On an error the journal stays,
/// and the next call goes on. The caller holds the journal's lock.
pub fn put_back(radio: &dyn Radio, journal: &Journal, t: &Timing) -> Result<Back, String> {
    let e = match journal.read().map_err(|e| e.to_string())? {
        Read::None => return Ok(Back::Nothing),
        Read::Entry(e) => e,
        Read::Damaged => return put_back_unknown(radio, journal),
    };
    let there = radio.adapters().map_err(|e| e.to_string())?;
    if there.iter().all(|a| a.id != e.adapter) {
        // The adapter is unplugged: it has no connection. A temporary
        // profile is not stored, so there is nothing to delete either.
        journal.clear().map_err(|e| e.to_string())?;
        return Ok(Back::Restored);
    }
    let back = match settled_elsewhere(radio, &e, t).map_err(|e| e.to_string())? {
        Some(c) => chosen(&c, &e),
        None => go_back(radio, &e, t)?,
    };
    for name in radio.own_profiles(&e.adapter).map_err(|e| e.to_string())? {
        radio
            .delete_own_profile(&e.adapter, &name)
            .map_err(|e| e.to_string())?;
    }
    journal.clear().map_err(|e| e.to_string())?;
    Ok(back)
}

/// What it means that the PC is on `c`, which is not ours.
fn chosen(c: &Connection, e: &Entry) -> Back {
    if e.back_to.as_ref() == Some(&c.profile) {
        Back::Restored
    } else {
        Back::LeftAlone
    }
}

fn go_back(radio: &dyn Radio, e: &Entry, t: &Timing) -> Result<Back, String> {
    let stored = match &e.back_to {
        Some(p)
            if radio
                .has_profile(&e.adapter, p)
                .map_err(|e| e.to_string())? =>
        {
            Some(p)
        }
        _ => None,
    };
    let elsewhere = |c: &Connection| !is_temporary(c, e);
    // Whether Windows took an order that ends the joining of ours.
    let mut moved = false;
    if let Some(p) = stored {
        for n in 0..t.tries.max(1) {
            if n > 0 {
                std::thread::sleep(t.pause);
            }
            // The user may have chosen a network meanwhile.
            if let Ok(Some(c)) = radio.current(&e.adapter)
                && elsewhere(&c)
            {
                return Ok(chosen(&c, e));
            }
            // Joining drops the app's network by itself.
            if radio.rejoin(&e.adapter, p).is_err() {
                continue;
            }
            moved = true;
            match wait_for(radio, &e.adapter, t.back, t.poll, &|| true, &elsewhere) {
                Ok(Some(c)) => return Ok(chosen(&c, e)),
                // It was asked for; whether it came cannot be seen.
                Err(Error::Denied) => return Ok(Back::Restored),
                Ok(None) | Err(_) => {}
            }
        }
    }
    // On no network before, the profile was deleted meanwhile, or its
    // network is out of range: at least off the app's.
    if let Some(c) = get_off(radio, e, moved, t)? {
        return Ok(chosen(&c, e));
    }
    Ok(if stored.is_some() {
        Back::NotInRange
    } else {
        Back::Restored
    })
}

/// Takes the adapter off our network and sees that it stays off: joining
/// may still be under way, which looks like being on no network. Returns
/// the other network the PC is on, if any.
fn get_off(
    radio: &dyn Radio,
    e: &Entry,
    mut told: bool,
    t: &Timing,
) -> Result<Option<Connection>, String> {
    let leave = || match radio.leave(&e.adapter) {
        // A radio that is off is on no network.
        Ok(()) | Err(Error::Off) => Ok(()),
        Err(e) => Err(e.to_string()),
    };
    let end = Instant::now() + t.back.max(t.settle * 4);
    let mut off_since = None;
    loop {
        match radio.current(&e.adapter) {
            Ok(Some(c)) if !is_temporary(&c, e) => return Ok(Some(c)),
            Ok(Some(_)) => {
                leave()?;
                told = true;
                off_since = None;
            }
            Ok(None) => {
                if !told {
                    leave()?;
                    told = true;
                }
                if off_since.get_or_insert_with(Instant::now).elapsed() >= t.settle {
                    return Ok(None);
                }
            }
            // Whether it left cannot be seen.
            Err(Error::Denied) => {
                leave()?;
                return Ok(None);
            }
            Err(e) => return Err(e.to_string()),
        }
        if Instant::now() >= end {
            return Err("still on the network of an app".into());
        }
        std::thread::sleep(t.poll);
    }
}

/// The journal is damaged: takes every adapter off a temporary network of
/// Andruna, which its profile's name tells.
fn put_back_unknown(radio: &dyn Radio, journal: &Journal) -> Result<Back, String> {
    for a in radio.adapters().map_err(|e| e.to_string())? {
        match radio.current(&a.id) {
            Ok(Some(c)) if profile::is_ours(&c.profile) => {
                radio.leave(&a.id).map_err(|e| e.to_string())?;
            }
            Ok(_) => {}
            Err(e) => return Err(e.to_string()),
        }
        for name in radio.own_profiles(&a.id).map_err(|e| e.to_string())? {
            radio
                .delete_own_profile(&a.id, &name)
                .map_err(|e| e.to_string())?;
        }
    }
    journal.clear().map_err(|e| e.to_string())?;
    Ok(Back::NotInRange)
}

/// Waits for the journal's lock and puts back what is left. For the watcher,
/// once sysd is gone.
pub fn put_back_alone(radio: &dyn Radio, journal: &Journal, t: &Timing) -> Result<Back, String> {
    let end = Instant::now() + t.lock;
    loop {
        if !journal.exists() {
            return Ok(Back::Nothing);
        }
        if let Some(_lock) = journal.lock().map_err(|e| e.to_string())? {
            return put_back(radio, journal, t);
        }
        if Instant::now() >= end {
            return Err("another process keeps the journal".into());
        }
        std::thread::sleep(t.poll);
    }
}

struct Active {
    held: Held,
    entry: Entry,
}

#[derive(Default)]
struct State {
    active: Option<Active>,
    /// Raised by Windows' notices.
    changes: u64,
    stopped: bool,
}

pub struct Sessions {
    radio: Arc<dyn Radio>,
    journal: Journal,
    host: Arc<dyn Host>,
    timing: Timing,
    /// Held while the adapter is moved; the journal's lock is in it.
    moving: Mutex<Option<Lock>>,
    state: Mutex<State>,
    changed: Condvar,
    watch: Mutex<Option<Box<dyn Send>>>,
    /// A way back that failed is being tried again. Changed under `moving`.
    again: AtomicBool,
}

/// How often the user is asked anew because the PC's network changed while
/// the question was open.
const QUESTIONS: usize = 3;

fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn fail_of(e: &Error) -> Fail {
    match e {
        Error::Denied => Fail::Denied,
        Error::Gone => Fail::NoAdapter,
        Error::Off => Fail::RadioOff,
        Error::Other(_) => Fail::Failed,
    }
}

/// How `wanted` is joined on a network with this security.
fn kind_for(s: &Security, wanted: Wanted) -> Option<Kind> {
    match wanted {
        Wanted::Open if s.is_open() => Some(Kind::Open),
        Wanted::Owe if s.owe => Some(Kind::Owe),
        Wanted::Wpa2 if s.psk && !s.wpa1_only => Some(Kind::Wpa2),
        // As Android, which tries a WPA2 password on a WPA3 network.
        Wanted::Wpa2 | Wanted::Wpa3 if s.sae => Some(Kind::Wpa3),
        _ => None,
    }
}

/// The networks of `r` in range, the strongest first.
fn offers(r: &Request, heard: &[AccessPoint]) -> Vec<Offer> {
    let mut out: Vec<Offer> = Vec::new();
    for (ssid, bssids) in &r.networks {
        for a in heard {
            if a.ssid != *ssid || !(bssids.is_empty() || bssids.contains(&a.bssid)) {
                continue;
            }
            let Some(kind) = kind_for(&a.security, r.wanted) else {
                continue;
            };
            match out.iter_mut().find(|o| o.ssid == *ssid && o.kind == kind) {
                Some(o) => o.rssi = o.rssi.max(Some(a.rssi)),
                None => out.push(Offer {
                    ssid: ssid.clone(),
                    bssids: bssids.clone(),
                    kind,
                    rssi: Some(a.rssi),
                }),
            }
        }
    }
    out.sort_by_key(|o| std::cmp::Reverse(o.rssi));
    if out.is_empty()
        && r.hidden
        && let [(ssid, bssids)] = &r.networks[..]
    {
        out.push(Offer {
            ssid: ssid.clone(),
            bssids: bssids.clone(),
            kind: match r.wanted {
                Wanted::Open => Kind::Open,
                Wanted::Owe => Kind::Owe,
                Wanted::Wpa2 => Kind::Wpa2,
                Wanted::Wpa3 => Kind::Wpa3,
            },
            rssi: None,
        });
    }
    out
}

impl Sessions {
    pub fn new(
        radio: Arc<dyn Radio>,
        journal: Journal,
        host: Arc<dyn Host>,
        timing: Timing,
    ) -> Arc<Self> {
        Arc::new(Self {
            radio,
            journal,
            host,
            timing,
            moving: Mutex::new(None),
            state: Mutex::default(),
            changed: Condvar::new(),
            watch: Mutex::new(None),
            again: AtomicBool::new(false),
        })
    }

    pub fn radio(&self) -> &Arc<dyn Radio> {
        &self.radio
    }

    /// Who has the adapter now.
    pub fn held(&self) -> Option<Held> {
        lock(&self.state).active.as_ref().map(|a| a.held.clone())
    }

    /// Puts back what an earlier run left, if anything. At sysd's start, on
    /// a thread of its own.
    pub fn recover(self: &Arc<Self>) {
        if !self.journal.exists() {
            return;
        }
        let mut moving = lock(&self.moving);
        match self.ready(&mut moving) {
            Ok(()) => {}
            Err(e) => {
                self.host.log(&format!("not put back: {e}"));
                self.try_again();
            }
        }
    }

    /// Takes the journal's lock (once) and puts back what is in it, so that
    /// a new network can be joined.
    fn ready(&self, moving: &mut Option<Lock>) -> Result<(), String> {
        if moving.is_none() {
            let end = Instant::now() + self.timing.lock;
            *moving = loop {
                if let Some(l) = self.journal.lock().map_err(|e| e.to_string())? {
                    break Some(l);
                }
                if Instant::now() >= end {
                    return Err("another process keeps the journal".into());
                }
                std::thread::sleep(self.timing.poll);
            };
        }
        if lock(&self.state).active.is_none() {
            let b = put_back(&*self.radio, &self.journal, &self.timing)?;
            if b != Back::Nothing {
                self.host.log(&format!("put back what was left: {b:?}"));
                self.host.held(None);
            }
        }
        Ok(())
    }

    /// The adapter to use: the one a network is joined on, else one that is
    /// on no network, else the first.
    fn adapter(&self) -> Result<(AdapterId, bool), Fail> {
        let all = self.radio.adapters().map_err(|e| fail_of(&e))?;
        if all.is_empty() {
            return Err(Fail::NoAdapter);
        }
        let held = self.held().map(|h| h.adapter);
        let on: Vec<_> = all.into_iter().filter(|a| a.radio_on).collect();
        on.iter()
            .find(|a| Some(&a.id) == held.as_ref())
            .or_else(|| on.iter().find(|a| !a.connected))
            .or_else(|| on.first())
            .map(|a| (a.id.clone(), a.connected))
            .ok_or(Fail::RadioOff)
    }

    /// Joins a network for an app. `ask` shows the user the networks (and
    /// whether the PC leaves one for it) and answers with the chosen one;
    /// nothing changes before it does. `wanted` says whether the app still
    /// wants it.
    pub fn join(
        self: &Arc<Self>,
        r: &Request,
        wanted: &dyn Fn() -> bool,
        ask: &dyn Fn(&[Offer], bool) -> Option<usize>,
    ) -> Result<Offer, Fail> {
        for (ssid, _) in &r.networks {
            let kind = match r.wanted {
                Wanted::Open => Kind::Open,
                Wanted::Owe => Kind::Owe,
                Wanted::Wpa2 => Kind::Wpa2,
                Wanted::Wpa3 => Kind::Wpa3,
            };
            profile::check(ssid, kind, &r.key).map_err(|_| Fail::Invalid)?;
        }
        for _ in 0..QUESTIONS {
            let (adapter, connected) = self.adapter()?;
            if connected && r.only_idle {
                return Err(Fail::Withdrawn);
            }
            let heard = self
                .radio
                .access_points(&adapter)
                .map_err(|e| fail_of(&e))?;
            let offers = offers(r, &heard);
            if offers.is_empty() {
                return Err(Fail::NotFound);
            }
            let chosen = ask(&offers, connected);
            if !wanted() {
                return Err(Fail::Withdrawn);
            }
            let offer = chosen
                .and_then(|i| offers.into_iter().nth(i))
                .ok_or(Fail::Refused)?;
            if self.move_to(r, &offer, &adapter, connected, wanted)? {
                return Ok(offer);
            }
        }
        Err(Fail::Failed)
    }

    /// False when the answer no longer fits: the user agreed while the PC
    /// was on no network (`connected` is false), and now it is on one.
    fn move_to(
        self: &Arc<Self>,
        r: &Request,
        o: &Offer,
        adapter: &AdapterId,
        connected: bool,
        wanted: &dyn Fn() -> bool,
    ) -> Result<bool, Fail> {
        let mut moving = lock(&self.moving);
        if lock(&self.state).stopped || !wanted() {
            return Err(Fail::Withdrawn);
        }
        self.ready(&mut moving).map_err(|e| {
            self.host.log(&format!("not joined: {e}"));
            Fail::NotSafe
        })?;
        let now = self.adapter()?;
        if now.0 != *adapter || (now.1 && !connected) {
            return Ok(false);
        }
        let name = profile::new_name().map_err(|_| Fail::NotSafe)?;
        let mut xml = profile::xml(&name, &o.ssid, o.rssi.is_none(), o.kind, &r.key)
            .map_err(|_| Fail::Invalid)?;
        let mut held = Held {
            adapter: adapter.clone(),
            package: r.package.clone(),
            id: r.id,
            shared: r.shared,
            ready: false,
        };
        // The network of the app before: its owner hears that it ended, and
        // the way back stays the one from before both.
        let before = lock(&self.state).active.take();
        if let Some(a) = &before {
            self.host.ended(a.held.id, End::Replaced);
        }
        let same = before.filter(|a| a.entry.adapter == *adapter);
        let entry = match &same {
            Some(a) => Ok(a.entry.clone()),
            // Nothing is joined, or on another adapter, whose radio was
            // turned off.
            None => self
                .ready(&mut moving)
                .map_err(|_| Fail::NotSafe)
                .and_then(|()| self.first_entry(adapter)),
        };
        let mut entry = match entry {
            Ok(e) => e,
            Err(f) => {
                if self.journal.exists() {
                    self.try_again();
                } else {
                    self.host.held(None);
                }
                return Err(f);
            }
        };
        self.host.held(Some(&held));
        entry.temporary.push((name.clone(), o.ssid.clone()));
        let written = self.journal.write(&entry).and_then(|()| {
            if same.is_some() {
                Ok(())
            } else {
                self.host.watcher()
            }
        });
        if let Err(e) = written {
            crate::wipe(&mut xml);
            self.host.log(&format!("not joined, no way back: {e}"));
            self.go_back();
            return Err(Fail::NotSafe);
        }
        // Changes from here on are looked at, also the joining itself.
        self.follow();
        let mut seen = lock(&self.state).changes;
        let started = self.radio.join(
            adapter,
            &Join {
                profile_xml: &xml,
                ssid: &o.ssid,
                bssids: &o.bssids,
            },
        );
        crate::wipe(&mut xml);
        let joined = match started {
            Ok(()) => wait_for(
                &*self.radio,
                adapter,
                self.timing.join,
                self.timing.poll,
                wanted,
                &|c| c.profile == name || (!c.stored && c.ssid == o.ssid),
            ),
            Err(e) => Err(e),
        };
        if !matches!(joined, Ok(Some(_))) || !wanted() {
            self.go_back();
            return Err(match joined {
                Err(e) => fail_of(&e),
                _ if !wanted() => Fail::Withdrawn,
                _ => Fail::Failed,
            });
        }
        held.ready = true;
        lock(&self.state).active = Some(Active {
            held: held.clone(),
            entry,
        });
        self.host.held(Some(&held));
        let me = Arc::downgrade(self);
        let id = r.id;
        let watching = std::thread::Builder::new()
            .name("wifi-session".into())
            .spawn(move || {
                let mut looked = Instant::now();
                // Not kept alive between two looks.
                while let Some(me) = me.upgrade() {
                    if !me.still_there(id, &mut seen, &mut looked) {
                        break;
                    }
                }
            });
        if watching.is_err() {
            self.host.log("the network is not followed");
        }
        Ok(true)
    }

    /// What has to be put back when the adapter leaves the network it is on
    /// now.
    fn first_entry(&self, adapter: &AdapterId) -> Result<Entry, Fail> {
        let current = self.radio.current(adapter).map_err(|e| fail_of(&e))?;
        let back_to = match current {
            None => None,
            Some(c)
                if c.stored
                    && self
                        .radio
                        .has_profile(adapter, &c.profile)
                        .map_err(|e| fail_of(&e))? =>
            {
                Some(c.profile)
            }
            Some(_) => return Err(Fail::NoWayBack),
        };
        Ok(Entry {
            adapter: adapter.clone(),
            back_to,
            temporary: Vec::new(),
        })
    }

    /// Hears Windows' notices from now on.
    fn follow(self: &Arc<Self>) {
        let mut w = lock(&self.watch);
        if w.is_some() {
            return;
        }
        let me = Arc::downgrade(self);
        *w = self
            .radio
            .watch(Arc::new(move |n| {
                if n == Notice::Changed
                    && let Some(me) = me.upgrade()
                {
                    lock(&me.state).changes += 1;
                    me.changed.notify_all();
                }
            }))
            .inspect_err(|e| self.host.log(&format!("no notices: {e}")))
            .ok();
    }

    /// Waits a moment for a change after `seen` and says whether network
    /// `id` is still joined; ends it when the PC is no longer on it. Looks
    /// also without a change when the last look is long ago.
    fn still_there(self: &Arc<Self>, id: u32, seen: &mut u64, looked: &mut Instant) -> bool {
        let entry = {
            let mut s = lock(&self.state);
            if s.changes == *seen {
                s = self
                    .changed
                    .wait_timeout(s, Duration::from_secs(1))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            let Some(a) = s.active.as_ref().filter(|a| a.held.id == id) else {
                return false;
            };
            if s.changes == *seen && looked.elapsed() < Duration::from_secs(30) {
                return true;
            }
            *seen = s.changes;
            *looked = Instant::now();
            a.entry.clone()
        };
        let on = |c: Option<Connection>| c.is_some_and(|c| is_temporary(&c, &entry));
        let end = Instant::now() + self.timing.lost;
        loop {
            match self.radio.current(&entry.adapter) {
                Ok(c) if on(c.clone()) => return true,
                // On another network: the user's choice, no use to wait.
                Ok(Some(_)) => break,
                Err(Error::Denied) => return true,
                Ok(None) | Err(_) => {}
            }
            if Instant::now() >= end {
                break;
            }
            std::thread::sleep(self.timing.poll);
        }
        self.end(id, Some(End::Lost));
        false
    }

    /// Puts the PC back; `moving` is held. The adapter is an app's until
    /// that worked, and the watcher stays.
    fn go_back(self: &Arc<Self>) {
        match put_back(&*self.radio, &self.journal, &self.timing) {
            Ok(b) => {
                self.host.log(&format!("put back: {b:?}"));
                self.host.held(None);
            }
            Err(e) => {
                self.host.log(&format!("not put back: {e}"));
                self.try_again();
            }
        }
    }

    /// Goes on with a way back that failed, until the journal is settled or
    /// a new join has it in hand; `moving` is held. When sysd ends before
    /// that, the watcher or the next start goes on.
    fn try_again(self: &Arc<Self>) {
        if lock(&self.state).stopped || self.again.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::downgrade(self);
        let mut pause = self.timing.again;
        let started = std::thread::Builder::new()
            .name("wifi-back".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(pause);
                    let Some(me) = me.upgrade() else {
                        return;
                    };
                    let mut moving = lock(&me.moving);
                    let over = {
                        let s = lock(&me.state);
                        s.stopped || s.active.is_some()
                    };
                    if over || !me.journal.exists() || me.ready(&mut moving).is_ok() {
                        me.again.store(false, Ordering::SeqCst);
                        return;
                    }
                    pause = (pause * 2).min(Duration::from_secs(60));
                }
            });
        if started.is_err() {
            self.again.store(false, Ordering::SeqCst);
            self.host.log("the way back is not tried again");
        }
    }

    fn end(self: &Arc<Self>, id: u32, why: Option<End>) {
        let _moving = lock(&self.moving);
        {
            let mut s = lock(&self.state);
            if s.active.as_ref().is_none_or(|a| a.held.id != id) {
                return;
            }
            if let Some(mut a) = s.active.take() {
                a.held.ready = false;
                self.host.held(Some(&a.held));
            }
        }
        self.changed.notify_all();
        if let Some(why) = why {
            self.host.ended(id, why);
        }
        self.go_back();
    }

    /// The app lets go of network `id`. Returns when the PC is back.
    pub fn leave(self: &Arc<Self>, id: u32) {
        self.end(id, None);
    }

    /// sysd stops: puts the PC back and joins nothing more.
    pub fn stop(self: &Arc<Self>) {
        lock(&self.state).stopped = true;
        if let Some(h) = self.held() {
            self.leave(h.id);
        }
        // Once more for a way back that failed.
        let mut moving = lock(&self.moving);
        if moving.is_some()
            && self.journal.exists()
            && let Err(e) = self.ready(&mut moving)
        {
            self.host.log(&format!("not put back: {e}"));
        }
        drop(moving);
        lock(&self.watch).take();
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
pub(crate) mod tests;
