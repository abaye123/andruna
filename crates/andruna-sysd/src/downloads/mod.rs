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
//!   connection failed or ended early), [`status::TOO_MANY_REDIRECTS`],
//!   [`status::INSUFFICIENT_SPACE`], [`status::FILE_ERROR`]. A failed
//!   download's file is deleted, as Android does.
//! - A cancelled download ([`Downloads::cancel`], the app's `remove`)
//!   stops at its next read and its partial file is deleted.

mod http;

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::broker::{Caller, DownloadArea, DownloadEvent, DownloadRequest, ErrorCode, Reply};
use andruna_ipc::{Notification, Progress};

use crate::documents::shared::Place;
use crate::documents::{self, DocError};
use crate::l10n::{Lang, text};
use crate::notifications::{Change, Posted};
use crate::{info, warn};

/// `Downloads.Impl.STATUS_*`.
pub mod status {
    pub const PENDING: u16 = 190;
    pub const RUNNING: u16 = 192;
    pub const SUCCESS: u16 = 200;
    pub const CANCELED: u16 = 490;
    pub const FILE_ERROR: u16 = 492;
    pub const UNHANDLED_REDIRECT: u16 = 493;
    pub const UNHANDLED_HTTP_CODE: u16 = 494;
    pub const HTTP_DATA_ERROR: u16 = 495;
    pub const TOO_MANY_REDIRECTS: u16 = 497;
    /// Android's 198: the query says `STATUS_FAILED` with
    /// `ERROR_INSUFFICIENT_SPACE`, but Android does not count it as
    /// completed (no completion broadcast or notification).
    pub const INSUFFICIENT_SPACE: u16 = 198;

    /// Whether the download ended (its thread is done).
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

/// One download being run.
struct Job {
    caller: Caller,
    request: DownloadRequest,
    cancel: AtomicBool,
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
    sink: Mutex<Option<Sink>>,
    state: Mutex<State>,
    slots: Condvar,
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
    };
    Reply::error(code, e.to_string())
}

/// How a run ended.
struct End {
    status: u16,
    bytes: u64,
    total: i64,
    path: String,
    mime: String,
}

impl Downloads {
    /// Downloads into the packages' shared storage (`shared`) and the
    /// provider's cache below `cache`; `notify` shows the notifications.
    pub fn new(shared: SharedStorage, cache: PathBuf, notify: Notify) -> Arc<Self> {
        Arc::new(Self {
            shared,
            cache,
            notify,
            sink: Mutex::new(None),
            state: Mutex::new(State::default()),
            slots: Condvar::new(),
        })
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

    /// Queues the caller's download: [`Reply::Done`], or an error for a
    /// request it does not take.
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
        };
        if !ok {
            return Reply::error(
                ErrorCode::Invalid,
                format!("`{}` is not a download destination", request.path),
            );
        }
        let job = Arc::new(Job {
            caller: caller.clone(),
            request,
            cancel: AtomicBool::new(false),
        });
        {
            let mut st = lock(&self.state);
            let key = (caller.package.clone(), job.request.id);
            // One that is being cancelled (the system server that asked
            // ended) gives way to the new one.
            if st
                .jobs
                .get(&key)
                .is_some_and(|j| !j.cancel.load(Ordering::SeqCst))
            {
                return Reply::error(ErrorCode::Invalid, "the download runs already");
            }
            if st.jobs.keys().filter(|(p, _)| *p == caller.package).count() >= MAX_PER_APP {
                return Reply::error(ErrorCode::Denied, "too many downloads");
            }
            st.jobs.insert(key, job.clone());
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("download".into())
            .spawn(move || me.run(job));
        match spawned {
            Ok(_) => Reply::Done,
            Err(e) => Reply::error(ErrorCode::Io, format!("cannot start: {e}")),
        }
    }

    /// Stops the caller's download `id`; its partial file goes with it.
    pub fn cancel(&self, caller: &Caller, id: u64) -> Reply {
        if let Some(job) = lock(&self.state).jobs.get(&(caller.package.clone(), id)) {
            job.cancel.store(true, Ordering::SeqCst);
            self.slots.notify_all();
        }
        (self.notify)(Change::Removed {
            package: caller.package.clone(),
            id: notification_id(id),
            tag: NOTIFICATION_TAG.into(),
        });
        Reply::Done
    }

    /// Stops every download: the system server that asked is gone, and the
    /// next one starts again what did not end.
    pub fn reset(&self) {
        let jobs: Vec<Arc<Job>> = lock(&self.state).jobs.values().cloned().collect();
        for j in jobs {
            j.cancel.store(true, Ordering::SeqCst);
            (self.notify)(Change::Removed {
                package: j.caller.package.clone(),
                id: notification_id(j.request.id),
                tag: NOTIFICATION_TAG.into(),
            });
        }
        self.slots.notify_all();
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

    /// Deletes a downloaded file of the caller.
    pub fn delete(&self, caller: &Caller, area: DownloadArea, path: &str) -> Reply {
        if !Self::path_ok(&caller.package, area, path) {
            return Reply::error(ErrorCode::Invalid, "not a download's file");
        }
        match self
            .place(&caller.package, area, path)
            .and_then(|p| p.delete())
        {
            Ok(()) => Reply::Done,
            Err(e) => doc_reply(e),
        }
    }

    fn tell(&self, job: &Job, end: &End) {
        let sink = lock(&self.sink).clone();
        if let Some(s) = sink {
            s(DownloadEvent {
                id: job.request.id,
                package: job.caller.package.clone(),
                status: end.status,
                bytes: end.bytes,
                total: end.total,
                path: end.path.clone(),
                mime_type: end.mime.clone(),
            });
        }
    }

    /// Shows the notification of `job` as Android's DownloadNotifier: the
    /// progress while it runs (visibility 0 and 1), the outcome when it
    /// ended (1 and 3), nothing for 2.
    fn show(&self, job: &Job, end: &End) {
        let v = job.request.visibility;
        let done = status::is_final(end.status);
        let shown = if done {
            status::is_completed(end.status)
                && matches!(
                    v,
                    visibility::VISIBLE_NOTIFY_COMPLETED
                        | visibility::VISIBLE_NOTIFY_ONLY_COMPLETION
                )
        } else {
            matches!(
                v,
                visibility::VISIBLE | visibility::VISIBLE_NOTIFY_COMPLETED
            )
        };
        let package = job.caller.package.clone();
        let id = notification_id(job.request.id);
        if !shown {
            if done {
                (self.notify)(Change::Removed {
                    package,
                    id,
                    tag: NOTIFICATION_TAG.into(),
                });
            }
            return;
        }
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
        // Wait for a slot.
        {
            let mut st = lock(&self.state);
            while st.running >= MAX_RUNNING && !job.cancel.load(Ordering::SeqCst) {
                st = self
                    .slots
                    .wait_timeout(st, Duration::from_secs(1))
                    .map(|(g, _)| g)
                    .unwrap_or_else(|e| e.into_inner().0);
            }
            st.running += 1;
        }
        let end = if job.cancel.load(Ordering::SeqCst) {
            None
        } else {
            Some(self.transfer(&job))
        };
        {
            let mut st = lock(&self.state);
            st.running -= 1;
            if st.jobs.get(&key).is_some_and(|j| Arc::ptr_eq(j, &job)) {
                st.jobs.remove(&key);
            }
        }
        self.slots.notify_all();
        match end {
            Some(end) if !job.cancel.load(Ordering::SeqCst) => {
                info!(
                    "download_ended",
                    package = job.caller.package,
                    id = job.request.id,
                    status = end.status,
                    bytes = end.bytes
                );
                self.show(&job, &end);
                self.tell(&job, &end);
            }
            _ => info!(
                "download_cancelled",
                package = job.caller.package,
                id = job.request.id
            ),
        }
    }

    /// Fetches the job's URL into its file; deletes the file unless it
    /// succeeded.
    fn transfer(&self, job: &Job) -> End {
        let mut end = End {
            status: status::RUNNING,
            bytes: 0,
            total: -1,
            path: String::new(),
            mime: String::new(),
        };
        self.tell(job, &end);
        self.show(job, &end);
        let mut written: Option<Place> = None;
        let status = self.fetch(job, &mut end, &mut written);
        end.status = status;
        if status != status::SUCCESS {
            if let Some(p) = written.take()
                && let Err(e) = p.delete()
            {
                warn!("download_cleanup_failed", path = p.path, error = e);
            }
            end.path.clear();
        }
        end
    }

    fn fetch(&self, job: &Job, end: &mut End, written: &mut Option<Place>) -> u16 {
        let Some(mut url) = Url::parse(&job.request.url) else {
            return status::UNHANDLED_HTTP_CODE;
        };
        let mut redirects = 0;
        let response = loop {
            if job.cancel.load(Ordering::SeqCst) {
                return status::CANCELED;
            }
            let r = match http::get(&url, &job.request.headers) {
                Ok(r) => r,
                Err(e) => {
                    warn!("download_failed", id = job.request.id, error = e);
                    return status::HTTP_DATA_ERROR;
                }
            };
            if is_redirect(r.status) {
                redirects += 1;
                if redirects > MAX_REDIRECTS {
                    return status::TOO_MANY_REDIRECTS;
                }
                match r.location().and_then(|l| url.join(&l)) {
                    Some(next) => {
                        url = next;
                        continue;
                    }
                    None => return status::UNHANDLED_REDIRECT,
                }
            }
            if r.status != 200 {
                return status_of_http(r.status);
            }
            break r;
        };
        let length = response.content_length();
        end.total = length.map_or(-1, |l| l.min(i64::MAX as u64) as i64);
        end.mime = if job.request.mime_type.is_empty() {
            response
                .content_type()
                .map(|t| normalize_mime(&t))
                .unwrap_or_default()
        } else {
            job.request.mime_type.clone()
        };
        let wanted = match job.request.area {
            DownloadArea::Shared => job.request.path.clone(),
            DownloadArea::Cache => cache_name(
                &url,
                response.content_disposition().as_deref(),
                response.content_location().as_deref(),
                &end.mime,
            ),
        };
        let mut place = match self.place(&job.caller.package, job.request.area, &wanted) {
            Ok(p) => p,
            Err(e) => {
                warn!("download_place_failed", path = wanted, error = e);
                return status::FILE_ERROR;
            }
        };
        let root = place.root.clone();
        let root = root.as_path();
        if std::fs::create_dir_all(root).is_err() {
            return status::FILE_ERROR;
        }
        let dir = root.join(&place.path);
        let dir = dir.parent().unwrap_or(root);
        if let (Some(len), Some(free)) = (length, disk::free(nearest_dir(dir, root)))
            && len > free
        {
            return status::INSUFFICIENT_SPACE;
        }
        // Never a file that is there, also one that comes this moment.
        let name = place.path.clone();
        let mut made = None;
        for n in 0..1000 {
            place.path = numbered(&name, n);
            match place.create() {
                Ok(f) => {
                    made = Some(f);
                    break;
                }
                Err(DocError::Io(e)) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                // A folder of that name.
                Err(_) if root.join(&place.path).is_dir() => {}
                Err(e) => {
                    warn!("download_file_failed", path = place.path, error = e);
                    return status::FILE_ERROR;
                }
            }
        }
        let Some(mut file) = made else {
            return status::FILE_ERROR;
        };
        let path = format!("{}{}", place.prefix, place.path);
        *written = Some(place);
        end.path = path;
        self.tell(job, end);
        self.show(job, end);
        let mut buf = vec![0u8; 64 * 1024];
        let mut last = Instant::now();
        loop {
            if job.cancel.load(Ordering::SeqCst) {
                return status::CANCELED;
            }
            let n = match response.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    warn!("download_read_failed", id = job.request.id, error = e);
                    return status::HTTP_DATA_ERROR;
                }
            };
            if let Err(e) = file.write_all(&buf[..n]) {
                return write_status(&e);
            }
            end.bytes += n as u64;
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                self.tell(job, end);
                self.show(job, end);
            }
        }
        if let Err(e) = file.flush().and_then(|()| file.sync_all()) {
            return write_status(&e);
        }
        if let Some(len) = length
            && end.bytes != len
        {
            return status::HTTP_DATA_ERROR;
        }
        end.total = end.bytes.min(i64::MAX as u64) as i64;
        status::SUCCESS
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
