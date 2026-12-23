//! Verified site links (ADR 0249): which `https` links of the web open an
//! app. An app names hosts in filters with `android:autoVerify`
//! ([`andruna_pkg::links::verify_hosts`]); a link to one opens the app only
//! when `https://<host>/.well-known/assetlinks.json` names the app's package
//! with one of its certificates, as Android's StatementService decides it.
//!
//! - The sites are read once after an install or an update and when the
//!   user asks for it, by one thread, never when a link is opened.
//! - A site that could not be read verifies nothing. One that confirmed
//!   the app before, for the same certificates, stays confirmed until it is
//!   read and says otherwise.
//! - The result and the user's switch are kept in `system\site-links.json`.
//!   An uninstall ends both.
//! - The system server gets the confirmed hosts (`package-links`) and
//!   resolves links with them; until then every link is the browser's.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use andruna_ipc::{ErrorCode, Request, Response, SiteLink, SiteState, is_valid_package_name};
use serde::{Deserialize, Serialize};

use crate::passkey::fetch::Unread;
use crate::server::Context;
use crate::{info, warn};

/// The relation that gives an app the site's links.
const RELATION: &str = "delegate_permission/common.handle_all_urls";
/// After this many sites in a row that could not be read the PC is taken to
/// be offline, and the rest of the app's sites are not tried.
const OFFLINE_AFTER: usize = 3;

/// Reads a site's asset links: the network in sysd.
pub trait Sites: Send + Sync {
    fn read(&self, host: &str) -> Result<String, Unread>;
}

impl Sites for crate::passkey::fetch::Https {
    fn read(&self, host: &str) -> Result<String, Unread> {
        self.asset_links(host)
    }
}

/// What the verification needs of an installed app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub package: String,
    pub installed_ms: u64,
    pub updated_ms: u64,
    /// The SHA-256 digests of its certificates, in lower case hex.
    pub signers: Vec<String>,
    /// The hosts to verify, some with `*.`.
    pub hosts: Vec<String>,
}

impl App {
    pub fn of(r: &andruna_pkg::db::PackageRecord) -> App {
        App {
            package: r.package.clone(),
            installed_ms: r.installed_ms,
            updated_ms: r.updated_ms,
            signers: r.signing.signers.clone(),
            // Andruna's own system packages open no links of the web.
            hosts: if r.system {
                Vec::new()
            } else {
                r.verify_hosts.clone().unwrap_or_default()
            },
        }
    }
}

/// What is kept of an app.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Entry {
    /// The user turned its links off.
    #[serde(default)]
    off: bool,
    /// [`App::updated_ms`] of the version whose sites were read.
    #[serde(default)]
    checked: Option<u64>,
    #[serde(default)]
    signers: Vec<String>,
    #[serde(default)]
    hosts: BTreeMap<String, Kept>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kept {
    Verified,
    Refused,
    Unread,
}

#[derive(Default)]
struct State {
    entries: BTreeMap<String, Entry>,
    /// The packages whose sites are to be read, the running one first.
    queue: VecDeque<String>,
    working: bool,
    /// The file is there but could not be read: what the user turned off is
    /// not known, so every app's links are off, and nothing is written over
    /// it before [`SiteLinks::sync`] put it aside.
    lost: bool,
}

impl State {
    fn entry(&mut self, package: &str) -> &mut Entry {
        let off = self.lost;
        self.entries
            .entry(package.to_string())
            .or_insert_with(|| Entry {
                off,
                ..Entry::default()
            })
    }
}

/// What a package's links do, for the system server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    pub on: bool,
    pub installed_ms: u64,
    pub hosts: Vec<String>,
}

type Apps = Box<dyn Fn() -> Vec<App> + Send + Sync>;
type Changed = Box<dyn Fn(&str) + Send + Sync>;

pub struct SiteLinks {
    path: PathBuf,
    apps: Apps,
    sites: Mutex<Arc<dyn Sites>>,
    /// Told the package whose [`SiteLinks::verified`] may have changed.
    changed: Changed,
    state: Mutex<State>,
    /// Held while the system server is told, from the look at the state on:
    /// the last it hears is the newest.
    telling: Mutex<()>,
}

/// Whether the asset links in `json` give the links of their site to
/// `package` signed with one of `signers`.
pub fn gives_links(json: &str, package: &str, signers: &[String]) -> bool {
    crate::passkey::statement_names(json, &[RELATION], package, signers)
}

impl SiteLinks {
    pub fn new(path: PathBuf, apps: Apps, sites: Arc<dyn Sites>, changed: Changed) -> Arc<Self> {
        let read = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e.to_string()),
        };
        let lost = read.is_err();
        let entries = read.unwrap_or_else(|e| {
            warn!("site_links_unreadable", error = e);
            BTreeMap::new()
        });
        Arc::new(Self {
            path,
            apps,
            sites: Mutex::new(sites),
            changed,
            state: Mutex::new(State {
                entries,
                lost,
                ..State::default()
            }),
            telling: Mutex::new(()),
        })
    }

    /// Reads the sites from `sites` from now on (tests).
    pub fn set_sites(&self, sites: Arc<dyn Sites>) {
        *self.sites.lock().unwrap_or_else(|e| e.into_inner()) = sites;
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn app(&self, package: &str) -> Option<App> {
        (self.apps)().into_iter().find(|a| a.package == package)
    }

    fn save(&self, st: &State) -> std::io::Result<()> {
        if st.lost {
            return Err(std::io::Error::other("the kept file cannot be read"));
        }
        self.write(st)
    }

    /// Where a file that could not be read is kept.
    fn aside(&self) -> PathBuf {
        self.path.with_extension("damaged.json")
    }

    /// After a file that could not be read: a copy of it, then a new one in
    /// which the links of every app that has some are off.
    fn recover(&self, st: &mut State, apps: &[App]) {
        for a in apps.iter().filter(|a| !a.hosts.is_empty()) {
            st.entry(&a.package);
        }
        let done = std::fs::copy(&self.path, self.aside()).and_then(|_| self.write(st));
        match done {
            Ok(()) => st.lost = false,
            // As it is, until the next time.
            Err(e) => warn!("site_links_not_put_aside", error = e),
        }
    }

    fn write(&self, st: &State) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_vec_pretty(&st.entries)?;
        let tmp = self.path.with_extension("json.new");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)
    }

    fn keep(&self, st: &State) {
        if let Err(e) = self.save(st) {
            warn!("site_links_not_kept", error = e);
        }
    }

    /// Follows the installed apps: forgets those that are gone and reads
    /// the sites of those installed or updated since.
    pub fn sync(self: &Arc<Self>) {
        let mut changed = Vec::new();
        {
            let mut st = self.lock();
            // Under the lock, so that of two calls the later one has the
            // newer apps.
            let apps = (self.apps)();
            if st.lost {
                self.recover(&mut st, &apps);
            }
            let names: BTreeSet<&String> = apps.iter().map(|a| &a.package).collect();
            let before = st.entries.len();
            st.entries.retain(|p, _| names.contains(p));
            let mut dirty = st.entries.len() != before;
            for a in &apps {
                let known = st.entries.get(&a.package);
                if a.hosts.is_empty() && known.is_none_or(|e| e.hosts.is_empty()) {
                    continue;
                }
                if known.is_some_and(|e| e.checked == Some(a.updated_ms)) {
                    continue;
                }
                let e = st.entry(&a.package);
                e.checked = None;
                let same = e.signers == a.signers;
                e.signers = a.signers.clone();
                e.hosts
                    .retain(|h, k| same && *k == Kept::Verified && a.hosts.contains(h));
                if !st.queue.contains(&a.package) {
                    st.queue.push_back(a.package.clone());
                }
                changed.push(a.package.clone());
                dirty = true;
            }
            if dirty {
                self.keep(&st);
            }
            self.work(&mut st);
        }
        for p in changed {
            (self.changed)(&p);
        }
    }

    /// Reads the sites of `package` again, as the user asked.
    pub fn check(self: &Arc<Self>, package: &str) {
        let mut st = self.lock();
        if !st.queue.iter().any(|p| p == package) {
            st.queue.push_back(package.to_string());
        }
        self.work(&mut st);
    }

    /// Starts the thread that reads the sites, unless it runs.
    fn work(self: &Arc<Self>, st: &mut State) {
        if st.working || st.queue.is_empty() {
            return;
        }
        let me = self.clone();
        st.working = std::thread::Builder::new()
            .name("site-links".into())
            .spawn(move || me.run())
            .is_ok();
    }

    fn run(&self) {
        loop {
            let package = {
                let mut st = self.lock();
                match st.queue.front() {
                    Some(p) => p.clone(),
                    None => {
                        st.working = false;
                        return;
                    }
                }
            };
            self.read_sites(&package);
            let mut st = self.lock();
            if let Some(i) = st.queue.iter().position(|p| *p == package) {
                st.queue.remove(i);
            }
            // Updated while its sites were read: again, for what it is now.
            let app = self.app(&package);
            let stale = app.is_some_and(|a| {
                st.entries
                    .get(&package)
                    .is_some_and(|e| e.checked != Some(a.updated_ms))
            });
            if stale {
                st.queue.push_back(package.clone());
            }
            drop(st);
            (self.changed)(&package);
        }
    }

    fn read_sites(&self, package: &str) {
        let Some(app) = self.app(package) else {
            return;
        };
        let sites = self.sites.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut found: BTreeMap<&str, Kept> = BTreeMap::new();
        let mut unread = 0;
        for h in &app.hosts {
            // A wildcard is confirmed by its domain, as on Android.
            let site = h.strip_prefix("*.").unwrap_or(h);
            if found.contains_key(site) {
                continue;
            }
            let kept = if unread >= OFFLINE_AFTER {
                Kept::Unread
            } else {
                match sites.read(site) {
                    Ok(json) if gives_links(&json, package, &app.signers) => Kept::Verified,
                    Ok(_) | Err(Unread::Refused(_)) => Kept::Refused,
                    Err(Unread::Failed(e)) => {
                        info!("site_unread", package = package, host = site, reason = e);
                        Kept::Unread
                    }
                }
            };
            unread = if kept == Kept::Unread { unread + 1 } else { 0 };
            found.insert(site, kept);
        }
        let mut st = self.lock();
        // Only for the app that was read for: not one that is gone or that
        // was updated meanwhile.
        if self.app(package).as_ref() != Some(&app) {
            return;
        }
        let e = st.entry(package);
        let same = e.signers == app.signers;
        let mut hosts = BTreeMap::new();
        for h in &app.hosts {
            let mut k = found[h.strip_prefix("*.").unwrap_or(h)];
            if k == Kept::Unread && same && e.hosts.get(h) == Some(&Kept::Verified) {
                k = Kept::Verified;
            }
            hosts.insert(h.clone(), k);
        }
        let count = |k: Kept| hosts.values().filter(|v| **v == k).count();
        info!(
            "site_links",
            package = package,
            verified = count(Kept::Verified),
            refused = count(Kept::Refused),
            unread = count(Kept::Unread)
        );
        e.signers = app.signers.clone();
        e.hosts = hosts;
        e.checked = Some(app.updated_ms);
        self.keep(&st);
    }

    /// Whether the links of `package` may open it.
    pub fn set_on(&self, package: &str, on: bool) -> std::io::Result<()> {
        {
            let mut st = self.lock();
            let e = st.entry(package);
            let before = std::mem::replace(&mut e.off, !on);
            if let Err(err) = self.save(&st) {
                // What is not kept is not said to be.
                if let Some(e) = st.entries.get_mut(package) {
                    e.off = before;
                }
                return Err(err);
            }
        }
        (self.changed)(package);
        Ok(())
    }

    /// An uninstalled app: its answers and its confirmed hosts are gone.
    pub fn forget(&self, package: &str) {
        let mut st = self.lock();
        st.queue.retain(|p| p != package);
        if st.entries.remove(package).is_some() {
            self.keep(&st);
        }
    }

    /// The hosts whose links open `package` now; `None` when it names none.
    pub fn verified(&self, package: &str) -> Option<Verified> {
        let app = self.app(package)?;
        let st = self.lock();
        let e = st.entries.get(package)?;
        // Confirmed for other certificates than the installed app's is not
        // confirmed.
        let ours = e.signers == app.signers;
        Some(Verified {
            on: !e.off,
            installed_ms: app.installed_ms,
            hosts: app
                .hosts
                .iter()
                .filter(|h| ours && e.hosts.get(*h) == Some(&Kept::Verified))
                .cloned()
                .collect(),
        })
    }

    /// Gives `send` what [`SiteLinks::verified`] says of `package`, in the
    /// order of the changes.
    pub fn tell(&self, package: &str, send: impl FnOnce(&Verified)) {
        let _order = self.telling.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = self.verified(package) {
            send(&v);
        }
    }

    fn describe(&self, app: &App) -> Response {
        let st = self.lock();
        let e = st.entries.get(&app.package);
        Response::SiteLinks {
            on: e.map_or(!st.lost, |e| !e.off),
            checking: st.queue.contains(&app.package),
            links: app
                .hosts
                .iter()
                .map(|h| SiteLink {
                    host: h.clone(),
                    state: match e.and_then(|e| e.hosts.get(h)) {
                        None => SiteState::Unchecked,
                        Some(Kept::Verified) => SiteState::Verified,
                        Some(Kept::Refused) => SiteState::Refused,
                        Some(Kept::Unread) => SiteState::Unread,
                    },
                })
                .collect(),
        }
    }

    /// Waits until no site is being read (tests).
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let end = std::time::Instant::now() + timeout;
        while self.lock().working {
            if std::time::Instant::now() > end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

/// `GetSiteLinks`, `SetSiteLinks` and `CheckSiteLinks`.
pub fn handle(ctx: &Context, req: Request, peer_pid: Option<u32>) -> Response {
    let from_app = peer_pid.is_some_and(|p| ctx.supervisor.package_for_pid(p).is_some());
    let (package, on, check) = match &req {
        Request::GetSiteLinks { package } => (package, None, false),
        Request::SetSiteLinks { package, on } => (package, Some(*on), false),
        Request::CheckSiteLinks { package } => (package, None, true),
        _ => return Response::error(ErrorCode::UnknownRequest, "not a site link request"),
    };
    if from_app {
        return Response::error(
            ErrorCode::NotPermitted,
            "app processes do not decide which links open them",
        );
    }
    if !is_valid_package_name(package) {
        return Response::error(
            ErrorCode::InvalidPackageName,
            format!("`{package}` is not a valid package name"),
        );
    }
    let Some(record) = ctx.store.get(package) else {
        return Response::error(
            ErrorCode::NotInstalled,
            format!("{package} is not installed"),
        );
    };
    let app = App::of(&record);
    let Some(links) = ctx.supervisor.site_links() else {
        return Response::error(ErrorCode::Internal, "site links are not set up");
    };
    if let Some(on) = on {
        if let Err(e) = links.set_on(package, on) {
            return Response::error(ErrorCode::Internal, format!("cannot keep the setting: {e}"));
        }
        info!("site_links_set", package = package, on = on);
    }
    if check && !app.hosts.is_empty() {
        links.check(package);
    }
    links.describe(&app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const CERT: &str = "aa11";
    const OTHER: &str = "bb22";

    fn statement(package: &str, cert: &str) -> String {
        format!(
            r#"[{{"relation":["{RELATION}"],"target":{{"namespace":"android_app",
            "package_name":"{package}","sha256_cert_fingerprints":["{cert}"]}}}}]"#
        )
    }

    /// Sites as a test makes them; one that is not here is not reachable.
    #[derive(Default)]
    struct Web {
        pages: Mutex<BTreeMap<String, Result<String, Unread>>>,
        reads: Mutex<Vec<String>>,
        slow_ms: AtomicUsize,
    }

    impl Web {
        fn put(&self, host: &str, page: Result<String, Unread>) {
            self.pages.lock().unwrap().insert(host.into(), page);
        }
        fn reads(&self) -> Vec<String> {
            std::mem::take(&mut *self.reads.lock().unwrap())
        }
    }

    impl Sites for Web {
        fn read(&self, host: &str) -> Result<String, Unread> {
            self.reads.lock().unwrap().push(host.into());
            std::thread::sleep(Duration::from_millis(
                self.slow_ms.load(Ordering::SeqCst) as u64
            ));
            let pages = self.pages.lock().unwrap();
            pages
                .get(host)
                .cloned()
                .unwrap_or(Err(Unread::Failed("offline".into())))
        }
    }

    struct Rig {
        dir: PathBuf,
        apps: Arc<Mutex<Vec<App>>>,
        web: Arc<Web>,
        links: Arc<SiteLinks>,
    }

    fn app(package: &str, updated_ms: u64, hosts: &[&str]) -> App {
        App {
            package: package.into(),
            installed_ms: 1,
            updated_ms,
            signers: vec![CERT.into()],
            hosts: hosts.iter().map(|h| h.to_string()).collect(),
        }
    }

    impl Rig {
        fn new(name: &str, apps: Vec<App>) -> Rig {
            let dir = std::env::temp_dir()
                .join(format!("andruna-site-links-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let apps = Arc::new(Mutex::new(apps));
            let web = Arc::new(Web::default());
            let links = Self::open(&dir, &apps, &web);
            Rig {
                dir,
                apps,
                web,
                links,
            }
        }

        fn open(
            dir: &std::path::Path,
            apps: &Arc<Mutex<Vec<App>>>,
            web: &Arc<Web>,
        ) -> Arc<SiteLinks> {
            let a = apps.clone();
            SiteLinks::new(
                dir.join("site-links.json"),
                Box::new(move || a.lock().unwrap().clone()),
                web.clone(),
                Box::new(|_| ()),
            )
        }

        fn sync(&self) {
            self.links.sync();
            assert!(self.links.wait_idle(Duration::from_secs(20)));
        }

        fn hosts(&self, package: &str) -> Vec<String> {
            self.links
                .verified(package)
                .map(|v| v.hosts)
                .unwrap_or_default()
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn only_the_site_s_own_word_verifies() {
        let hosts = [
            "ok.example",
            "*.wild.example",
            "other.example",
            "cert.example",
            "gone.example",
            "bad.example",
            "moved.example",
            "off.example",
        ];
        let r = Rig::new(
            "word",
            vec![
                app("a.b", 1, &hosts),
                app("c.d", 1, &["ok.example"]),
                app("e.f", 1, &[]),
            ],
        );
        r.web.put("ok.example", Ok(statement("a.b", "AA:11")));
        r.web.put("wild.example", Ok(statement("a.b", CERT)));
        r.web.put("other.example", Ok(statement("a.bc", CERT)));
        r.web.put("cert.example", Ok(statement("a.b", OTHER)));
        r.web.put(
            "gone.example",
            Err(Unread::Refused("HTTP status 404".into())),
        );
        r.web.put("bad.example", Ok("{not json".into()));
        r.web.put(
            "moved.example",
            Err(Unread::Refused("HTTP status 301".into())),
        );
        assert_eq!(
            r.links.verified("a.b"),
            None,
            "nothing before the sites were read"
        );
        r.sync();
        assert_eq!(r.hosts("a.b"), ["ok.example", "*.wild.example"]);
        // The same site does not name the other app.
        assert_eq!(r.hosts("c.d"), [""; 0]);
        assert_eq!(r.links.verified("e.f"), None);
        assert_eq!(r.links.verified("not.there"), None);
        let Response::SiteLinks {
            on,
            checking,
            links,
        } = r.links.describe(&app("a.b", 1, &hosts))
        else {
            panic!()
        };
        assert!(on && !checking);
        let states: Vec<SiteState> = links.iter().map(|l| l.state).collect();
        let (y, n, u) = (SiteState::Verified, SiteState::Refused, SiteState::Unread);
        assert_eq!(states, [y, y, n, n, n, n, n, u]);
    }

    #[test]
    fn sites_are_read_at_an_install_an_update_and_a_request_only() {
        let r = Rig::new("when", vec![app("a.b", 1, &["x.example"])]);
        r.web.put("x.example", Ok(statement("a.b", CERT)));
        r.sync();
        assert_eq!(r.web.reads(), ["x.example"]);
        r.sync();
        // Also not at the next start.
        let again = Rig::open(&r.dir, &r.apps, &r.web);
        again.sync();
        assert!(again.wait_idle(Duration::from_secs(20)));
        assert_eq!(again.verified("a.b").unwrap().hosts, ["x.example"]);
        assert_eq!(r.web.reads(), [""; 0]);
        // An update while the site cannot be read: what it confirmed for
        // the same certificate holds, a new host is not confirmed.
        *r.apps.lock().unwrap() = vec![app("a.b", 2, &["x.example", "y.example"])];
        r.web
            .put("x.example", Err(Unread::Failed("timeout".into())));
        r.sync();
        assert_eq!(r.web.reads(), ["x.example", "y.example"]);
        assert_eq!(r.hosts("a.b"), ["x.example"]);
        // The user asks again: now the site says no.
        r.web
            .put("x.example", Err(Unread::Refused("HTTP status 404".into())));
        r.web.put("y.example", Ok(statement("a.b", CERT)));
        r.links.check("a.b");
        assert!(r.links.wait_idle(Duration::from_secs(20)));
        assert_eq!(r.hosts("a.b"), ["y.example"]);
        // Another certificate starts from nothing.
        let mut other = app("a.b", 3, &["y.example"]);
        other.signers = vec![OTHER.into()];
        *r.apps.lock().unwrap() = vec![other];
        r.web
            .put("y.example", Err(Unread::Failed("timeout".into())));
        assert_eq!(r.hosts("a.b"), [""; 0], "before it is read");
        r.sync();
        assert_eq!(r.hosts("a.b"), [""; 0]);
    }

    #[test]
    fn the_switch_is_per_app_and_an_uninstall_ends_it() {
        let both = vec![app("a.b", 1, &["x.example"]), app("c.d", 1, &["z.example"])];
        let r = Rig::new("switch", both.clone());
        r.web.put("x.example", Ok(statement("a.b", CERT)));
        r.web.put("z.example", Ok(statement("c.d", CERT)));
        r.sync();
        r.links.set_on("a.b", false).unwrap();
        assert!(!r.links.verified("a.b").unwrap().on);
        assert!(r.links.verified("c.d").unwrap().on);
        // An update keeps it.
        r.apps.lock().unwrap()[0].updated_ms = 2;
        r.sync();
        assert!(!r.links.verified("a.b").unwrap().on);
        assert_eq!(r.hosts("a.b"), ["x.example"]);
        // Gone and installed again: asked of the site again, and on.
        r.apps.lock().unwrap().remove(0);
        r.links.forget("a.b");
        assert_eq!(r.links.verified("a.b"), None);
        *r.apps.lock().unwrap() = both;
        r.web
            .put("x.example", Err(Unread::Failed("timeout".into())));
        r.sync();
        let v = r.links.verified("a.b").unwrap();
        assert!(v.on);
        assert_eq!(v.hosts, [""; 0]);
    }

    /// What the user turned off is not known any more: everything is off, and
    /// the file is kept.
    #[test]
    fn a_file_that_cannot_be_read_turns_no_link_on() {
        let both = vec![app("a.b", 1, &["x.example"]), app("c.d", 1, &["z.example"])];
        let r = Rig::new("damaged", both.clone());
        r.web.put("x.example", Ok(statement("a.b", CERT)));
        r.web.put("z.example", Ok(statement("c.d", CERT)));
        r.sync();
        r.links.set_on("a.b", false).unwrap();
        let path = r.dir.join("site-links.json");
        let mut cut = std::fs::read(&path).unwrap();
        cut.truncate(cut.len() / 2);
        std::fs::write(&path, &cut).unwrap();
        let on = |l: &Arc<SiteLinks>, p: &str| l.verified(p).is_some_and(|v| v.on);

        let again = Rig::open(&r.dir, &r.apps, &r.web);
        let Response::SiteLinks { on: shown, .. } = again.describe(&both[0]) else {
            panic!()
        };
        assert!(!shown);
        // Not written over before it is put aside.
        assert!(again.set_on("c.d", true).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), cut);
        again.sync();
        assert!(again.wait_idle(Duration::from_secs(20)));
        assert!(!on(&again, "a.b") && !on(&again, "c.d"));
        assert_eq!(std::fs::read(again.aside()).unwrap(), cut);
        // The user decides again, an app installed later is on as always,
        // and all of it is kept.
        again.set_on("c.d", true).unwrap();
        r.apps.lock().unwrap().push(app("e.f", 1, &["w.example"]));
        again.sync();
        assert!(again.wait_idle(Duration::from_secs(20)));
        let third = Rig::open(&r.dir, &r.apps, &r.web);
        assert!(!on(&third, "a.b") && on(&third, "c.d") && on(&third, "e.f"));

        // One that is there and cannot even be opened stays as it is.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let fourth = Rig::open(&r.dir, &r.apps, &r.web);
        fourth.sync();
        assert!(fourth.wait_idle(Duration::from_secs(20)));
        assert!(!on(&fourth, "a.b") && !on(&fourth, "c.d") && !on(&fourth, "e.f"));
        assert!(fourth.set_on("c.d", true).is_err());
        assert!(path.is_dir());
    }

    /// One thread has looked and not yet told when another changes the
    /// switch and tells: the last word is the switch as it is.
    #[test]
    fn the_last_told_is_the_newest() {
        let r = Rig::new("told", vec![app("a.b", 1, &["x.example"])]);
        r.sync();
        let told = Arc::new(Mutex::new(Vec::new()));
        let (looked, has_looked) = std::sync::mpsc::channel();
        let (l, t) = (r.links.clone(), told.clone());
        let slow = std::thread::spawn(move || {
            l.tell("a.b", |v| {
                looked.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
                t.lock().unwrap().push(v.on);
            });
        });
        has_looked.recv().unwrap();
        r.links.set_on("a.b", false).unwrap();
        r.links.tell("a.b", |v| told.lock().unwrap().push(v.on));
        slow.join().unwrap();
        assert_eq!(*told.lock().unwrap(), [true, false]);
    }

    #[test]
    fn an_app_that_goes_or_changes_while_its_sites_are_read() {
        let r = Rig::new(
            "race",
            vec![app("a.b", 1, &["x.example"]), app("c.d", 1, &["z.example"])],
        );
        r.web.put("x.example", Ok(statement("a.b", CERT)));
        r.web.put("z.example", Ok(statement("c.d", CERT)));
        r.web.slow_ms.store(150, Ordering::SeqCst);
        r.links.sync();
        // Both at once: one read each.
        let (l1, l2) = (r.links.clone(), r.links.clone());
        let t = std::thread::spawn(move || l1.check("a.b"));
        l2.check("a.b");
        t.join().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        // The first is uninstalled, the second updated, during the reads.
        r.apps.lock().unwrap().remove(0);
        r.links.forget("a.b");
        std::thread::sleep(Duration::from_millis(150));
        r.apps.lock().unwrap()[0] = app("c.d", 2, &["z.example", "w.example"]);
        assert!(r.links.wait_idle(Duration::from_secs(20)));
        r.sync();
        assert_eq!(r.links.verified("a.b"), None);
        assert_eq!(r.hosts("c.d"), ["z.example"]);
        let reads = r.web.reads();
        assert_eq!(reads.iter().filter(|h| *h == "x.example").count(), 1);
        assert_eq!(reads.iter().filter(|h| *h == "w.example").count(), 1);
    }

    #[test]
    fn a_pc_that_is_offline_is_noticed() {
        let hosts: Vec<String> = (0..50).map(|i| format!("h{i}.example")).collect();
        let hosts: Vec<&str> = hosts.iter().map(String::as_str).collect();
        let r = Rig::new("offline", vec![app("a.b", 1, &hosts)]);
        r.sync();
        assert_eq!(r.web.reads().len(), OFFLINE_AFTER);
        assert_eq!(r.hosts("a.b"), [""; 0]);
    }

    /// A small deterministic generator stands in for a fuzzer: whatever a
    /// site answers, it is read without a panic, and a changed statement
    /// never names another app.
    #[test]
    fn any_answer_of_a_site_is_survived() {
        let good = statement("a.b", CERT);
        let signers = [CERT.to_string()];
        assert!(gives_links(&good, "a.b", &signers));
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..20_000 {
            let mut b = good.clone().into_bytes();
            for _ in 0..1 + next() % 4 {
                let at = next() as usize % b.len();
                match next() % 3 {
                    0 => b[at] = next() as u8,
                    1 => {
                        b.truncate(at.max(1));
                    }
                    _ => b.insert(at, b"[]{}\",:0\\u"[next() as usize % 10]),
                }
            }
            let text = String::from_utf8_lossy(&b);
            let _ = gives_links(&text, "a.b", &signers);
            assert!(!gives_links(&text, "com.bank", &signers));
            assert!(!gives_links(&text, "a.b", &[]));
        }
        // Nesting far beyond what a statement has.
        let deep = "[".repeat(200_000);
        assert!(!gives_links(&deep, "a.b", &signers));
        for odd in [
            "",
            "[]",
            "null",
            "[1]",
            "[{}]",
            r#"[{"relation":5,"target":[]}]"#,
        ] {
            assert!(!gives_links(odd, "a.b", &signers), "{odd}");
        }
    }
}
