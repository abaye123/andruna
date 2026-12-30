//! The network as Windows has it (ADR 0188).
//!
//! The network apps have is the adapter `GetBestInterfaceEx` names for a
//! public address (Windows' routing decision; nothing is sent). Its level,
//! cost and roaming flag are Windows' connectivity hint
//! (`GetNetworkConnectivityHint` for the PC, `...ForInterface` for one
//! adapter); its addresses, gateways and DNS servers come from
//! `GetAdaptersAddresses`, its transport from the adapter's type.
//!
//! A VPN is recognized by its adapter: a tunnel or a proprietary virtual
//! link (`IF_TYPE_TUNNEL`, `IF_TYPE_PROP_VIRTUAL`), or a point-to-point
//! link that Windows' VPN client dialed (`RasEnumConnections`, device type
//! `vpn`). VPN software whose adapter pretends to be an Ethernet card is
//! Ethernet to Windows, and so to apps.

use std::ffi::c_void;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, HANDLE, NO_ERROR, WIN32_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST,
    GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, GetBestInterfaceEx, GetIfEntry2,
    GetNetworkConnectivityHint, GetNetworkConnectivityHintForInterface, IF_TYPE_ETHERNET_CSMACD,
    IF_TYPE_IEEE80211, IF_TYPE_PPP, IF_TYPE_PROP_VIRTUAL, IF_TYPE_TUNNEL, IF_TYPE_WWANPP,
    IF_TYPE_WWANPP2, IP_ADAPTER_ADDRESSES_LH, MIB_IF_ROW2, MIB_IPFORWARD_ROW2, MIB_IPINTERFACE_ROW,
    MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW, NotifyIpInterfaceChange,
    NotifyNetworkConnectivityHintChange, NotifyRouteChange2, NotifyUnicastIpAddressChange,
};
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, NdisPhysicalMediumBluetooth};
use windows::Win32::NetworkManagement::Rras::{RASCONNW, RASDT_Vpn, RasEnumConnectionsW};
use windows::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, IpDadStateDeprecated, IpDadStatePreferred,
    NL_NETWORK_CONNECTIVITY_HINT, NetworkConnectivityCostHintUnrestricted,
    NetworkConnectivityLevelHintConstrainedInternetAccess,
    NetworkConnectivityLevelHintInternetAccess, NetworkConnectivityLevelHintNone, SOCKADDR,
    SOCKADDR_IN, SOCKADDR_IN6, SOCKET_ADDRESS,
};

use super::{Level, Link, Signal, Snapshot, Source, Transport, lock};

/// Windows' connectivity hint for the PC or one adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hint {
    /// `None`: Windows says there is no connectivity.
    level: Option<Level>,
    metered: bool,
    roaming: bool,
}

/// What is said when Windows gives no hint: nothing that is not known.
const NO_HINT: Hint = Hint {
    level: Some(Level::Local),
    metered: true,
    roaming: false,
};

fn hint(h: &NL_NETWORK_CONNECTIVITY_HINT) -> Hint {
    Hint {
        level: match h.ConnectivityLevel {
            l if l == NetworkConnectivityLevelHintNone => None,
            l if l == NetworkConnectivityLevelHintInternetAccess => Some(Level::Internet),
            l if l == NetworkConnectivityLevelHintConstrainedInternetAccess => Some(Level::Captive),
            // Local access, unknown and hidden.
            _ => Some(Level::Local),
        },
        metered: h.ConnectivityCost != NetworkConnectivityCostHintUnrestricted,
        roaming: h.Roaming,
    }
}

fn hint_of_pc() -> Hint {
    let mut h = NL_NETWORK_CONNECTIVITY_HINT::default();
    // SAFETY: `h` is a valid out pointer for the call.
    match unsafe { GetNetworkConnectivityHint(&mut h) } {
        NO_ERROR => hint(&h),
        _ => NO_HINT,
    }
}

fn hint_of_interface(index: u32) -> Hint {
    let mut h = NL_NETWORK_CONNECTIVITY_HINT::default();
    // SAFETY: `h` is a valid out pointer for the call.
    match unsafe { GetNetworkConnectivityHintForInterface(index, &mut h) } {
        NO_ERROR => hint(&h),
        _ => NO_HINT,
    }
}

/// One adapter of `GetAdaptersAddresses`.
#[derive(Clone, Debug, Default)]
struct Adapter {
    /// `AdapterName`, a GUID.
    id: String,
    luid: u64,
    index: u32,
    index6: u32,
    if_type: u32,
    up: bool,
    /// Windows' name of the connection (a dialed VPN's is its entry's).
    name: String,
    mtu: u32,
    metric: u32,
    addresses: Vec<(IpAddr, u8)>,
    gateways: Vec<IpAddr>,
    dns: Vec<IpAddr>,
    domain: String,
}

/// The address of a Windows socket address.
///
/// # Safety
/// `a` must hold a null pointer or a valid address of its length.
unsafe fn ip(a: &SOCKET_ADDRESS) -> Option<IpAddr> {
    if a.lpSockaddr.is_null() {
        return None;
    }
    // SAFETY: a valid address starts with its family.
    let family = unsafe { (*a.lpSockaddr).sa_family };
    let len = a.iSockaddrLength as usize;
    if family == AF_INET && len >= size_of::<SOCKADDR_IN>() {
        // SAFETY: an AF_INET address of that length is a SOCKADDR_IN.
        let v4 = unsafe { (*a.lpSockaddr.cast::<SOCKADDR_IN>()).sin_addr.S_un.S_addr };
        Some(Ipv4Addr::from(u32::from_be(v4)).into())
    } else if family == AF_INET6 && len >= size_of::<SOCKADDR_IN6>() {
        // SAFETY: an AF_INET6 address of that length is a SOCKADDR_IN6.
        let v6 = unsafe { (*a.lpSockaddr.cast::<SOCKADDR_IN6>()).sin6_addr.u.Byte };
        Some(Ipv6Addr::from(v6).into())
    } else {
        None
    }
}

/// The deprecated site-local DNS servers (`fec0:0:0:ffff::1` to `::3`)
/// Windows lists for an adapter without IPv6 DNS servers.
fn placeholder_dns(a: &IpAddr) -> bool {
    matches!(a, IpAddr::V6(v) if v.segments()[0] & 0xffc0 == 0xfec0)
}

fn adapters() -> io::Result<Vec<Adapter>> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST;
    let mut size = 32 * 1024u32;
    // The list may grow between two calls.
    for _ in 0..5 {
        // u64 elements: the structures hold pointers and 64-bit integers.
        let mut buf = vec![0u64; size.div_ceil(8) as usize];
        let first = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `buf` is writable for `size` bytes and aligned for the
        // structures; `size` is a valid in and out pointer.
        let r = unsafe {
            GetAdaptersAddresses(AF_UNSPEC.0.into(), flags, None, Some(first), &mut size)
        };
        match WIN32_ERROR(r) {
            NO_ERROR => {
                // SAFETY: the call filled `buf`, which outlives the walk,
                // with a list that starts at `first`.
                return Ok(unsafe { walk(first) });
            }
            ERROR_BUFFER_OVERFLOW => continue,
            // ERROR_NO_DATA: no adapter has an address.
            WIN32_ERROR(232) => return Ok(Vec::new()),
            e => return Err(io::Error::from_raw_os_error(e.0 as i32)),
        }
    }
    Err(io::Error::other("the adapter list keeps growing"))
}

/// The DNS domains of the networks this PC is on.
pub fn suffixes() -> Vec<String> {
    let mut l: Vec<String> = adapters()
        .unwrap_or_default()
        .into_iter()
        .map(|a| a.domain)
        .collect();
    l.retain(|d| !d.is_empty());
    l
}

/// This PC's names. They change only with a restart of Windows.
pub fn own_names() -> Vec<String> {
    use windows::Win32::System::SystemInformation::{
        ComputerNameDnsFullyQualified, ComputerNameDnsHostname, ComputerNameNetBIOS,
        GetComputerNameExW,
    };
    use windows::core::PWSTR;
    static NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let name = |kind| {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` is writable for `len` characters, and `len` is a
        // valid in and out pointer.
        unsafe { GetComputerNameExW(kind, Some(PWSTR(buf.as_mut_ptr())), &mut len) }.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    };
    let kinds = [
        ComputerNameDnsHostname,
        ComputerNameDnsFullyQualified,
        ComputerNameNetBIOS,
    ];
    NAMES
        .get_or_init(|| kinds.into_iter().filter_map(name).collect())
        .clone()
}

/// Copies the adapter list out of the buffer it points into.
///
/// # Safety
/// `first` must start a list `GetAdaptersAddresses` filled, alive for the
/// call.
unsafe fn walk(first: *const IP_ADAPTER_ADDRESSES_LH) -> Vec<Adapter> {
    let mut out = Vec::new();
    let mut next = first;
    // SAFETY: each `Next` is null or the next valid entry of its list, and
    // the strings are NUL-terminated (the caller's contract).
    unsafe {
        while let Some(a) = next.as_ref() {
            let mut v = Adapter {
                id: a.AdapterName.to_string().unwrap_or_default(),
                luid: a.Luid.Value,
                index: a.Anonymous1.Anonymous.IfIndex,
                index6: a.Ipv6IfIndex,
                if_type: a.IfType,
                up: a.OperStatus == IfOperStatusUp,
                name: a.FriendlyName.to_string().unwrap_or_default(),
                mtu: a.Mtu,
                metric: a.Ipv4Metric,
                domain: if a.DnsSuffix.is_null() {
                    String::new()
                } else {
                    a.DnsSuffix.to_string().unwrap_or_default()
                },
                ..Default::default()
            };
            let mut u = a.FirstUnicastAddress.cast_const();
            while let Some(x) = u.as_ref() {
                // Not the ones still being checked for duplicates.
                if (x.DadState == IpDadStatePreferred || x.DadState == IpDadStateDeprecated)
                    && let Some(ip) = ip(&x.Address)
                {
                    v.addresses.push((ip, x.OnLinkPrefixLength));
                }
                u = x.Next;
            }
            let mut g = a.FirstGatewayAddress.cast_const();
            while let Some(x) = g.as_ref() {
                v.gateways.extend(ip(&x.Address));
                g = x.Next;
            }
            let mut d = a.FirstDnsServerAddress.cast_const();
            while let Some(x) = d.as_ref() {
                v.dns.extend(ip(&x.Address).filter(|a| !placeholder_dns(a)));
                d = x.Next;
            }
            out.push(v);
            next = a.Next;
        }
    }
    out
}

/// The index of the adapter Windows routes internet traffic through
/// (IPv4, else IPv6).
fn internet_route() -> Option<u32> {
    let mut v4 = SOCKADDR_IN {
        sin_family: AF_INET,
        ..Default::default()
    };
    v4.sin_addr.S_un.S_addr = u32::from_ne_bytes([1, 1, 1, 1]);
    let mut v6 = SOCKADDR_IN6 {
        sin6_family: AF_INET6,
        ..Default::default()
    };
    v6.sin6_addr.u.Byte = Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111).octets();
    [
        (&raw const v4).cast::<SOCKADDR>(),
        (&raw const v6).cast::<SOCKADDR>(),
    ]
    .into_iter()
    .find_map(|to| {
        let mut index = 0u32;
        // SAFETY: `to` is a valid socket address that outlives the call;
        // `index` is a valid out pointer.
        (unsafe { GetBestInterfaceEx(to, &mut index) } == 0).then_some(index)
    })
}

fn is_bluetooth(index: u32) -> bool {
    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    // SAFETY: an initialized row with its index set.
    let read = unsafe { GetIfEntry2(&mut row) };
    read == NO_ERROR && row.PhysicalMediumType == NdisPhysicalMediumBluetooth
}

/// Whether Windows' VPN client dialed the connection `name`.
fn dialed_vpn(name: &str) -> bool {
    let text = |s: &[u16]| {
        let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        String::from_utf16_lossy(&s[..end])
    };
    let one = size_of::<RASCONNW>() as u32;
    let mut room = 4u32;
    for _ in 0..3 {
        let mut list = vec![RASCONNW::default(); room as usize];
        list[0].dwSize = one;
        let (mut size, mut count) = (room * one, 0u32);
        // SAFETY: `list` is writable for `size` bytes, its first entry says
        // the structure's size; `size` and `count` are valid pointers.
        let r = unsafe { RasEnumConnectionsW(Some(list.as_mut_ptr()), &mut size, &mut count) };
        if r == 0 {
            // SAFETY: RASDT_Vpn is a NUL-terminated constant.
            let vpn = unsafe { RASDT_Vpn.to_string() }.unwrap_or_default();
            return list.iter().take(count as usize).any(|c| {
                // Copied out: the structure is packed.
                let (entry, kind) = (c.szEntryName, c.szDeviceType);
                text(&entry) == name && text(&kind).eq_ignore_ascii_case(&vpn)
            });
        }
        let wanted = size.div_ceil(one);
        if wanted <= room {
            return false;
        }
        room = wanted;
    }
    false
}

/// What an adapter needs a call of its own for.
struct Probe<'a> {
    hint: &'a dyn Fn(u32) -> Hint,
    bluetooth: &'a dyn Fn(u32) -> bool,
    dialed_vpn: &'a dyn Fn(&str) -> bool,
}

fn transport(a: &Adapter, probe: &Probe) -> Transport {
    match a.if_type {
        IF_TYPE_IEEE80211 => Transport::Wifi,
        IF_TYPE_ETHERNET_CSMACD if (probe.bluetooth)(a.index) => Transport::Bluetooth,
        IF_TYPE_ETHERNET_CSMACD => Transport::Ethernet,
        IF_TYPE_WWANPP | IF_TYPE_WWANPP2 => Transport::Cellular,
        IF_TYPE_TUNNEL | IF_TYPE_PROP_VIRTUAL => Transport::Vpn,
        IF_TYPE_PPP if (probe.dialed_vpn)(&a.name) => Transport::Vpn,
        _ => Transport::Other,
    }
}

/// Interface names given so far, by adapter.
type Names = Vec<(u64, String)>;

/// Names the adapters as apps' network interfaces are named: by kind,
/// numbered from 0 starting with the ones that have a gateway, then the
/// connected ones; a name stays with its adapter.
fn name(adapters: &[Adapter], names: &mut Names) {
    let mut order: Vec<&Adapter> = adapters.iter().filter(|a| a.index != 0).collect();
    order.sort_by_key(|a| (!a.up || a.gateways.is_empty(), !a.up, a.index));
    for a in order {
        if names.iter().any(|(l, _)| *l == a.luid) {
            continue;
        }
        let prefix = match a.if_type {
            // IF_TYPE_SOFTWARE_LOOPBACK: never the network of apps.
            24 => continue,
            IF_TYPE_IEEE80211 => "wlan",
            IF_TYPE_WWANPP | IF_TYPE_WWANPP2 => "rmnet",
            IF_TYPE_PPP | IF_TYPE_PROP_VIRTUAL | IF_TYPE_TUNNEL => "tun",
            _ => "eth",
        };
        let free = (0..)
            .map(|n| format!("{prefix}{n}"))
            .find(|c| !names.iter().any(|(_, n)| n == c));
        names.extend(free.map(|n| (a.luid, n)));
    }
}

/// The state, from what Windows reports: the adapters, the index of the one
/// with the route to the internet and the PC's hint.
fn snapshot(
    adapters: &[Adapter],
    route: Option<u32>,
    pc: Hint,
    probe: &Probe,
    names: &mut Names,
) -> Snapshot {
    name(adapters, names);
    let connected: Vec<&Adapter> = adapters
        .iter()
        .filter(|a| a.up && !a.gateways.is_empty())
        .collect();
    let mut s = Snapshot {
        links: Vec::new(),
        connected: connected.iter().map(|a| a.luid).collect(),
        ..Default::default()
    };
    let link = |a: &Adapter, h: Hint, level: Level| Link {
        adapter: a.luid,
        level,
        metered: h.metered,
        roaming: h.roaming,
        transport: transport(a, probe),
        interface: names
            .iter()
            .find(|(l, _)| *l == a.luid)
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| "eth0".into()),
        mtu: a.mtu.min(65535),
        addresses: a.addresses.clone(),
        gateways: a.gateways.clone(),
        dns: a.dns.clone(),
        domain: a.domain.clone(),
        id: super::Adapter {
            id: a.id.clone(),
            name: a.name.clone(),
            index: if a.index != 0 { a.index } else { a.index6 },
        },
    };
    let default = route.and_then(|r| {
        adapters
            .iter()
            .find(|a| a.up && r != 0 && (a.index == r || a.index6 == r))
    });
    // The PC's hint is the one of the network internet traffic uses.
    if let (Some(default), Some(level)) = (default, pc.level) {
        s.links.push(link(default, pc, level));
        if s.links[0].transport == Transport::Vpn {
            // What carries it: the adapter Windows prefers without the VPN.
            let below = connected
                .into_iter()
                .filter(|a| a.luid != default.luid && transport(a, probe) != Transport::Vpn)
                .min_by_key(|a| a.metric);
            if let Some(a) = below {
                let h = (probe.hint)(a.index);
                s.links.push(link(a, h, h.level.unwrap_or(Level::Local)));
            }
        }
    }
    // A VPN often has no gateway: it is the route itself.
    let leads_out = |a: &&Adapter| {
        let route = matches!(
            a.if_type,
            IF_TYPE_PPP | IF_TYPE_PROP_VIRTUAL | IF_TYPE_TUNNEL
        );
        a.up && !a.addresses.is_empty() && (route || !a.gateways.is_empty())
    };
    s.others = adapters
        .iter()
        .filter(leads_out)
        .filter(|a| s.links.iter().all(|l| l.adapter != a.luid))
        .filter_map(|a| {
            let h = (probe.hint)(a.index);
            Some(link(a, h, h.level?))
        })
        .collect();
    s.dead_ends = adapters
        .iter()
        .filter(|a| a.if_type == IF_TYPE_IEEE80211 && a.up && !a.addresses.is_empty())
        .filter(|a| s.links.iter().chain(&s.others).all(|l| l.adapter != a.luid))
        .map(|a| link(a, (probe.hint)(a.index), Level::Local))
        .collect();
    s
}

/// Windows' network, for [`super::Monitor`].
#[derive(Default)]
pub struct WindowsNetwork {
    names: Mutex<Names>,
}

impl Source for WindowsNetwork {
    fn read(&self) -> Snapshot {
        let adapters = adapters()
            .inspect_err(|e| crate::warn!("network_adapters_failed", error = e))
            .unwrap_or_default();
        let s = snapshot(
            &adapters,
            internet_route(),
            hint_of_pc(),
            &Probe {
                hint: &hint_of_interface,
                bluetooth: &is_bluetooth,
                dialed_vpn: &dialed_vpn,
            },
            &mut lock(&self.names),
        );
        Snapshot {
            wifi: crate::wifi::state(),
            ..s
        }
    }

    fn watch(&self, changed: Arc<Signal>) -> io::Result<Box<dyn Send>> {
        watch_dns(changed.clone());
        Ok(Box::new(Notifications::register(changed)?))
    }
}

/// Windows has no notification for an adapter's DNS servers alone (set by
/// hand, while the address stays); they are in the registry with the rest
/// of its TCP/IP parameters.
fn watch_dns(changed: Arc<Signal>) {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    if let Err(e) = crate::regwatch::watch(
        "dns-watch",
        &[
            (
                HKEY_LOCAL_MACHINE,
                r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SYSTEM\CurrentControlSet\Services\Tcpip6\Parameters\Interfaces",
            ),
        ],
        Duration::from_millis(50),
        move || changed.raise(),
    ) {
        crate::warn!("dns_watch_failed", error = e);
    }
}

/// The registered notifications; canceled on drop, which waits for a
/// callback that runs.
struct Notifications {
    handles: Vec<HANDLE>,
    /// What the callbacks' context points to.
    signal: Arc<Signal>,
}

// SAFETY: the handles may be canceled from any thread; the signal is
// thread-safe.
unsafe impl Send for Notifications {}

impl Notifications {
    fn register(signal: Arc<Signal>) -> io::Result<Self> {
        let mut n = Self {
            handles: Vec::new(),
            signal,
        };
        let context = Some(Arc::as_ptr(&n.signal).cast::<c_void>());
        let (mut hint, mut interface, mut route, mut address) = (
            HANDLE::default(),
            HANDLE::default(),
            HANDLE::default(),
            HANDLE::default(),
        );
        // SAFETY: for all four, the callbacks have the types the calls ask
        // for; `context` points to the signal, which `n` keeps alive until
        // Drop canceled them; the handles are valid out pointers.
        let results = unsafe {
            [
                (
                    NotifyNetworkConnectivityHintChange(Some(on_hint), context, false, &mut hint),
                    hint,
                ),
                (
                    NotifyIpInterfaceChange(
                        AF_UNSPEC,
                        Some(on_interface),
                        context,
                        false,
                        &mut interface,
                    ),
                    interface,
                ),
                (
                    NotifyRouteChange2(
                        AF_UNSPEC,
                        Some(on_route),
                        Arc::as_ptr(&n.signal).cast::<c_void>(),
                        false,
                        &mut route,
                    ),
                    route,
                ),
                (
                    NotifyUnicastIpAddressChange(
                        AF_UNSPEC,
                        Some(on_address),
                        context,
                        false,
                        &mut address,
                    ),
                    address,
                ),
            ]
        };
        let mut failed = None;
        for (r, h) in results {
            if r == NO_ERROR {
                n.handles.push(h);
            } else {
                failed = Some(io::Error::from_raw_os_error(r.0 as i32));
            }
        }
        match failed {
            // Dropping `n` cancels the ones that were registered.
            Some(e) => Err(e),
            None => Ok(n),
        }
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        for h in self.handles.drain(..) {
            // SAFETY: a handle the registration returned, canceled once and
            // not from one of its callbacks.
            let _ = unsafe { CancelMibChangeNotify2(h) };
        }
    }
}

/// # Safety
/// `context` must point to a live [`Signal`].
unsafe fn raise(context: *const c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the registration's context (the caller's contract).
        unsafe { &*context.cast::<Signal>() }.raise();
    }));
}

unsafe extern "system" fn on_hint(context: *const c_void, _: NL_NETWORK_CONNECTIVITY_HINT) {
    // SAFETY: the context given at registration.
    unsafe { raise(context) }
}

unsafe extern "system" fn on_interface(
    context: *const c_void,
    _: *const MIB_IPINTERFACE_ROW,
    _: MIB_NOTIFICATION_TYPE,
) {
    // SAFETY: the context given at registration.
    unsafe { raise(context) }
}

unsafe extern "system" fn on_route(
    context: *const c_void,
    _: *const MIB_IPFORWARD_ROW2,
    _: MIB_NOTIFICATION_TYPE,
) {
    // SAFETY: the context given at registration.
    unsafe { raise(context) }
}

unsafe extern "system" fn on_address(
    context: *const c_void,
    _: *const MIB_UNICASTIPADDRESS_ROW,
    _: MIB_NOTIFICATION_TYPE,
) {
    // SAFETY: the context given at registration.
    unsafe { raise(context) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERNET: Hint = Hint {
        level: Some(Level::Internet),
        metered: false,
        roaming: false,
    };

    fn adapter(luid: u64, if_type: u32, gateway: bool) -> Adapter {
        Adapter {
            luid,
            index: luid as u32,
            if_type,
            up: true,
            name: format!("adapter {luid}"),
            mtu: 1500,
            metric: luid as u32,
            addresses: vec![("10.0.0.2".parse().unwrap(), 24)],
            gateways: gateway
                .then(|| "10.0.0.1".parse().unwrap())
                .into_iter()
                .collect(),
            ..Default::default()
        }
    }

    fn of(adapters: &[Adapter], route: Option<u32>, pc: Hint) -> Snapshot {
        let probe = Probe {
            hint: &|_| Hint {
                metered: true,
                ..INTERNET
            },
            bluetooth: &|i| i == 60,
            dialed_vpn: &|n| n == "adapter 23",
        };
        snapshot(adapters, route, pc, &probe, &mut Names::new())
    }

    #[test]
    fn the_adapter_with_the_route_is_the_network() {
        let a = [adapter(5, 71, true), adapter(6, 6, true)];
        let s = of(&a, Some(6), INTERNET);
        assert_eq!(s.links.len(), 1);
        assert_eq!(s.links[0].adapter, 6);
        assert_eq!(s.links[0].transport, Transport::Ethernet);
        assert_eq!(s.links[0].interface, "eth0");
        assert!(!s.links[0].metered);
        assert_eq!(s.connected, [5, 6]);
    }

    #[test]
    fn an_adapter_that_leads_out_can_be_chosen() {
        let others = |s: Snapshot| s.others.iter().map(|l| l.adapter).collect::<Vec<_>>();
        // A VPN has no gateway; a card without one leads nowhere.
        let mut down = adapter(8, 71, true);
        down.up = false;
        let a = [
            adapter(5, 71, true),
            adapter(6, 6, true),
            adapter(7, 6, false),
            down,
            adapter(9, IF_TYPE_TUNNEL, false),
        ];
        assert_eq!(others(of(&a, Some(6), INTERNET)), [5, 9]);
        assert_eq!(others(of(&a, None, INTERNET)), [5, 6, 9]);
        // Also the one that carries a VPN is there once.
        let s = of(&a, Some(9), INTERNET);
        assert_eq!(s.links.len() + s.others.len(), 3);
        assert_eq!(s.links[0].id.index, 9);
        assert!(others(of(&[], None, INTERNET)).is_empty());
    }

    #[test]
    fn no_route_or_no_connectivity_is_no_network() {
        let a = [adapter(5, 71, true)];
        assert!(of(&a, None, INTERNET).links.is_empty());
        let none = Hint {
            level: None,
            ..INTERNET
        };
        assert!(of(&a, Some(5), none).links.is_empty());
        let mut down = adapter(5, 71, true);
        down.up = false;
        let s = of(&[down], Some(5), INTERNET);
        assert!(s.links.is_empty() && s.connected.is_empty());
    }

    #[test]
    fn a_vpn_lists_what_carries_it() {
        for if_type in [IF_TYPE_TUNNEL, IF_TYPE_PROP_VIRTUAL] {
            let a = [adapter(5, 71, true), adapter(9, if_type, false)];
            let s = of(&a, Some(9), INTERNET);
            let t: Vec<_> = s.links.iter().map(|l| (l.adapter, l.transport)).collect();
            assert_eq!(t, [(9, Transport::Vpn), (5, Transport::Wifi)]);
            assert_eq!(s.links[0].interface, "tun0");
            // The carrier's cost is its own.
            assert!(!s.links[0].metered && s.links[1].metered);
        }
    }

    #[test]
    fn a_dialed_link_is_a_vpn_only_when_the_vpn_client_dialed_it() {
        let s = of(&[adapter(23, IF_TYPE_PPP, false)], Some(23), INTERNET);
        assert_eq!(s.links[0].transport, Transport::Vpn);
        let s = of(&[adapter(24, IF_TYPE_PPP, false)], Some(24), INTERNET);
        assert_eq!(s.links[0].transport, Transport::Other);
        let s = of(&[adapter(60, 6, true)], Some(60), INTERNET);
        assert_eq!(s.links[0].transport, Transport::Bluetooth);
    }

    #[test]
    fn hints_claim_only_what_windows_said() {
        use windows::Win32::Networking::WinSock::{
            NL_NETWORK_CONNECTIVITY_LEVEL_HINT, NetworkConnectivityCostHintFixed,
        };
        let level = |l: i32| {
            hint(&NL_NETWORK_CONNECTIVITY_HINT {
                ConnectivityLevel: NL_NETWORK_CONNECTIVITY_LEVEL_HINT(l),
                ..Default::default()
            })
        };
        // Unknown, none, local, internet, constrained, hidden.
        assert_eq!(level(0).level, Some(Level::Local));
        assert_eq!(level(1).level, None);
        assert_eq!(level(2).level, Some(Level::Local));
        assert_eq!(level(3).level, Some(Level::Internet));
        assert_eq!(level(4).level, Some(Level::Captive));
        assert_eq!(level(5).level, Some(Level::Local));
        // An unknown cost is not called unmetered.
        assert!(level(3).metered);
        let cost = |c| {
            hint(&NL_NETWORK_CONNECTIVITY_HINT {
                ConnectivityCost: c,
                ..Default::default()
            })
            .metered
        };
        assert!(cost(NetworkConnectivityCostHintFixed));
        assert!(!cost(NetworkConnectivityCostHintUnrestricted));
    }

    #[test]
    fn names_stay_with_their_adapter() {
        let mut names = Names::new();
        let mut idle = adapter(4, 71, false);
        idle.up = false;
        name(
            &[idle, adapter(9, 71, true), adapter(12, 6, false)],
            &mut names,
        );
        name(&[adapter(4, 71, true), adapter(13, 6, true)], &mut names);
        let n = |l: u64| names.iter().find(|x| x.0 == l).unwrap().1.as_str();
        assert_eq!(
            [n(9), n(4), n(12), n(13)],
            ["wlan0", "wlan1", "eth0", "eth1"]
        );
    }

    /// This PC's state can be read, and its notifications registered and
    /// canceled. Nothing on the PC is changed, so no notification is
    /// provoked.
    #[test]
    fn windows_answers() {
        let w = WindowsNetwork::default();
        let s = w.read();
        for l in &s.links {
            println!(
                "{:?} {:?} metered={} roaming={} {} addresses={} gateways={} dns={}; \
                 the adapter's own hint {:?}",
                l.transport,
                l.level,
                l.metered,
                l.roaming,
                l.interface,
                l.addresses.len(),
                l.gateways.len(),
                l.dns.len(),
                internet_route().map(hint_of_interface)
            );
            assert!(!l.addresses.is_empty());
            assert!(l.mtu > 0);
        }
        assert_eq!(w.read(), s, "nothing changed in between");
        let signal = Arc::new(Signal::default());
        let n = Notifications::register(signal.clone()).expect("the notifications register");
        assert_eq!(n.handles.len(), 4);
        // The callbacks raise the signal they were given.
        // SAFETY: `signal` is alive.
        unsafe {
            on_hint(
                Arc::as_ptr(&signal).cast(),
                NL_NETWORK_CONNECTIVITY_HINT::default(),
            )
        };
        assert!(signal.wait_settled(Duration::from_millis(10), Duration::from_millis(100)));
        drop(n);
    }
}
