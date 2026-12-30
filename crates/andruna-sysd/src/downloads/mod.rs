//! Downloads apps ask `DownloadManager` for (ADR 0220): sysd's part of
//! Android's DownloadProvider.
//!
//! The system server's `downloads` provider keeps the rows (what the app
//! asked, the status the app queries) and hands each download to sysd
//! ([`Downloads::start`]). sysd fetches it with WinHTTP on a thread of its
//! own, outside the app, so it goes on when the app ends, writes the file,
//! shows the progress and completion notification as Android's
//! DownloadNotifier does, and tells the system server what became of it
//! ([`DownloadEvent`]).
//!
//! - The destination is the app's shared storage (`setDestinationInExternal
//!   PublicDir`, `setDestinationInExternalFilesDir`, `setDestinationUri`:
//!   a path relative to its `/sdcard`), or the provider's own cache (the
//!   default destination), a directory per package under sysd's root
//!   that no app opens. A name that is taken gets `-1`, `-2`, ... before its
//!   extension, as Android's `Helpers.generateSaveFile`.
//! - Redirects are followed by hand, at most [`MAX_REDIRECTS`], as
//!   Android's DownloadThread (301, 302, 303, 307, 308).
//! - Every end that is not a success is one of Android's statuses: the
//!   HTTP status for 400 to 599, [`status::UNHANDLED_REDIRECT`],
//!   [`status::UNHANDLED_HTTP_CODE`], [`status::HTTP_DATA_ERROR`] (the
//!   connection failed or ended early), [`status::CANNOT_RESUME`],
//!   [`status::TOO_MANY_REDIRECTS`], [`status::INSUFFICIENT_SPACE`],
//!   [`status::FILE_ERROR`]. A failed download's file is deleted, as
//!   Android does.
//! - A start is one attempt. A lost connection, a 500 or a 503 ends it
//!   with [`status::WAITING_TO_RETRY`] and the partial file is kept; the
//!   system server starts the next attempt, which goes on with `Range` and
//!   `If-Match` ([`resume`], [`DownloadPart`]). The bytes told are on disk
//!   before they are told.
//! - A download stops at its next read when it is removed (its partial
//!   file is deleted), paused (the file is kept and the end is told) or
//!   when the system server that asked is gone (the file is kept).
//! - A download into the shared storage waits while the app's data is being
//!   saved or restored, and one that runs keeps that from beginning
//!   ([`HoldData`], ADR 0263).

mod http;
mod removals;
mod resume;

use std::collections::HashMap;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::broker::{
    Caller, DownloadArea, DownloadEvent, DownloadPart, DownloadRequest, ErrorCode, Reply,
};
use andruna_ipc::{Notification, Progress};

use andruna_lx::inet::local;

use crate::backup::{Held, HoldData};
use crate::documents::shared::Place;
use crate::documents::{self, DocError};
use crate::l10n::{Lang, text};
use crate::notifications::{Change, Posted};

use crate::{info, warn};
use removals::{Removal, Removals};

/// `Downloads.Impl.STATUS_*`.
pub mod status {
    pub const PENDING: u16 = 190;
    pub const RUNNING: u16 = 192;
    pub const WAITING_TO_RETRY: u16 = 194;
    pub const WAITING_FOR_NETWORK: u16 = 195;
    /// Waiting for an unmetered network.
    pub const QUEUED_FOR_WIFI: u16 = 196;
    pub const SUCCESS: u16 = 200;
    pub const CANNOT_RESUME: u16 = 489;
    pub const FILE_ERROR: u16 = 492;
    pub const UNHANDLED_REDIRECT: u16 = 493;
    pub const UNHANDLED_HTTP_CODE: u16 = 494;
    pub const HTTP_DATA_ERROR: u16 = 495;
    pub const TOO_MANY_REDIRECTS: u16 = 497;
    /// Android's 198: the query says `STATUS_FAILED` with
    /// `ERROR_INSUFFICIENT_SPACE`, but Android does not count it as
    /// completed (no completion broadcast or notification).
    pub const INSUFFICIENT_SPACE: u16 = 198;

    /// Whether an attempt ended and another one is to come.
    pub fn is_waiting(s: u16) -> bool {
        matches!(s, WAITING_TO_RETRY | WAITING_FOR_NETWORK | QUEUED_FOR_WIFI)
    }

    /// Whether the download ended, with no further attempt.
    pub fn is_final(s: u16) -> bool {
        s == INSUFFICIENT_SPACE || is_completed(s)
    }

    /// `Downloads.Impl.isStatusCompleted`: a success or an error, for which
    /// Android sends `ACTION_DOWNLOAD_COMPLETE` and shows the outcome.
    pub fn is_completed(s: u16) -> bool {
        (200..300).contains(&s) || (400..600).contains(&s)
    }
}

/// `DownloadManager.Request.VISIBILITY_*`.
pub mod visibility {
    pub const VISIBLE: u8 = 0;
    pub const VISIBLE_NOTIFY_COMPLETED: u8 = 1;
    pub const HIDDEN: u8 = 2;
    pub const VISIBLE_NOTIFY_ONLY_COMPLETION: u8 = 3;
}

/// Android's DownloadThread follows this many redirects.
pub const MAX_REDIRECTS: usize = 5;
/// Downloads that run at once; more wait, pending.
pub const MAX_RUNNING: usize = 4;
/// Downloads one app may have running or waiting.
pub const MAX_PER_APP: usize = 32;
/// How often progress is told and shown.
pub const PROGRESS_EVERY: Duration = Duration::from_millis(1000);
/// The tag of download notifications, among the app's own.
pub const NOTIFICATION_TAG: &str = "andruna.download";
/// The longest URL taken.
const MAX_URL: usize = 8 * 1024;
/// The most headers a request may carry.
const MAX_HEADERS: usize = 64;

pub use crate::documents::shared::SharedStorage;
/// Where events go: the system server's broker channel.
pub type Sink = Arc<dyn Fn(DownloadEvent) + Send + Sync>;
/// Shows and removes notifications (the system server's presenter).
pub type Notify = Box<dyn Fn(Change) + Send + Sync>;

/// A parsed `http` or `https` URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// The path and query, from its `/`.
    pub path: String,
}

impl std::fmt::Display for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scheme = if self.secure { "https" } else { "http" };
        write!(f, "{scheme}://{}", self.host)?;
        if self.port != if self.secure { 443 } else { 80 } {
            write!(f, ":{}", self.port)?;
        }
        f.write_str(&self.path)
    }
}

impl Url {
    /// Parses an absolute `http` or `https` URL; the user info and the
    /// fragment are left out.
    pub fn parse(s: &str) -> Option<Self> {
        if s.len() > MAX_URL || s.chars().any(|c| c.is_control() || c == ' ') {
            return None;
        }
        let (scheme, rest) = s.split_once("://")?;
        let secure = match scheme.to_ascii_lowercase().as_str() {
            "http" => false,
            "https" => true,
            _ => return None,
        };
        let rest = rest.split('#').next().unwrap_or("");
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(end);
        let authority = authority.rsplit('@').next().unwrap_or("");
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (h, after) = v6.split_once(']')?;
            (format!("[{h}]"), after.strip_prefix(':'))
        } else {
            match authority.split_once(':') {
                Some((h, p)) => (h.to_string(), Some(p)),
                None => (authority.to_string(), None),
            }
        };
        if host.is_empty() || host.len() > 253 {
            return None;
        }
        let port = match port {
            Some("") | None => {
                if secure {
                    443
                } else {
                    80
                }
            }
            Some(p) => p.parse().ok().filter(|p| *p != 0)?,
        };
        let path = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        Some(Self {
            secure,
            host,
            port,
            path,
        })
    }

    /// `location` (a redirect's) resolved against this URL.
    pub fn join(&self, location: &str) -> Option<Self> {
        let l = location.trim();
        if l.contains("://") {
            return Self::parse(l);
        }
        let scheme = if self.secure { "https" } else { "http" };
        let authority = if (self.secure && self.port == 443) || (!self.secure && self.port == 80) {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        };
        if let Some(rest) = l.strip_prefix("//") {
            return Self::parse(&format!("{scheme}://{rest}"));
        }
        if l.starts_with('/') {
            return Self::parse(&format!("{scheme}://{authority}{l}"));
        }
        let base = self.path.split('?').next().unwrap_or("/");
        let dir = &base[..base.rfind('/').map_or(1, |i| i + 1)];
        let mut out: Vec<&str> = Vec::new();
        let joined = format!("{dir}{l}");
        let (p, query) = match joined.split_once('?') {
            Some((p, q)) => (p.to_string(), Some(q.to_string())),
            None => (joined.clone(), None),
        };
        let segments: Vec<&str> = p.split('/').collect();
        for (i, seg) in segments.iter().enumerate() {
            match *seg {
                "." => {}
                ".." => {
                    out.pop();
                }
                s if i == 0 && s.is_empty() => {}
                s => out.push(s),
            }
        }
        let trailing = matches!(segments.last(), Some(&".") | Some(&".."));
        let mut path = format!("/{}", out.join("/"));
        if trailing && !path.ends_with('/') {
            path.push('/');
        }
        if let Some(q) = query {
            path = format!("{path}?{q}");
        }
        Self::parse(&format!("{scheme}://{authority}{path}"))
    }

    /// The last segment of the path, percent-decoded; `None` for a
    /// directory.
    fn last_segment(&self) -> Option<String> {
        let p = self.path.split('?').next().unwrap_or("");
        last_segment(p)
    }
}

fn last_segment(path: &str) -> Option<String> {
    if path.ends_with('/') {
        return None;
    }
    let seg = path.rsplit('/').next()?;
    let s = percent_decode(seg);
    (!s.is_empty()).then_some(s)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The `filename` of a `Content-Disposition` header, as Android's
/// `Helpers.parseContentDisposition` reads it.
pub fn disposition_name(header: &str) -> Option<String> {
    for part in header.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("filename") {
            let v = v.trim().trim_matches('"');
            let name = v.rsplit(['/', '\\']).next().unwrap_or("");
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// A media type without its parameters, in lower case (Android's
/// `Intent.normalizeMimeType`).
pub fn normalize_mime(t: &str) -> String {
    t.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// The extension for a media type, as Android's
/// `Helpers.chooseExtensionFromMimeType`: a known type's, `.html` or
/// `.txt` for other text, `.bin` otherwise.
pub fn extension_for(mime: &str) -> &'static str {
    match mime {
        "application/vnd.android.package-archive" => ".apk",
        "application/zip" => ".zip",
        "application/pdf" => ".pdf",
        "application/json" => ".json",
        "application/octet-stream" => ".bin",
        "image/jpeg" => ".jpg",
        "image/png" => ".png",
        "image/gif" => ".gif",
        "image/webp" => ".webp",
        "audio/mpeg" => ".mp3",
        "audio/ogg" => ".ogg",
        "video/mp4" => ".mp4",
        "video/webm" => ".webm",
        "text/html" => ".html",
        "text/plain" => ".txt",
        t if t.starts_with("text/") => ".txt",
        _ => ".bin",
    }
}

/// A file name Windows and Android both take: characters FAT does not
/// take become `_` (Android's `FileUtils.buildValidFatFilename`), no
/// leading dots, at most 200 bytes.
pub fn valid_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if c < ' '
                || matches!(
                    c,
                    '"' | '*' | '/' | ':' | '<' | '>' | '?' | '\\' | '|' | '\u{7f}'
                )
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    while s.starts_with('.') {
        s.remove(0);
    }
    while s.ends_with('.') || s.ends_with(' ') {
        s.pop();
    }
    while s.len() > 200 {
        s.pop();
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    if s.is_empty() || reserved {
        format!("downloadfile{s}")
    } else {
        s
    }
}

/// The name of a download in the provider's cache, chosen as Android's
/// `Helpers.chooseFilename` does: the response's `Content-Disposition`,
/// its `Content-Location`, the URL's last segment, or `downloadfile`;
/// with the media type's extension when it has none.
pub fn cache_name(
    url: &Url,
    disposition: Option<&str>,
    location: Option<&str>,
    mime: &str,
) -> String {
    let name = disposition
        .and_then(disposition_name)
        .or_else(|| location.and_then(|l| last_segment(l.split('?').next().unwrap_or(l))))
        .or_else(|| url.last_segment())
        .unwrap_or_else(|| "downloadfile".to_string());
    let mut name = valid_name(&name);
    if !name.contains('.') {
        name.push_str(extension_for(mime));
    }
    name
}

/// `path` with `-n` before its extension (`a.apk`, `a-1.apk`).
pub fn numbered(path: &str, n: u32) -> String {
    if n == 0 {
        return path.to_string();
    }
    let (dir, name) = match path.rfind('/') {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    };
    match name.rfind('.').filter(|i| *i > 0) {
        Some(i) => format!("{dir}{}-{n}{}", &name[..i], &name[i..]),
        None => format!("{dir}{name}-{n}"),
    }
}

/// Whether `path` (relative to `package`'s shared storage) may be a
/// download's destination: not another app's own directories, as
/// Android's `checkFileUriDestination`.
pub fn shared_path_ok(package: &str, path: &str) -> bool {
    let Ok(names) = documents::shared::names(path) else {
        return false;
    };
    match names.as_slice() {
        [android, kind, pkg, ..]
            if android.eq_ignore_ascii_case("Android")
                && ["data", "media", "obb", "sandbox"]
                    .iter()
                    .any(|k| kind.eq_ignore_ascii_case(k)) =>
        {
            *pkg == package && names.len() > 3
        }
        _ => true,
    }
}

/// The status of an HTTP answer that is neither a success nor a
/// redirect, as Android's `StopRequestException.throwUnhandledHttpError`.
pub fn status_of_http(code: u32) -> u16 {
    match code {
        400..=599 => code as u16,
        300..=399 => status::UNHANDLED_REDIRECT,
        _ => status::UNHANDLED_HTTP_CODE,
    }
}

/// Whether Android's DownloadThread follows `code`.
fn is_redirect(code: u32) -> bool {
    matches!(code, 301 | 302 | 303 | 307 | 308)
}

/// What a [`Job`] was told to do, beside a pause (the status it ends with).
mod stop {
    /// Nothing: it runs.
    pub const NONE: u16 = 0;
    /// The system server that asked is gone: the next one goes on.
    pub const HALT: u16 = 1;
    /// The download was removed.
    pub const REMOVE: u16 = 2;
}

/// One attempt at a download.
struct Job {
    caller: Caller,
    request: DownloadRequest,
    /// One of [`stop`], or the status of a pause.
    stop: AtomicU16,
    /// The file being written. Whoever takes it deletes it, so a file of
    /// the same name that comes later is left alone.
    file: Mutex<Option<Place>>,
    /// The attempt this one takes over from, which may still write.
    after: Option<Arc<Job>>,
    /// Its end was told: another attempt may be asked for. Set with
    /// `file` held, so a removal comes before the end is told, and is not
    /// told, or after, and deletes the file here.
    ended: AtomicBool,
    /// Set with the state's lock held, once nothing of it runs.
    finished: AtomicBool,
}

impl Job {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst) != stop::NONE
    }

    /// Whether it is still at work for the system server.
    fn live(&self) -> bool {
        !self.stopped() && !self.ended.load(Ordering::SeqCst)
    }

    /// Whether nobody waits for this attempt's outcome any more.
    fn dropped(&self) -> bool {
        matches!(self.stop.load(Ordering::SeqCst), stop::HALT | stop::REMOVE)
    }

    /// A removal stays one, and a halt is not turned into a pause.
    fn tell_stop(&self, s: u16) {
        let _ = self
            .stop
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |now| {
                let over = match s {
                    stop::REMOVE => true,
                    stop::HALT => now != stop::REMOVE,
                    _ => now == stop::NONE,
                };
                over.then_some(s)
            });
    }
}

/// Why an attempt ended without the whole file.
enum Ended {
    /// With one of Android's error statuses.
    Failed(u16),
    /// It was told to stop.
    Stopped,
}

#[derive(Default)]
struct State {
    jobs: HashMap<(String, u64), Arc<Job>>,
    running: usize,
}

/// The downloads of one sysd.
pub struct Downloads {
    shared: SharedStorage,
    cache: PathBuf,
    notify: Notify,
    local_network: LocalNetwork,
    way: DownloadWay,
    hold_data: HoldData,
    sink: Mutex<Option<Sink>>,
    state: Mutex<State>,
    slots: Condvar,
    /// The files attempts write now, with the download's id. Held while a
    /// file is made, opened or deleted, after a job's `file`.
    names: Mutex<HashMap<Name, u64>>,
    /// Files to delete once the app's data is free.
    removals: Removals,
}

/// Whether a package may use the local network, after asking the user when
/// that is due.
pub type LocalNetwork = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// Whether `url` names a device of the local network now: then the user is
/// asked. Only for the question; what is connected to is checked again
/// ([`Via::checked`]), so a name that does not resolve, or does so
/// otherwise a moment later, reaches no device.
///
/// A name that only the app's proxy looks up is not looked up here for it.
fn is_local_host(url: &Url, via: &Via) -> bool {
    let host = url.host.trim_start_matches('[').trim_end_matches(']');
    if matches!(via, Via::Way(w) if w.names_there()) {
        return host
            .parse()
            .is_ok_and(|ip| local::is_local(&SocketAddr::new(ip, url.port)));
    }
    crate::app_proxy::addresses(host, url.port).is_ok_and(|l| l.iter().any(local::is_local))
}

/// The longest time between two looks whether an app's data is free.
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// How a download leaves the PC (ADR 0250).
pub enum Via {
    /// Through Windows' proxy, when it has one.
    Windows,
    Direct,
    /// As the app's own connections do.
    Way(crate::app_proxy::Way),
}

/// The way of a package's downloads now, or the Linux errno of the refusal.
pub type DownloadWay = Box<dyn Fn(&str) -> Result<Via, i32> + Send + Sync>;

impl Via {
    /// The way of an app that may not use the local network, or was not
    /// asked: sysd looks a name up once and connects only to an address it
    /// checked, or to the proxy. `None` for one that needs no check.
    fn checked(&self, local_network: bool) -> Option<crate::app_proxy::Way> {
        use crate::app_proxy::{Upstream, Way};
        let direct = |windows_proxy| Way {
            upstream: Upstream::Direct { windows_proxy },
            route: crate::app_network::Route::Auto,
            local_network: false,
            this_pc: true,
            open: Default::default(),
        };
        match self {
            // It looks at the address itself.
            Self::Way(w) => Some(w.clone()),
            _ if local_network => None,
            // Whatever Windows' settings are: whether a proxy is used is
            // decided for this address, by the one that connects.
            Self::Windows => Some(direct(true)),
            Self::Direct => Some(direct(false)),
        }
    }
}

/// A file's package, area and path, as Windows compares names.
type Name = (String, u8, String);

fn name_of(package: &str, area: DownloadArea, path: &str) -> Name {
    (package.to_string(), area.to_u8(), path.to_lowercase())
}

impl Place {
    /// The path as the system server names it.
    fn full(&self) -> String {
        format!("{}{}", self.prefix, self.path)
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn doc_reply(e: DocError) -> Reply {
    let code = match &e {
        DocError::Denied => ErrorCode::Denied,
        DocError::NotFound => ErrorCode::NotFound,
        DocError::Invalid(_) => ErrorCode::Invalid,
        DocError::NoDialogHost => ErrorCode::NoDialogHost,
        DocError::Io(_) => ErrorCode::Io,
        DocError::Unsupported(_) => ErrorCode::Unsupported,
        DocError::Again => ErrorCode::Again,
    };
    Reply::error(code, e.to_string())
}

/// How far a download is, as [`DownloadEvent`] tells it.
struct End {
    status: u16,
    bytes: u64,
    total: i64,
    path: String,
    mime: String,
    url: String,
    etag: String,
    failed: u32,
    retry_after: u32,
}

impl End {
    fn from(part: &DownloadPart) -> Self {
        Self {
            status: status::RUNNING,
            bytes: part.bytes,
            total: part.total,
            path: part.path.clone(),
            mime: String::new(),
            url: String::new(),
            etag: part.etag.clone(),
            failed: part.failed,
            retry_after: 0,
        }
    }
}

impl Downloads {
    /// Downloads into the packages' shared storage (`shared`) and the
    /// provider's cache below `cache`; `notify` shows the notifications;
    /// `local_network` says what may come from there; `hold_data` is asked
    /// before anything of a package's shared storage is touched.
    pub fn new(
        shared: SharedStorage,
        cache: PathBuf,
        notify: Notify,
        local_network: LocalNetwork,
        way: DownloadWay,
        hold_data: HoldData,
    ) -> Arc<Self> {
        let removals = Removals::new(cache.with_file_name("download-removals.txt"));
        let me = Arc::new(Self {
            shared,
            cache,
            notify,
            local_network,
            way,
            hold_data,
            sink: Mutex::new(None),
            state: Mutex::new(State::default()),
            slots: Condvar::new(),
            names: Mutex::new(HashMap::new()),
            removals,
        });
        me.wait_for_removals();
        me
    }

    /// Where events go from now on (the broker channel being served).
    pub fn set_sink(&self, sink: Option<Sink>) {
        *lock(&self.sink) = sink;
    }

    fn place(&self, package: &str, area: DownloadArea, path: &str) -> Result<Place, DocError> {
        match area {
            DownloadArea::Shared => (self.shared)(package, path),
            DownloadArea::Cache => Ok(Place::new(self.cache.join(package), path)),
        }
    }

    fn path_ok(package: &str, area: DownloadArea, path: &str) -> bool {
        match area {
            DownloadArea::Shared => shared_path_ok(package, path),
            DownloadArea::Cache => !path.contains('/') && documents::shared::names(path).is_ok(),
        }
    }

    /// Queues an attempt at the caller's download: [`Reply::Done`], also
    /// when it runs already (the system server may ask again when it did
    /// not hear the answer), or an error for a request it does not take.
    pub fn start(self: &Arc<Self>, caller: &Caller, request: DownloadRequest) -> Reply {
        if Url::parse(&request.url).is_none() {
            return Reply::error(ErrorCode::Invalid, "not an http or https URL");
        }
        if request.headers.len() > MAX_HEADERS
            || request.headers.iter().any(|h| {
                h.contains(['\r', '\n'])
                    || h.split_once(':').is_none_or(|(n, _)| {
                        n.trim().is_empty() || n.contains(|c: char| c.is_whitespace())
                    })
            })
        {
            return Reply::error(ErrorCode::Invalid, "a request header is malformed");
        }
        let ok = match request.area {
            DownloadArea::Shared => Self::path_ok(&caller.package, request.area, &request.path),
            DownloadArea::Cache => request.path.is_empty(),
        } && (request.part.path.is_empty()
            || Self::path_ok(&caller.package, request.area, &request.part.path));
        if !ok {
            return Reply::error(
                ErrorCode::Invalid,
                format!("`{}` is not a download destination", request.path),
            );
        }
        let key = (caller.package.clone(), request.id);
        let job = {
            let mut st = lock(&self.state);
            let after = st.jobs.get(&key).cloned();
            if after.as_ref().is_some_and(|j| j.live()) {
                return Reply::Done;
            }
            let others = st
                .jobs
                .iter()
                .filter(|(k, j)| k.0 == caller.package && **k != key && j.live());
            if others.count() >= MAX_PER_APP {
                return Reply::error(ErrorCode::Denied, "too many downloads");
            }
            let job = Arc::new(Job {
                caller: caller.clone(),
                request,
                stop: AtomicU16::new(stop::NONE),
                file: Mutex::new(None),
                after,
                ended: AtomicBool::new(false),
                finished: AtomicBool::new(false),
            });
            st.jobs.insert(key.clone(), job.clone());
            job
        };
        let me = self.clone();
        let mine = job.clone();
        let spawned = std::thread::Builder::new()
            .name("download".into())
            .spawn(move || me.run(mine));
        match spawned {
            Ok(_) => Reply::Done,
            Err(e) => {
                let mut st = lock(&self.state);
                match &job.after {
                    // Still what a later attempt has to wait for.
                    Some(j) if !j.finished.load(Ordering::SeqCst) => {
                        st.jobs.insert(key, j.clone());
                    }
                    _ => {
                        st.jobs.remove(&key);
                    }
                }
                Reply::error(ErrorCode::Io, format!("cannot start: {e}"))
            }
        }
    }

    /// Stops the caller's download `id`. With `pause` 0 it is removed: its
    /// partial file goes with it and nothing more is told. Otherwise the
    /// file is kept and the attempt ends with the status `pause`.
    pub fn cancel(&self, caller: &Caller, id: u64, pause: u16) -> Reply {
        let how = match pause {
            0 => stop::REMOVE,
            status::WAITING_FOR_NETWORK | status::QUEUED_FOR_WIFI => pause,
            _ => return Reply::error(ErrorCode::Invalid, "not a status of a pause"),
        };
        let job = lock(&self.state)
            .jobs
            .get(&(caller.package.clone(), id))
            .cloned();
        if let Some(job) = job {
            job.tell_stop(how);
            self.slots.notify_all();
            if how == stop::REMOVE {
                self.delete_file(&job, lock(&job.file).take());
            }
        }
        if how == stop::REMOVE {
            self.unshow(&caller.package, id);
        }
        Reply::Done
    }

    /// Stops every download: the system server that asked is gone, and the
    /// next one goes on with what did not end.
    pub fn reset(&self) {
        let jobs: Vec<Arc<Job>> = lock(&self.state).jobs.values().cloned().collect();
        for j in jobs {
            j.tell_stop(stop::HALT);
            self.unshow(&j.caller.package, j.request.id);
        }
        self.slots.notify_all();
    }

    fn unshow(&self, package: &str, id: u64) {
        (self.notify)(Change::Removed {
            package: package.to_string(),
            id: notification_id(id),
            tag: NOTIFICATION_TAG.into(),
        });
    }

    /// Opens a downloaded file of the caller.
    pub fn open(
        &self,
        caller: &Caller,
        area: DownloadArea,
        path: &str,
        mode: &str,
    ) -> Result<(File, u64), Reply> {
        if !Self::path_ok(&caller.package, area, path) {
            return Err(Reply::error(ErrorCode::Invalid, "not a download's file"));
        }
        self.place(&caller.package, area, path)
            .and_then(|p| p.open(mode))
            .map_err(doc_reply)
    }

    /// Deletes `file` of `job`.
    fn delete_file(&self, job: &Job, file: Option<Place>) {
        let Some(p) = file else { return };
        let mut names = lock(&self.names);
        if let Err(e) = p.delete() {
            warn!(
                "download_cleanup_failed",
                id = job.request.id,
                error = e.for_log()
            );
        }
        names.remove(&name_of(&job.caller.package, job.request.area, &p.full()));
    }

    /// Deletes a downloaded file of the caller, but not one that a
    /// download writes: a download that took the name since.
    /// While the app's data is being saved or restored it is noted, and done
    /// after that.
    pub fn delete(self: &Arc<Self>, caller: &Caller, area: DownloadArea, path: &str) -> Reply {
        if !Self::path_ok(&caller.package, area, path) {
            return Reply::error(ErrorCode::Invalid, "not a download's file");
        }
        let _data = match area {
            DownloadArea::Cache => None,
            DownloadArea::Shared => match (self.hold_data)(&caller.package) {
                Ok(held) => {
                    self.do_removals(&caller.package);
                    Some(held)
                }
                Err(n) => {
                    let noted = self.removals.add(Removal {
                        made_before: n.since,
                        package: caller.package.clone(),
                        path: path.to_string(),
                    });
                    if !noted {
                        return Reply::error(ErrorCode::Io, n.why);
                    }
                    self.wait_for_removals();
                    return Reply::Done;
                }
            },
        };
        let names = lock(&self.names);
        if names.contains_key(&name_of(&caller.package, area, path)) {
            return Reply::Done;
        }
        match self
            .place(&caller.package, area, path)
            .and_then(|p| p.delete())
        {
            Ok(()) => Reply::Done,
            Err(e) => doc_reply(e),
        }
    }

    /// Deletes the files of `package` that were noted. The caller holds the
    /// app's data; before anything new is made in it, so that no new file
    /// has a noted name.
    fn do_removals(&self, package: &str) {
        let mut list = self.removals.list();
        let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut list.files)
            .into_iter()
            .partition(|r| r.package == package);
        list.files = rest;
        if due.is_empty() {
            return;
        }
        let names = lock(&self.names);
        for r in due {
            if names.contains_key(&name_of(&r.package, DownloadArea::Shared, &r.path)) {
                continue;
            }
            let its = |f: &File, _: &Path| match f.metadata()?.created()? < r.made_before {
                true => Ok(()),
                false => Err(DocError::NotFound),
            };
            let deleted = self
                .place(&r.package, DownloadArea::Shared, &r.path)
                .and_then(|p| documents::shared::delete_checked(&p.root, &p.path, &its));
            match deleted {
                Ok(()) => info!("download_removed_late", package = r.package),
                Err(DocError::NotFound) => {}
                Err(e) => warn!(
                    "download_cleanup_failed",
                    package = r.package,
                    error = e.for_log()
                ),
            }
        }
        drop(names);
        self.removals.keep(&list);
    }

    /// Has a thread do what was noted as soon as the apps' data is free;
    /// one is enough.
    fn wait_for_removals(self: &Arc<Self>) {
        {
            let mut list = self.removals.list();
            if list.files.is_empty() || list.waited_for {
                return;
            }
            list.waited_for = true;
        }
        let me = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("download-removals".into())
            .spawn(move || {
                let mut pause = Duration::from_millis(500);
                while let Some(me) = me.upgrade() {
                    let mut packages: Vec<String> = {
                        let mut list = me.removals.list();
                        if list.files.is_empty() {
                            list.waited_for = false;
                            return;
                        }
                        list.files.iter().map(|r| r.package.clone()).collect()
                    };
                    packages.sort();
                    packages.dedup();
                    for p in packages {
                        if let Ok(_data) = (me.hold_data)(&p) {
                            me.do_removals(&p);
                        }
                    }
                    if me.removals.list().files.is_empty() {
                        continue;
                    }
                    drop(me);
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(LOOK_EVERY);
                }
            });
        if let Err(e) = spawned {
            // The next download or removal of the app does them, or sysd's
            // next start.
            warn!("download_removals_wait", error = e);
            self.removals.list().waited_for = false;
        }
    }

    fn tell(&self, job: &Job, end: &End) {
        // The sink first: a job of an earlier system server was told to
        // stop before the next one's sink was set, so it never tells that.
        let sink = lock(&self.sink).clone();
        if let Some(s) = sink
            && !job.dropped()
        {
            s(DownloadEvent {
                id: job.request.id,
                package: job.caller.package.clone(),
                status: end.status,
                bytes: end.bytes,
                total: end.total,
                path: end.path.clone(),
                mime_type: end.mime.clone(),
                url: end.url.clone(),
                etag: end.etag.clone(),
                failed: end.failed,
                retry_after: end.retry_after,
            });
        }
    }

    /// Shows the notification of `job` as Android's DownloadNotifier: the
    /// progress while it runs and that it waits for an unmetered network
    /// (visibility 0 and 1), the outcome when it ended (1 and 3), nothing
    /// for 2 or while it waits otherwise.
    fn show(&self, job: &Job, end: &End) {
        if job.dropped() {
            return;
        }
        let v = job.request.visibility;
        let waits = status::is_waiting(end.status);
        let done = status::is_final(end.status);
        let shown = if done {
            status::is_completed(end.status)
                && matches!(
                    v,
                    visibility::VISIBLE_NOTIFY_COMPLETED
                        | visibility::VISIBLE_NOTIFY_ONLY_COMPLETION
                )
        } else {
            (!waits || end.status == status::QUEUED_FOR_WIFI)
                && matches!(
                    v,
                    visibility::VISIBLE | visibility::VISIBLE_NOTIFY_COMPLETED
                )
        };
        if !shown {
            if done || waits {
                self.unshow(&job.caller.package, job.request.id);
            }
            return;
        }
        let package = job.caller.package.clone();
        let id = notification_id(job.request.id);
        let lang = Lang::current();
        let title = if !job.request.title.is_empty() {
            job.request.title.clone()
        } else if !end.path.is_empty() {
            end.path.rsplit('/').next().unwrap_or("").to_string()
        } else {
            text(lang, "download_untitled", &[])
        };
        let (body, progress, importance) = if done {
            let key = if end.status == status::SUCCESS {
                "download_complete"
            } else {
                "download_failed"
            };
            (text(lang, key, &[]), None, 3)
        } else if waits {
            (text(lang, "download_waiting", &[]), None, 2)
        } else if end.total > 0 {
            let per_mille = (end.bytes.min(end.total as u64) * 1000 / end.total as u64) as u16;
            let percent = (per_mille / 10).to_string();
            (
                text(lang, "download_percent", &[("percent", percent.as_str())]),
                Some(Progress::PerMille(per_mille)),
                2,
            )
        } else {
            (text(lang, "download_running", &[]), Some(Progress::Busy), 2)
        };
        (self.notify)(Change::Posted(Box::new(Posted {
            notification: Notification {
                package,
                id,
                tag: NOTIFICATION_TAG.into(),
                channel: if done {
                    "andruna.downloads.complete".into()
                } else {
                    "andruna.downloads.active".into()
                },
                title,
                text: body,
                importance,
                activity: String::new(),
                icon_png: Vec::new(),
                sub_text: String::new(),
                picture: Vec::new(),
                progress,
                alert_once: !done,
                actions: Vec::new(),
            },
            small: None,
            large: None,
            color: 0,
        })));
    }

    fn run(self: Arc<Self>, job: Arc<Job>) {
        let key = (job.caller.package.clone(), job.request.id);
        let data = self.wait_for_data(&job);
        {
            let mut st = lock(&self.state);
            let wait = |st| {
                self.slots
                    .wait_timeout(st, Duration::from_secs(1))
                    .map(|(g, _)| g)
                    .unwrap_or_else(|e| e.into_inner().0)
            };
            // The attempt before may still be in a read, and writes the
            // same file: also one that is stopped waits, for the next.
            while job
                .after
                .as_ref()
                .is_some_and(|j| !j.finished.load(Ordering::SeqCst))
            {
                st = wait(st);
            }
            while st.running >= MAX_RUNNING && !job.stopped() {
                st = wait(st);
            }
            st.running += 1;
        }
        let end = self.transfer(&job);
        let dropped = {
            let _file = lock(&job.file);
            let dropped = job.dropped();
            if !dropped {
                info!(
                    "download_ended",
                    package = job.caller.package,
                    id = job.request.id,
                    status = end.status,
                    bytes = end.bytes,
                    failed = end.failed
                );
                job.ended.store(true, Ordering::SeqCst);
                self.show(&job, &end);
                self.tell(&job, &end);
            }
            dropped
        };
        if let Some(p) = &*lock(&job.file) {
            lock(&self.names).remove(&name_of(&job.caller.package, job.request.area, &p.full()));
        }
        if dropped {
            // One shown while it was being stopped.
            self.unshow(&job.caller.package, job.request.id);
            info!(
                "download_stopped",
                package = job.caller.package,
                id = job.request.id
            );
        }
        // The file is closed.
        drop(data);
        {
            let mut st = lock(&self.state);
            st.running -= 1;
            job.finished.store(true, Ordering::SeqCst);
            if st.jobs.get(&key).is_some_and(|j| Arc::ptr_eq(j, &job)) {
                st.jobs.remove(&key);
            }
        }
        self.slots.notify_all();
    }

    /// Waits until the app's data is not being saved or restored, and keeps
    /// that from beginning until the answer is dropped. `None` for a file
    /// that is not in the app's data, and for a job that was stopped.
    fn wait_for_data(&self, job: &Job) -> Option<Held> {
        if job.request.area != DownloadArea::Shared {
            return None;
        }
        let mut pause = Duration::ZERO;
        while !job.stopped() {
            match (self.hold_data)(&job.caller.package) {
                Ok(held) => {
                    self.do_removals(&job.caller.package);
                    return Some(held);
                }
                Err(n) if pause.is_zero() => info!(
                    "download_waits_for_data",
                    package = job.caller.package,
                    id = job.request.id,
                    why = n.why
                ),
                Err(_) => {}
            }
            pause = (pause + Duration::from_secs(1)).min(LOOK_EVERY);
            let st = lock(&self.state);
            // A stop is heard at once.
            if !job.stopped() {
                drop(self.slots.wait_timeout(st, pause));
            }
        }
        None
    }

    /// One attempt at the job's URL. Its file is kept when the download
    /// succeeded or another attempt is to come, else deleted.
    fn transfer(&self, job: &Job) -> End {
        let mut end = End::from(&job.request.part);
        if !job.stopped() {
            self.tell(job, &end);
            self.show(job, &end);
        }
        let mut progress = false;
        match self.fetch(job, &mut end, &mut progress) {
            Ok(()) => end.status = status::SUCCESS,
            Err(Ended::Failed(s)) => {
                (end.status, end.failed) =
                    resume::after_failure(s, end.failed, progress, !end.etag.is_empty());
            }
            Err(Ended::Stopped) => end.status = job.stop.load(Ordering::SeqCst),
        }
        if !job.dropped() && status::is_final(end.status) && end.status != status::SUCCESS {
            let mut file = lock(&job.file);
            // An attempt that got no answer has not opened its file.
            let name = name_of(&job.caller.package, job.request.area, &end.path);
            if file.is_none()
                && !end.path.is_empty()
                && !job.dropped()
                && !lock(&self.names).contains_key(&name)
            {
                *file = self
                    .place(&job.caller.package, job.request.area, &end.path)
                    .ok();
            }
            self.delete_file(job, file.take());
            end.path.clear();
        }
        end
    }

    /// Opens the partial file earlier attempts left, with its size; `None`
    /// when it is not there or cannot be it.
    fn open_part(&self, job: &Job) -> Result<Option<(File, u64)>, Ended> {
        let part = &job.request.part;
        if part.path.is_empty() {
            return Ok(None);
        }
        let mut slot = lock(&job.file);
        if job.stopped() {
            return Err(Ended::Stopped);
        }
        let mut names = lock(&self.names);
        let name = name_of(&job.caller.package, job.request.area, &part.path);
        if names.contains_key(&name) {
            // The file was deleted and another download took the name.
            return Ok(None);
        }
        let opened = self
            .place(&job.caller.package, job.request.area, &part.path)
            .and_then(|p| p.open("rw").map(|f| (p, f)));
        match opened {
            // Shorter than what was on disk: another file of that name.
            Ok((_, (_, len))) if len > 0 && len < part.bytes => Ok(None),
            Ok((p, f)) => {
                names.insert(name, job.request.id);
                *slot = Some(p);
                Ok(Some(f))
            }
            Err(DocError::NotFound | DocError::Invalid(_)) => Ok(None),
            Err(e) => {
                warn!(
                    "download_file_failed",
                    id = job.request.id,
                    error = e.for_log()
                );
                Err(Ended::Failed(status::FILE_ERROR))
            }
        }
    }

    /// Makes the file of a new download: `wanted`, or a numbered name when
    /// that is taken.
    fn new_file(&self, job: &Job, wanted: &str, end: &mut End) -> Result<File, Ended> {
        let failed = Err(Ended::Failed(status::FILE_ERROR));
        let mut slot = lock(&job.file);
        if job.stopped() {
            return Err(Ended::Stopped);
        }
        let mut place = match self.place(&job.caller.package, job.request.area, wanted) {
            Ok(p) => p,
            Err(e) => {
                warn!(
                    "download_place_failed",
                    id = job.request.id,
                    error = e.for_log()
                );
                return failed;
            }
        };
        if std::fs::create_dir_all(&place.root).is_err() {
            return failed;
        }
        // Never a file that is there, also one that comes this moment.
        let name = place.path.clone();
        let mut names = lock(&self.names);
        for n in 0..1000 {
            place.path = numbered(&name, n);
            let claim = name_of(&job.caller.package, job.request.area, &place.full());
            if names.contains_key(&claim) {
                continue;
            }
            match place.create() {
                Ok(f) => {
                    names.insert(claim, job.request.id);
                    end.path = place.full();
                    *slot = Some(place);
                    return Ok(f);
                }
                Err(DocError::Io(e)) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                // A folder of that name.
                Err(_) if place.root.join(&place.path).is_dir() => {}
                Err(e) => {
                    warn!(
                        "download_file_failed",
                        id = job.request.id,
                        error = e.for_log()
                    );
                    return failed;
                }
            }
        }
        failed
    }

    /// Sends the request and follows redirects: the first answer that is
    /// not one.
    fn ask(
        &self,
        job: &Job,
        end: &mut End,
        resume: Option<(u64, &str)>,
    ) -> Result<(Url, http::Response), Ended> {
        let Some(mut url) = Url::parse(&job.request.url) else {
            return Err(Ended::Failed(status::UNHANDLED_HTTP_CODE));
        };
        let mut redirects = 0;
        let mut for_good = true;
        loop {
            if job.stopped() {
                return Err(Ended::Stopped);
            }
            // As a connection Android drops: the app may not reach the
            // local network (ADR 0247), also where a redirect leads there.
            let refused = |why: &str| {
                warn!("download_refused", id = job.request.id, reason = why);
                Err(Ended::Failed(status::HTTP_DATA_ERROR))
            };
            let via = match (self.way)(&job.caller.package) {
                Ok(v) => v,
                Err(e) => {
                    warn!("download_no_way", id = job.request.id, errno = e);
                    return Err(Ended::Failed(status::HTTP_DATA_ERROR));
                }
            };
            let local = is_local_host(&url, &via);
            if local && !(self.local_network)(&job.caller.package) {
                return refused("the local network");
            }
            let get = |proxy| http::get(&url, &job.request.headers, resume, proxy);
            let sent = match (via.checked(local), &via) {
                (Some(w), _) => crate::app_proxy::bridge(w)
                    .map_err(|e| e.to_string())
                    .and_then(|b| get(http::Proxy::At(b.at))),
                (None, Via::Direct) => get(http::Proxy::None),
                (None, _) => get(http::Proxy::Windows),
            };
            let r = match sent {
                Ok(r) => r,
                Err(e) => {
                    warn!("download_failed", id = job.request.id, error = e);
                    return Err(Ended::Failed(status::HTTP_DATA_ERROR));
                }
            };
            // WinHTTP connects to this PC itself; everywhere else sysd did.
            if !local && !r.remote().is_some_and(|a| local::is_own(a.ip())) {
                return refused("a connection past the check");
            }
            if !is_redirect(r.status) {
                return Ok((url, r));
            }
            redirects += 1;
            if redirects > MAX_REDIRECTS {
                return Err(Ended::Failed(status::TOO_MANY_REDIRECTS));
            }
            url = r
                .location()
                .and_then(|l| url.join(&l))
                .ok_or(Ended::Failed(status::UNHANDLED_REDIRECT))?;
            // Later attempts go where the download moved to, as Android's.
            for_good &= matches!(r.status, 301 | 308);
            if for_good {
                end.url = url.to_string();
            }
        }
    }

    fn fetch(&self, job: &Job, end: &mut End, progress: &mut bool) -> Result<(), Ended> {
        let part = &job.request.part;
        let failed = |s| Err(Ended::Failed(s));
        if job.stopped() {
            return Err(Ended::Stopped);
        }
        let mut old = self.open_part(job)?;
        if old.is_none() {
            // Not this download's any more.
            end.path.clear();
        }
        let whole = part.bytes > 0 && u64::try_from(part.total) == Ok(part.bytes);
        let resuming = part.bytes > 0
            && old.as_ref().is_some_and(|(_, len)| *len >= part.bytes)
            && (whole
                || (!part.etag.is_empty() && (part.total < 0 || part.bytes < part.total as u64)));
        if resuming && let Some((f, _)) = &mut old {
            // What came after the last bytes told may not be on disk.
            f.set_len(part.bytes)
                .and_then(|()| f.seek(SeekFrom::Start(part.bytes)))
                .map_err(|e| Ended::Failed(write_status(&e)))?;
            if whole {
                // Only its end was not told.
                return f.sync_all().map_err(|e| Ended::Failed(write_status(&e)));
            }
        } else {
            // Nothing to go on from, or no way to check it: from the
            // beginning.
            end.bytes = 0;
            end.total = -1;
            end.etag.clear();
        }
        let (url, response) = self.ask(
            job,
            end,
            resuming.then_some((part.bytes, part.etag.as_str())),
        )?;
        match response.status {
            200 if !resuming => {}
            206 if resuming => {}
            // The whole file, a part nobody asked for, another version, no
            // such part: as Android's DownloadThread.
            200 | 206 | 412 | 416 => return failed(status::CANNOT_RESUME),
            503 => {
                end.retry_after = resume::retry_after(response.retry_after().as_deref());
                return failed(503);
            }
            s => return failed(status_of_http(s)),
        }
        let encoding = response.transfer_encoding();
        let mut file = if resuming {
            let Some(total) = resume::continues(
                response.content_range().as_deref(),
                response.etag().as_deref(),
                part.bytes,
                part.total,
                &part.etag,
            ) else {
                warn!("download_part_does_not_fit", id = job.request.id);
                return failed(status::CANNOT_RESUME);
            };
            end.total = total.min(i64::MAX as u64) as i64;
            self.check_space(job, &end.path, total - part.bytes)?;
            match old {
                Some((f, _)) => f,
                None => return failed(status::FILE_ERROR),
            }
        } else {
            end.total = match (&encoding, response.content_length()) {
                (None, Some(l)) => l.min(i64::MAX as u64) as i64,
                _ => -1,
            };
            end.etag = resume::strong_etag(response.etag().as_deref()).unwrap_or_default();
            end.mime = if job.request.mime_type.is_empty() {
                response
                    .content_type()
                    .map(|t| normalize_mime(&t))
                    .unwrap_or_default()
            } else {
                job.request.mime_type.clone()
            };
            if !resume::finish_known(
                end.total,
                encoding.as_deref(),
                response.connection().as_deref(),
            ) {
                return failed(status::CANNOT_RESUME);
            }
            let wanted = match job.request.area {
                DownloadArea::Shared => job.request.path.clone(),
                DownloadArea::Cache => cache_name(
                    &url,
                    response.content_disposition().as_deref(),
                    response.content_location().as_deref(),
                    &end.mime,
                ),
            };
            // What the old file holds is free before the new bytes come.
            let held = old.as_ref().map_or(0, |(_, len)| *len);
            let need = u64::try_from(end.total).unwrap_or(0);
            self.check_space(job, &wanted, need.saturating_sub(held))?;
            match old {
                Some((f, _)) => {
                    f.set_len(0).map_err(|e| Ended::Failed(write_status(&e)))?;
                    f
                }
                None => self.new_file(job, &wanted, end)?,
            }
        };
        self.tell(job, end);
        self.show(job, end);
        let mut on_disk = end.bytes;
        let r = self.receive(job, &response, &mut file, end, progress, &mut on_disk);
        match (r, file.sync_all()) {
            (Ok(()), Err(e)) => {
                end.bytes = on_disk;
                return failed(write_status(&e));
            }
            (Err(e), Err(_)) => {
                end.bytes = on_disk;
                return Err(e);
            }
            (r, Ok(())) => r?,
        }
        end.total = end.bytes.min(i64::MAX as u64) as i64;
        Ok(())
    }

    /// Writes the response's body to `file` and checks that the file has
    /// the size announced. `on_disk` is what of it was synced.
    fn receive(
        &self,
        job: &Job,
        response: &http::Response,
        file: &mut File,
        end: &mut End,
        progress: &mut bool,
        on_disk: &mut u64,
    ) -> Result<(), Ended> {
        let failed = |s| Err(Ended::Failed(s));
        let size = u64::try_from(end.total).ok();
        let mut buf = vec![0u8; 64 * 1024];
        let mut last = Instant::now();
        loop {
            if job.stopped() {
                return Err(Ended::Stopped);
            }
            let n = match response.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    warn!("download_read_failed", id = job.request.id, error = e);
                    return failed(status::HTTP_DATA_ERROR);
                }
            };
            if size.is_some_and(|s| end.bytes + n as u64 > s) {
                return failed(status::CANNOT_RESUME);
            }
            if let Err(e) = file.write_all(&buf[..n]) {
                return failed(write_status(&e));
            }
            *progress = true;
            end.bytes += n as u64;
            if last.elapsed() >= PROGRESS_EVERY {
                // The next attempt may go on from what is told now.
                if let Err(e) = file.sync_data() {
                    return failed(write_status(&e));
                }
                *on_disk = end.bytes;
                last = Instant::now();
                self.tell(job, end);
                self.show(job, end);
            }
        }
        if size.is_some_and(|s| end.bytes != s) {
            return failed(status::HTTP_DATA_ERROR);
        }
        Ok(())
    }

    /// Fails with [`status::INSUFFICIENT_SPACE`] when `need` bytes do not
    /// fit where `path` is.
    fn check_space(&self, job: &Job, path: &str, need: u64) -> Result<(), Ended> {
        let Ok(p) = self.place(&job.caller.package, job.request.area, path) else {
            return Ok(());
        };
        if std::fs::create_dir_all(&p.root).is_err() {
            return Err(Ended::Failed(status::FILE_ERROR));
        }
        let at = p.root.join(&p.path);
        let dir = at.parent().unwrap_or(&p.root);
        match disk::free(nearest_dir(dir, &p.root)) {
            Some(free) if need > free => Err(Ended::Failed(status::INSUFFICIENT_SPACE)),
            _ => Ok(()),
        }
    }
}

/// The status of a failed write: no space, or a file error.
fn write_status(e: &std::io::Error) -> u16 {
    // ERROR_HANDLE_DISK_FULL, ERROR_DISK_FULL.
    if matches!(e.raw_os_error(), Some(39) | Some(112))
        || e.kind() == std::io::ErrorKind::StorageFull
    {
        status::INSUFFICIENT_SPACE
    } else {
        status::FILE_ERROR
    }
}

/// The deepest existing directory of `dir`, not above `root`.
fn nearest_dir<'a>(dir: &'a Path, root: &'a Path) -> &'a Path {
    let mut d = dir;
    while !d.is_dir() && d != root {
        match d.parent() {
            Some(p) => d = p,
            None => break,
        }
    }
    d
}

/// The notification id of download `id` (Android's are the row ids).
pub fn notification_id(id: u64) -> i32 {
    (id & 0x7fff_ffff) as i32
}

mod disk {
    use std::path::Path;

    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::HSTRING;

    /// The bytes free for this user on the volume of `dir`.
    pub fn free(dir: &Path) -> Option<u64> {
        let d = HSTRING::from(dir.as_os_str());
        let mut free = 0u64;
        // SAFETY: the path string outlives the call; `free` is a u64 the
        // call writes.
        unsafe { GetDiskFreeSpaceExW(&d, Some(&mut free), None, None) }.ok()?;
        Some(free)
    }
}

#[cfg(test)]
mod tests;
