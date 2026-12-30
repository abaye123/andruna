//! What the user chose for one app's network (ADR 0250): its proxy (as
//! Windows', none, or one of its own) and the PC's adapter it uses.
//!
//! A file per package, `system\network\<package>.json`; without one the app
//! follows Windows. The proxy's password is in it encrypted for the Windows
//! user and leaves sysd only towards the proxy. A file that cannot be read,
//! or a password that cannot be decrypted, is not "no choice": the app has
//! no way out until the user chooses again.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use andruna_ipc::{
    AdapterInfo, AppNetworkState, ErrorCode, ProxyKind, ProxyMode, Request, Response,
    is_valid_package_name,
};
use serde::{Deserialize, Serialize};

use andruna_ipc::host::WebProxy;

use crate::app_proxy::tunnel::MAX_SOCKS_CREDENTIAL;
use crate::network::Adapter;
use crate::server::Context;
use crate::{error, info, warn};

/// Binds the encrypted password to its use; the package is added.
const ENTROPY: &str = "andruna app proxy 1 ";
const MAX_HOST: usize = 253;
/// Of the user name and of the password, in bytes.
const MAX_CREDENTIAL: usize = 256;

/// What the app's own proxy speaks (ADR 0289).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Http,
    Socks5,
}

/// A proxy of the app's own.
#[derive(Clone, PartialEq, Eq)]
pub struct Own {
    pub kind: Kind,
    /// Also the connections the app opens itself (ADR 0289).
    pub all: bool,
    pub host: String,
    pub port: u16,
    /// The user name and the password.
    pub login: Option<(String, String)>,
}

/// Not derived: a password never reaches a log.
impl std::fmt::Debug for Own {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} {}:{}", self.kind, self.host, self.port)?;
        if self.login.is_some() {
            f.write_str(" with a login")?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Proxy {
    /// Windows' proxy settings (ADR 0148).
    #[default]
    Windows,
    None,
    Own(Own),
    /// The user's choice cannot be read: nothing connects.
    Unreadable,
}

pub use andruna_ipc::host::Route;

/// Which of the networks the system server knows is the app's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Network {
    /// The PC's.
    Auto,
    Id(u32),
    /// The chosen one is not connected, and the user wants no other.
    None,
}

/// The proxy an app is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    Windows,
    None,
    /// [`crate::app_proxy::OWN`].
    Own,
}

/// The `package-network` line of `package`.
pub fn line(package: &str, network: Network, proxy: Shown) -> String {
    let network = match network {
        Network::Auto => "auto".to_string(),
        Network::Id(id) => id.to_string(),
        Network::None => "none".to_string(),
    };
    let own = crate::app_proxy::OWN;
    match proxy {
        Shown::Windows => format!("package-network {package} {network} windows - 0\n"),
        Shown::None => format!("package-network {package} {network} none - 0\n"),
        Shown::Own => format!(
            "package-network {package} {network} own {} {}\n",
            own.ip(),
            own.port()
        ),
    }
}

/// What a process of the app is told ([`andruna_ipc::host`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub local_proxies: Vec<String>,
    pub route: Route,
    /// Only at its start.
    pub web_proxy: WebProxy,
    /// All connections through the app's own proxy. Only at its start: a
    /// change ends the app's processes.
    pub through: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Kept {
    #[serde(default)]
    proxy: KeptProxy,
    #[serde(default)]
    adapter: Option<KeptAdapter>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
enum KeptProxy {
    #[default]
    Windows,
    None,
    Own {
        /// Not in a file from before there was a choice.
        #[serde(default)]
        kind: Kind,
        /// All connections go through it.
        #[serde(default)]
        all: bool,
        host: String,
        port: u16,
        #[serde(default)]
        user: String,
        /// The password, encrypted for the Windows user, in hex.
        #[serde(default)]
        password: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct KeptAdapter {
    /// Windows' identifier of the adapter, which stays with it.
    id: String,
    /// Its name when it was chosen, to say which one is gone.
    name: String,
    /// Use the one Windows chooses while it is not connected.
    #[serde(default)]
    fall_back: bool,
}

/// The adapter of a choice that cannot be read; no adapter has this id.
const UNREADABLE: &str = "unreadable";

/// `Err`: there is a file, and nobody knows what it says.
type Entry = Result<Kept, ()>;

pub struct AppNetworks {
    dir: PathBuf,
    entries: Mutex<BTreeMap<String, Entry>>,
    /// The directory could not be listed: nobody knows who has a choice.
    unlisted: bool,
}

/// What the user chose of the password with a proxy.
#[derive(Clone, PartialEq, Eq)]
pub enum Password {
    Keep,
    Set(String),
}

/// What the user chose for an app's proxy.
#[derive(Clone)]
pub struct Chosen<'a> {
    pub mode: ProxyMode,
    /// Its kind and whether all connections go through it; `None`: as chosen
    /// before, from a manager that does not know of them.
    pub kind: Option<(ProxyKind, bool)>,
    pub host: &'a str,
    pub port: u16,
    pub user: &'a str,
    pub password: Password,
}

impl Chosen<'_> {
    /// Windows' proxy, or none.
    pub fn plain(mode: ProxyMode) -> Self {
        Chosen {
            mode,
            kind: None,
            host: "",
            port: 0,
            user: "",
            password: Password::Keep,
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.is_ascii() || !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

fn entropy(package: &str) -> Vec<u8> {
    format!("{ENTROPY}{package}").into_bytes()
}

/// A proxy's host as the user typed it: a name or an address, without a
/// scheme, a port or white space.
pub fn valid_host(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= MAX_HOST
        && (h.parse::<std::net::IpAddr>().is_ok()
            || h.split('.').all(|l| {
                !l.is_empty()
                    && l.len() <= 63
                    && !l.starts_with('-')
                    && !l.ends_with('-')
                    && l.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            }))
}

impl AppNetworks {
    pub fn new(dir: PathBuf) -> Self {
        let mut entries = BTreeMap::new();
        let list = match std::fs::read_dir(&dir).and_then(|d| d.collect::<io::Result<Vec<_>>>()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            l => l,
        };
        if let Err(e) = &list {
            error!("app_networks_unreadable", error = e);
        }
        let unlisted = list.is_err();
        for e in list.unwrap_or_default() {
            let path = e.path();
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let Some(package) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let read = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<Kept>(&b).map_err(|e| e.to_string()));
            if let Err(e) = &read {
                warn!("app_network_unreadable", package = package, error = e);
            }
            entries.insert(package.to_string(), read.map_err(|_| ()));
        }
        Self {
            dir,
            entries: Mutex::new(entries),
            unlisted,
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `None`: no choice.
    fn entry(&self, package: &str) -> Option<Entry> {
        let known = self.lock().get(package).cloned();
        known.or(self.unlisted.then_some(Err(())))
    }

    fn path(&self, package: &str) -> PathBuf {
        self.dir.join(format!("{package}.json"))
    }

    fn change(&self, package: &str, f: impl FnOnce(&mut Kept) -> io::Result<()>) -> io::Result<()> {
        let mut all = self.lock();
        let before = all.get(package).cloned();
        let before = before.or(self.unlisted.then_some(Err(())));
        let mut now = match before {
            None => Kept::default(),
            Some(Ok(k)) => k,
            // The user chooses anew; what cannot be read stays closed: an
            // adapter nobody has.
            Some(Err(())) => Kept {
                proxy: KeptProxy::Own {
                    kind: Kind::Http,
                    all: true,
                    host: String::new(),
                    port: 0,
                    user: String::new(),
                    password: None,
                },
                adapter: Some(KeptAdapter {
                    id: UNREADABLE.into(),
                    name: "?".into(),
                    fall_back: false,
                }),
            },
        };
        f(&mut now)?;
        write(&self.dir, &self.path(package), &now)?;
        all.insert(package.to_string(), Ok(now));
        Ok(())
    }

    /// Sets the app's proxy; [`Password::Keep`] keeps the password only for
    /// the same proxy and user.
    pub fn set_proxy(&self, package: &str, chosen: &Chosen<'_>) -> io::Result<()> {
        let &Chosen {
            mode,
            kind,
            host,
            port,
            user,
            ref password,
        } = chosen;
        let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidInput, why.to_string());
        let clean = |s: &str| s.len() <= MAX_CREDENTIAL && !s.chars().any(char::is_control);
        self.change(package, |k| {
            k.proxy = match mode {
                ProxyMode::Windows => KeptProxy::Windows,
                ProxyMode::None => KeptProxy::None,
                ProxyMode::Own => {
                    if !valid_host(host) || port == 0 {
                        return Err(bad("the proxy needs a host and a port"));
                    }
                    let (kind, all) = match (kind, &k.proxy) {
                        (Some((ProxyKind::Http, all)), _) => (Kind::Http, all),
                        (Some((ProxyKind::Socks5, all)), _) => (Kind::Socks5, all),
                        (Some((ProxyKind::Other(_), _)), _) => {
                            return Err(bad("not a kind of proxy"));
                        }
                        (None, KeptProxy::Own { kind, all, .. }) => (*kind, *all),
                        (None, _) => (Kind::Http, false),
                    };
                    let socks = kind == Kind::Socks5;
                    let clean = |s: &str| clean(s) && (!socks || s.len() <= MAX_SOCKS_CREDENTIAL);
                    // A colon ends the user name in what an HTTP proxy gets.
                    if !clean(user) || (!socks && user.contains(':')) {
                        return Err(bad("the user name cannot be used"));
                    }
                    let secret = match password {
                        Password::Set(p) if !clean(p) => {
                            return Err(bad("the password cannot be used"));
                        }
                        Password::Set(p) if p.is_empty() || user.is_empty() => None,
                        Password::Set(p) => Some(hex(&crate::sys::dpapi_protect(
                            p.as_bytes(),
                            &entropy(package),
                        )?)),
                        Password::Keep => match &k.proxy {
                            KeptProxy::Own {
                                kind: k,
                                host: h,
                                port: p,
                                user: u,
                                password,
                                all: _,
                            } if (*k, h.as_str(), *p, u.as_str()) == (kind, host, port, user) => {
                                password.clone()
                            }
                            _ => None,
                        },
                    };
                    KeptProxy::Own {
                        kind,
                        all,
                        host: host.into(),
                        port,
                        user: user.into(),
                        password: secret,
                    }
                }
                ProxyMode::Unreadable | ProxyMode::Other(_) => {
                    return Err(bad("not a choice of proxy"));
                }
            };
            Ok(())
        })
    }

    /// Sets the app's adapter; `None`: the one Windows chooses.
    pub fn set_adapter(
        &self,
        package: &str,
        adapter: Option<(&str, &str)>,
        fall_back: bool,
    ) -> io::Result<()> {
        self.change(package, |k| {
            k.adapter = adapter.map(|(id, name)| KeptAdapter {
                id: id.into(),
                name: name.into(),
                fall_back,
            });
            Ok(())
        })
    }

    /// The app's proxy now.
    pub fn proxy(&self, package: &str) -> Proxy {
        match self.entry(package) {
            None => Proxy::Windows,
            Some(Err(())) => Proxy::Unreadable,
            Some(Ok(k)) => match &k.proxy {
                KeptProxy::Windows => Proxy::Windows,
                KeptProxy::None => Proxy::None,
                KeptProxy::Own {
                    kind,
                    all,
                    host,
                    port,
                    user,
                    password,
                } => {
                    if host.is_empty() {
                        return Proxy::Unreadable;
                    }
                    let secret = password.as_ref().map(|p| {
                        let blob = unhex(p)?;
                        let plain = crate::sys::dpapi_unprotect(&blob, &entropy(package)).ok()?;
                        String::from_utf8(plain).ok()
                    });
                    match secret {
                        Some(None) => {
                            warn!("app_proxy_password_unreadable", package = package);
                            Proxy::Unreadable
                        }
                        s => Proxy::Own(Own {
                            kind: *kind,
                            all: *all,
                            host: host.clone(),
                            port: *port,
                            login: (!user.is_empty())
                                .then(|| (user.clone(), s.flatten().unwrap_or_default())),
                        }),
                    }
                }
            },
        }
    }

    /// Whether all of the app's connections go through its own proxy; also
    /// when nobody can say what the user chose.
    pub fn through(&self, package: &str) -> bool {
        match self.entry(package) {
            None => false,
            Some(Err(())) => true,
            Some(Ok(k)) => matches!(k.proxy, KeptProxy::Own { all: true, .. }),
        }
    }

    /// Which of `adapters` the app uses now.
    pub fn route(&self, package: &str, adapters: &[Adapter]) -> Route {
        match self.entry(package) {
            None => Route::Auto,
            Some(Err(())) => Route::Gone,
            Some(Ok(k)) => match &k.adapter {
                None => Route::Auto,
                Some(a) => match adapters.iter().find(|x| x.id == a.id) {
                    Some(x) => Route::Adapter(x.index),
                    None if a.fall_back => Route::Auto,
                    None => Route::Gone,
                },
            },
        }
    }

    /// What a process of `package` is told; `windows`: the endpoints of
    /// Windows' proxy an app may reach (ADR 0148).
    pub fn told(&self, package: &str, adapters: &[Adapter], windows: Vec<String>) -> Told {
        let route = self.route(package, adapters);
        let own = crate::app_proxy::OWN.to_string();
        let entry = self.entry(package);
        let chosen = entry.is_some();
        let tied = match entry {
            Some(Ok(k)) => k.adapter.is_some(),
            Some(Err(())) => true,
            None => false,
        };
        let proxy = self.proxy(package);
        let mut local_proxies = match proxy {
            Proxy::Windows => windows,
            _ => Vec::new(),
        };
        // Also once the choice is back at Windows': a WebView keeps the way
        // it started with, which then leads where Windows says.
        if chosen {
            local_proxies.push(own.clone());
        }
        Told {
            local_proxies,
            route,
            web_proxy: match proxy {
                Proxy::Windows if !tied => WebProxy::Windows,
                Proxy::None if !tied => WebProxy::None,
                _ => WebProxy::Through(own),
            },
            through: self.through(package),
        }
    }

    /// The network and the proxy the system server tells `package`.
    pub fn announced(
        &self,
        package: &str,
        networks: &[crate::network::Network],
    ) -> (Network, Shown) {
        let adapters = crate::network::adapters_of(networks);
        let network = match self.route(package, &adapters) {
            Route::Auto => Network::Auto,
            Route::Gone => Network::None,
            Route::Adapter(i) => networks
                .iter()
                .find(|n| n.link.id.index == i)
                .map_or(Network::None, |n| Network::Id(n.id)),
        };
        let proxy = match self.proxy(package) {
            Proxy::Windows => Shown::Windows,
            Proxy::None => Shown::None,
            Proxy::Own(_) | Proxy::Unreadable => Shown::Own,
        };
        (network, proxy)
    }

    /// The apps with a choice of their own.
    pub fn packages(&self) -> Vec<String> {
        self.lock().keys().cloned().collect()
    }

    /// An uninstalled app's choices are gone.
    pub fn forget(&self, package: &str) {
        let mut all = self.lock();
        if all.remove(package).is_some()
            && let Err(e) = std::fs::remove_file(self.path(package))
        {
            warn!("app_network_not_removed", package = package, error = e);
        }
    }

    /// What the app's page shows; never the password.
    pub fn describe(&self, package: &str, adapters: &[Adapter]) -> AppNetworkState {
        let kept = match self.entry(package) {
            Some(Ok(k)) => k,
            None => Kept::default(),
            Some(Err(())) => Kept {
                proxy: KeptProxy::Windows,
                adapter: Some(KeptAdapter {
                    id: UNREADABLE.into(),
                    name: "?".into(),
                    fall_back: false,
                }),
            },
        };
        let mut s = AppNetworkState {
            mode: ProxyMode::Windows,
            kind: ProxyKind::Http,
            all: self.through(package),
            host: String::new(),
            port: 0,
            user: String::new(),
            has_password: false,
            adapter: String::new(),
            adapter_name: String::new(),
            fall_back: false,
            connected: true,
            adapters: adapters
                .iter()
                .map(|a| AdapterInfo {
                    id: a.id.clone(),
                    name: a.name.clone(),
                })
                .collect(),
        };
        match kept.proxy {
            KeptProxy::Windows => {}
            KeptProxy::None => s.mode = ProxyMode::None,
            KeptProxy::Own {
                kind,
                all: _,
                host,
                port,
                user,
                password,
            } => {
                s.kind = match kind {
                    Kind::Http => ProxyKind::Http,
                    Kind::Socks5 => ProxyKind::Socks5,
                };
                s.mode = ProxyMode::Own;
                s.has_password = password.is_some();
                (s.host, s.port, s.user) = (host, port, user);
            }
        }
        if let Some(a) = kept.adapter {
            s.connected = s.adapters.iter().any(|x| x.id == a.id);
            (s.adapter, s.adapter_name, s.fall_back) = (a.id, a.name, a.fall_back);
        }
        if self.proxy(package) == Proxy::Unreadable {
            s.mode = ProxyMode::Unreadable;
        }
        s
    }
}

fn write(dir: &Path, path: &Path, k: &Kept) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("new");
    std::fs::write(&tmp, serde_json::to_vec_pretty(k)?)?;
    std::fs::rename(&tmp, path)
}

/// `GetAppNetwork`, `SetAppProxy` and `SetAppAdapter`.
pub fn handle(ctx: &Context, req: Request, peer_pid: Option<u32>) -> Response {
    if peer_pid.is_some_and(|p| ctx.supervisor.package_for_pid(p).is_some()) {
        return Response::error(
            ErrorCode::NotPermitted,
            "app processes do not see or change an app's proxy and adapter",
        );
    }
    let package = match &req {
        Request::GetAppNetwork { package }
        | Request::SetAppProxy { package, .. }
        | Request::SetAppAdapter { package, .. } => package.clone(),
        _ => return Response::error(ErrorCode::UnknownRequest, "not an app network request"),
    };
    if !is_valid_package_name(&package) {
        return Response::error(
            ErrorCode::InvalidPackageName,
            format!("`{package}` is not a valid package name"),
        );
    }
    if ctx.store.get(&package).is_none() {
        return Response::error(
            ErrorCode::NotInstalled,
            format!("{package} is not installed"),
        );
    }
    let networks = ctx.supervisor.app_networks();
    let adapters = ctx.supervisor.network_adapters();
    let tell = |r: io::Result<()>| r.inspect(|()| ctx.supervisor.app_network_changed(&package));
    let changed = match req {
        Request::SetAppProxy {
            mode,
            host,
            port,
            user,
            password,
            kind,
            ..
        } => {
            let password = match password {
                None => Password::Keep,
                Some(p) => Password::Set(String::from_utf8_lossy(p.expose()).into_owned()),
            };
            let chosen = Chosen {
                mode,
                kind,
                host: &host,
                port,
                user: &user,
                password,
            };
            Some(ctx.supervisor.set_app_proxy(&package, &chosen))
        }
        Request::SetAppAdapter { id, fall_back, .. } => Some(tell(if id.is_empty() {
            networks.set_adapter(&package, None, false)
        } else {
            let known = networks.describe(&package, &adapters);
            let name = match adapters.iter().find(|a| a.id == id) {
                Some(a) => Some(a.name.clone()),
                // The one that was chosen, now gone: only the switch.
                None => (known.adapter == id).then_some(known.adapter_name),
            };
            match name {
                Some(n) => networks.set_adapter(&package, Some((&id, &n)), fall_back),
                None => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the PC has no such adapter",
                )),
            }
        })),
        _ => None,
    };
    match changed {
        Some(Err(e)) => {
            return Response::error(ErrorCode::Internal, format!("cannot keep the choice: {e}"));
        }
        Some(Ok(())) => info!("app_network_set", package = package),
        None => {}
    }
    Response::AppNetwork(networks.describe(&package, &adapters))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir()
                .join(format!("andruna-app-network-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            Dir(d)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn adapter(id: &str, index: u32) -> Adapter {
        Adapter {
            id: id.into(),
            name: format!("name of {id}"),
            index,
        }
    }

    fn proxy<'a>(host: &'a str, user: &'a str, password: Password) -> Chosen<'a> {
        Chosen {
            mode: ProxyMode::Own,
            kind: Some((ProxyKind::Http, false)),
            host,
            port: 3128,
            user,
            password,
        }
    }

    const NONE: ProxyMode = ProxyMode::None;
    const WINDOWS: ProxyMode = ProxyMode::Windows;

    fn own(n: &AppNetworks, p: &str, user: &str, pw: Password) -> io::Result<()> {
        n.set_proxy(p, &proxy("proxy.example", user, pw))
    }

    #[test]
    fn a_choice_is_one_app_s_and_survives_a_restart_and_ends_with_the_app() {
        let d = Dir::new("choice");
        let n = AppNetworks::new(d.0.clone());
        assert_eq!(n.proxy("a.b"), Proxy::Windows);
        own(&n, "a.b", "me", Password::Set("s3cret".into())).unwrap();
        n.set_proxy("c.d", &Chosen::plain(NONE)).unwrap();
        let again = AppNetworks::new(d.0.clone());
        let Proxy::Own(o) = again.proxy("a.b") else {
            panic!()
        };
        assert_eq!(o.login, Some(("me".into(), "s3cret".into())));
        assert_eq!(again.proxy("c.d"), Proxy::None);
        assert_eq!(again.proxy("e.f"), Proxy::Windows);
        // Neither the file nor what is logged or shown has the password.
        let text = std::fs::read_to_string(d.0.join("a.b.json")).unwrap();
        assert!(!text.contains("s3cret") && !text.contains(&hex(b"s3cret")));
        assert!(!format!("{o:?}").contains("s3cret"));
        assert!(!format!("{:?}", again.describe("a.b", &[])).contains("s3cret"));
        again.forget("a.b");
        assert_eq!(again.proxy("a.b"), Proxy::Windows);
        assert_eq!(AppNetworks::new(d.0.clone()).proxy("a.b"), Proxy::Windows);
        assert_eq!(again.proxy("c.d"), Proxy::None);
    }

    #[test]
    fn a_file_from_before_there_was_a_choice_is_an_http_proxy() {
        let d = Dir::new("kind");
        std::fs::create_dir_all(&d.0).unwrap();
        let old = r#"{"proxy":{"mode":"own","host":"proxy.example","port":3128,
            "user":"","password":null},"adapter":null}"#;
        std::fs::write(d.0.join("a.b.json"), old).unwrap();
        let odd = old.replace("\"host\"", "\"kind\":\"carrier-pigeon\",\"host\"");
        std::fs::write(d.0.join("c.d.json"), odd).unwrap();
        let n = AppNetworks::new(d.0.clone());
        let Proxy::Own(o) = n.proxy("a.b") else {
            panic!()
        };
        assert_eq!((o.kind, o.host.as_str()), (Kind::Http, "proxy.example"));
        assert!(!o.all && !n.through("a.b"));
        assert_eq!(n.describe("a.b", &[]).kind, ProxyKind::Http);
        // A kind of a later version is not taken for another.
        assert_eq!(n.proxy("c.d"), Proxy::Unreadable);
        assert!(n.through("c.d") && n.told("c.d", &[], Vec::new()).through);
        // Another choice made anew does not open this one.
        n.set_adapter("c.d", None, false).unwrap();
        assert!(n.through("c.d"));
        n.set_proxy("c.d", &Chosen::plain(NONE)).unwrap();
        assert!(!n.through("c.d"));
        let mut c = proxy("proxy.example", "a:b", Password::Set("s3cret".into()));
        c.kind = Some((ProxyKind::Socks5, false));
        n.set_proxy("a.b", &c).unwrap();
        let again = AppNetworks::new(d.0.clone());
        let Proxy::Own(o) = again.proxy("a.b") else {
            panic!()
        };
        assert_eq!(o.kind, Kind::Socks5);
        assert_eq!(o.login, Some(("a:b".into(), "s3cret".into())));
        let s = again.describe("a.b", &[]);
        assert_eq!((s.kind, s.all), (ProxyKind::Socks5, false));
        // The switch keeps the password and is kept.
        (c.kind, c.password) = (Some((ProxyKind::Socks5, true)), Password::Keep);
        again.set_proxy("a.b", &c).unwrap();
        let n = AppNetworks::new(d.0.clone());
        let Proxy::Own(o) = n.proxy("a.b") else {
            panic!()
        };
        assert!(o.all && o.login.is_some_and(|l| l.1 == "s3cret"));
        assert!(n.through("a.b") && n.describe("a.b", &[]).all && !n.through("e.f"));
        // A manager that does not know of them leaves both as they are, with
        // the password; for an app without a proxy it means what it did.
        c.kind = None;
        n.set_proxy("a.b", &c).unwrap();
        let kept = |n: &AppNetworks, p: &str| match n.proxy(p) {
            Proxy::Own(o) => (o.kind, o.all, o.login.map(|l| l.1)),
            p => panic!("{p:?}"),
        };
        let was = (Kind::Socks5, true, Some("s3cret".to_string()));
        assert_eq!(kept(&n, "a.b"), was);
        (c.host, c.user) = ("other.example", "me");
        n.set_proxy("a.b", &c).unwrap();
        let there = (Kind::Socks5, true, Some(String::new()));
        assert_eq!(kept(&n, "a.b"), there);
        n.set_proxy("e.f", &c).unwrap();
        assert_eq!(kept(&n, "e.f"), (Kind::Http, false, Some(String::new())));
        // What cannot be read does not open by this.
        std::fs::write(d.0.join("g.h.json"), "{").unwrap();
        let n = AppNetworks::new(d.0.clone());
        n.set_proxy("g.h", &c).unwrap();
        assert!(n.through("g.h"));
    }

    #[test]
    fn a_password_is_kept_only_for_its_proxy_and_user() {
        let d = Dir::new("password");
        let n = AppNetworks::new(d.0.clone());
        let login = |n: &AppNetworks| match n.proxy("a.b") {
            Proxy::Own(o) => o.login.map(|l| l.1),
            p => panic!("{p:?}"),
        };
        own(&n, "a.b", "me", Password::Set("s3cret".into())).unwrap();
        own(&n, "a.b", "me", Password::Keep).unwrap();
        assert_eq!(login(&n).as_deref(), Some("s3cret"));
        own(&n, "a.b", "you", Password::Keep).unwrap();
        assert_eq!(login(&n).as_deref(), Some(""));
        own(&n, "a.b", "me", Password::Set("s3cret".into())).unwrap();
        n.set_proxy("a.b", &proxy("evil.example", "me", Password::Keep))
            .unwrap();
        assert_eq!(login(&n).as_deref(), Some(""));
        // The same address, asked another way, is another proxy.
        own(&n, "a.b", "me", Password::Set("s3cret".into())).unwrap();
        let mut socks = proxy("proxy.example", "me", Password::Keep);
        socks.kind = Some((ProxyKind::Socks5, false));
        n.set_proxy("a.b", &socks).unwrap();
        assert_eq!(login(&n).as_deref(), Some(""));
        // Another app's file does not decrypt.
        own(&n, "a.b", "me", Password::Set("s3cret".into())).unwrap();
        std::fs::copy(d.0.join("a.b.json"), d.0.join("c.d.json")).unwrap();
        assert_eq!(
            AppNetworks::new(d.0.clone()).proxy("c.d"),
            Proxy::Unreadable
        );
    }

    #[test]
    fn what_cannot_be_read_or_used_is_not_no_choice() {
        let d = Dir::new("unreadable");
        std::fs::create_dir_all(&d.0).unwrap();
        std::fs::write(d.0.join("a.b.json"), "{").unwrap();
        let n = AppNetworks::new(d.0.clone());
        assert_eq!(n.proxy("a.b"), Proxy::Unreadable);
        assert_eq!(n.route("a.b", &[adapter("x", 3)]), Route::Gone);
        assert_eq!(n.describe("a.b", &[]).mode, ProxyMode::Unreadable);
        let s = n.describe("a.b", &[adapter("x", 3)]);
        assert!(!s.connected && s.adapter == UNREADABLE);
        // One choice made anew does not open the other.
        std::fs::write(d.0.join("e.f.json"), "{").unwrap();
        let m = AppNetworks::new(d.0.clone());
        m.set_proxy("e.f", &Chosen::plain(WINDOWS)).unwrap();
        assert_eq!(m.proxy("e.f"), Proxy::Windows);
        assert_eq!(m.route("e.f", &[adapter("x", 3)]), Route::Gone);
        m.set_adapter("e.f", None, false).unwrap();
        assert_eq!(m.route("e.f", &[adapter("x", 3)]), Route::Auto);
        // Nor is a directory that cannot be listed: here, a file.
        let m = AppNetworks::new(d.0.join("e.f.json"));
        assert_eq!(m.proxy("g.h"), Proxy::Unreadable);
        assert_eq!(m.route("g.h", &[]), Route::Gone);
        n.set_adapter("a.b", None, false).unwrap();
        assert_eq!(n.proxy("a.b"), Proxy::Unreadable);
        n.set_proxy("a.b", &Chosen::plain(WINDOWS)).unwrap();
        assert_eq!(n.proxy("a.b"), Proxy::Windows);
        for (host, port, user, pw) in [
            ("", 80, "", ""),
            ("a b", 80, "", ""),
            ("http://a", 80, "", ""),
            ("a:80", 80, "", ""),
            ("a", 0, "", ""),
            ("a", 80, "x:y", ""),
            ("a", 80, "x\r\n", ""),
            ("a", 80, "x", "p\nq"),
        ] {
            let mut c = proxy(host, user, Password::Set(pw.into()));
            c.port = port;
            let r = n.set_proxy("c.d", &c);
            assert!(r.is_err(), "{host} {port} {user:?} {pw:?}");
        }
        let long = "x".repeat(MAX_CREDENTIAL);
        for (kind, user) in [
            (ProxyKind::Other(9), "me"),
            (ProxyKind::Socks5, long.as_str()),
        ] {
            let mut c = proxy("a", user, Password::Keep);
            c.kind = Some((kind, false));
            assert!(n.set_proxy("c.d", &c).is_err(), "{kind:?}");
        }
        assert_eq!(n.proxy("c.d"), Proxy::Windows);
        assert!(valid_host("proxy_1.example") && valid_host("::1") && valid_host("10.0.0.1"));
    }

    #[test]
    fn an_adapter_that_is_gone_is_replaced_only_when_the_user_said_so() {
        let d = Dir::new("adapter");
        let n = AppNetworks::new(d.0.clone());
        let both = [adapter("wifi", 5), adapter("vpn", 9)];
        let gone = [adapter("wifi", 5)];
        assert_eq!(n.route("a.b", &both), Route::Auto);
        n.set_adapter("a.b", Some(("vpn", "Work")), false).unwrap();
        n.set_adapter("c.d", Some(("vpn", "Work")), true).unwrap();
        assert_eq!(n.route("a.b", &both), Route::Adapter(9));
        assert_eq!(n.route("a.b", &gone), Route::Gone);
        assert_eq!(n.route("a.b", &[]), Route::Gone);
        assert_eq!(n.route("c.d", &both), Route::Adapter(9));
        assert_eq!(n.route("c.d", &gone), Route::Auto);
        let s = n.describe("a.b", &gone);
        assert!(!s.connected && s.adapter_name == "Work" && s.adapters.len() == 1);
        // The proxy's choice is apart.
        assert_eq!(n.proxy("a.b"), Proxy::Windows);
    }

    #[test]
    fn an_app_is_told_its_own_way_and_no_other_app_is() {
        let d = Dir::new("told");
        let n = AppNetworks::new(d.0.clone());
        let windows = || vec!["127.0.0.1:8888".to_string()];
        let own_end = "127.83.0.1:3128".to_string();
        let told = |p: &str| n.told(p, &[adapter("wifi", 5)], windows());
        let plain = Told {
            local_proxies: windows(),
            route: Route::Auto,
            web_proxy: WebProxy::Windows,
            through: false,
        };
        own(&n, "a.b", "me", Password::Set("s3cret".into())).unwrap();
        n.set_proxy("c.d", &Chosen::plain(NONE)).unwrap();
        n.set_adapter("e.f", Some(("wifi", "Wi-Fi")), false)
            .unwrap();
        assert_eq!(told("a.b").local_proxies, std::slice::from_ref(&own_end));
        assert_eq!(told("a.b").web_proxy, WebProxy::Through(own_end.clone()));
        // Windows' proxy is not there for an app that shall have none.
        assert_eq!(told("c.d").local_proxies, std::slice::from_ref(&own_end));
        assert_eq!(told("c.d").web_proxy, WebProxy::None);
        assert_eq!(told("e.f").local_proxies.len(), 2);
        assert_eq!(told("e.f").route, Route::Adapter(5));
        assert_eq!(told("e.f").web_proxy, WebProxy::Through(own_end));
        assert_eq!(told("g.h"), plain);
        n.forget("a.b");
        assert_eq!(told("a.b"), plain);
        assert_eq!(
            line("a.b", Network::Id(103), Shown::Own),
            "package-network a.b 103 own 127.83.0.1 3128\n"
        );
        assert_eq!(
            line("a.b", Network::Auto, Shown::Windows),
            "package-network a.b auto windows - 0\n"
        );
    }
}
