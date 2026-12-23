//! sysd's service for the system server's NsdService (ADR 0212): one per
//! broker channel. It runs the browses, resolves and registrations the
//! system server asks for on Windows' DNS-SD API and reports what browses
//! find as events. When the channel closes ([`Service::reset`]) every
//! browse stops and every registration is withdrawn.
//!
//! Windows keeps a registration after the process that made it ends, so
//! the names this service registered are kept in a ledger file; a service
//! made later (sysd started again after a crash) withdraws the names it
//! finds there.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::dnssd;
use crate::records::{self, Address, ServiceInfo, ServiceType};
use crate::wire::{EBUSY, ECANCELED, EINVAL, EIO, EPERM, ETIMEDOUT, Event, Request, Response};

/// Whether the encoded `request` looks for or announces something on the
/// local network; ending such a request does not.
pub fn uses_network(request: &[u8]) -> bool {
    matches!(
        Request::decode(request),
        Ok(Request::Browse { .. } | Request::Resolve { .. } | Request::Register { .. })
    )
}

/// The answer to a package that may not use the local network.
pub fn refused() -> Vec<u8> {
    Response::Status(-EPERM).encode()
}

/// `ENOENT`: no browse, resolve or registration with that id.
pub const ENOENT: i32 = 2;
/// How long a resolve may take (Android's backend keeps asking; an app
/// that waits longer stops it itself).
pub const RESOLVE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long Windows may take to register or withdraw a name.
const REGISTER_TIMEOUT: Duration = Duration::from_secs(15);
/// How often expired instances are looked for.
const SWEEP: Duration = Duration::from_secs(5);

struct Seen {
    name: String,
    expires: Instant,
}

struct BrowseState {
    browse: Option<dnssd::Browse>,
    ty: ServiceType,
    iface: u32,
    /// Instances found, by name without case.
    seen: HashMap<String, Seen>,
}

#[derive(Default)]
struct State {
    browses: HashMap<u32, BrowseState>,
    resolves: HashMap<u32, dnssd::ResolveCancel>,
    stopped: HashSet<u32>,
    /// Registration id: the full name Windows registered.
    registrations: HashMap<u32, String>,
    /// Names of an earlier run still to withdraw.
    leftovers: Vec<String>,
    closed: bool,
}

struct Inner {
    sink: Box<dyn Fn(Vec<u8>) + Send + Sync>,
    state: Mutex<State>,
    ledger: Option<PathBuf>,
    host: String,
}

/// The service of one broker channel.
pub struct Service {
    inner: Arc<Inner>,
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, events: Vec<Event>) {
        for e in events {
            (self.sink)(e.encode());
        }
    }

    /// Writes the ledger: the registered names and the leftovers not yet
    /// withdrawn.
    fn write_ledger(&self, st: &State) {
        let Some(path) = &self.ledger else {
            return;
        };
        let mut text = String::new();
        for n in st.registrations.values().chain(st.leftovers.iter()) {
            text.push_str(n);
            text.push('\n');
        }
        if text.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(path, text) {
            eprintln!("nsd: cannot write {}: {e}", path.display());
        }
    }

    fn on_answer(&self, id: u32, status: u32, ptrs: Vec<dnssd::Ptr>) {
        if status != 0 {
            return;
        }
        let mut events = Vec::new();
        {
            let mut st = self.lock();
            let Some(b) = st.browses.get_mut(&id) else {
                return;
            };
            for p in ptrs {
                let Some(name) = records::instance_of(&p.instance, &b.ty) else {
                    continue;
                };
                let key = name.to_lowercase();
                if p.ttl == 0 {
                    if let Some(s) = b.seen.remove(&key) {
                        events.push(Event::Lost {
                            id,
                            name: s.name,
                            service_type: b.ty.base(),
                            iface: b.iface,
                        });
                    }
                    continue;
                }
                let expires = Instant::now() + Duration::from_secs(u64::from(p.ttl));
                match b.seen.get_mut(&key) {
                    Some(s) => s.expires = s.expires.max(expires),
                    None => {
                        b.seen.insert(
                            key,
                            Seen {
                                name: name.clone(),
                                expires,
                            },
                        );
                        events.push(Event::Found {
                            id,
                            name,
                            service_type: b.ty.base(),
                            iface: b.iface,
                        });
                    }
                }
            }
        }
        self.send(events);
    }

    /// Reports instances whose records expired without a refresh as lost
    /// (RFC 6762 10: a record is gone when its time to live ends).
    fn sweep(&self) -> bool {
        let now = Instant::now();
        let mut events = Vec::new();
        {
            let mut st = self.lock();
            if st.closed {
                return false;
            }
            for (id, b) in st.browses.iter_mut() {
                let gone: Vec<String> = b
                    .seen
                    .iter()
                    .filter(|(_, s)| s.expires <= now)
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in gone {
                    if let Some(s) = b.seen.remove(&k) {
                        events.push(Event::Lost {
                            id: *id,
                            name: s.name,
                            service_type: b.ty.base(),
                            iface: b.iface,
                        });
                    }
                }
            }
        }
        self.send(events);
        true
    }
}

impl Service {
    /// A service that sends its events (encoded [`Event`]s) to `sink` and
    /// keeps its registered names in `ledger`, withdrawing those an
    /// earlier run left there.
    pub fn new(
        sink: impl Fn(Vec<u8>) + Send + Sync + 'static,
        ledger: Option<PathBuf>,
    ) -> Arc<Self> {
        let leftovers: Vec<String> = ledger
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| {
                t.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let inner = Arc::new(Inner {
            sink: Box::new(sink),
            state: Mutex::new(State {
                leftovers: leftovers.clone(),
                ..Default::default()
            }),
            ledger,
            host: dnssd::local_host_name(),
        });
        let weak = Arc::downgrade(&inner);
        let _ = std::thread::Builder::new()
            .name("nsd-sweep".into())
            .spawn(move || sweep_loop(weak, leftovers));
        Arc::new(Self { inner })
    }

    /// Answers one encoded [`Request`] with an encoded [`Response`].
    pub fn handle(&self, request: &[u8]) -> Vec<u8> {
        match Request::decode(request) {
            Ok(r) => self.answer(r).encode(),
            Err(_) => Response::Status(-EINVAL).encode(),
        }
    }

    /// Answers one request.
    pub fn answer(&self, r: Request) -> Response {
        match r {
            Request::Browse {
                id,
                service_type,
                iface,
            } => self.browse(id, &service_type, iface),
            Request::StopBrowse { id } => {
                let b = self.inner.lock().browses.remove(&id);
                // Dropping it cancels Windows' browse.
                Response::Status(if b.is_some() { 0 } else { -ENOENT })
            }
            Request::Resolve {
                id,
                name,
                service_type,
                iface,
            } => self.resolve(id, &name, &service_type, iface),
            Request::StopResolve { id } => {
                let mut st = self.inner.lock();
                match st.resolves.get(&id).cloned() {
                    Some(c) => {
                        st.stopped.insert(id);
                        drop(st);
                        c.cancel();
                        Response::Status(0)
                    }
                    None => Response::Status(-ENOENT),
                }
            }
            Request::Register {
                id,
                name,
                service_type,
                port,
                txt,
            } => self.register(id, &name, &service_type, port, &txt),
            Request::Unregister { id } => {
                let full = self.inner.lock().registrations.remove(&id);
                let Some(full) = full else {
                    return Response::Status(-ENOENT);
                };
                let r = dnssd::deregister(&full, &self.inner.host, REGISTER_TIMEOUT);
                let st = self.inner.lock();
                self.inner.write_ledger(&st);
                Response::Status(if r.is_ok() { 0 } else { -EIO })
            }
        }
    }

    fn browse(&self, id: u32, service_type: &str, iface: u32) -> Response {
        let Some(ty) = ServiceType::parse(service_type) else {
            return Response::Status(-EINVAL);
        };
        let query = ty.query_name();
        {
            let mut st = self.inner.lock();
            if st.closed {
                return Response::Status(-EIO);
            }
            if st.browses.contains_key(&id) {
                return Response::Status(-EBUSY);
            }
            st.browses.insert(
                id,
                BrowseState {
                    browse: None,
                    ty,
                    iface,
                    seen: HashMap::new(),
                },
            );
        }
        let weak = Arc::downgrade(&self.inner);
        let started = dnssd::browse(&query, iface, move |status, ptrs| {
            if let Some(i) = weak.upgrade() {
                i.on_answer(id, status, ptrs);
            }
        });
        let mut st = self.inner.lock();
        match started {
            Ok(b) => match st.browses.get_mut(&id) {
                Some(s) => {
                    s.browse = Some(b);
                    Response::Status(0)
                }
                // Stopped meanwhile: `b` is dropped (cancelled) here.
                None => Response::Status(0),
            },
            Err(e) => {
                st.browses.remove(&id);
                eprintln!("nsd: DnsServiceBrowse({query}) failed: {e}");
                Response::Status(-EIO)
            }
        }
    }

    fn resolve(&self, id: u32, name: &str, service_type: &str, iface: u32) -> Response {
        let Some(ty) = ServiceType::parse(service_type) else {
            return Response::Status(-EINVAL);
        };
        if name.is_empty() {
            return Response::Status(-EINVAL);
        }
        let full = ty.instance_name(name);
        let (resolve, cancel) = {
            let mut st = self.inner.lock();
            if st.closed {
                return Response::Status(-EIO);
            }
            if st.resolves.contains_key(&id) {
                return Response::Status(-EBUSY);
            }
            let (r, c) = match dnssd::Resolve::start(&full, iface) {
                Ok(x) => x,
                Err(e) => {
                    eprintln!("nsd: DnsServiceResolve({full}) failed: {e}");
                    return Response::Status(-EIO);
                }
            };
            st.resolves.insert(id, c.clone());
            (r, c)
        };
        let answer = resolve.wait(RESOLVE_TIMEOUT, &cancel);
        let stopped = {
            let mut st = self.inner.lock();
            st.resolves.remove(&id);
            st.stopped.remove(&id)
        };
        if stopped {
            return Response::Status(-ECANCELED);
        }
        match answer {
            None => Response::Status(-ETIMEDOUT),
            Some((dnssd::ERROR_CANCELLED, _)) => Response::Status(-ECANCELED),
            Some((0, Some(i))) => Response::Resolved(service_info(&ty, name, i)),
            Some((status, _)) => {
                eprintln!("nsd: resolve of {full} failed: {status}");
                Response::Status(-EIO)
            }
        }
    }

    fn register(
        &self,
        id: u32,
        name: &str,
        service_type: &str,
        port: u16,
        txt: &records::Txt,
    ) -> Response {
        let Some(ty) = ServiceType::parse(service_type) else {
            return Response::Status(-EINVAL);
        };
        // Windows' API advertises no subtypes.
        if ty.subtype.is_some() {
            return Response::Status(-EINVAL);
        }
        let name = records::truncate_name(name);
        if name.is_empty() {
            return Response::Status(-EINVAL);
        }
        let Ok(props) = records::txt_for_windows(txt) else {
            return Response::Status(-EINVAL);
        };
        {
            let st = self.inner.lock();
            if st.closed {
                return Response::Status(-EIO);
            }
            if st.registrations.contains_key(&id) {
                return Response::Status(-EBUSY);
            }
        }
        let full = ty.instance_name(name);
        match dnssd::register(&full, &self.inner.host, port, &props, REGISTER_TIMEOUT) {
            Ok(got) => {
                let mut st = self.inner.lock();
                if st.closed {
                    drop(st);
                    let _ = dnssd::deregister(&got, &self.inner.host, REGISTER_TIMEOUT);
                    return Response::Status(-EIO);
                }
                st.registrations.insert(id, got.clone());
                self.inner.write_ledger(&st);
                Response::Registered {
                    name: records::instance_of(&got, &ty).unwrap_or_else(|| name.to_string()),
                }
            }
            Err(e) => {
                eprintln!("nsd: DnsServiceRegister({full}) failed: {e}");
                Response::Status(-EIO)
            }
        }
    }

    /// Stops every browse and resolve and withdraws every registration
    /// (the channel closed). The service answers nothing afterwards.
    pub fn reset(&self) {
        let (browses, resolves, regs) = {
            let mut st = self.inner.lock();
            st.closed = true;
            (
                std::mem::take(&mut st.browses),
                std::mem::take(&mut st.resolves),
                std::mem::take(&mut st.registrations),
            )
        };
        drop(browses);
        for c in resolves.values() {
            c.cancel();
        }
        for full in regs.values() {
            if let Err(e) = dnssd::deregister(full, &self.inner.host, REGISTER_TIMEOUT) {
                eprintln!("nsd: cannot withdraw {full}: {e}");
            }
        }
        let st = self.inner.lock();
        self.inner.write_ledger(&st);
    }

    /// The full names registered now (tests).
    pub fn registered(&self) -> Vec<String> {
        self.inner.lock().registrations.values().cloned().collect()
    }
}

fn sweep_loop(inner: Weak<Inner>, leftovers: Vec<String>) {
    for full in leftovers {
        let Some(i) = inner.upgrade() else {
            return;
        };
        if let Err(e) = dnssd::deregister(&full, &i.host, REGISTER_TIMEOUT) {
            eprintln!("nsd: cannot withdraw {full} of an earlier run: {e}");
        }
        let mut st = i.lock();
        st.leftovers.retain(|n| *n != full);
        i.write_ledger(&st);
    }
    loop {
        std::thread::sleep(SWEEP);
        match inner.upgrade() {
            Some(i) if i.sweep() => {}
            _ => return,
        }
    }
}

/// The app's view of a resolved instance: Windows' addresses (IPv4 first,
/// unspecified ones left out) and its TXT pairs as attributes.
fn service_info(ty: &ServiceType, asked: &str, i: dnssd::Instance) -> ServiceInfo {
    let mut addresses = Vec::new();
    if let Some(a) = i.ip4.filter(|a| *a != [0; 4]) {
        addresses.push(Address::v4(a));
    }
    if let Some(a) = i.ip6.filter(|a| *a != [0; 16]) {
        addresses.push(Address::v6(a, i.iface));
    }
    ServiceInfo {
        name: records::instance_of(&i.full_name, ty).unwrap_or_else(|| asked.to_string()),
        service_type: ty.base(),
        host: i.host.trim_end_matches('.').to_string(),
        port: i.port,
        addresses,
        txt: records::txt_from_pairs(&i.properties),
        iface: i.iface,
    }
}
