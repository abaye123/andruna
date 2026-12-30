//! Windows' proxy settings for apps (ADR 0148): apps follow the proxy the
//! user set in Windows as Android apps follow the device's proxy.
//!
//! - [`read`] takes the user's configuration
//!   (`WinHttpGetIEProxyConfigForCurrentUser`: automatic detection, a PAC
//!   address, a static proxy and its bypass list) and [`parse`] turns it
//!   into what Android's `ProxyInfo` can hold ([`Settings`]).
//! - The system server gets it as the control line [`line`] and answers
//!   `ConnectivityManager.getDefaultProxy()` from it; a change goes to
//!   running apps as Android sends it (`PROXY_CHANGE_ACTION` and each
//!   app's `updateHttpProxy`).
//! - With automatic detection or a PAC address, apps get a PAC
//!   `ProxyInfo`; Android's `PacProxySelector` asks the system server's
//!   `com.android.net.IProxyService`, which asks sysd ([`resolve`]):
//!   Windows evaluates the script (`WinHttpGetProxyForUrl`), and when that
//!   fails the static proxy applies, as in Windows.
//! - A proxy on this PC (a loopback address) would be out of the apps'
//!   reach (ADR 0101). The endpoints of the configured proxy that are on
//!   loopback, and those a PAC answer named, are the only loopback
//!   endpoints sysd connects to for an app ([`connect_for`]): it makes the
//!   connection outside the container and duplicates the socket into the
//!   app's process.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::{info, warn};

/// Linux `EINVAL`.
const EINVAL: i32 = 22;
/// Linux `EAFNOSUPPORT`.
const EAFNOSUPPORT: i32 = 97;
/// Linux `ETIMEDOUT`.
const ETIMEDOUT: i32 = 110;
/// Linux `ENETUNREACH` and `EHOSTUNREACH`.
const ENETUNREACH: i32 = 101;
const EHOSTUNREACH: i32 = 113;
/// Linux `ECONNREFUSED`.
const ECONNREFUSED: i32 = 111;
/// Linux `AF_INET` and `AF_INET6`.
const AF_INET: i32 = 2;
const AF_INET6: i32 = 10;
/// The PAC address apps see for automatic detection without one: WPAD's
/// usual location. Apps do not fetch it; Windows resolves (see [`resolve`]).
pub const WPAD_URL: &str = "http://wpad/wpad.dat";
/// The most loopback endpoints PAC answers may add.
const MAX_PAC_LOCAL: usize = 16;

/// The user's proxy configuration as Windows reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WinConfig {
    pub auto_detect: bool,
    pub pac_url: Option<String>,
    /// `host:port`, or `scheme=host:port` entries separated by `;`.
    pub proxy: Option<String>,
    /// Hosts that skip the proxy, separated by `;` (or white space).
    pub bypass: Option<String>,
}

/// What apps get, in Android's terms.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// The proxy for HTTP and HTTPS.
    pub proxy: Option<(String, u16)>,
    /// Android's exclusion list entries (`*.example.com`, `10.*`).
    pub exclusions: Vec<String>,
    /// The PAC address apps see (with automatic detection or a script).
    pub pac: Option<String>,
}

/// Android's exclusion list entry syntax (`Proxy.EXCLLIST_REGEXP`'s
/// items): labels of letters, digits and `*`, joined by `-` and `.`.
fn valid_exclusion(s: &str) -> bool {
    !s.is_empty()
        && s.split('.').all(|label| {
            !label.is_empty()
                && label.split('-').all(|p| {
                    !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '*')
                })
        })
}

/// A `host:port` (or `[v6]:port`, or `host` alone, port 80).
fn host_port(s: &str) -> Option<(String, u16)> {
    let s = s.trim();
    let s = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
        .unwrap_or(s)
        .trim_end_matches('/');
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('[') {
        let (h, tail) = rest.split_once(']')?;
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if tail.is_empty() => 80,
            None => return None,
        };
        return Some((h.to_string(), port));
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => Some((h.to_string(), p.parse().ok()?)),
        Some(_) => None,
        None => Some((s.to_string(), 80)),
    }
}

/// The proxy for HTTP and HTTPS in Windows' proxy string: the single
/// proxy, or the `https=` entry, else the `http=` one. A configuration
/// with only `socks=` or `ftp=` gives none (Android's global proxy is an
/// HTTP proxy).
fn pick_proxy(s: &str) -> Option<(String, u16)> {
    let entries: Vec<&str> = s
        .split([';', ' '])
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .collect();
    let mut http = None;
    let mut https = None;
    let mut plain = None;
    for e in entries {
        match e.split_once('=') {
            Some((scheme, v)) => match scheme.trim().to_ascii_lowercase().as_str() {
                "https" => https = https.or(host_port(v)),
                "http" => http = http.or(host_port(v)),
                _ => {}
            },
            None => plain = plain.or(host_port(e)),
        }
    }
    plain.or(https).or(http)
}

/// Windows' bypass list as Android exclusions. `<local>` (names without a
/// dot) has no Android form and is left out; so are entries with a scheme
/// or a port.
fn exclusions(bypass: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in bypass.split([';', ' ', ',', '\t', '\n', '\r']) {
        let e = e.trim().to_ascii_lowercase();
        if valid_exclusion(&e) && !out.contains(&e) {
            out.push(e);
        }
    }
    out
}

/// What apps get for `c` (module documentation).
pub fn parse(c: &WinConfig) -> Settings {
    let pac = c
        .pac_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
        .or_else(|| c.auto_detect.then(|| WPAD_URL.to_string()));
    Settings {
        proxy: c.proxy.as_deref().and_then(pick_proxy),
        exclusions: c.bypass.as_deref().map(exclusions).unwrap_or_default(),
        pac,
    }
}

/// The system server's control line:
/// `proxy <host|-> <port> <exclusions,comma-separated|-> <pac-url|->`.
pub fn line(s: &Settings) -> String {
    let (host, port) = match &s.proxy {
        Some((h, p)) => (h.as_str(), *p),
        None => ("-", 0),
    };
    let excl = if s.exclusions.is_empty() {
        "-".to_string()
    } else {
        s.exclusions.join(",")
    };
    let pac = s
        .pac
        .as_deref()
        .filter(|u| !u.contains(char::is_whitespace))
        .unwrap_or("-");
    format!("proxy {host} {port} {excl} {pac}\n")
}

/// The endpoints of a proxy host that an app may not reach itself: a
/// loopback address, `localhost` (both of its addresses), or an address of
/// the local network, which an app without that permission must reach for
/// the internet (ADR 0247).
fn brokered_endpoints(host: &str, port: u16) -> Vec<SocketAddr> {
    if host.eq_ignore_ascii_case("localhost") {
        return vec![
            SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
            SocketAddr::new(Ipv6Addr::LOCALHOST.into(), port),
        ];
    }
    match host.parse::<IpAddr>() {
        Ok(ip)
            if ip.to_canonical().is_loopback()
                || andruna_lx::inet::local::is_local(&SocketAddr::new(ip, port)) =>
        {
            vec![SocketAddr::new(ip.to_canonical(), port)]
        }
        _ => vec![],
    }
}

/// Where the configuration comes from.
#[derive(Clone, Debug)]
pub enum Source {
    /// The user's Windows settings.
    Windows,
    /// A fixed configuration, for tests (which must not change the
    /// user's settings).
    Fixed(WinConfig),
}

#[derive(Default)]
struct State {
    config: WinConfig,
    settings: Settings,
    /// Loopback endpoints PAC answers named.
    pac_local: Vec<SocketAddr>,
    /// Why Windows last had no answer, to log a reason once and not with
    /// every request.
    pac_error: Option<String>,
}

impl State {
    /// Whether `error` is news: the last request did not fail with it.
    fn pac_failed(&mut self, error: &str) -> bool {
        if self.pac_error.as_deref() == Some(error) {
            return false;
        }
        self.pac_error = Some(error.into());
        true
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static SOURCE: Mutex<Option<Source>> = Mutex::new(None);

type Listener = Arc<dyn Fn(&Settings, &[String]) + Send + Sync>;
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reads the configuration from the source.
pub fn read() -> WinConfig {
    match lock(&SOURCE).clone().unwrap_or(Source::Windows) {
        Source::Windows => win::current_user_config().unwrap_or_default(),
        Source::Fixed(c) => c,
    }
}

/// Replaces the source (tests) and applies it now.
pub fn set_source(s: Source) {
    *lock(&SOURCE) = Some(s);
    reload("source");
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = lock(&STATE);
    let st = g.get_or_insert_with(|| {
        let config = read();
        State {
            settings: parse(&config),
            config,
            pac_local: vec![],
            pac_error: None,
        }
    });
    f(st)
}

/// The settings apps get now.
pub fn current() -> Settings {
    with_state(|s| s.settings.clone())
}

fn endpoints_of(st: &State) -> Vec<SocketAddr> {
    let mut v: Vec<SocketAddr> = st
        .settings
        .proxy
        .as_ref()
        .map(|(h, p)| brokered_endpoints(h, *p))
        .unwrap_or_default();
    for e in &st.pac_local {
        if !v.contains(e) {
            v.push(*e);
        }
    }
    v
}

/// The loopback endpoints apps may reach through sysd now, as strings.
pub fn local_endpoints() -> Vec<String> {
    with_state(|s| endpoints_of(s).iter().map(SocketAddr::to_string).collect())
}

/// Calls `f` with the settings and the loopback endpoints after each
/// change.
pub fn on_change(f: impl Fn(&Settings, &[String]) + Send + Sync + 'static) {
    lock(&LISTENERS).push(Arc::new(f));
}

fn notify() {
    let (s, e) = (current(), local_endpoints());
    let listeners: Vec<Listener> = lock(&LISTENERS).clone();
    for l in listeners {
        l(&s, &e);
    }
}

/// Reads the configuration again; tells the listeners when it changed.
pub fn reload(why: &str) {
    let config = read();
    let changed = with_state(|st| {
        if st.config == config {
            return false;
        }
        st.settings = parse(&config);
        st.config = config;
        st.pac_local.clear();
        st.pac_error = None;
        true
    });
    if changed {
        let s = current();
        info!(
            "proxy",
            why = why,
            proxy = s
                .proxy
                .as_ref()
                .map_or("-".to_string(), |(h, p)| format!("{h}:{p}")),
            pac = s.pac.as_deref().unwrap_or("-"),
            exclusions = s.exclusions.len(),
            local = local_endpoints().join(",")
        );
        notify();
    }
}

/// Watches Windows' proxy settings (from the first call on).
pub fn watch() {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let _ = current();
    if let Err(e) = crate::regwatch::watch(
        "proxy-watch",
        &[
            (
                HKEY_CURRENT_USER,
                r"Software\Microsoft\Windows\CurrentVersion\Internet Settings",
            ),
            (
                HKEY_CURRENT_USER,
                r"Software\Policies\Microsoft\Windows\CurrentVersion\Internet Settings",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\Policies\Microsoft\Windows\CurrentVersion\Internet Settings",
            ),
        ],
        Duration::from_millis(300),
        || reload("change"),
    ) {
        warn!("proxy_watch_failed", error = e);
    }
}

/// Whether `host` matches a Windows bypass list (`*` wildcards, `<local>`
/// for names without a dot).
fn bypassed(host: &str, bypass: &str) -> bool {
    let host = host.to_ascii_lowercase();
    bypass
        .split([';', ' ', ',', '\t'])
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .any(|e| {
            if e == "<local>" {
                return !host.contains('.');
            }
            glob(e.as_bytes(), host.as_bytes())
        })
}

fn glob(p: &[u8], s: &[u8]) -> bool {
    match p.split_first() {
        None => s.is_empty(),
        Some((b'*', rest)) => (0..=s.len()).any(|i| glob(rest, &s[i..])),
        Some((c, rest)) => s.first() == Some(c) && glob(rest, &s[1..]),
    }
}

/// Windows' proxy list (`a:80;b:8080`, maybe with `scheme=` entries) as
/// a PAC answer (`PROXY a:80; PROXY b:8080`).
fn pac_answer(list: &str, scheme: &str) -> String {
    let mut out = Vec::new();
    for e in list
        .split([';', ' '])
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        let v = match e.split_once('=') {
            Some((s, v)) if s.eq_ignore_ascii_case(scheme) => v,
            Some(_) => continue,
            None => e,
        };
        if let Some((h, p)) = host_port(v) {
            let h = if h.contains(':') { format!("[{h}]") } else { h };
            out.push(format!("PROXY {h}:{p}"));
        }
    }
    if out.is_empty() {
        "DIRECT".into()
    } else {
        out.join("; ")
    }
}

/// The PAC answer for `url` (`PROXY host:port; ...` or `DIRECT`), as
/// Android's `IProxyService.resolvePacFile` gives it. Loopback proxies in
/// the answer become reachable for apps.
pub fn resolve(url: &str) -> String {
    let config = with_state(|s| s.config.clone());
    let scheme = url.split_once("://").map_or("http", |(s, _)| s);
    let host = url
        .split_once("://")
        .map_or(url, |(_, r)| r)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host_only = if let Some(r) = host.strip_prefix('[') {
        r.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    let from_pac = if config.auto_detect || config.pac_url.is_some() {
        match win::proxy_for_url(url, config.auto_detect, config.pac_url.as_deref()) {
            Ok(r) => {
                with_state(|st| st.pac_error = None);
                Some(r.map_or("DIRECT".to_string(), |l| pac_answer(&l, scheme)))
            }
            // Also where Windows looks for a proxy and the network names
            // none, as on most home networks.
            Err(e) => {
                let e = e.to_string();
                if with_state(|st| st.pac_failed(&e)) {
                    warn!("proxy_pac_failed", error = e);
                }
                None
            }
        }
    } else {
        None
    };
    let answer = from_pac.unwrap_or_else(|| match &config.proxy {
        Some(p)
            if !config
                .bypass
                .as_deref()
                .is_some_and(|b| bypassed(host_only, b)) =>
        {
            pac_answer(p, scheme)
        }
        _ => "DIRECT".into(),
    });
    // Loopback proxies of the answer.
    let mut added = false;
    for e in answer.split(';').map(str::trim) {
        let Some((h, p)) = e.strip_prefix("PROXY ").and_then(host_port) else {
            continue;
        };
        for ep in brokered_endpoints(&h, p) {
            added |= with_state(|st| {
                if st.pac_local.contains(&ep) || st.pac_local.len() >= MAX_PAC_LOCAL {
                    return false;
                }
                st.pac_local.push(ep);
                true
            });
        }
    }
    if added {
        notify();
    }
    answer
}

/// The first proxy of a PAC answer ([`resolve`]); `None`: a direct
/// connection comes first.
pub fn first_proxy(answer: &str) -> Option<(String, u16)> {
    host_port(answer.split(';').next()?.trim().strip_prefix("PROXY ")?)
}

/// Connects a TCP socket of Linux `family` to `target`, one of the
/// loopback endpoints apps may reach, outside the container, and
/// duplicates it into process `pid`: the `WSAPROTOCOL_INFOW` bytes, or the
/// Linux errno. With `local_network`, `target` may also be a device of the
/// local network, never this PC (ADR 0247), reached through the adapter
/// `index`. Without `windows` the app does not use Windows' proxy (ADR
/// 0250). Any other target is refused.
pub fn connect_for(
    pid: u32,
    family: i32,
    target: &str,
    local_network: bool,
    windows: bool,
    index: Option<u32>,
) -> Result<Vec<u8>, i32> {
    use andruna_lx::inet::local;
    let addr: SocketAddr = target.parse().map_err(|_| EINVAL)?;
    // An IPv6 address keeps its scope (the adapter of a link-local one).
    let canon = match addr.ip().to_canonical() {
        IpAddr::V4(ip) => SocketAddr::new(ip.into(), addr.port()),
        IpAddr::V6(_) => addr,
    };
    let near = local_network && local::is_local(&canon) && !local::is_own(canon.ip());
    let allowed = near || (windows && with_state(|s| endpoints_of(s).contains(&canon)));
    if !allowed {
        warn!("proxy_connect_refused", pid = pid, target = target);
        return Err(ECONNREFUSED);
    }
    win::connect_and_duplicate(pid, family, canon, index).map(|(info, _)| info)
}

/// The Windows calls.
pub mod win {
    use std::ffi::c_void;
    use std::io;
    use std::net::SocketAddr;

    use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_NAMED_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY,
        WINHTTP_AUTO_DETECT_TYPE_DHCP, WINHTTP_AUTO_DETECT_TYPE_DNS_A,
        WINHTTP_AUTOPROXY_AUTO_DETECT, WINHTTP_AUTOPROXY_CONFIG_URL, WINHTTP_AUTOPROXY_OPTIONS,
        WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_PROXY_INFO, WinHttpCloseHandle,
        WinHttpGetIEProxyConfigForCurrentUser, WinHttpGetProxyForUrl, WinHttpOpen,
    };
    use windows::Win32::Networking::WinSock as ws;
    use windows::core::{HSTRING, PCWSTR, PWSTR};

    use super::{
        AF_INET, AF_INET6, EAFNOSUPPORT, ECONNREFUSED, EHOSTUNREACH, ENETUNREACH, ETIMEDOUT,
        WinConfig,
    };

    /// Takes a string WinHTTP allocated.
    fn take(p: PWSTR) -> Option<String> {
        if p.is_null() {
            return None;
        }
        // SAFETY: WinHTTP returns NUL-terminated strings it allocated with
        // GlobalAlloc; read once, freed once.
        let s = unsafe { p.to_string() }.ok();
        // SAFETY: as above; freed once.
        let _ = unsafe { GlobalFree(Some(HGLOBAL(p.0 as *mut c_void))) };
        s.filter(|s| !s.is_empty())
    }

    /// The user's proxy configuration.
    pub fn current_user_config() -> io::Result<WinConfig> {
        let mut c = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
        // SAFETY: `c` is a valid out structure; its strings are taken
        // below.
        unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut c) }.map_err(io::Error::other)?;
        Ok(WinConfig {
            auto_detect: c.fAutoDetect.as_bool(),
            pac_url: take(c.lpszAutoConfigUrl),
            proxy: take(c.lpszProxy),
            bypass: take(c.lpszProxyBypass),
        })
    }

    /// Windows' proxy list for `url` by automatic detection or the script
    /// at `pac`; `None`: direct.
    pub fn proxy_for_url(url: &str, auto: bool, pac: Option<&str>) -> io::Result<Option<String>> {
        // SAFETY: a new WinHTTP session without a proxy of its own (the
        // script is fetched directly, as Windows does); closed below.
        let session = unsafe {
            WinHttpOpen(
                &HSTRING::from("Andruna"),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if session.is_null() {
            return Err(io::Error::last_os_error());
        }
        let pac_w = pac.map(HSTRING::from);
        let mut opts = WINHTTP_AUTOPROXY_OPTIONS {
            fAutoLogonIfChallenged: true.into(),
            ..Default::default()
        };
        if auto {
            opts.dwFlags |= WINHTTP_AUTOPROXY_AUTO_DETECT;
            opts.dwAutoDetectFlags = WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
        }
        if let Some(p) = &pac_w {
            opts.dwFlags |= WINHTTP_AUTOPROXY_CONFIG_URL;
            opts.lpszAutoConfigUrl = PCWSTR(p.as_ptr());
        }
        let mut info = WINHTTP_PROXY_INFO::default();
        // SAFETY: a live session; the strings outlive the call; `info`'s
        // strings are taken below.
        let r =
            unsafe { WinHttpGetProxyForUrl(session, &HSTRING::from(url), &mut opts, &mut info) };
        // SAFETY: closed once.
        let _ = unsafe { WinHttpCloseHandle(session) };
        r.map_err(io::Error::other)?;
        let list = take(info.lpszProxy);
        let _ = take(info.lpszProxyBypass);
        Ok(if info.dwAccessType == WINHTTP_ACCESS_TYPE_NAMED_PROXY {
            list
        } else {
            debug_assert!(info.dwAccessType == WINHTTP_ACCESS_TYPE_NO_PROXY || list.is_none());
            None
        })
    }

    struct Sock(ws::SOCKET);

    impl Drop for Sock {
        fn drop(&mut self) {
            // SAFETY: owned by this value and closed once; a duplicate in
            // another process keeps the connection open.
            let _ = unsafe { ws::closesocket(self.0) };
        }
    }

    fn startup() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let mut d = ws::WSADATA::default();
            // SAFETY: a valid out structure; a failure shows in the calls
            // that follow.
            let _ = unsafe { ws::WSAStartup(0x0202, &mut d) };
        });
    }

    fn last() -> i32 {
        // SAFETY: reads the thread's Winsock error.
        unsafe { ws::WSAGetLastError() }.0
    }

    fn errno(wsa: i32) -> i32 {
        match wsa {
            x if x == ws::WSAETIMEDOUT.0 => ETIMEDOUT,
            x if x == ws::WSAEHOSTUNREACH.0 => EHOSTUNREACH,
            x if x == ws::WSAENETUNREACH.0 => ENETUNREACH,
            _ => ECONNREFUSED,
        }
    }

    /// Connects (family as the guest's socket, an IPv4 target mapped into
    /// IPv6 for an IPv6 socket) and duplicates the socket into `pid`.
    pub fn connect_and_duplicate(
        pid: u32,
        family: i32,
        target: SocketAddr,
        index: Option<u32>,
    ) -> Result<(Vec<u8>, SocketAddr), i32> {
        let s = connected(family, target, index)?;
        let from = s.local_addr().map_err(|_| ECONNREFUSED)?;
        let mut info = ws::WSAPROTOCOL_INFOW::default();
        // SAFETY: a live connected socket; `info` receives the duplicate's
        // description for process `pid`.
        if unsafe { ws::WSADuplicateSocketW(raw(&s), pid, &mut info) } != 0 {
            return Err(errno(last()));
        }
        // SAFETY: a plain-data structure viewed as its bytes.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &info as *const ws::WSAPROTOCOL_INFOW as *const u8,
                size_of::<ws::WSAPROTOCOL_INFOW>(),
            )
        };
        Ok((bytes.to_vec(), from))
    }

    fn raw(s: &std::net::TcpStream) -> ws::SOCKET {
        use std::os::windows::io::AsRawSocket;
        ws::SOCKET(s.as_raw_socket() as usize)
    }

    /// The connection ends with a reset when it is closed.
    pub fn reset_on_close(s: &std::net::TcpStream) {
        let now = ws::LINGER {
            l_onoff: 1,
            l_linger: 0,
        };
        // SAFETY: a plain-data structure viewed as its bytes.
        let value = unsafe {
            std::slice::from_raw_parts((&raw const now).cast::<u8>(), size_of::<ws::LINGER>())
        };
        // SAFETY: a live socket and an option value of its size.
        unsafe { ws::setsockopt(raw(s), ws::SOL_SOCKET, ws::SO_LINGER, Some(value)) };
    }

    /// Ends a read or write of `s` that another thread waits in; shutting the
    /// socket down does not wake it.
    pub fn cancel_waits(s: &std::net::TcpStream) {
        use std::os::windows::io::AsRawSocket;
        let h = windows::Win32::Foundation::HANDLE(s.as_raw_socket() as *mut _);
        // SAFETY: a live socket, which is a file handle; no operation is
        // named, so no memory is read.
        let _ = unsafe { windows::Win32::System::IO::CancelIoEx(h, None) };
    }

    /// Connects to `target` through the adapter `index`; never through
    /// another one.
    pub fn connect(target: SocketAddr, index: Option<u32>) -> Result<std::net::TcpStream, i32> {
        connected(
            if target.is_ipv4() { AF_INET } else { AF_INET6 },
            target,
            index,
        )
    }

    fn connected(
        family: i32,
        target: SocketAddr,
        index: Option<u32>,
    ) -> Result<std::net::TcpStream, i32> {
        startup();
        let v6 = match (family, target) {
            (AF_INET6, _) => true,
            (AF_INET, SocketAddr::V4(_)) => false,
            _ => return Err(EAFNOSUPPORT),
        };
        let af = if v6 { ws::AF_INET6.0 } else { ws::AF_INET.0 };
        // SAFETY: plain values, no protocol info.
        let s = unsafe {
            ws::WSASocketW(
                i32::from(af),
                ws::SOCK_STREAM.0,
                ws::IPPROTO_TCP.0,
                None,
                0,
                ws::WSA_FLAG_OVERLAPPED | ws::WSA_FLAG_NO_HANDLE_INHERIT,
            )
        }
        .map_err(|_| errno(last()))?;
        let s = Sock(s);
        if v6 {
            // Also IPv4, and before the adapter is set for it.
            let off = 0i32.to_ne_bytes();
            // SAFETY: a live socket; a four-byte option value.
            unsafe { ws::setsockopt(s.0, ws::IPPROTO_IPV6.0, ws::IPV6_V6ONLY, Some(&off)) };
        }
        // A peer that vanished without a word (sleep, a VPN that dropped)
        // ends the connection after about two minutes.
        let tcp = ws::IPPROTO_TCP.0;
        for (level, name, value) in [
            (ws::SOL_SOCKET, ws::SO_KEEPALIVE, 1i32),
            (tcp, ws::TCP_KEEPIDLE, 60),
            (tcp, ws::TCP_KEEPINTVL, 10),
            (tcp, ws::TCP_KEEPCNT, 6),
        ] {
            // SAFETY: a live socket; a four-byte option value.
            unsafe { ws::setsockopt(s.0, level, name, Some(&value.to_ne_bytes())) };
        }
        // An adapter does not lead to the PC itself.
        let ip = target.ip().to_canonical();
        if let Some(i) = index.filter(|_| !andruna_lx::inet::local::is_own(ip)) {
            // IP_UNICAST_IF takes the index in network byte order.
            let (level, value) = if ip.is_ipv4() {
                (ws::IPPROTO_IP.0, i.to_be_bytes())
            } else {
                (ws::IPPROTO_IPV6.0, i.to_ne_bytes())
            };
            // SAFETY: a live socket; a four-byte option value.
            if unsafe { ws::setsockopt(s.0, level, ws::IP_UNICAST_IF, Some(&value)) } != 0 {
                return Err(ENETUNREACH);
            }
        }
        let r = if v6 {
            let ip = match target {
                SocketAddr::V4(a) => a.ip().to_ipv6_mapped(),
                SocketAddr::V6(a) => *a.ip(),
            };
            let mut a = ws::SOCKADDR_IN6 {
                sin6_family: ws::AF_INET6,
                sin6_port: target.port().to_be(),
                ..Default::default()
            };
            a.sin6_addr.u.Byte = ip.octets();
            if let SocketAddr::V6(t) = target {
                a.Anonymous.sin6_scope_id = t.scope_id();
            }
            // SAFETY: a live socket and a valid address of its size.
            unsafe {
                ws::connect(
                    s.0,
                    &a as *const ws::SOCKADDR_IN6 as *const ws::SOCKADDR,
                    size_of::<ws::SOCKADDR_IN6>() as i32,
                )
            }
        } else {
            let SocketAddr::V4(t) = target else {
                return Err(EAFNOSUPPORT);
            };
            let mut a = ws::SOCKADDR_IN {
                sin_family: ws::AF_INET,
                sin_port: t.port().to_be(),
                ..Default::default()
            };
            a.sin_addr.S_un.S_addr = u32::from_ne_bytes(t.ip().octets());
            // SAFETY: a live socket and a valid address of its size.
            unsafe {
                ws::connect(
                    s.0,
                    &a as *const ws::SOCKADDR_IN as *const ws::SOCKADDR,
                    size_of::<ws::SOCKADDR_IN>() as i32,
                )
            }
        };
        if r == ws::SOCKET_ERROR {
            return Err(errno(last()));
        }
        use std::os::windows::io::FromRawSocket;
        let raw = s.0.0;
        std::mem::forget(s);
        // SAFETY: a live socket, owned by the stream from here on.
        Ok(unsafe { std::net::TcpStream::from_raw_socket(raw as u64) })
    }

    /// Whether this process has the end `peer` of a connection to `here`,
    /// both on the loopback of IPv4.
    pub fn own_connection(peer: std::net::SocketAddrV4, here: std::net::SocketAddrV4) -> bool {
        use windows::Win32::NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
        };
        let mut size = 64 * 1024u32;
        for _ in 0..5 {
            let mut buf = vec![0u32; size.div_ceil(4) as usize];
            // SAFETY: `buf` is writable for `size` bytes.
            let r = unsafe {
                GetExtendedTcpTable(
                    Some(buf.as_mut_ptr().cast()),
                    &mut size,
                    false,
                    ws::AF_INET.0.into(),
                    TCP_TABLE_OWNER_PID_CONNECTIONS,
                    0,
                )
            };
            match r {
                0 => {
                    const WORDS: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
                    // State, local address and port, remote address and
                    // port, process; addresses and ports in network order.
                    let port = |w: u32| u16::from_be(w as u16);
                    let ip = |w: u32| std::net::Ipv4Addr::from(w.to_ne_bytes());
                    return buf[1..].chunks_exact(WORDS).take(buf[0] as usize).any(|r| {
                        (ip(r[1]), port(r[2])) == (*peer.ip(), peer.port())
                            && (ip(r[3]), port(r[4])) == (*here.ip(), here.port())
                            && r[5] == std::process::id()
                    });
                }
                // ERROR_INSUFFICIENT_BUFFER
                122 => size += 16 * 1024,
                _ => return false,
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(proxy: Option<&str>, bypass: Option<&str>) -> WinConfig {
        WinConfig {
            proxy: proxy.map(String::from),
            bypass: bypass.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn a_failure_is_news_once() {
        let mut st = State {
            config: WinConfig::default(),
            settings: Settings::default(),
            pac_local: vec![],
            pac_error: None,
        };
        assert!(st.pac_failed("a"));
        assert!(!st.pac_failed("a"));
        assert!(st.pac_failed("b"), "another reason");
        st.pac_error = None;
        assert!(st.pac_failed("b"), "after an answer");
    }

    #[test]
    fn no_configuration_is_no_proxy() {
        let s = parse(&WinConfig::default());
        assert_eq!(s, Settings::default());
        assert_eq!(line(&s), "proxy - 0 - -\n");
    }

    #[test]
    fn a_static_proxy_and_its_bypass_list() {
        let s = parse(&cfg(
            Some("proxy.corp:8080"),
            Some("*.corp.example;10.*; <local>;http://x;host:80;LOCALHOST;*.corp.example"),
        ));
        assert_eq!(s.proxy, Some(("proxy.corp".into(), 8080)));
        assert_eq!(s.exclusions, ["*.corp.example", "10.*", "localhost"]);
        assert_eq!(s.pac, None);
        assert_eq!(
            line(&s),
            "proxy proxy.corp 8080 *.corp.example,10.*,localhost -\n"
        );
    }

    #[test]
    fn per_scheme_proxies_take_https_first() {
        let s = parse(&cfg(Some("http=a:3128;https=b:3129;socks=c:1080"), None));
        assert_eq!(s.proxy, Some(("b".into(), 3129)));
        let s = parse(&cfg(Some("http=a:3128"), None));
        assert_eq!(s.proxy, Some(("a".into(), 3128)));
        // Only SOCKS: Android's global proxy is an HTTP proxy.
        assert_eq!(parse(&cfg(Some("socks=c:1080"), None)).proxy, None);
        // No port: 80; a scheme prefix is dropped.
        assert_eq!(
            parse(&cfg(Some("http://p"), None)).proxy,
            Some(("p".into(), 80))
        );
        assert_eq!(
            parse(&cfg(Some("[::1]:8888"), None)).proxy,
            Some(("::1".into(), 8888))
        );
    }

    #[test]
    fn pac_and_automatic_detection() {
        let s = parse(&WinConfig {
            pac_url: Some("http://cfg.corp/proxy.pac".into()),
            auto_detect: true,
            proxy: Some("p:1".into()),
            ..Default::default()
        });
        assert_eq!(s.pac.as_deref(), Some("http://cfg.corp/proxy.pac"));
        assert_eq!(line(&s), "proxy p 1 - http://cfg.corp/proxy.pac\n");
        let s = parse(&WinConfig {
            auto_detect: true,
            ..Default::default()
        });
        assert_eq!(s.pac.as_deref(), Some(WPAD_URL));
    }

    #[test]
    fn the_brokered_endpoints_are_the_proxys_only() {
        assert_eq!(
            brokered_endpoints("127.0.0.1", 8888),
            ["127.0.0.1:8888".parse::<SocketAddr>().unwrap()]
        );
        assert_eq!(brokered_endpoints("localhost", 3128).len(), 2);
        assert_eq!(
            brokered_endpoints("::ffff:127.0.0.1", 1),
            ["127.0.0.1:1".parse::<SocketAddr>().unwrap()]
        );
        assert!(brokered_endpoints("proxy.corp", 8080).is_empty());
        assert!(brokered_endpoints("203.0.113.1", 8080).is_empty());
        // On the local network: also for an app that may not go there.
        assert_eq!(
            brokered_endpoints("10.255.255.1", 8080),
            ["10.255.255.1:8080".parse::<SocketAddr>().unwrap()]
        );
    }

    #[test]
    fn windows_proxy_lists_become_pac_answers() {
        assert_eq!(
            pac_answer("a:80;b:8080", "https"),
            "PROXY a:80; PROXY b:8080"
        );
        assert_eq!(pac_answer("http=a:80;https=b:81", "https"), "PROXY b:81");
        assert_eq!(pac_answer("ftp=a:21", "https"), "DIRECT");
        assert_eq!(pac_answer("[::1]:3128", "http"), "PROXY [::1]:3128");
    }

    #[test]
    fn bypass_matching() {
        assert!(bypassed("intranet", "<local>"));
        assert!(!bypassed("example.com", "<local>"));
        assert!(bypassed("a.corp.example", "*.corp.example"));
        assert!(bypassed("10.1.2.3", "x;10.*"));
        assert!(!bypassed("example.com", "*.corp.example"));
    }

    #[test]
    fn windows_configuration_is_read() {
        // Whatever the user set; the call must work.
        win::current_user_config().unwrap();
    }
}
