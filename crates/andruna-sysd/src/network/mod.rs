//! The PC's network for apps, followed while they run (ADR 0095, ADR 0188).
//!
//! Windows says when its network changes ([`win::WindowsNetwork`] registers
//! `NotifyNetworkConnectivityHintChange`, `NotifyIpInterfaceChange`,
//! `NotifyRouteChange2` and `NotifyUnicastIpAddressChange`; nothing is
//! polled). [`Monitor`] waits for a burst of notifications to settle, reads
//! the state once, and when it differs tells its listener the networks apps
//! have now ([`line`], the system server's `network` control line).
//!
//! Apps share Windows' network stack and its routes, so what they have is
//! the network Windows routes internet traffic through. When that is a VPN,
//! the network that carries it is listed too, as Android lists a VPN's
//! underlying network. The PC's Wi-Fi adapter is followed beside the
//! networks, connected or not ([`crate::wifi`]). [`Tracker`] gives each network an id, as Android's
//! connectivity service does: a network that went away and came back, or one
//! on another adapter, is a new network.
//!
//! What Windows does not know is not filled in: no validation without
//! Windows' word that the internet is reachable, no unmetered claim without
//! an unrestricted cost, no transport for an adapter of another kind.

use std::net::IpAddr;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::wifi::WifiState;
use crate::{info, warn};

pub mod win;

/// What Windows says a network reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// No internet access, or not known.
    Local,
    /// The internet behind a sign-in page (`ConstrainedInternetAccess`).
    Captive,
    Internet,
}

/// The kind of link, where Android has a transport for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Wifi,
    Ethernet,
    Cellular,
    Bluetooth,
    Vpn,
    /// Another kind of adapter: no transport is claimed.
    Other,
}

/// One network as Windows has it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// The adapter (its LUID): what makes it the same network.
    pub adapter: u64,
    pub level: Level,
    /// The cost is not known to be unrestricted.
    pub metered: bool,
    pub roaming: bool,
    pub transport: Transport,
    /// The interface name apps see (`wlan0`, `eth0`, ...).
    pub interface: String,
    pub mtu: u32,
    /// Addresses with their prefix lengths.
    pub addresses: Vec<(IpAddr, u8)>,
    /// Default gateways; none for a link that is the default route itself
    /// (most VPNs).
    pub gateways: Vec<IpAddr>,
    pub dns: Vec<IpAddr>,
    /// The DNS search domain, empty for none.
    pub domain: String,
    /// The adapter as Windows and the user know it.
    pub id: Adapter,
}

/// An adapter internet traffic can go through, for the user to choose
/// (ADR 0250).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Adapter {
    /// Windows' identifier, which stays with it.
    pub id: String,
    /// Windows' name of the connection.
    pub name: String,
    /// Its interface index now.
    pub index: u32,
}

/// The adapters of `networks`.
pub fn adapters_of(networks: &[Network]) -> Vec<Adapter> {
    networks.iter().map(|n| n.link.id.clone()).collect()
}

/// The PC's network state at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The network internet traffic goes through, then, when it is a VPN,
    /// the one that carries it. Empty without a network.
    pub links: Vec<Link>,
    /// The other connected networks that lead out of the PC, which an app
    /// uses only when it or the user asks for them (ADR 0250).
    pub others: Vec<Link>,
    /// Every adapter that is connected and has a default gateway.
    pub connected: Vec<u64>,
    /// The Wi-Fi adapter, used or not (ADR 0124).
    pub wifi: WifiState,
    /// Connected Wi-Fi networks that lead nowhere (no gateway), as a
    /// device's own network may: only for the app they were joined for.
    pub dead_ends: Vec<Link>,
}

/// A Wi-Fi network that is joined for an app (ADR 0267), or is about to be:
/// what its adapter has is not the PC's network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Joined {
    /// The adapter ([`Adapter::id`]).
    pub adapter: String,
    /// The number of the join.
    pub id: u32,
    pub package: String,
    /// Every app uses the network.
    pub shared: bool,
    /// The PC is on it.
    pub ready: bool,
}

impl Joined {
    /// Takes the adapter's network out of `s`. The app's own network, when
    /// it is there with an address.
    fn take(&self, s: &mut Snapshot) -> Option<Link> {
        let ours = |l: &Link| l.id.id.eq_ignore_ascii_case(&self.adapter);
        let was_default = s.links.iter().any(ours);
        let mut found = None;
        for list in [&mut s.links, &mut s.others, &mut s.dead_ends] {
            if let Some(i) = list.iter().position(ours) {
                found = Some(list.remove(i));
            }
        }
        if let Some(l) = &found {
            s.connected.retain(|a| *a != l.adapter);
        }
        s.wifi.ipv4 = s.wifi.ipv4.filter(|_| self.ready && self.shared);
        let mut link = found.filter(|l| self.ready && !l.addresses.is_empty())?;
        // A network of its own, not the one the adapter had before. No LUID
        // has these bits: they would be an interface type of 65535.
        link.adapter = 0xffff_0000_0000_0000 | u64::from(self.id);
        if !self.shared {
            link.level = Level::Local;
            return Some(link);
        }
        s.connected.push(link.adapter);
        if was_default || s.links.is_empty() {
            s.links.insert(0, link);
        } else {
            s.others.push(link);
        }
        None
    }
}

/// The network joined for one app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppNetwork {
    /// [`Joined::id`].
    pub joined: u32,
    pub package: String,
    pub network: Network,
}

/// What a [`Monitor`] tells its listener.
#[derive(Clone, Copy, Debug)]
pub enum Change<'a> {
    /// The Wi-Fi adapter's state. Told before the networks of the same
    /// change: an app that hears of a Wi-Fi network finds its address.
    Wifi(&'a WifiState),
    Networks(&'a [Network]),
    /// The other networks ([`Snapshot::others`]). Told before the networks
    /// of the same change, so that one that is no longer
    /// the default is known here when it leaves them.
    Others(&'a [Network]),
    /// The network joined for one app came, changed or went.
    App(Option<&'a AppNetwork>),
    /// After all of a change: every network, the default one first.
    Settled(&'a [Network]),
}

/// Where the state comes from: Windows, or a script in tests.
pub trait Source: Send + Sync {
    /// The state now.
    fn read(&self) -> Snapshot;
    /// Raises `changed` (from any thread) whenever the state may have
    /// changed, until the returned guard is dropped.
    fn watch(&self, changed: Arc<Signal>) -> std::io::Result<Box<dyn Send>>;
}

/// A network apps have, with its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    /// Android's network ids start at 100 and end at 65535.
    pub id: u32,
    pub link: Link,
}

const FIRST_ID: u32 = 100;
const LAST_ID: u32 = 65535;

/// Gives networks their ids and says what to tell apps.
#[derive(Debug)]
pub struct Tracker {
    next: u32,
    networks: Vec<Network>,
    others: Vec<Network>,
    app: Option<AppNetwork>,
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            next: FIRST_ID,
            networks: Vec::new(),
            others: Vec::new(),
            app: None,
        }
    }
}

impl Tracker {
    /// The networks apps have now, the default one first.
    pub fn networks(&self) -> &[Network] {
        &self.networks
    }

    /// The other ones ([`Snapshot::others`]).
    pub fn others(&self) -> &[Network] {
        &self.others
    }

    /// The network joined for one app.
    pub fn app(&self) -> Option<&AppNetwork> {
        self.app.as_ref()
    }

    /// Takes the network joined for `joined`'s app; whether it changed.
    fn update_app(&mut self, joined: Option<&Joined>, link: Option<Link>) -> bool {
        let old = self.app.take();
        self.app = joined.zip(link).map(|(j, link)| AppNetwork {
            joined: j.id,
            package: j.package.clone(),
            network: Network {
                id: match &old {
                    Some(o) if o.joined == j.id => o.network.id,
                    _ => self.id(),
                },
                link,
            },
        });
        self.app != old
    }

    fn all(&self) -> Vec<Network> {
        self.networks.iter().chain(&self.others).cloned().collect()
    }

    /// Takes the other networks of `s`; whether they changed. After
    /// [`Self::update`].
    pub fn update_others(&mut self, s: &Snapshot, before: &[Network]) -> bool {
        let old = std::mem::take(&mut self.others);
        let mut now: Vec<Network> = Vec::new();
        for link in &s.others {
            let known = old
                .iter()
                .chain(before)
                .find(|n| n.link.adapter == link.adapter)
                .map(|n| n.id)
                .filter(|id| self.networks.iter().all(|n| n.id != *id));
            let id = known.unwrap_or_else(|| {
                loop {
                    let id = self.id();
                    if now.iter().chain(&old).all(|n| n.id != id) {
                        break id;
                    }
                }
            });
            now.push(Network {
                id,
                link: link.clone(),
            });
        }
        let changed = now != old;
        self.others = now;
        changed
    }

    fn id(&mut self) -> u32 {
        loop {
            let id = self.next;
            self.next = if id == LAST_ID { FIRST_ID } else { id + 1 };
            let app = self.app.iter().map(|a| &a.network);
            let mut all = self.networks.iter().chain(&self.others).chain(app);
            if all.all(|n| n.id != id) {
                return id;
            }
        }
    }

    /// Takes the state `s`; the lists of networks to tell, in order (none
    /// when nothing changed).
    ///
    /// When Windows moves to another network while the old one is still
    /// connected (a cable plugged in beside Wi-Fi), the first list still
    /// holds the old one after the new: Android makes the new network
    /// available before it lets the old one go. A network that is gone is
    /// simply missing from the list.
    pub fn update(&mut self, s: &Snapshot) -> Vec<Vec<Network>> {
        let old = self.networks.clone();
        let mut now: Vec<Network> = Vec::new();
        for link in &s.links {
            let id = old
                .iter()
                .chain(&self.others)
                .find(|n| n.link.adapter == link.adapter)
                .map(|n| n.id);
            let id = id.unwrap_or_else(|| self.id());
            now.push(Network {
                id,
                link: link.clone(),
            });
        }
        if now == old {
            return Vec::new();
        }
        self.networks = now.clone();
        let mut lists = Vec::new();
        let replaced: Vec<Network> = old
            .into_iter()
            .filter(|o| now.iter().all(|n| n.id != o.id))
            .filter(|o| s.connected.contains(&o.link.adapter))
            .collect();
        if !now.is_empty() && !replaced.is_empty() {
            lists.push(now.iter().cloned().chain(replaced).collect());
        }
        lists.push(now);
        lists
    }
}

fn list<T: ToString>(v: impl IntoIterator<Item = T>) -> String {
    let v: Vec<String> = v.into_iter().map(|x| x.to_string()).collect();
    if v.is_empty() {
        "-".into()
    } else {
        v.join(",")
    }
}

/// The control line of the networks apps have: `network <n>`, then for each
/// `<id> <local|captive|internet> <metered|unmetered> <roaming|home>
/// <transport> <interface> <mtu> <address/prefix,...|-> <gateway,...|->
/// <dns,...|-> <domain|->`, the default network first.
pub fn line(networks: &[Network]) -> String {
    list_line("network", networks)
}

/// The control line of the other networks, `network-others`, in the same
/// form.
pub fn others_line(networks: &[Network]) -> String {
    list_line("network-others", networks)
}

/// The control line of the network joined for one app: `network-app <join>
/// <package>`, then as in [`line`]; `network-app 0 - 0` for none.
pub fn app_line(app: Option<&AppNetwork>) -> String {
    match app {
        Some(a) => list_line(
            &format!("network-app {} {}", a.joined, a.package),
            std::slice::from_ref(&a.network),
        ),
        None => list_line("network-app 0 -", &[]),
    }
}

fn list_line(kind: &str, networks: &[Network]) -> String {
    let mut out = format!("{kind} {}", networks.len());
    for Network { id, link: l } in networks {
        let domain = if l.domain.is_empty() || l.domain.contains(char::is_whitespace) {
            "-"
        } else {
            &l.domain
        };
        out.push_str(&format!(
            " {id} {} {} {} {} {} {} {} {} {} {domain}",
            match l.level {
                Level::Local => "local",
                Level::Captive => "captive",
                Level::Internet => "internet",
            },
            if l.metered { "metered" } else { "unmetered" },
            if l.roaming { "roaming" } else { "home" },
            transport_name(l.transport),
            l.interface,
            l.mtu,
            list(l.addresses.iter().map(|(a, p)| format!("{a}/{p}"))),
            list(&l.gateways),
            list(&l.dns),
        ));
    }
    out.push('\n');
    out
}

fn transport_name(t: Transport) -> &'static str {
    match t {
        Transport::Wifi => "wifi",
        Transport::Ethernet => "ethernet",
        Transport::Cellular => "cellular",
        Transport::Bluetooth => "bluetooth",
        Transport::Vpn => "vpn",
        Transport::Other => "other",
    }
}

/// Raised by Windows' callbacks; the monitor's thread waits on it.
#[derive(Default)]
pub struct Signal {
    state: Mutex<SignalState>,
    changed: Condvar,
}

#[derive(Default)]
struct SignalState {
    raised: bool,
    closed: bool,
}

impl Signal {
    /// The state may have changed.
    pub fn raise(&self) {
        lock(&self.state).raised = true;
        self.changed.notify_all();
    }

    fn close(&self) {
        lock(&self.state).closed = true;
        self.changed.notify_all();
    }

    /// Waits for a change and then for `settle` without another one, at
    /// most `longest` after the first; false once closed.
    fn wait_settled(&self, settle: Duration, longest: Duration) -> bool {
        let mut s = lock(&self.state);
        while !s.raised && !s.closed {
            s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        let end = Instant::now() + longest;
        let mut quiet = (Instant::now() + settle).min(end);
        while !s.closed {
            if s.raised {
                s.raised = false;
                quiet = (Instant::now() + settle).min(end);
            }
            let left = quiet.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        false
    }
}

fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A connection change makes a burst of notifications (the link, its
/// addresses, its routes, then Windows' internet check). The state is read
/// this long after the last one,
pub const SETTLE: Duration = Duration::from_millis(250);
/// and at the latest this long after the first.
pub const LONGEST: Duration = Duration::from_millis(1000);

#[derive(Default)]
struct State {
    tracker: Tracker,
    wifi: WifiState,
    joined: Option<Joined>,
}

/// Follows a [`Source`] and tells a listener the networks apps have and the
/// Wi-Fi adapter's state.
pub struct Monitor {
    source: Arc<dyn Source>,
    state: Mutex<State>,
    signal: Arc<Signal>,
    watch: Mutex<Option<Box<dyn Send>>>,
}

impl Monitor {
    /// Reads the state and follows it: `listener` gets each change (the
    /// lists of networks are [`Tracker::update`]'s) on the monitor's thread. Without
    /// notifications (logged) the state stays the one read here.
    pub fn start(source: Arc<dyn Source>, listener: impl Fn(Change) + Send + 'static) -> Arc<Self> {
        let signal = Arc::new(Signal::default());
        // Watched before it is read: no change falls in between.
        let watch = source
            .watch(signal.clone())
            .inspect_err(|e| warn!("network_watch_failed", error = e))
            .ok();
        let m = Arc::new(Self {
            source,
            state: Mutex::default(),
            signal,
            watch: Mutex::new(watch),
        });
        {
            let now = m.source.read();
            let mut s = lock(&m.state);
            s.wifi = now.wifi;
            s.tracker.update(&now);
            s.tracker.update_others(&now, &[]);
            log(s.tracker.networks(), "start");
        }
        let (signal, me) = (m.signal.clone(), Arc::downgrade(&m));
        let spawned = std::thread::Builder::new()
            .name("network-watch".into())
            .spawn(move || {
                while signal.wait_settled(SETTLE, LONGEST) {
                    let Some(m) = me.upgrade() else { return };
                    let mut now = m.source.read();
                    // Told with the lock held, so that a system server
                    // that starts now (`with_current`) gets the lists in
                    // order.
                    let mut s = lock(&m.state);
                    let joined = s.joined.clone();
                    let app = joined.as_ref().and_then(|j| j.take(&mut now));
                    let app = s.tracker.update_app(joined.as_ref(), app);
                    if s.wifi != now.wifi {
                        s.wifi = now.wifi;
                        listener(Change::Wifi(&s.wifi));
                    }
                    let before = s.tracker.networks().to_vec();
                    let others_before = s.tracker.others().to_vec();
                    let lists = s.tracker.update(&now);
                    let others = s.tracker.update_others(&now, &before);
                    let changed = others || !lists.is_empty();
                    // One that becomes the default stays known here until
                    // it is, so that it is at no moment in neither.
                    let promoted: Vec<Network> = (s.tracker.networks().iter())
                        .filter(|n| others_before.iter().any(|o| o.id == n.id))
                        .cloned()
                        .collect();
                    if !promoted.is_empty() {
                        let mut both = s.tracker.others().to_vec();
                        both.extend(promoted.iter().cloned());
                        listener(Change::Others(&both));
                    } else if others {
                        listener(Change::Others(s.tracker.others()));
                    }
                    for networks in lists {
                        log(&networks, "change");
                        listener(Change::Networks(&networks));
                    }
                    if !promoted.is_empty() {
                        listener(Change::Others(s.tracker.others()));
                    }
                    if app {
                        listener(Change::App(s.tracker.app()));
                    }
                    if changed {
                        listener(Change::Settled(&s.tracker.all()));
                    }
                }
            });
        if let Err(e) = spawned {
            warn!("network_watch_failed", error = e);
        }
        m
    }

    /// A Wi-Fi network is being joined for an app, is joined, or (`None`)
    /// the PC is back on its own.
    pub fn set_joined(&self, joined: Option<Joined>) {
        lock(&self.state).joined = joined;
        self.signal.raise();
    }

    /// Calls `f` with the Wi-Fi adapter and the networks now; no change is
    /// told meanwhile.
    pub fn with_current<R>(&self, f: impl FnOnce(&WifiState, &[Network], &[Network]) -> R) -> R {
        let s = lock(&self.state);
        f(&s.wifi, s.tracker.networks(), s.tracker.others())
    }

    /// Calls `f` with every network now; no change is told meanwhile.
    pub fn with_all<R>(&self, f: impl FnOnce(&[Network]) -> R) -> R {
        let s = lock(&self.state);
        f(&s.tracker.all())
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        // No notification comes after the guard's drop.
        lock(&self.watch).take();
        self.signal.close();
    }
}

/// One log line per list, without addresses or names.
fn log(networks: &[Network], why: &str) {
    info!(
        "network",
        why = why,
        networks = list(networks.iter().map(|n| format!(
            "{}:{}:{}{}{}",
            n.id,
            transport_name(n.link.transport),
            format!("{:?}", n.link.level).to_lowercase(),
            if n.link.metered { ":metered" } else { "" },
            if n.link.roaming { ":roaming" } else { "" },
        )))
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(adapter: u64, transport: Transport) -> Link {
        Link {
            adapter,
            level: Level::Internet,
            metered: false,
            roaming: false,
            transport,
            interface: "eth0".into(),
            mtu: 1500,
            addresses: vec![("192.168.1.7".parse().unwrap(), 24)],
            gateways: vec!["192.168.1.1".parse().unwrap()],
            dns: vec!["192.168.1.1".parse().unwrap()],
            domain: String::new(),
            id: Adapter::default(),
        }
    }

    fn state(links: Vec<Link>, connected: &[u64]) -> Snapshot {
        Snapshot {
            links,
            connected: connected.to_vec(),
            ..Default::default()
        }
    }

    fn ids(lists: &[Vec<Network>]) -> Vec<Vec<u32>> {
        lists
            .iter()
            .map(|l| l.iter().map(|n| n.id).collect())
            .collect()
    }

    /// A cable beside Wi-Fi: each is in one list, with the same id.
    #[test]
    fn a_network_that_is_not_the_default_keeps_its_id() {
        let mut t = Tracker::default();
        let (wifi, cable, vpn) = (
            link(1, Transport::Wifi),
            link(2, Transport::Ethernet),
            link(3, Transport::Vpn),
        );
        let mut step = |links: &[&Link], others: &[&Link]| {
            let own = |l: &[&Link]| l.iter().map(|x| (*x).clone()).collect::<Vec<_>>();
            let s = Snapshot {
                links: own(links),
                others: own(others),
                ..Default::default()
            };
            let before = t.networks().to_vec();
            t.update(&s);
            let changed = t.update_others(&s, &before);
            let ids = |n: &[Network]| n.iter().map(|n| n.id).collect::<Vec<_>>();
            (ids(t.networks()), ids(t.others()), changed)
        };
        assert_eq!(step(&[&wifi], &[]), (vec![100], vec![], false));
        let r = step(&[&wifi], &[&cable, &vpn]);
        assert_eq!(r, (vec![100], vec![101, 102], true));
        let r = step(&[&wifi], &[&cable, &vpn]);
        assert_eq!(r, (vec![100], vec![101, 102], false));
        // The cable becomes the default, and back.
        let r = step(&[&cable], &[&wifi, &vpn]);
        assert_eq!(r, (vec![101], vec![100, 102], true));
        let r = step(&[&wifi], &[&cable]);
        assert_eq!(r, (vec![100], vec![101], true));
        // Gone and back is a new network.
        assert_eq!(step(&[&wifi], &[]), (vec![100], vec![], true));
        assert_eq!(step(&[&wifi], &[&vpn]).1, [103]);
        assert_eq!(step(&[], &[]), (vec![], vec![], true));
    }

    #[test]
    fn a_network_keeps_its_id_until_it_goes() {
        let mut t = Tracker::default();
        let wifi = link(1, Transport::Wifi);
        assert_eq!(ids(&t.update(&state(vec![wifi.clone()], &[1]))), [[100]]);
        // The same state again is no change.
        assert!(t.update(&state(vec![wifi.clone()], &[1])).is_empty());
        // Another property of it is.
        let mut metered = wifi.clone();
        metered.metered = true;
        assert_eq!(ids(&t.update(&state(vec![metered], &[1]))), [[100]]);
        assert_eq!(ids(&t.update(&Snapshot::default())), [[0u32; 0]]);
        // Back: a new network.
        assert_eq!(ids(&t.update(&state(vec![wifi], &[1]))), [[101]]);
    }

    #[test]
    fn a_replaced_network_goes_after_the_new_one_came() {
        let mut t = Tracker::default();
        let (wifi, cable) = (link(1, Transport::Wifi), link(2, Transport::Ethernet));
        t.update(&state(vec![wifi.clone()], &[1]));
        // A cable beside the connected Wi-Fi.
        let lists = t.update(&state(vec![cable], &[1, 2]));
        assert_eq!(ids(&lists), [vec![101, 100], vec![101]]);
        // The cable is pulled: it is gone before Wi-Fi takes over.
        assert_eq!(ids(&t.update(&state(vec![wifi], &[1]))), [[102]]);
    }

    #[test]
    fn the_network_below_a_vpn_stays() {
        let mut t = Tracker::default();
        let (wifi, vpn) = (link(1, Transport::Wifi), link(9, Transport::Vpn));
        t.update(&state(vec![wifi.clone()], &[1]));
        let up = t.update(&state(vec![vpn, wifi.clone()], &[1, 9]));
        assert_eq!(ids(&up), [[101, 100]]);
        assert_eq!(ids(&t.update(&state(vec![wifi], &[1]))), [[100]]);
    }

    /// A Wi-Fi network joined for one app (ADR 0267) is nobody else's, and
    /// the PC's own is a new network when it is back.
    #[test]
    fn a_network_joined_for_an_app() {
        let home = |adapter: u64, t| {
            let mut l = link(adapter, t);
            l.id.id = format!("{{a{adapter}}}");
            l
        };
        let (wifi, cable) = (home(1, Transport::Wifi), home(2, Transport::Ethernet));
        let mut t = Tracker::default();
        let mut step = |s: Snapshot, j: Option<&Joined>| {
            let mut s = s;
            let link = j.and_then(|j| j.take(&mut s));
            t.update_app(j, link);
            let before = t.networks().to_vec();
            t.update(&s);
            t.update_others(&s, &before);
            let ids = |n: &[Network]| n.iter().map(|n| n.id).collect::<Vec<_>>();
            (
                ids(t.networks()),
                ids(t.others()),
                t.app().map(|a| (a.joined, a.network.id)),
            )
        };
        let mut j = Joined {
            adapter: "{A1}".into(),
            id: 7,
            package: "com.example.lamp".into(),
            shared: false,
            ready: false,
        };
        let alone = || state(vec![wifi.clone()], &[1]);
        assert_eq!(step(alone(), None), (vec![100], vec![], None));
        // On the way: the adapter's network is nobody's.
        assert_eq!(step(alone(), Some(&j)), (vec![], vec![], None));
        j.ready = true;
        // No address yet.
        let mut bare = wifi.clone();
        bare.addresses.clear();
        let s = state(vec![bare], &[1]);
        assert_eq!(step(s, Some(&j)), (vec![], vec![], None));
        assert_eq!(step(alone(), Some(&j)), (vec![], vec![], Some((7, 101))));
        // Without a gateway.
        let s = Snapshot {
            dead_ends: vec![wifi.clone()],
            ..Default::default()
        };
        assert_eq!(step(s, Some(&j)), (vec![], vec![], Some((7, 101))));
        assert_eq!(step(alone(), None), (vec![102], vec![], None));
        // Beside a cable, which stays the PC's network. The app's network is
        // numbered first, as the monitor takes it first.
        let mut both = state(vec![cable.clone()], &[1, 2]);
        both.others = vec![wifi.clone()];
        j.id = 8;
        let r = step(both.clone(), Some(&j));
        assert_eq!(r, (vec![104], vec![], Some((8, 103))));
        // For every app: a new network in the same place.
        j.shared = true;
        assert_eq!(step(both, Some(&j)), (vec![104], vec![105], None));
        assert_eq!(step(alone(), Some(&j)), (vec![105], vec![], None));
        let s = Snapshot {
            dead_ends: vec![wifi.clone()],
            ..Default::default()
        };
        assert_eq!(step(s, Some(&j)), (vec![105], vec![], None));
        // The adapter is gone.
        assert_eq!(step(Snapshot::default(), Some(&j)), (vec![], vec![], None));
    }

    #[test]
    fn app_lines() {
        assert_eq!(app_line(None), "network-app 0 - 0\n");
        let a = AppNetwork {
            joined: 7,
            package: "com.example.lamp".into(),
            network: Network {
                id: 104,
                link: Link {
                    level: Level::Local,
                    ..link(1, Transport::Wifi)
                },
            },
        };
        assert_eq!(
            app_line(Some(&a)),
            "network-app 7 com.example.lamp 1 104 local unmetered home wifi eth0 1500 \
             192.168.1.7/24 192.168.1.1 192.168.1.1 -\n"
        );
    }

    #[test]
    fn ids_wrap_and_skip_the_ones_in_use() {
        let mut t = Tracker::default();
        let wifi = link(1, Transport::Wifi);
        t.update(&state(vec![wifi.clone()], &[1]));
        t.next = LAST_ID;
        let a = t.update(&state(vec![link(2, Transport::Vpn), wifi.clone()], &[1]));
        assert_eq!(ids(&a), [[LAST_ID, 100]]);
        let b = t.update(&state(vec![link(3, Transport::Vpn), wifi], &[1]));
        assert_eq!(ids(&b), [[101, 100]]);
    }

    #[test]
    fn lines() {
        assert_eq!(line(&[]), "network 0\n");
        let mut wifi = link(1, Transport::Wifi);
        wifi.domain = "lan".into();
        wifi.addresses.push(("fe80::1".parse().unwrap(), 64));
        let vpn = Link {
            level: Level::Local,
            metered: true,
            roaming: true,
            interface: "tun0".into(),
            mtu: 1280,
            addresses: vec![],
            gateways: vec![],
            dns: vec![],
            ..link(2, Transport::Vpn)
        };
        let n = |id, link| Network { id, link };
        assert_eq!(
            line(&[n(101, vpn), n(100, wifi)]),
            "network 2 101 local metered roaming vpn tun0 1280 - - - - \
             100 internet unmetered home wifi eth0 1500 192.168.1.7/24,fe80::1/64 \
             192.168.1.1 192.168.1.1 lan\n"
        );
    }

    /// A source whose state the test sets.
    #[derive(Default)]
    struct Script(Mutex<(Snapshot, Option<Arc<Signal>>)>);

    impl Source for Script {
        fn read(&self) -> Snapshot {
            lock(&self.0).0.clone()
        }

        fn watch(&self, changed: Arc<Signal>) -> std::io::Result<Box<dyn Send>> {
            lock(&self.0).1 = Some(changed);
            Ok(Box::new(()))
        }
    }

    #[test]
    fn a_network_that_becomes_the_default_is_at_no_moment_gone() {
        let pc = Arc::new(Script::default());
        let (wifi, cable) = (link(1, Transport::Wifi), link(2, Transport::Ethernet));
        let set = |default: &Link, other: &Link| {
            let mut s = lock(&pc.0);
            s.0 = state(vec![default.clone()], &[1, 2]);
            s.0.others = vec![other.clone()];
            if let Some(s) = s.1.as_ref() {
                s.raise();
            }
        };
        set(&wifi, &cable);
        let (tx, rx) = std::sync::mpsc::channel();
        let m = Monitor::start(pc.clone(), move |c| {
            let ids = |n: &[Network]| n.iter().map(|n| n.id).collect::<Vec<_>>();
            let _ = tx.send(match c {
                Change::Networks(n) => (Some(ids(n)), None),
                Change::Others(n) => (None, Some(ids(n))),
                _ => (None, None),
            });
        });
        let (mut networks, mut others) = m.with_current(|_, n, o| (vec![n[0].id], vec![o[0].id]));
        assert_eq!((&networks, &others), (&vec![100], &vec![101]));
        set(&cable, &wifi);
        loop {
            match rx.recv_timeout(Duration::from_secs(20)).unwrap() {
                (None, None) => break,
                (n, o) => {
                    networks = n.unwrap_or(networks);
                    others = o.unwrap_or(others);
                }
            }
            for id in [100, 101] {
                assert!(networks.contains(&id) || others.contains(&id), "{id}");
            }
        }
        assert_eq!((networks, others), (vec![101], vec![100]));
    }

    #[test]
    fn the_wifi_adapter_is_followed_without_a_network_change() {
        use crate::wifi::Link as Adapter;
        let pc = Arc::new(Script::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let m = Monitor::start(pc.clone(), move |c| {
            let _ = tx.send(match c {
                Change::Wifi(w) => format!("{:?}", w.link),
                Change::App(n) => format!("app {}", n.is_some()),
                Change::Networks(n) => format!("{} networks", n.len()),
                Change::Others(n) => format!("{} others", n.len()),
                Change::Settled(n) => format!("{} in all", n.len()),
            });
        });
        assert_eq!(m.with_current(|w, _, _| w.link), Adapter::Absent);
        let set = |adapter, links: Vec<Link>| {
            let mut s = lock(&pc.0);
            s.0 = state(links, &[]);
            s.0.wifi.link = adapter;
            s.1.as_ref().unwrap().raise();
        };
        let next = || rx.recv_timeout(Duration::from_secs(20)).unwrap();
        // Plugged in, connected (the adapter first), removed.
        set(Adapter::Disconnected, vec![]);
        assert_eq!(next(), "Disconnected");
        assert_eq!(m.with_current(|w, _, _| w.link), Adapter::Disconnected);
        set(Adapter::Connected, vec![link(1, Transport::Wifi)]);
        assert_eq!([next(), next()], ["Connected", "1 networks"]);
        assert_eq!(next(), "1 in all");
        set(Adapter::Absent, vec![]);
        assert_eq!([next(), next()], ["Absent", "0 networks"]);
        assert_eq!(next(), "0 in all");
        // The same state again is no change.
        set(Adapter::Absent, vec![]);
        assert!(rx.recv_timeout(SETTLE * 4).is_err());
    }

    #[test]
    fn a_burst_is_one_change() {
        let s = Arc::new(Signal::default());
        let t = s.clone();
        let burst = std::thread::spawn(move || {
            for _ in 0..10 {
                t.raise();
                std::thread::sleep(Duration::from_millis(5));
            }
            t.raise();
            Instant::now()
        });
        assert!(s.wait_settled(Duration::from_millis(300), Duration::from_secs(10)));
        let settled = Instant::now();
        assert!(settled > burst.join().unwrap());
        assert!(!lock(&s.state).raised, "nothing is left of the burst");
    }

    #[test]
    fn an_endless_burst_is_read_in_between_and_close_ends_the_wait() {
        let s = Arc::new(Signal::default());
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (t, st) = (s.clone(), stop.clone());
        let burst = std::thread::spawn(move || {
            while !st.load(std::sync::atomic::Ordering::SeqCst) {
                t.raise();
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let from = Instant::now();
        assert!(s.wait_settled(Duration::from_secs(5), Duration::from_millis(100)));
        assert!(from.elapsed() < Duration::from_secs(4));
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        burst.join().unwrap();
        s.close();
        assert!(!s.wait_settled(Duration::from_secs(5), Duration::from_secs(5)));
    }
}
