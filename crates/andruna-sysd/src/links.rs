//! Links from Windows to apps (ADR 0199): a link of an app's own URI
//! scheme (`com.example.app://oauth?code=...`) that a browser meets comes
//! back to the app.
//!
//! **Registration.** Windows starts `andruna-launch --view "<uri>"` for the
//! schemes registered in `HKEY_CURRENT_USER\Software\Classes`:
//!
//! ```text
//! <scheme>
//!   (default)              URL:<scheme>
//!   URL Protocol           (empty)
//!   AndrunaCommand         the command below: the mark that the key is ours
//!   shell\open\command     "<install folder>\andruna-launch.exe" --view "%1"
//! ```
//!
//! A scheme is registered while an installed app has an enabled activity a
//! browser may open with it ([`andruna_pkg::links`]) and the user agreed
//! that links open the app ([`LinkChoices`]), and never when Windows or
//! another program has it: a scheme on the fixed lists ([`registrable`]), a
//! key without our mark, a key of the machine, or any handler Windows
//! names for it. A key whose command is no longer the one in its mark was
//! taken over by another program: only the mark is removed.
//! [`AppLinks::reconcile`] compares what is registered with what should be,
//! at sysd's start and after every change; it needs no list of its own, as
//! it finds the marked keys.
//!
//! **Opening.** The URI comes from outside: [`check_uri`] bounds its length
//! and characters, the scheme must belong to an app with the user's
//! consent, and the system server starts only exported `BROWSABLE`
//! activities with an intent it builds itself from the URI. The URI may
//! carry a sign-in code and is never logged.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::proto::links::{LINKS_OFF, LINKS_ON, LINKS_UNDECIDED};
use andruna_ipc::{
    AppLink, ErrorCode, LinkApp, LinkState, Request, Response, is_valid_package_name,
};
use andruna_pkg::db::PackageRecord;
use andruna_pkg::store::Store;
use andruna_pkg::sys::{self as registry, RegValue};

use crate::server::Context;
use crate::supervisor::StartOrigin;
use crate::{Layout, info, warn};

/// The classes of the current user, below `HKEY_CURRENT_USER`.
const CLASSES: &str = r"Software\Classes";
/// Test-only: the key below `HKEY_CURRENT_USER` that takes the place of
/// [`CLASSES`], honored only with a development or test root and only below
/// [`TEST_CLASSES_PREFIX`]. Without it such a root registers nothing.
pub const TEST_CLASSES_ENV: &str = "ANDRUNA_TEST_CLASSES";
const TEST_CLASSES_PREFIX: &str = r"Software\Andruna\Tests\";
/// The value that marks a key as Andruna's and holds its command.
pub const MARK: &str = "AndrunaCommand";
const COMMAND_KEY: &str = r"shell\open\command";

/// Schemes that are never registered besides [`crate::uri::denied`]: the
/// web's and the PC's own, which users expect to open their browser, mail,
/// phone and map programs, installed or not.
const RESERVED: &[&str] = &[
    "http",
    "https",
    "ws",
    "wss",
    "mailto",
    "tel",
    "sms",
    "smsto",
    "mms",
    "mmsto",
    "sip",
    "sips",
    "geo",
    "market",
    "webcal",
    "webcals",
    "feed",
    "news",
    "nntp",
    "snews",
    "irc",
    "ircs",
    "magnet",
    "im",
    "xmpp",
    "voicemail",
    "bluetooth",
    "wifi",
    "chrome",
    "edge",
    "firefox",
    "browser",
    "steam",
    "onenote",
    "outlook",
    "winget",
];

/// At most this many links in [`RATE_WINDOW`].
const RATE_COUNT: usize = 10;
const RATE_WINDOW: Duration = Duration::from_secs(10);

/// Whether Andruna may ever register `scheme` (lowercase).
pub fn registrable(scheme: &str) -> bool {
    !crate::uri::denied(scheme) && !RESERVED.contains(&scheme)
}

/// The schemes of a package's links that can be registered, sorted.
pub fn link_schemes(links: &[andruna_pkg::links::LinkActivity]) -> Vec<String> {
    let all: BTreeSet<&String> = links
        .iter()
        .flat_map(|l| &l.schemes)
        .filter(|s| registrable(s))
        .collect();
    all.into_iter().cloned().collect()
}

/// The URI of a link as the app gets it, and its scheme: at most
/// [`crate::uri::MAX_URI`] bytes, no control characters, everything that is
/// no URI character percent-encoded, the scheme in lower case (as Android's
/// filters compare it) and one that may be registered.
pub fn check_uri(uri: &str) -> Result<(String, String), &'static str> {
    if uri.len() > crate::uri::MAX_URI {
        return Err("too long");
    }
    let scheme = crate::uri::scheme(uri).ok_or("no scheme")?;
    if !registrable(&scheme) {
        return Err("a scheme Andruna does not take");
    }
    match crate::uri::normalize(&uri[scheme.len()..]) {
        Ok(rest) if scheme.len() + rest.len() <= crate::uri::MAX_URI => {
            Ok((format!("{scheme}{rest}"), scheme))
        }
        Ok(_) | Err(crate::uri::Refused::Invalid("too long")) => Err("too long"),
        Err(_) => Err("a control character"),
    }
}

/// The user's choice per app, in `system\link-apps.txt`:
///
/// ```text
/// andruna-link-apps 1
/// <package> on|off
/// ```
///
/// An app without a line was not asked about: its links are not
/// registered. Uninstalling an app forgets its choice.
pub struct LinkChoices {
    path: PathBuf,
}

const CHOICES_HEADER: &str = "andruna-link-apps 1";

impl LinkChoices {
    pub fn new(system_dir: &Path) -> Self {
        Self {
            path: system_dir.join("link-apps.txt"),
        }
    }

    pub fn all(&self) -> BTreeMap<String, u8> {
        let text = std::fs::read_to_string(&self.path).unwrap_or_default();
        let mut lines = text.lines();
        if lines.next().map(str::trim) != Some(CHOICES_HEADER) {
            return BTreeMap::new();
        }
        lines
            .filter_map(|line| {
                let (package, choice) = line.trim().split_once(' ')?;
                let choice = match choice {
                    "on" => LINKS_ON,
                    "off" => LINKS_OFF,
                    _ => return None,
                };
                is_valid_package_name(package).then(|| (package.to_owned(), choice))
            })
            .collect()
    }

    pub fn get(&self, package: &str) -> u8 {
        self.all().get(package).copied().unwrap_or(LINKS_UNDECIDED)
    }

    /// Keeps `choice` for `package`; [`LINKS_UNDECIDED`] forgets it.
    pub fn set(&self, package: &str, choice: u8) -> io::Result<()> {
        let mut all = self.all();
        if choice == LINKS_UNDECIDED {
            if all.remove(package).is_none() {
                return Ok(());
            }
        } else {
            all.insert(package.to_owned(), choice);
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut text = format!("{CHOICES_HEADER}\n");
        for (package, choice) in &all {
            let word = if *choice == LINKS_ON { "on" } else { "off" };
            text.push_str(&format!("{package} {word}\n"));
        }
        let tmp = self.path.with_extension("txt.new");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)
    }
}

/// The states apps set for their components (`setComponentEnabledSetting`),
/// as the system server keeps them (java/services `ComponentStates`):
/// (package, class or `-` for the package) to PackageManager's state.
type ComponentStates = HashMap<(String, String), u8>;

const STATES_HEADER: &str = "andruna-component-states 1";

fn parse_component_states(text: &str) -> ComponentStates {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some(STATES_HEADER) {
        return HashMap::new();
    }
    lines
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            match w[..] {
                ["0", package, class, state] => {
                    Some(((package.into(), class.into()), state.parse().ok()?))
                }
                _ => None,
            }
        })
        .collect()
}

/// The schemes of `r`'s link activities that are enabled now.
fn enabled_schemes(r: &PackageRecord, states: &ComponentStates) -> BTreeSet<String> {
    let state = |class: &str| {
        states
            .get(&(r.package.clone(), class.to_owned()))
            .copied()
            .unwrap_or(0)
    };
    // 2, 3 and 4: disabled, by the user, until used.
    if state("-") >= 2 {
        return BTreeSet::new();
    }
    r.links
        .iter()
        .flatten()
        .filter(|l| match state(&l.activity) {
            0 => l.enabled,
            s => s == 1,
        })
        .flat_map(|l| l.schemes.iter().cloned())
        .collect()
}

/// Where schemes are registered, and what they start.
pub struct Classes {
    /// The key below `HKEY_CURRENT_USER`.
    root: String,
    command: String,
}

/// What a scheme's key is.
#[derive(Debug, PartialEq, Eq)]
enum Owner {
    Nobody,
    /// Ours, with this command.
    Andruna(String),
    /// Another program's or Windows' own.
    Other,
    /// Ours until another program wrote its command over it.
    TakenOver,
}

impl Classes {
    pub fn new(root: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            command: command.into(),
        }
    }

    /// The registration for this sysd: the user's classes for the product,
    /// [`TEST_CLASSES_ENV`] for a development or test root, else none.
    pub fn for_server(launch_exe: &Path, instance: &str, root: Option<&Path>) -> Option<Self> {
        let exe = launch_exe.display();
        match root {
            None if instance == andruna_ipc::DEFAULT_INSTANCE => {
                Some(Self::new(CLASSES, format!("\"{exe}\" --view \"%1\"")))
            }
            None => None,
            Some(r) => {
                let classes = std::env::var(TEST_CLASSES_ENV).ok()?;
                let name = classes.strip_prefix(TEST_CLASSES_PREFIX)?;
                if name.is_empty() || name.starts_with('\\') {
                    return None;
                }
                let root = r.display();
                Some(Self::new(
                    classes,
                    format!(
                        "\"{exe}\" --instance {instance} --root \"{root}\" --quiet --view \"%1\""
                    ),
                ))
            }
        }
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    fn key(&self, scheme: &str) -> String {
        format!("{}\\{scheme}", self.root)
    }

    fn owner(&self, scheme: &str) -> Owner {
        let key = self.key(scheme);
        if let Ok(mark) = registry::read_user_string(&key, MARK) {
            let command = registry::read_user_string(&format!("{key}\\{COMMAND_KEY}"), "");
            return if command.is_ok_and(|c| c == mark) {
                Owner::Andruna(mark)
            } else {
                Owner::TakenOver
            };
        }
        if registry::user_key_exists(&key)
            || self.on_machine(scheme)
            || crate::sys::protocol_handler(scheme).is_some()
        {
            return Owner::Other;
        }
        Owner::Nobody
    }

    /// Whether the machine's classes have the scheme (or a class of that
    /// name): a program installed for all users, or Windows.
    fn on_machine(&self, scheme: &str) -> bool {
        registry::machine_key_exists(&format!("{CLASSES}\\{scheme}"))
    }

    fn register(&self, scheme: &str) -> io::Result<()> {
        let key = self.key(scheme);
        // The mark goes last: a key without its command is never ours.
        registry::write_user_key(
            &format!("{key}\\{COMMAND_KEY}"),
            &[("", RegValue::Str(&self.command))],
        )?;
        registry::write_user_key(
            &key,
            &[
                ("", RegValue::Str(&format!("URL:{scheme}"))),
                ("URL Protocol", RegValue::Str("")),
                (MARK, RegValue::Str(&self.command)),
            ],
        )
    }

    /// The schemes of every key with our mark.
    fn marked(&self) -> Vec<String> {
        registry::user_subkeys(&self.root)
            .unwrap_or_default()
            .into_iter()
            .filter(|s| registry::read_user_string(&self.key(s), MARK).is_ok())
            .collect()
    }
}

/// What a reconcile did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub registered: Vec<String>,
    pub removed: Vec<String>,
    /// Wanted, but Windows or another program has them.
    pub taken: Vec<String>,
}

/// The links of the installed apps.
pub struct AppLinks {
    store: Arc<Store>,
    choices: LinkChoices,
    component_states: PathBuf,
    classes: Option<Classes>,
    /// One reconcile or change of a choice at a time.
    lock: Mutex<()>,
    opened: Mutex<VecDeque<Instant>>,
}

impl AppLinks {
    pub fn new(layout: &Layout, store: Arc<Store>, classes: Option<Classes>) -> Self {
        Self {
            store,
            choices: LinkChoices::new(&layout.root.join("system")),
            component_states: crate::appcontainer::data_dir(
                layout,
                crate::framework::SYSTEM_PACKAGE,
            )
            .join("data")
            .join("system")
            .join("component-states.txt"),
            classes,
            lock: Mutex::new(()),
            opened: Mutex::new(VecDeque::new()),
        }
    }

    fn states(&self) -> ComponentStates {
        // The system server's: it puts the newest state in the file's place.
        crate::state_file::read(&self.component_states)
            .map(|(t, _)| parse_component_states(&String::from_utf8_lossy(&t)))
            .unwrap_or_default()
    }

    /// The packages with the user's consent and the schemes they take now.
    fn consenting(&self) -> Vec<(PackageRecord, BTreeSet<String>)> {
        let choices = self.choices.all();
        let states = self.states();
        self.store
            .list()
            .into_iter()
            .filter(|r| !r.system && choices.get(&r.package) == Some(&LINKS_ON))
            .map(|r| {
                let schemes = enabled_schemes(&r, &states);
                (r, schemes)
            })
            .collect()
    }

    /// Makes the registration match the installed apps, their enabled
    /// states and the user's choices.
    pub fn reconcile(&self) -> Reconciled {
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.reconcile_locked()
    }

    fn reconcile_locked(&self) -> Reconciled {
        let mut done = Reconciled::default();
        let Some(classes) = &self.classes else {
            return done;
        };
        let wanted: BTreeSet<String> = self
            .consenting()
            .into_iter()
            .flat_map(|(_, s)| s)
            .filter(|s| registrable(s))
            .collect();
        let failed = |what: &str, scheme: &str, e: io::Error| {
            warn!(
                "link_scheme_failed",
                action = what,
                scheme = scheme,
                error = e
            );
        };
        for scheme in classes.marked() {
            match classes.owner(&scheme) {
                Owner::TakenOver => {
                    info!("link_scheme_taken_over", scheme = scheme);
                    if let Err(e) = registry::delete_user_value(&classes.key(&scheme), MARK) {
                        failed("unmark", &scheme, e);
                    }
                }
                Owner::Andruna(_) if !wanted.contains(&scheme) || classes.on_machine(&scheme) => {
                    match registry::delete_user_key(&classes.key(&scheme)) {
                        Ok(()) => done.removed.push(scheme),
                        Err(e) => failed("remove", &scheme, e),
                    }
                }
                _ => {}
            }
        }
        for scheme in wanted {
            match classes.owner(&scheme) {
                Owner::Andruna(command) if command == classes.command => {}
                Owner::Andruna(_) | Owner::Nobody => match classes.register(&scheme) {
                    Ok(()) => done.registered.push(scheme),
                    Err(e) => failed("register", &scheme, e),
                },
                Owner::Other | Owner::TakenOver => done.taken.push(scheme),
            }
        }
        if done != Reconciled::default() {
            info!(
                "link_schemes",
                registered = done.registered.join(","),
                removed = done.removed.join(","),
                taken = done.taken.join(",")
            );
        }
        done
    }

    /// Forgets an uninstalled app's choice and removes its schemes.
    pub fn forget(&self, package: &str) {
        {
            let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = self.choices.set(package, LINKS_UNDECIDED) {
                warn!("link_choice_not_forgotten", package = package, error = e);
            }
        }
        self.reconcile();
    }

    fn set_choice(&self, package: &str, choice: u8) -> io::Result<()> {
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.choices.set(package, choice)?;
        self.reconcile_locked();
        Ok(())
    }

    /// The package's choice and schemes, with what Windows does with them.
    fn describe(&self, r: &PackageRecord) -> Response {
        let choice = self.choices.get(&r.package);
        let links = link_schemes(r.links.as_deref().unwrap_or_default())
            .into_iter()
            .map(|scheme| {
                let state = match self.classes.as_ref().map(|c| c.owner(&scheme)) {
                    Some(Owner::Andruna(_)) if choice == LINKS_ON => LinkState::Registered,
                    Some(Owner::Other | Owner::TakenOver) => LinkState::Taken,
                    _ => LinkState::Off,
                };
                AppLink { scheme, state }
            })
            .collect();
        Response::AppLinks { choice, links }
    }

    /// Whether another link may open now ([`RATE_COUNT`]).
    fn may_open(&self) -> bool {
        let mut opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        while opened
            .front()
            .is_some_and(|t| now.duration_since(*t) >= RATE_WINDOW)
        {
            opened.pop_front();
        }
        if opened.len() >= RATE_COUNT {
            return false;
        }
        opened.push_back(now);
        true
    }
}

/// The links of `ctx`'s sysd; without a registration when none was set up
/// (tests of other requests).
fn of(ctx: &Context) -> Arc<AppLinks> {
    ctx.supervisor
        .app_links()
        .unwrap_or_else(|| Arc::new(AppLinks::new(&ctx.layout, ctx.store.clone(), None)))
}

/// `GetAppLinks`, `SetAppLinks` and `OpenLink`.
pub fn handle(ctx: &Context, req: Request, peer_pid: Option<u32>) -> Response {
    let from_app = peer_pid.is_some_and(|p| ctx.supervisor.package_for_pid(p).is_some());
    if from_app && !matches!(req, Request::GetAppLinks { .. }) {
        return Response::error(
            ErrorCode::NotPermitted,
            "app processes do not open links or change which apps get them",
        );
    }
    match req {
        Request::GetAppLinks { package } => settings(ctx, &package, None),
        Request::SetAppLinks { package, choice } => settings(ctx, &package, Some(choice)),
        Request::OpenLink { package, uri } => open(ctx, &package, &uri, peer_pid),
        _ => Response::error(ErrorCode::UnknownRequest, "not a link request"),
    }
}

fn settings(ctx: &Context, package: &str, choice: Option<u8>) -> Response {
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
    let links = of(ctx);
    if let Some(choice) = choice {
        if !matches!(choice, LINKS_ON | LINKS_OFF) {
            return Response::error(
                ErrorCode::InvalidChoice,
                format!("not a choice about links: {choice}"),
            );
        }
        if let Err(e) = links.set_choice(package, choice) {
            return Response::error(ErrorCode::Internal, format!("cannot keep the setting: {e}"));
        }
        info!("app_links_set", package = package, on = choice == LINKS_ON);
    }
    links.describe(&record)
}

/// What the system server did with a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkAnswer {
    /// The running app got it.
    Delivered { package: String },
    /// The app's process starts with this activity, which gets it.
    Start { package: String, activity: String },
    /// Several apps take it.
    Choose(Vec<String>),
    /// No activity takes it.
    Nobody,
}

fn open(ctx: &Context, package: &str, uri: &str, peer_pid: Option<u32>) -> Response {
    let refuse = |code: ErrorCode, reason: &str| {
        info!("link_refused", package = package, reason = reason);
        Response::error(code, format!("the link was not opened: {reason}"))
    };
    if !package.is_empty() && !is_valid_package_name(package) {
        return refuse(ErrorCode::InvalidPackageName, "not a package name");
    }
    let (uri, scheme) = match check_uri(uri) {
        Ok(u) => u,
        Err(reason) => return refuse(ErrorCode::Malformed, reason),
    };
    let links = of(ctx);
    if !links.may_open() {
        return refuse(ErrorCode::Busy, "too many links at once");
    }
    let apps: Vec<PackageRecord> = links
        .consenting()
        .into_iter()
        .filter(|(r, s)| s.contains(&scheme) && (package.is_empty() || r.package == package))
        .map(|(r, _)| r)
        .collect();
    if apps.is_empty() {
        return refuse(ErrorCode::NotInstalled, "no app takes it");
    }
    let names: Vec<String> = apps.iter().map(|r| r.package.clone()).collect();
    let origin = StartOrigin::client(crate::supervisor::OPEN_LINK, peer_pid);
    match ctx.supervisor.open_link(&names, &uri, &origin) {
        Ok(LinkAnswer::Delivered { package } | LinkAnswer::Start { package, .. }) => {
            info!("link_opened", package = package, scheme = scheme);
            Response::LinkOpened {
                package,
                apps: Vec::new(),
            }
        }
        Ok(LinkAnswer::Choose(packages)) => Response::LinkOpened {
            package: String::new(),
            apps: packages
                .into_iter()
                .map(|package| LinkApp {
                    label: crate::pkg::label_and_icon(&ctx.store, &package, "").0,
                    package,
                })
                .collect(),
        },
        Ok(LinkAnswer::Nobody) => refuse(ErrorCode::NotInstalled, "no activity takes it"),
        Err(f) => {
            warn!(
                "link_failed",
                package = package,
                code = format!("{:?}", f.code),
                reason = f.message
            );
            Response::error(f.code, f.message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use andruna_pkg::links::LinkActivity;

    #[test]
    fn schemes_of_windows_and_the_web_are_never_registered() {
        for s in [
            "http",
            "https",
            "file",
            "mailto",
            "tel",
            "ms-settings",
            "ms-msdt",
            "javascript",
            "intent",
            "content",
            "search-ms",
            "sms",
            "geo",
            "x",
        ] {
            assert!(!registrable(s), "{s}");
        }
        for s in ["com.example.app", "fb123456", "msauth.com.example", "myapp"] {
            assert!(registrable(s), "{s}");
        }
    }

    #[test]
    fn a_uri_from_outside_is_bounded_and_encoded() {
        let ok = |u: &str| check_uri(u).unwrap();
        assert_eq!(
            ok("Com.Example.App://oauth?code=a%2Fb&state=1#f"),
            (
                "com.example.app://oauth?code=a%2Fb&state=1#f".to_string(),
                "com.example.app".to_string()
            )
        );
        // Google's reversed client ids are longer than 64 characters.
        let google = format!(
            "com.googleusercontent.apps.{}:/oauth2redirect",
            "1".repeat(60)
        );
        assert_eq!(ok(&google).0, google);
        // Nothing that ends an argument or a control line stays as it is.
        let (u, _) = ok("myapp://x\" --uninstall com.a.b \\\u{5d0}");
        assert_eq!(u, "myapp://x%22%20--uninstall%20com.a.b%20%5C%D7%90");
        assert_eq!(
            check_uri("myapp://a\nopen-link"),
            Err("a control character")
        );
        assert_eq!(check_uri("no scheme"), Err("no scheme"));
        assert_eq!(check_uri("--uninstall"), Err("no scheme"));
        assert!(check_uri("https://example.com/").is_err());
        assert!(check_uri("file:///C:/x").is_err());
        let long = format!("myapp://{}", "a".repeat(crate::uri::MAX_URI));
        assert_eq!(check_uri(&long), Err("too long"));
        // Too long only once encoded.
        let grows = format!("myapp://{}", " ".repeat(crate::uri::MAX_URI / 2));
        assert_eq!(check_uri(&grows), Err("too long"));
    }

    #[test]
    fn the_choices_are_kept_per_app() {
        let dir = std::env::temp_dir().join(format!("andruna-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let c = LinkChoices::new(&dir);
        assert_eq!(c.get("a.b"), LINKS_UNDECIDED);
        c.set("a.b", LINKS_ON).unwrap();
        c.set("c.d", LINKS_OFF).unwrap();
        assert_eq!((c.get("a.b"), c.get("c.d")), (LINKS_ON, LINKS_OFF));
        c.set("a.b", LINKS_UNDECIDED).unwrap();
        assert_eq!(c.all(), [("c.d".to_string(), LINKS_OFF)].into());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_activities_and_packages_take_no_links() {
        let mut r: PackageRecord = serde_json::from_value(serde_json::json!({
            "package": "a.b", "uid": 10000, "install_salt": "", "version_code": 1,
            "version_name": "", "labels": [], "min_sdk": 21, "target_sdk": 34,
            "signing": {"scheme": "V2", "signers": [], "certificates": [], "lineage": []},
            "splits": [], "abi": null, "has_code": true, "launchers": [], "permissions": [],
            "installed_ms": 0, "updated_ms": 0, "size_bytes": 0, "has_icon": false,
            "compile": ""
        }))
        .unwrap();
        assert!(enabled_schemes(&r, &HashMap::new()).is_empty());
        let link = |a: &str, enabled, s: &str| LinkActivity {
            activity: a.into(),
            enabled,
            schemes: vec![s.into()],
        };
        r.links = Some(vec![
            link("a.b.On", true, "on"),
            link("a.b.Off", false, "off"),
        ]);
        let schemes = |states: &str| {
            let text = format!("{STATES_HEADER}\n{states}");
            enabled_schemes(&r, &parse_component_states(&text))
                .into_iter()
                .collect::<Vec<_>>()
                .join(",")
        };
        assert_eq!(schemes(""), "on");
        assert_eq!(schemes("0 a.b a.b.On 2\n0 a.b a.b.Off 1\n"), "off");
        assert_eq!(schemes("0 a.b - 3\n"), "");
        assert_eq!(
            schemes("0 a.b - 1\n0 other a.b.On 2\n10 a.b a.b.On 2\n"),
            "on"
        );
        assert!(parse_component_states("something else\n0 a.b - 2").is_empty());
    }

    /// The registry under a key of this test only.
    struct TestClasses(String);

    impl Drop for TestClasses {
        fn drop(&mut self) {
            let _ = registry::delete_user_key(&self.0);
        }
    }

    #[test]
    fn a_key_is_ours_only_while_its_command_is() {
        let root = TestClasses(format!(
            "{TEST_CLASSES_PREFIX}links-unit-{}",
            std::process::id()
        ));
        let c = Classes::new(
            root.0.clone(),
            "\"C:\\x\\andruna-launch.exe\" --view \"%1\"",
        );
        let scheme = format!("andrunaunit{}", std::process::id());
        assert_eq!(c.owner(&scheme), Owner::Nobody);
        c.register(&scheme).unwrap();
        assert_eq!(c.owner(&scheme), Owner::Andruna(c.command.clone()));
        assert_eq!(c.marked(), std::slice::from_ref(&scheme));
        // Another program registers itself over it.
        registry::write_user_key(
            &format!("{}\\{COMMAND_KEY}", c.key(&scheme)),
            &[("", RegValue::Str("\"C:\\other.exe\" \"%1\""))],
        )
        .unwrap();
        assert_eq!(c.owner(&scheme), Owner::TakenOver);
        registry::delete_user_value(&c.key(&scheme), MARK).unwrap();
        assert_eq!(c.owner(&scheme), Owner::Other);
        assert!(c.marked().is_empty());
        // The uninstaller leaves what is not ours, or another folder's.
        let mine = format!("{scheme}a");
        let elsewhere = format!("{scheme}b");
        c.register(&mine).unwrap();
        Classes::new(
            root.0.clone(),
            "\"C:\\y\\andruna-launch.exe\" --view \"%1\"",
        )
        .register(&elsewhere)
        .unwrap();
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\installer\uninstall-cleanup.ps1");
        let status = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
            ])
            .arg("-File")
            .arg(script)
            .args(["-InstallDir", r"C:\x", "-Classes", &root.0])
            .status()
            .unwrap();
        assert!(status.success());
        let mut left = registry::user_subkeys(&root.0).unwrap();
        left.sort();
        assert_eq!(left, [scheme, elsewhere]);
        // Classes of the machine are not free either.
        assert_eq!(c.owner("exefile"), Owner::Other);
    }
}
