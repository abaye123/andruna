//! Android to Windows URI handoff (ADR 0160): an implicit intent that no
//! installed Android app handles reaches Windows' registered handler for
//! its URI's scheme (the default browser for `https:`, the mail app for
//! `mailto:`, and so on). The system server decides that no Android app
//! handles the intent and sends the URI on the broker channel
//! (`Call::UriHandoff`); sysd decides whether Windows may open it.
//!
//! A URI is opened only when
//! - it has a scheme of two or more characters (a one-letter "scheme" is a
//!   drive letter) and at most [`MAX_URI`] bytes,
//! - its scheme is not denied ([`denied`]: schemes that run local code,
//!   open local paths or reach Windows' own components, and the schemes
//!   Android resolves itself),
//! - Windows has a handler for the scheme that is not the "pick an app"
//!   dialog and does not run a script host ([`usable`]),
//! - and the calling package opened fewer than [`RATE_COUNT`] URIs in the
//!   last [`RATE_WINDOW`].
//!
//! The URI is percent-encoded first ([`normalize`]): characters outside
//! RFC 3986's set, quotes and spaces among them, never reach the handler's
//! command line. sysd logs the scheme and host, never the whole URI.
//!
//! An Android settings intent (ADR 0186) arrives as
//! `android.settings:<name>`, a scheme the system server makes only from
//! the intent's action, and opens the page of Windows Settings that
//! [`settings_page`] lists for it. An app's own `ms-settings:` URI stays
//! denied.
//!
//! An event for the calendar arrives as `android.event:<fields>` in the
//! same way and is a file for Windows' calendar ([`crate::calendar`]).

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::broker::{Caller, ErrorCode, Reply};

use crate::sys::ProtocolHandler;
use crate::{info, warn};

/// The longest URI handed to Windows, in bytes after encoding.
pub const MAX_URI: usize = 8192;
/// At most this many opens per package in [`RATE_WINDOW`].
pub const RATE_COUNT: usize = 5;
pub const RATE_WINDOW: Duration = Duration::from_secs(10);

/// Schemes never handed to Windows, whatever handler it has.
const DENIED: &[&str] = &[
    // Local files and code.
    "file",
    "javascript",
    "vbscript",
    "jscript",
    "livescript",
    "data",
    "blob",
    "jar",
    "mk",
    "res",
    "its",
    "mhtml",
    "hcp",
    "help",
    "shell",
    "search",
    "cmd",
    "powershell",
    "ftp",
    "smb",
    "nfs",
    "dav",
    "webdav",
    "ldap",
    "ldaps",
    "telnet",
    "ssh",
    "rlogin",
    "callto",
    "about",
    "view-source",
    // Resolved inside Android, never by Windows.
    "content",
    "android.resource",
    "android-app",
    "intent",
    "package",
    "andruna",
];

/// Scheme prefixes never handed to Windows: Windows' and Office's own
/// components (`ms-msdt`, `ms-officecmd`, `ms-appinstaller`,
/// `search-ms`, `ms-settings`, `windowsdefender`...).
const DENIED_PREFIXES: &[&str] = &["ms-", "search-", "windows", "microsoft", "shell-", "mshelp"];

/// Programs a handler must not be: they run scripts or commands given on
/// their command line, or hand the link back to an app (Andruna's launcher,
/// ADR 0199: Android's own resolution already found no app for it).
const SCRIPT_HOSTS: &[&str] = &[
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "wscript.exe",
    "cscript.exe",
    "mshta.exe",
    "rundll32.exe",
    "regsvr32.exe",
    "msiexec.exe",
    "openwith.exe",
    "conhost.exe",
    "bash.exe",
    "wsl.exe",
    "andruna-launch.exe",
];

/// The scheme of a settings intent: the action without its
/// `android.settings.` prefix follows.
const SETTINGS_SCHEME: &str = "android.settings";

/// The page of Windows Settings (`ms-settings:<page>`) for the settings
/// action `android.settings.<name>`, where Windows has the same settings.
/// Actions about access an Android app can be given have none, since no
/// page of Windows gives it: see [`settings_notice`].
fn settings_page(name: &str) -> Option<&'static str> {
    Some(match name {
        // The home page.
        "SETTINGS" => "",
        "WIRELESS_SETTINGS"
        | "NETWORK_PROVIDER_SETTINGS"
        | "panel.action.INTERNET_CONNECTIVITY" => "network-status",
        "WIFI_SETTINGS" | "WIFI_IP_SETTINGS" | "panel.action.WIFI" => "network-wifi",
        "AIRPLANE_MODE_SETTINGS" => "network-airplanemode",
        "DATA_ROAMING_SETTINGS" | "NETWORK_OPERATOR_SETTINGS" | "APN_SETTINGS" => {
            "network-cellular"
        }
        "DATA_USAGE_SETTINGS" | "MOBILE_DATA_USAGE" | "DATA_SAVER_SETTINGS" => "datausage",
        "TETHER_SETTINGS" => "network-mobilehotspot",
        "VPN_SETTINGS" => "network-vpn",
        "BLUETOOTH_SETTINGS" | "BLUETOOTH_PAIRING_SETTINGS" => "bluetooth",
        "ACTION_PRINT_SETTINGS" => "printers",
        "SOUND_SETTINGS" | "panel.action.VOLUME" => "sound",
        "DISPLAY_SETTINGS" | "AUTO_ROTATE_SETTINGS" => "display",
        "NIGHT_DISPLAY_SETTINGS" => "nightlight",
        "DARK_THEME_SETTINGS" => "colors",
        "LOCK_SCREEN_SETTINGS" => "lockscreen",
        "DATE_SETTINGS" => "dateandtime",
        "LOCALE_SETTINGS" | "INPUT_METHOD_SETTINGS" | "INPUT_METHOD_SUBTYPE_SETTINGS" => {
            "regionlanguage"
        }
        "REGION_SETTINGS" | "REGIONAL_PREFERENCES_SETTINGS" => "regionformatting",
        "HARD_KEYBOARD_SETTINGS" => "typing",
        "ACCESSIBILITY_SETTINGS" | "TEXT_READING_SETTINGS" => "easeofaccess-display",
        // com.android.settings.TTS_SETTINGS, and the voice data an engine
        // installs (ADR 0239).
        "TTS_SETTINGS" => "speech",
        "CAPTIONING_SETTINGS" => "easeofaccess-closedcaptioning",
        "MAGNIFICATION_SETTINGS" => "easeofaccess-magnifier",
        "SECURITY_SETTINGS" | "BIOMETRIC_ENROLL" | "FINGERPRINT_ENROLL" => "signinoptions",
        "PRIVACY_SETTINGS" | "PRIVACY_CONTROLS" => "privacy",
        "LOCATION_SOURCE_SETTINGS" => "privacy-location",
        "BATTERY_SAVER_SETTINGS" => "batterysaver",
        "INTERNAL_STORAGE_SETTINGS" | "MEMORY_CARD_SETTINGS" | "STORAGE_MANAGER_SETTINGS" => {
            "storagesense"
        }
        "DEVICE_INFO_SETTINGS" | "DEVICE_NAME" => "about",
        "SYSTEM_UPDATE_SETTINGS" => "windowsupdate",
        "APPLICATION_DEVELOPMENT_SETTINGS" => "developers",
        // Windows lists Andruna's apps among its own on these pages.
        "APPLICATION_SETTINGS"
        | "APPLICATION_DETAILS_SETTINGS"
        | "MANAGE_APPLICATIONS_SETTINGS"
        | "MANAGE_ALL_APPLICATIONS_SETTINGS" => "appsfeatures",
        "MANAGE_DEFAULT_APPS_SETTINGS" => "defaultapps",
        "NOTIFICATION_SETTINGS"
        | "ALL_APPS_NOTIFICATION_SETTINGS"
        | "APP_NOTIFICATION_SETTINGS"
        | "CHANNEL_NOTIFICATION_SETTINGS" => "notifications",
        "ZEN_MODE_SETTINGS" | "ZEN_MODE_PRIORITY_SETTINGS" => "quiethours",
        _ => return None,
    })
}

/// Android's "add an account" page, for Google accounts: the system server
/// asks for it only when the intent's account types allow `com.google`.
const ADD_ACCOUNT: &str = "ADD_ACCOUNT_SETTINGS";

/// What the user is told when an app opens a settings page for access that
/// Andruna cannot give or that needs no permission here (ADR 0202): the key
/// of the text in `res/strings.*.txt`. Every Android device has these
/// pages, so apps do not expect that none opens.
fn settings_notice(name: &str) -> Option<&'static str> {
    Some(match name {
        "MANAGE_UNKNOWN_APP_SOURCES" => "settings_unknown_sources",
        "REQUEST_IGNORE_BATTERY_OPTIMIZATIONS" | "IGNORE_BATTERY_OPTIMIZATION_SETTINGS" => {
            "settings_battery"
        }
        "USAGE_ACCESS_SETTINGS" => "settings_usage_access",
        "ACTION_NOTIFICATION_LISTENER_SETTINGS"
        | "NOTIFICATION_LISTENER_DETAIL_SETTINGS"
        | "NOTIFICATION_POLICY_ACCESS_SETTINGS" => "settings_notification_access",
        "REQUEST_SCHEDULE_EXACT_ALARM" => "settings_exact_alarm",
        _ => return None,
    })
}

/// Shows a text (its key) to the user of a package.
pub type Notice = Box<dyn Fn(&str, &'static str) + Send + Sync>;

/// Andruna's own answers to settings intents (the supervisor's, or a
/// test's).
pub struct Screens {
    /// Whether there is a Google sign-in (microG is installed). An account
    /// that is signed in already does not matter here:
    /// [`Self::add_account`] tells the user.
    pub can_add_account: Box<dyn Fn() -> bool + Send + Sync>,
    /// Opens the Google sign-in for an app (the package) and waits for its
    /// end; true when the account was added.
    pub add_account: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// Shows the text of the key over the package's window.
    pub notice: Notice,
}

/// Why a URI is not handed to Windows.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Malformed, too long or a denied scheme.
    Invalid(&'static str),
    /// Windows has no usable handler for the scheme.
    NoHandler,
    /// The caller opened too many URIs lately.
    RateLimited,
    /// The user did not add an account.
    NotAdded,
}

/// The lowercase scheme of `uri`, or None when it has none (RFC 3986:
/// a letter, then letters, digits, `+`, `-` and `.`).
pub fn scheme(uri: &str) -> Option<String> {
    let (s, _) = uri.split_once(':')?;
    let mut chars = s.chars();
    if !chars.next()?.is_ascii_alphabetic()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        // Reversed client ids of sign-in services have about 72 characters.
        || s.len() > 255
    {
        return None;
    }
    Some(s.to_ascii_lowercase())
}

/// Whether `scheme` (lowercase) is never handed to Windows.
pub fn denied(scheme: &str) -> bool {
    scheme.len() < 2
        || DENIED.contains(&scheme)
        || DENIED_PREFIXES.iter().any(|p| scheme.starts_with(p))
}

/// `uri` with every character outside RFC 3986's unreserved and reserved
/// characters (and `%`) percent-encoded as UTF-8; control characters
/// refuse it. Spaces, quotes, `<`, `>`, `^`, `` ` ``, `{`, `}`, `|` and
/// `\` are encoded, so nothing in the URI can end the argument a
/// handler's command line gives it.
pub fn normalize(uri: &str) -> Result<String, Refused> {
    let mut out = String::with_capacity(uri.len());
    for c in uri.chars() {
        if c.is_control() {
            return Err(Refused::Invalid("a control character"));
        }
        if c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c) {
            out.push(c);
        } else {
            let mut b = [0u8; 4];
            for byte in c.encode_utf8(&mut b).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    if out.len() > MAX_URI {
        return Err(Refused::Invalid("too long"));
    }
    Ok(out)
}

/// The host of a hierarchical URI (`scheme://[user@]host[:port]/...`),
/// for the log; empty for other URIs (`mailto:`, `tel:`).
pub fn host(uri: &str) -> &str {
    let Some((_, rest)) = uri.split_once("://") else {
        return "";
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    if host_port.starts_with('[') {
        return host_port
            .split(']')
            .next()
            .map_or("", |h| &host_port[..h.len() + 1]);
    }
    host_port.split(':').next().unwrap_or("")
}

/// Whether Windows' `handler` may be started: a chosen app (not the
/// "pick an app" dialog) that is not a script host.
pub fn usable(handler: &ProtocolHandler) -> bool {
    if handler.prog_id.eq_ignore_ascii_case("Undecided") {
        return false;
    }
    if handler.executable.is_empty() {
        // A packaged app's handler is named by its app ID.
        return !handler.app_id.is_empty();
    }
    let exe = handler
        .executable
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    !SCRIPT_HOSTS.contains(&exe.as_str())
}

/// The name of the handler Windows would start for `scheme`, when it is
/// one the handoff uses (tests compare what the app sees with it).
pub fn windows_handler(scheme: &str) -> Option<String> {
    if denied(scheme) {
        return None;
    }
    crate::sys::protocol_handler(scheme)
        .filter(usable)
        .map(|h| h.name)
}

/// Finds Windows' handler for a scheme.
pub type HandlerLookup = Box<dyn Fn(&str) -> Option<ProtocolHandler> + Send + Sync>;
/// Starts Windows' handler with a checked URI.
pub type Opener = Arc<dyn Fn(&str) -> io::Result<()> + Send + Sync>;

/// The handoff: checks, rate limits and opens (ADR 0160).
pub struct UriHandoff {
    lookup: HandlerLookup,
    opener: Mutex<Opener>,
    opened: Mutex<HashMap<String, VecDeque<Instant>>>,
    screens: Mutex<Option<Arc<Screens>>>,
    /// Where the files of events are written.
    events: Option<PathBuf>,
}

impl Default for UriHandoff {
    fn default() -> Self {
        Self::new(
            Box::new(crate::sys::protocol_handler),
            Arc::new(crate::sys::shell_open_uri),
        )
    }
}

impl UriHandoff {
    pub fn new(lookup: HandlerLookup, opener: Opener) -> Self {
        Self {
            lookup,
            opener: Mutex::new(opener),
            opened: Mutex::new(HashMap::new()),
            screens: Mutex::new(None),
            events: None,
        }
    }

    /// Events for the calendar are files in `dir`; without it there is no
    /// calendar.
    pub fn with_events(mut self, dir: PathBuf) -> Self {
        self.events = Some(dir);
        self
    }

    /// Opens an event for the calendar with Windows' program for calendar
    /// files; `uri` alone asks whether there is one.
    fn event(&self, caller: &Caller, uri: &str, open: bool) -> Result<String, Refused> {
        let dir = self.events.as_ref().ok_or(Refused::NoHandler)?;
        let handler = (self.lookup)(crate::calendar::EXTENSION)
            .filter(usable)
            .ok_or(Refused::NoHandler)?;
        if !open {
            return Ok(handler.name);
        }
        if uri.len() > MAX_URI {
            return Err(Refused::Invalid("too long"));
        }
        let event = crate::calendar::Event::parse(uri).ok_or(Refused::Invalid("not an event"))?;
        if !self.admit(&caller.package, Instant::now()) {
            warn!("calendar_event_rate_limited", package = caller.package);
            return Err(Refused::RateLimited);
        }
        let file = event.write(dir).map_err(|e| {
            warn!("calendar_event_failed", package = caller.package, error = e);
            Refused::Invalid("the event cannot be written")
        })?;
        info!(
            "calendar_event",
            package = caller.package,
            handler = handler.name
        );
        self.start(caller, file.display().to_string(), crate::calendar::SCHEME);
        Ok(handler.name)
    }

    /// Sets what answers the settings intents that are Andruna's own.
    pub fn set_screens(&self, screens: Screens) {
        *self.screens.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(screens));
    }

    /// [`Self::set_screens`] unless something answers already (a test).
    pub fn set_default_screens(&self, screens: Screens) {
        self.screens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(|| Arc::new(screens));
    }

    /// Replaces what starts Windows' handler. Tests observe the URIs sysd
    /// would open with it, without starting a browser.
    pub fn set_opener(&self, opener: Opener) {
        *self.opener.lock().unwrap_or_else(|e| e.into_inner()) = opener;
    }

    /// The checked URI and Windows' handler for it.
    pub fn check(&self, uri: &str) -> Result<(String, ProtocolHandler), Refused> {
        if uri.len() > MAX_URI {
            return Err(Refused::Invalid("too long"));
        }
        let scheme = scheme(uri).ok_or(Refused::Invalid("no scheme"))?;
        if scheme == SETTINGS_SCHEME {
            let page = settings_page(&uri[scheme.len() + 1..]).ok_or(Refused::NoHandler)?;
            let handler = (self.lookup)("ms-settings")
                .filter(usable)
                .ok_or(Refused::NoHandler)?;
            return Ok((format!("ms-settings:{page}"), handler));
        }
        if denied(&scheme) {
            return Err(Refused::Invalid("a denied scheme"));
        }
        let uri = normalize(uri)?;
        let handler = (self.lookup)(&scheme).ok_or(Refused::NoHandler)?;
        if !usable(&handler) {
            return Err(Refused::NoHandler);
        }
        Ok((uri, handler))
    }

    /// Counts an open by `package`; false when it opened too many lately.
    fn admit(&self, package: &str, now: Instant) -> bool {
        let mut opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        let times = opened.entry(package.to_string()).or_default();
        while times
            .front()
            .is_some_and(|t| now.duration_since(*t) >= RATE_WINDOW)
        {
            times.pop_front();
        }
        if times.len() >= RATE_COUNT {
            return false;
        }
        times.push_back(now);
        true
    }

    /// Answers a settings intent with Andruna's own screen or text; `None`
    /// when `uri` is not one of those.
    fn own_screen(
        &self,
        caller: &Caller,
        uri: &str,
        open: bool,
    ) -> Option<Result<String, Refused>> {
        let name = uri.strip_prefix(SETTINGS_SCHEME)?.strip_prefix(':')?;
        let notice = settings_notice(name);
        if notice.is_none() && name != ADD_ACCOUNT {
            return None;
        }
        let screens = self
            .screens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Some((|| {
            let screens = screens.ok_or(Refused::NoHandler)?;
            if notice.is_none() && !(screens.can_add_account)() {
                return Err(Refused::NoHandler);
            }
            if open {
                // Counted apart from what opens programs of Windows.
                let own = format!("{}/settings", caller.package);
                if !self.admit(&own, Instant::now()) {
                    warn!(
                        "settings_rate_limited",
                        package = caller.package,
                        action = name
                    );
                    return Err(Refused::RateLimited);
                }
                info!("settings_opened", package = caller.package, action = name);
                match notice {
                    Some(key) => (screens.notice)(&caller.package, key),
                    None if (screens.add_account)(&caller.package) => {}
                    None => return Err(Refused::NotAdded),
                }
            }
            Ok("Andruna".into())
        })())
    }

    /// Checks `uri` for `caller` and, with `open`, starts Windows'
    /// handler with it on a thread of its own (the app's startActivity
    /// does not wait for the browser to start). Only the Google sign-in is
    /// waited for.
    pub fn handoff(&self, caller: &Caller, uri: &str, open: bool) -> Result<String, Refused> {
        if let Some(r) = self.own_screen(caller, uri, open) {
            return r;
        }
        if scheme(uri).as_deref() == Some(crate::calendar::SCHEME) {
            return self.event(caller, uri, open);
        }
        let (uri, handler) = self.check(uri)?;
        if !open {
            return Ok(handler.name);
        }
        let scheme = scheme(&uri).unwrap_or_default();
        if !self.admit(&caller.package, Instant::now()) {
            warn!(
                "uri_handoff_rate_limited",
                package = caller.package,
                scheme = scheme
            );
            return Err(Refused::RateLimited);
        }
        info!(
            "uri_handoff",
            package = caller.package,
            scheme = scheme,
            host = host(&uri),
            handler = handler.name
        );
        self.start(caller, uri, &scheme);
        Ok(handler.name)
    }

    /// Opens `target` on a thread of its own.
    fn start(&self, caller: &Caller, target: String, scheme: &str) {
        let opener = self
            .opener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let package = caller.package.clone();
        let scheme = scheme.to_string();
        let spawned = std::thread::Builder::new()
            .name("uri-handoff".into())
            .spawn(move || {
                if let Err(e) = opener(&target) {
                    warn!(
                        "uri_handoff_failed",
                        package = package,
                        scheme = scheme,
                        error = e
                    );
                }
            });
        if let Err(e) = spawned {
            warn!("uri_handoff_failed", error = e);
        }
    }

    /// The broker's answer to `Call::UriHandoff`.
    pub fn call(&self, caller: &Caller, uri: &str, open: bool) -> Reply {
        match self.handoff(caller, uri, open) {
            Ok(app_name) => Reply::UriHandler { app_name },
            Err(Refused::Invalid(why)) => Reply::error(ErrorCode::Invalid, why),
            Err(Refused::NoHandler) => {
                Reply::error(ErrorCode::NotFound, "Windows has no handler for the scheme")
            }
            Err(Refused::RateLimited) => {
                Reply::error(ErrorCode::Denied, "too many URIs opened in a short time")
            }
            Err(Refused::NotAdded) => Reply::error(ErrorCode::Denied, "no account was added"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handler(prog_id: &str, exe: &str, app_id: &str) -> ProtocolHandler {
        ProtocolHandler {
            prog_id: prog_id.into(),
            executable: exe.into(),
            app_id: app_id.into(),
            name: "App".into(),
        }
    }

    fn handoff(opened: Arc<Mutex<Vec<String>>>) -> UriHandoff {
        UriHandoff::new(
            Box::new(|s| match s {
                "https" | "whatsapp" => Some(handler(
                    "ChromeHTML",
                    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                    "Chrome",
                )),
                "mailto" => Some(handler("AppXabc", "", "Microsoft.Outlook!App")),
                "tel" => Some(handler(
                    "Undecided",
                    r"C:\Windows\system32\OpenWith.exe",
                    "",
                )),
                "ms-settings" => Some(handler("AppXset", "", "windows.settings!App")),
                "evil" => Some(handler("Evil", r"C:\Windows\System32\cmd.exe", "")),
                _ => None,
            }),
            Arc::new(move |u| {
                opened.lock().unwrap().push(u.to_string());
                Ok(())
            }),
        )
    }

    fn app() -> Caller {
        Caller {
            uid: 10_042,
            package: "com.example.mail".into(),
            pid: 0,
        }
    }

    #[test]
    fn an_event_opens_as_a_file() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let event = "android.event:start=20261224&end=20261225&title=x";
        // No calendar: no folder for the files, or no program for them.
        let h = handoff(opened.clone());
        assert_eq!(h.handoff(&app(), event, true), Err(Refused::NoHandler));
        let dir = std::env::temp_dir().join(format!("andruna-event-uri-{}", std::process::id()));
        let h = handoff(opened.clone()).with_events(dir.clone());
        assert_eq!(h.handoff(&app(), event, false), Err(Refused::NoHandler));
        let sink = opened.clone();
        let h = UriHandoff::new(
            Box::new(|s| (s == ".ics").then(|| handler("Cal", "", "Calendar!App"))),
            Arc::new(move |u| {
                sink.lock().unwrap().push(u.to_string());
                Ok(())
            }),
        )
        .with_events(dir.clone());
        assert!(h.handoff(&app(), "android.event:", false).is_ok());
        assert_eq!(
            h.handoff(&app(), "android.event:", true),
            Err(Refused::Invalid("not an event"))
        );
        assert!(!dir.exists(), "nothing written yet");
        assert!(h.handoff(&app(), event, true).is_ok());
        let end = Instant::now() + Duration::from_secs(10);
        while opened.lock().unwrap().is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        let file = opened.lock().unwrap().remove(0);
        assert!(file.ends_with(".ics") && file.starts_with(&dir.display().to_string()));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("SUMMARY:x\r\n"), "{text}");
        for _ in 1..RATE_COUNT {
            assert!(h.handoff(&app(), event, true).is_ok());
        }
        assert_eq!(h.handoff(&app(), event, true), Err(Refused::RateLimited));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn schemes() {
        assert_eq!(scheme("HTTPS://a").as_deref(), Some("https"));
        assert_eq!(
            scheme("com.example.app:/cb").as_deref(),
            Some("com.example.app")
        );
        assert_eq!(scheme("c:\\windows"), Some("c".into()));
        assert_eq!(scheme("/a/b"), None);
        assert_eq!(scheme("1abc:x"), None);
        assert_eq!(scheme("a b:x"), None);
    }

    #[test]
    fn denied_schemes() {
        for s in [
            "file",
            "ms-msdt",
            "ms-officecmd",
            "ms-appinstaller",
            "search-ms",
            "javascript",
            "vbscript",
            "c",
            "content",
            "windowsdefender",
        ] {
            assert!(denied(s), "{s}");
        }
        for s in [
            "http", "https", "mailto", "tel", "sms", "geo", "whatsapp", "tg", "zoommtg",
        ] {
            assert!(!denied(s), "{s}");
        }
    }

    #[test]
    fn normalizes() {
        assert_eq!(
            normalize("https://a.org/x?q=a b\"c<d>").unwrap(),
            "https://a.org/x?q=a%20b%22c%3Cd%3E"
        );
        assert_eq!(
            normalize("mailto:a@b.org?subject=\u{5e9}").unwrap(),
            "mailto:a@b.org?subject=%D7%A9"
        );
        assert_eq!(normalize("https://a/%41").unwrap(), "https://a/%41");
        assert!(normalize("https://a/\n").is_err());
        assert!(normalize(&format!("https://a/{}", "\u{5d0}".repeat(MAX_URI / 4))).is_err());
    }

    #[test]
    fn hosts() {
        assert_eq!(host("https://user:pw@Example.org:8443/a?b"), "Example.org");
        assert_eq!(host("https://[::1]:80/"), "[::1]");
        assert_eq!(host("mailto:a@b.org"), "");
        assert_eq!(host("https://github.com"), "github.com");
    }

    #[test]
    fn handlers() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let h = handoff(opened.clone());
        let c = app();
        assert_eq!(h.handoff(&c, "https://a.org/", false), Ok("App".into()));
        assert_eq!(h.handoff(&c, "mailto:a@b.org", false), Ok("App".into()));
        // "Pick an app", a script host, no handler, a denied scheme.
        assert_eq!(h.handoff(&c, "tel:+972", false), Err(Refused::NoHandler));
        assert_eq!(h.handoff(&c, "evil:x", false), Err(Refused::NoHandler));
        assert_eq!(h.handoff(&c, "geo:1,2", false), Err(Refused::NoHandler));
        assert!(matches!(
            h.handoff(&c, "file:///c:/x", true),
            Err(Refused::Invalid(_))
        ));
        assert!(matches!(
            h.handoff(&c, "ms-msdt:/id", true),
            Err(Refused::Invalid(_))
        ));
        assert!(matches!(
            h.handoff(&c, r"C:\Windows\a.exe", true),
            Err(Refused::Invalid(_))
        ));
        // Queries open nothing.
        std::thread::sleep(Duration::from_millis(50));
        assert!(opened.lock().unwrap().is_empty());
    }

    /// Settings intents open Windows' page for the same settings; names
    /// without one resolve to nothing, and an app's own `ms-settings:` URI
    /// is refused as before.
    #[test]
    fn settings_pages() {
        let h = handoff(Arc::default());
        let uri = |u: &str| h.check(u).map(|(u, _)| u);
        for (name, page) in [
            ("SETTINGS", "ms-settings:"),
            ("BLUETOOTH_SETTINGS", "ms-settings:bluetooth"),
            ("WIFI_SETTINGS", "ms-settings:network-wifi"),
            ("LOCATION_SOURCE_SETTINGS", "ms-settings:privacy-location"),
            ("panel.action.VOLUME", "ms-settings:sound"),
            ("TTS_SETTINGS", "ms-settings:speech"),
        ] {
            assert_eq!(uri(&format!("android.settings:{name}")), Ok(page.into()));
        }
        for name in [
            "",
            "bluetooth",
            "action.MANAGE_OVERLAY_PERMISSION",
            "USAGE_ACCESS_SETTINGS",
            "BLUETOOTH_SETTINGS?x",
        ] {
            let r = uri(&format!("android.settings:{name}"));
            assert_eq!(r, Err(Refused::NoHandler), "{name}");
        }
        assert!(matches!(
            uri("ms-settings:bluetooth"),
            Err(Refused::Invalid(_))
        ));
        // Windows without the Settings app.
        let none = UriHandoff::new(Box::new(|_| None), Arc::new(|_| Ok(())));
        assert_eq!(
            none.check("android.settings:SETTINGS").unwrap_err(),
            Refused::NoHandler
        );
    }

    /// Pages Android always has and Windows does not: a text for access
    /// Andruna does not give, the Google sign-in for a new account.
    #[test]
    fn settings_of_andruna() {
        let h = handoff(Arc::default());
        let c = app();
        let usage = "android.settings:USAGE_ACCESS_SETTINGS";
        let add = "android.settings:ADD_ACCOUNT_SETTINGS";
        assert_eq!(h.handoff(&c, usage, false), Err(Refused::NoHandler));
        let told = Arc::new(Mutex::new(Vec::new()));
        let t = told.clone();
        let microg = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let m = microg.clone();
        h.set_screens(Screens {
            can_add_account: Box::new(move || m.load(std::sync::atomic::Ordering::Relaxed)),
            add_account: Box::new(|p| p == "com.example.mail"),
            notice: Box::new(move |p, key| t.lock().unwrap().push(format!("{p} {key}"))),
        });
        assert_eq!(h.handoff(&c, usage, false), Ok("Andruna".into()));
        assert!(told.lock().unwrap().is_empty());
        assert_eq!(h.handoff(&c, usage, true), Ok("Andruna".into()));
        assert_eq!(
            *told.lock().unwrap(),
            ["com.example.mail settings_usage_access"]
        );
        // No microG: as a device without the page.
        assert_eq!(h.handoff(&c, add, true), Err(Refused::NoHandler));
        microg.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(h.handoff(&c, add, false), Ok("Andruna".into()));
        assert_eq!(h.handoff(&c, add, true), Ok("Andruna".into()));
        let other = Caller {
            uid: 10_043,
            package: "org.example.b".into(),
            pid: 0,
        };
        assert_eq!(h.handoff(&other, add, true), Err(Refused::NotAdded));
        // Windows' pages as before, and nothing for unknown names.
        assert!(
            h.handoff(&c, "android.settings:WIFI_SETTINGS", false)
                .is_ok()
        );
        assert_eq!(
            h.handoff(&c, "android.settings:NO_SUCH", false),
            Err(Refused::NoHandler)
        );
    }

    #[test]
    fn every_settings_text_exists() {
        use crate::l10n::{Lang, text};
        for name in [
            "MANAGE_UNKNOWN_APP_SOURCES",
            "REQUEST_IGNORE_BATTERY_OPTIMIZATIONS",
            "USAGE_ACCESS_SETTINGS",
            "ACTION_NOTIFICATION_LISTENER_SETTINGS",
            "REQUEST_SCHEDULE_EXACT_ALARM",
        ] {
            let key = settings_notice(name).unwrap();
            assert_ne!(text(Lang::En, key, &[]), key);
            assert_ne!(text(Lang::He, key, &[]), key);
        }
    }

    #[test]
    fn opens_and_rate_limits() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let h = handoff(opened.clone());
        let c = app();
        for i in 0..RATE_COUNT {
            assert!(h.handoff(&c, &format!("https://a.org/{i} x"), true).is_ok());
        }
        assert_eq!(
            h.handoff(&c, "https://a.org/again", true),
            Err(Refused::RateLimited)
        );
        // Another package has its own count.
        let other = Caller {
            uid: 10_043,
            package: "org.example.b".into(),
            pid: 0,
        };
        assert!(h.handoff(&other, "whatsapp://send?text=hi", true).is_ok());
        let end = Instant::now() + Duration::from_secs(5);
        while opened.lock().unwrap().len() < RATE_COUNT + 1 {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut o = opened.lock().unwrap().clone();
        o.sort();
        assert_eq!(o[0], "https://a.org/0%20x");
        assert!(o.contains(&"whatsapp://send?text=hi".to_string()));
    }

    #[test]
    fn admits_again_after_the_window() {
        let h = handoff(Arc::new(Mutex::new(Vec::new())));
        let t = Instant::now();
        for _ in 0..RATE_COUNT {
            assert!(h.admit("p", t));
        }
        assert!(!h.admit("p", t + Duration::from_secs(1)));
        assert!(h.admit("p", t + RATE_WINDOW));
    }
}
