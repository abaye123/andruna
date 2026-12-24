//! sysd's Wi-Fi service (ADR 0267): answers the system server's
//! [`wire::Request`]s and sends [`wire::Event`]s. There is one for as long
//! as sysd runs; a system server's channel comes and goes
//! ([`Service::set_sink`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::journal::Journal;
use crate::profile::Kind;
use crate::radio::{Error, Notice, Radio};
use crate::session::{End, Fail, Held, Host, Offer, Request, Sessions, Timing, Wanted};
use crate::wire::{self, Current, Event, Heard, Reason, Response};

/// Android's limit for an app in use: 4 scans in 2 minutes.
const SCANS: usize = 4;
const SCAN_WINDOW: Duration = Duration::from_secs(120);
/// The package of the system server's own requests.
const SYSTEM: &str = "android";
/// The most networks one request names.
const MAX_NETWORKS: usize = 64;
/// The most requests to join that wait at a time.
const MAX_JOINS: usize = 16;

/// The most of them of one app.
const MAX_JOINS_OF_APP: usize = 4;

/// What the service needs of sysd.
pub trait Hooks: Send + Sync {
    /// Starts the process that puts the network back when sysd is gone.
    fn watcher(&self) -> std::io::Result<()>;
    /// Whether a process of `package` runs: [`Service::app_ended`] follows.
    fn runs(&self, package: &str) -> bool;
    /// Who has the adapter now.
    fn held(&self, held: Option<&Held>);
    /// Asks the user whether `package` may join one of the networks, for as
    /// long as `wanted` says so; `leaves`: the PC leaves its own for it.
    fn ask(
        &self,
        package: &str,
        offers: &[Offer],
        leaves: bool,
        wanted: &dyn Fn() -> bool,
    ) -> Option<usize>;
    /// `package` wanted to join a network, and Windows' location consent is
    /// missing: the user can give it.
    fn denied(&self, package: &str);
    /// For the log; names no network.
    fn log(&self, what: &str);
}

type Sink = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

#[derive(Default)]
struct Out(Mutex<Option<Sink>>);

impl Out {
    fn send(&self, e: &Event) {
        let sink = lock(&self.0).clone();
        if let Some(s) = sink {
            s(e.encode());
        }
    }
}

struct Asked {
    package: String,
    /// Whether it is still wanted.
    wanted: Arc<AtomicBool>,
}

/// The joins that were asked for and did not end.
type Joins = Arc<Mutex<HashMap<u32, Asked>>>;

/// The packages of the threads that join, one entry for each: a join that
/// was let go still counts until its thread is through.
type Working = Arc<Mutex<Vec<String>>>;

struct Turn(Working, String);

impl Turn {
    fn take(working: &Working, package: &str) -> Option<Self> {
        let mut w = lock(working);
        let own = w.iter().filter(|p| *p == package).count();
        if w.len() >= MAX_JOINS || own >= MAX_JOINS_OF_APP {
            return None;
        }
        w.push(package.to_string());
        Some(Self(working.clone(), package.to_string()))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut w = lock(&self.0);
        if let Some(i) = w.iter().position(|p| *p == self.1) {
            w.swap_remove(i);
        }
    }
}

struct Shared {
    hooks: Arc<dyn Hooks>,
    out: Arc<Out>,
    joins: Joins,
}

impl Host for Shared {
    fn watcher(&self) -> std::io::Result<()> {
        self.hooks.watcher()
    }
    fn held(&self, held: Option<&Held>) {
        self.hooks.held(held);
    }
    fn ended(&self, id: u32, _: End) {
        lock(&self.joins).remove(&id);
        self.out.send(&Event::Lost { id });
    }
    fn log(&self, what: &str) {
        self.hooks.log(what);
    }
}

pub struct Service {
    radio: Arc<dyn Radio>,
    sessions: Arc<Sessions>,
    hooks: Arc<dyn Hooks>,
    out: Arc<Out>,
    joins: Joins,
    working: Working,
    scans: Mutex<HashMap<String, Vec<Instant>>>,
    watch: Mutex<Option<Box<dyn Send>>>,
}

fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn errno(e: &Error) -> i32 {
    match e {
        Error::Denied => wire::EACCES,
        Error::Gone => wire::ENODEV,
        Error::Off => wire::ENETDOWN,
        Error::Other(_) => wire::EIO,
    }
}

fn reason(f: Fail) -> Reason {
    match f {
        Fail::NoAdapter | Fail::RadioOff => Reason::NoWifi,
        Fail::Denied => Reason::Denied,
        Fail::NotFound => Reason::NotFound,
        Fail::Invalid => Reason::Invalid,
        Fail::Refused => Reason::Refused,
        Fail::Withdrawn => Reason::Withdrawn,
        Fail::Failed => Reason::Failed,
        Fail::NoWayBack => Reason::NoWayBack,
        Fail::NotSafe => Reason::NotSafe,
    }
}

impl Service {
    pub fn new(
        radio: Arc<dyn Radio>,
        journal: Journal,
        hooks: Arc<dyn Hooks>,
        timing: Timing,
    ) -> Arc<Self> {
        let out = Arc::new(Out::default());
        let joins = Joins::default();
        let host = Arc::new(Shared {
            hooks: hooks.clone(),
            out: out.clone(),
            joins: joins.clone(),
        });
        Arc::new(Self {
            sessions: Sessions::new(radio.clone(), journal, host, timing),
            radio,
            hooks,
            out,
            joins,
            working: Working::default(),
            scans: Mutex::default(),
            watch: Mutex::new(None),
        })
    }

    /// Puts back what an earlier run left ([`Sessions::recover`]).
    pub fn recover(&self) {
        self.sessions.recover();
    }

    /// Where events go: the channel of the system server that runs now.
    pub fn set_sink(&self, sink: Option<Sink>) {
        *lock(&self.out.0) = sink;
    }

    /// The system server ended, and every app with it: its joins end.
    pub fn reset(self: &Arc<Self>) {
        for (_, j) in lock(&self.joins).drain() {
            j.wanted.store(false, Ordering::SeqCst);
        }
        if let Some(h) = self.sessions.held() {
            self.leave_later(h.id);
        }
    }

    /// The last process of `package` ended: what it joined or asked for ends.
    pub fn app_ended(self: &Arc<Self>, package: &str) {
        let mine: Vec<u32> = {
            let j = lock(&self.joins);
            let mine = j.iter().filter(|(_, j)| j.package == package);
            mine.map(|(id, j)| {
                j.wanted.store(false, Ordering::SeqCst);
                *id
            })
            .collect()
        };
        for id in mine {
            // The system server's part of it ends too: the app may come back
            // and ask again.
            let held = self.sessions.held().is_some_and(|h| h.id == id);
            if lock(&self.joins).remove(&id).is_some() && held {
                self.leave_later(id);
                self.out.send(&Event::Lost { id });
            }
        }
    }

    /// sysd stops: returns when the PC is on its own network.
    pub fn stop(&self) {
        for (_, j) in lock(&self.joins).drain() {
            j.wanted.store(false, Ordering::SeqCst);
        }
        self.sessions.stop();
        lock(&self.watch).take();
    }

    fn follow(&self) {
        let mut w = lock(&self.watch);
        if w.is_none() {
            let out = self.out.clone();
            *w = self
                .radio
                .watch(Arc::new(move |n| {
                    out.send(&match n {
                        Notice::ScanDone { ok } => Event::Scanned { ok },
                        Notice::Changed => Event::Changed,
                    });
                }))
                .ok();
        }
    }

    /// The adapter apps are told of: the one that is connected, else the
    /// first with its radio on.
    fn adapter(&self) -> Result<String, i32> {
        let all = self.radio.adapters().map_err(|e| errno(&e))?;
        let held = self.sessions.held().map(|h| h.adapter);
        let on = || all.iter().filter(|a| a.radio_on);
        on().find(|a| Some(&a.id) == held.as_ref())
            .or_else(|| on().find(|a| a.connected))
            .or_else(|| on().next())
            .map(|a| a.id.clone())
            .ok_or(if all.is_empty() {
                wire::ENODEV
            } else {
                wire::ENETDOWN
            })
    }

    /// Answers one request of `package`; the response's bytes.
    pub fn handle(self: &Arc<Self>, package: &str, request: &[u8]) -> Vec<u8> {
        let r = match wire::Request::decode(request) {
            Ok(q) => self.answer(package, q),
            Err(_) => Err(wire::EINVAL),
        };
        r.unwrap_or_else(|e| Response::Status(-e)).encode()
    }

    fn answer(self: &Arc<Self>, package: &str, q: wire::Request) -> Result<Response, i32> {
        self.follow();
        match q {
            wire::Request::State => Ok(Response::State(match self.adapter() {
                Ok(_) => wire::ON,
                Err(wire::ENODEV) => wire::ABSENT,
                Err(wire::ENETDOWN) => wire::OFF,
                Err(e) => return Err(e),
            })),
            wire::Request::Connection => self.connection(package).map(Response::Connection),
            wire::Request::Scan => {
                let adapter = self.adapter()?;
                // The system server's own are not an app's.
                if package != SYSTEM {
                    let mut scans = lock(&self.scans);
                    scans.retain(|_, l| {
                        l.retain(|t| t.elapsed() < SCAN_WINDOW);
                        !l.is_empty()
                    });
                    let own = scans.entry(package.to_string()).or_default();
                    if own.len() >= SCANS {
                        return Err(wire::EAGAIN);
                    }
                    own.push(Instant::now());
                }
                self.radio.scan(&adapter).map_err(|e| errno(&e))?;
                Ok(Response::Status(0))
            }
            wire::Request::Results => {
                let l = self
                    .radio
                    .access_points(&self.adapter()?)
                    .map_err(|e| errno(&e))?;
                Ok(Response::Results(
                    l.into_iter()
                        .map(|a| Heard {
                            ssid: a.ssid,
                            bssid: a.bssid,
                            rssi: a.rssi,
                            frequency_mhz: a.frequency_mhz,
                            age_ms: a.age_ms,
                            capabilities: a.capabilities,
                            elements: a.elements,
                        })
                        .collect(),
                ))
            }
            wire::Request::Join {
                id,
                hidden,
                shared,
                only_idle,
                security,
                key,
                networks,
            } => {
                let wanted = match security {
                    wire::OPEN => Wanted::Open,
                    wire::OWE => Wanted::Owe,
                    wire::WPA2 => Wanted::Wpa2,
                    wire::WPA3 => Wanted::Wpa3,
                    _ => return Err(wire::EINVAL),
                };
                if networks.is_empty() || networks.len() > MAX_NETWORKS {
                    return Err(wire::EINVAL);
                }
                self.start_join(Request {
                    id,
                    package: package.to_string(),
                    networks,
                    wanted,
                    key,
                    hidden,
                    shared,
                    only_idle,
                })
            }
            wire::Request::Leave { id } => {
                if let Some(w) = lock(&self.joins).remove(&id) {
                    w.wanted.store(false, Ordering::SeqCst);
                    self.leave_later(id);
                }
                Ok(Response::Status(0))
            }
        }
    }

    /// Apps see the PC's network, or the one that was joined for them.
    fn connection(&self, package: &str) -> Result<Option<Current>, i32> {
        let held = self.sessions.held();
        if let Some(h) = &held
            && !h.shared
            && h.package != package
        {
            return Ok(None);
        }
        let adapter = self.adapter()?;
        let Some(c) = self.radio.current(&adapter).map_err(|e| errno(&e))? else {
            return Ok(None);
        };
        let heard = self.radio.access_points(&adapter).unwrap_or_default();
        let at = heard.iter().find(|a| a.bssid == c.bssid);
        Ok(Some(Current {
            joined: held.map_or(0, |h| h.id),
            rssi: at.map_or(c.rssi, |a| a.rssi),
            frequency_mhz: at.map_or(0, |a| a.frequency_mhz),
            ssid: c.ssid,
            bssid: c.bssid,
            rx_kbps: c.rx_kbps,
            tx_kbps: c.tx_kbps,
            security: match c.kind {
                Some(Kind::Open) => wire::OPEN,
                Some(Kind::Owe) => wire::OWE,
                Some(Kind::Wpa2) => wire::WPA2,
                Some(Kind::Wpa3) => wire::WPA3,
                None => wire::OTHER,
            },
        }))
    }

    fn start_join(self: &Arc<Self>, r: Request) -> Result<Response, i32> {
        let id = r.id;
        let turn = Turn::take(&self.working, &r.package).ok_or(wire::EBUSY)?;
        let wanted = Arc::new(AtomicBool::new(true));
        {
            let mut j = lock(&self.joins);
            if id == 0 || j.contains_key(&id) {
                return Err(wire::EINVAL);
            }
            let asked = Asked {
                package: r.package.clone(),
                wanted: wanted.clone(),
            };
            j.insert(id, asked);
        }
        // Asked after the join is known, so that an app that ends now ends it.
        if !self.hooks.runs(&r.package) {
            lock(&self.joins).remove(&id);
            return Err(wire::EAGAIN);
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("wifi-join".into())
            .spawn(move || {
                let _turn = turn;
                let is_wanted = || wanted.load(Ordering::SeqCst);
                let joined = me.sessions.join(&r, &is_wanted, &|offers, leaves| {
                    me.hooks.ask(&r.package, offers, leaves, &is_wanted)
                });
                match joined {
                    Ok(_) if is_wanted() => me.out.send(&Event::Joined { id }),
                    // It let go at the last moment.
                    Ok(_) => {
                        me.sessions.leave(id);
                        me.out.send(&Event::Lost { id });
                    }
                    Err(f) => {
                        me.hooks.log(&format!("not joined: {f:?}"));
                        lock(&me.joins).remove(&id);
                        me.out.send(&Event::Unavailable {
                            id,
                            reason: reason(f),
                        });
                        if f == Fail::Denied && is_wanted() {
                            me.hooks.denied(&r.package);
                        }
                    }
                }
            });
        if spawned.is_err() {
            lock(&self.joins).remove(&id);
            return Err(wire::EIO);
        }
        Ok(Response::Status(0))
    }

    /// Going back takes seconds; the caller does not wait. A join that is
    /// not through leaves by itself when it is no longer wanted.
    fn leave_later(self: &Arc<Self>, id: u32) {
        if self.sessions.held().is_none_or(|h| h.id != id) {
            return;
        }
        let me = self.clone();
        if std::thread::Builder::new()
            .name("wifi-leave".into())
            .spawn(move || me.sessions.leave(id))
            .is_err()
        {
            self.sessions.leave(id);
        }
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
