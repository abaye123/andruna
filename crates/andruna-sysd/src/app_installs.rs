//! Installs and uninstalls that apps ask for (ADR 0211): stores, and apps
//! that update themselves.
//!
//! The system server forwards an app's `PackageInstaller` session, and the
//! APK of an `ACTION_INSTALL_PACKAGE` or `ACTION_VIEW` intent, as broker
//! calls. sysd stages the files itself: [`AppInstalls::write`] creates a
//! file in the session's directory under sysd's root and gives the system
//! server a handle to write it; the app (or the system server, copying the
//! intent's `content://` address as the app) writes through it. A
//! `file://` address of an app below API 24 is copied by
//! [`AppInstalls::copy`], from the app's own data and shared storage only.
//!
//! [`AppInstalls::commit`] installs what one session holds, or the
//! children of a multi-package session together:
//! 1. nobody can write the staged files from here on;
//! 2. it checks that the app requests `REQUEST_INSTALL_PACKAGES` (an app
//!    below API 26 need not, as on Android before 8) and that the
//!    user allows it to install apps (the special app access of ADR 0203,
//!    asked in sysd's dialog when not yet allowed);
//! 3. verifies the staged APKs with andruna-pkg as a manager install does,
//!    with those of the installed version a partial session adds to, and
//!    refuses at once what the install would refuse anyway: a
//!    downgrade, or an update signed by another key;
//! 4. asks the user in the manager's window (dialog type 8, or 16 which
//!    names every app of several), in front of the app;
//! 5. stops the apps being replaced when they run, as Android does, and
//!    installs with the store, all of them or none; the requesting app
//!    becomes the installer of record.
//!
//! Every outcome is one of Android's legacy codes (`INSTALL_SUCCEEDED`,
//! `INSTALL_FAILED_*`), which the system server turns into the status the
//! app receives. The staged files are deleted after a commit and an
//! abandon. Those of other sessions stay when sysd or the system server
//! ends; the next system server says which sessions it kept
//! ([`AppInstalls::sync`]), and the rest goes. A session whose install had
//! begun is not kept: its files are marked before the first change, so
//! that it installs at most once.
//!
//! [`AppInstalls::uninstall`] asks the user (dialog type 9) and then
//! uninstalls as the manager does.
//!
//! [`AppInstalls::failed`] tells the user that an install the app asked
//! for by intent failed (dialog type 10), as Android's "App not installed"
//! does when the app did not ask for the result.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::broker::{Caller, ErrorCode as BrokerError, InstallPart, KeptInstall, Reply};
use andruna_ipc::{
    DialogBody, ErrorCode, InstallDialog, InstallFailedDialog, InstallSetDialog, Response,
    UninstallDialog, choice,
};
use andruna_pkg::permissions::REQUEST_INSTALL_PACKAGES;
use andruna_pkg::progress::InstallObserver;
use andruna_pkg::store::{self, Store};

use crate::dialogs::{Dialogs, RequestError};
use crate::documents::DocError;
use crate::documents::shared::Place;
use crate::{info, warn};

/// Android's legacy install codes (`PackageManager.INSTALL_*`).
pub mod status {
    pub const INSTALL_SUCCEEDED: i32 = 1;
    pub const INVALID_APK: i32 = -2;
    pub const INSUFFICIENT_STORAGE: i32 = -4;
    pub const UPDATE_INCOMPATIBLE: i32 = -7;
    pub const OLDER_SDK: i32 = -12;
    pub const VERSION_DOWNGRADE: i32 = -25;
    pub const PERMISSION_MODEL_DOWNGRADE: i32 = -26;
    pub const MISSING_SPLIT: i32 = -28;
    pub const NO_CERTIFICATES: i32 = -103;
    pub const INTERNAL_ERROR: i32 = -110;
    pub const DUPLICATE_PERMISSION: i32 = -112;
    pub const NO_MATCHING_ABIS: i32 = -113;
    pub const ABORTED: i32 = -115;

    /// `PackageManager.DELETE_SUCCEEDED`.
    pub const DELETE_SUCCEEDED: i32 = 1;
    /// `PackageManager.DELETE_FAILED_INTERNAL_ERROR`.
    pub const DELETE_FAILED_INTERNAL_ERROR: i32 = -1;
    /// `PackageManager.DELETE_FAILED_ABORTED`.
    pub const DELETE_FAILED_ABORTED: i32 = -5;
}

/// Most files in one session.
pub const MAX_FILES: usize = 64;
/// Most bytes of one session's files.
pub const MAX_BYTES: u64 = 4 << 30;
/// Most open sessions of one app.
pub const MAX_SESSIONS: usize = 8;
/// The file an intent's APK is staged as.
const INTENT_FILE: &str = "base.apk";
/// Apps from this API level on may not give `file://` addresses
/// (`FileUriExposedException`).
const NO_FILE_URIS_SDK: u32 = 24;
/// In the directory of a session whose install has begun. No name an app
/// can give.
const BEGUN: &str = ".installing";
/// How long a commit waits for the staged files' last writer to close.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// How long the user has to answer.
pub const DIALOG_TIMEOUT: Duration = crate::permissions::DIALOG_TIMEOUT;

/// What sysd does for an install besides the store: the supervisor in
/// sysd, a test double in tests.
pub trait Host: Send + Sync {
    /// Whether `package` may install apps: it holds the special app access
    /// or the user allows it now (sysd's access dialog).
    fn allows_installs(&self, package: &str) -> bool;
    /// Stops `package` when it runs; an error when it does not end.
    fn stop(&self, package: &str) -> Result<(), String>;
    /// Whether `package` runs.
    fn running(&self, package: &str) -> bool;
    /// `package` was installed or updated: tell the system server.
    fn installed(&self, package: &str);
    /// The kept data of `package` was deleted for an install that is about
    /// to happen: what belongs to it elsewhere goes too.
    fn data_deleted(&self, package: &str);
    /// Uninstalls `package` as the manager does.
    fn uninstall(&self, package: &str) -> Response;
    /// Opens the file at the guest path `path` for reading when it is in
    /// `package`'s own data or shared storage ([`open_own`]).
    fn open_file(&self, package: &str, path: &str) -> Result<(File, u64), DocError>;
}

/// The installs of one sysd.
pub struct AppInstalls {
    dir: PathBuf,
    store: Arc<Store>,
    dialogs: Arc<Dialogs>,
    host: Box<dyn Host>,
    /// Sessions being committed, by package and session.
    committing: Mutex<HashSet<(String, u32)>>,
    /// [`MAX_BYTES`]; less in tests.
    max_bytes: u64,
}

/// Tells the host of deleted data.
struct Observer<'a>(&'a dyn Host);

impl InstallObserver for Observer<'_> {
    fn data_deleted(&self, package: &str) {
        self.0.data_deleted(package);
    }
}

/// The sessions of one commit, until it ends.
struct Committing<'a> {
    installs: &'a AppInstalls,
    keys: Vec<(String, u32)>,
}

impl Drop for Committing<'_> {
    fn drop(&mut self) {
        let mut c = self.installs.committing();
        for k in &self.keys {
            c.remove(k);
        }
    }
}

/// The legacy code for a pipe error of the store.
pub fn legacy_status(code: ErrorCode) -> i32 {
    use status::*;
    match code {
        ErrorCode::InvalidPackage
        | ErrorCode::InvalidSplits
        | ErrorCode::EncryptedBundle
        | ErrorCode::MixedPackages
        | ErrorCode::MixedSigners
        | ErrorCode::MissingBase => INVALID_APK,
        ErrorCode::InvalidSignature => NO_CERTIFICATES,
        ErrorCode::SignerMismatch => UPDATE_INCOMPATIBLE,
        ErrorCode::MissingSplits => MISSING_SPLIT,
        ErrorCode::SdkTooNew => OLDER_SDK,
        ErrorCode::IncompatibleAbi => NO_MATCHING_ABIS,
        ErrorCode::Downgrade | ErrorCode::KeptDataNewer => VERSION_DOWNGRADE,
        ErrorCode::PermissionDowngrade => PERMISSION_MODEL_DOWNGRADE,
        ErrorCode::DuplicatePermission => DUPLICATE_PERMISSION,
        ErrorCode::Cancelled => ABORTED,
        _ => INTERNAL_ERROR,
    }
}

/// Whether `name` may name a staged file: what an app gives
/// `openWrite`, without paths.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn result(status: i32, package: &str, message: impl Into<String>) -> Reply {
    Reply::InstallResult {
        status,
        package: package.to_string(),
        message: message.into(),
        installed: Vec::new(),
    }
}

/// The file `rel` in the folder `dir` of the app's directory `data`.
fn below(data: &Path, dir: &str, rel: &str) -> Result<(File, u64), DocError> {
    // `..` must not lead out of `dir` either.
    if rel.split(['/', '\\']).any(|c| c == "..") {
        return Err(DocError::Denied);
    }
    Place::new(data.into(), &format!("{dir}{rel}")).open("r")
}

/// An app's own file at the guest path `path`, for reading: below `data`,
/// the app's data directory as Windows has it, or where `shared` says that
/// a path in its shared storage is. Any other path is refused, and so is a
/// link that leads out, also one in the place of a folder above the storage
/// or the private files: the app can change everything in `data`.
pub fn open_own(
    data: &Path,
    package: &str,
    path: &str,
    shared: &dyn Fn(&str) -> Result<Place, DocError>,
) -> Result<(File, u64), DocError> {
    const SHARED: [&str; 4] = [
        "/sdcard/",
        "/storage/emulated/0/",
        "/storage/self/primary/",
        "/mnt/sdcard/",
    ];
    if let Some(rel) = SHARED.iter().find_map(|p| path.strip_prefix(p)) {
        return match shared(rel).and_then(|p| p.open("r")) {
            // Where apps wrote by the fixed path.
            Err(DocError::NotFound) => below(data, "storage/emulated/0/", rel),
            r => r,
        };
    }
    for (guest, dir) in [
        ("/data/data/", "user"),
        ("/data/user/0/", "user"),
        ("/data/user_de/0/", "user_de"),
    ] {
        let rel = path
            .strip_prefix(guest)
            .and_then(|r| r.strip_prefix(package))
            .and_then(|r| r.strip_prefix('/'));
        if let Some(rel) = rel {
            return below(data, &format!("data/{dir}/0/{package}/"), rel);
        }
    }
    Err(DocError::Denied)
}

fn refuse(code: BrokerError, message: impl Into<String>) -> Reply {
    Reply::error(code, message)
}

impl AppInstalls {
    /// Installs staged under `dir`. What earlier runs left there stays for
    /// [`AppInstalls::sync`], except the sessions whose install had begun
    /// and those of apps that are gone.
    pub fn new(
        dir: PathBuf,
        store: Arc<Store>,
        dialogs: Arc<Dialogs>,
        host: Box<dyn Host>,
    ) -> Self {
        let me = Self {
            dir,
            store,
            dialogs,
            host,
            committing: Mutex::new(HashSet::new()),
            max_bytes: MAX_BYTES,
        };
        me.sweep(&|package, session| {
            me.store.get(package).is_some()
                && !me.session_dir(package, session).join(BEGUN).exists()
        });
        me
    }

    fn committing(&self) -> std::sync::MutexGuard<'_, HashSet<(String, u32)>> {
        self.committing.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_committing(&self, package: &str, session: u32) -> bool {
        self.committing().contains(&(package.to_string(), session))
    }

    /// Deletes the staged files of every session `keep` does not name.
    fn sweep(&self, keep: &dyn Fn(&str, u32) -> bool) {
        for app in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let package = app.file_name().to_string_lossy().into_owned();
            for s in std::fs::read_dir(app.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                let name = s.file_name().to_string_lossy().into_owned();
                let id = u32::from_str_radix(&name, 16).ok();
                if id.is_some_and(|id| format!("{id:08x}") == name && keep(&package, id)) {
                    continue;
                }
                info!("install_session_dropped", package = package, session = name);
                if let Err(e) = std::fs::remove_dir_all(s.path()) {
                    warn!(
                        "install_session_not_deleted",
                        package = package,
                        session = name,
                        error = e
                    );
                }
            }
            // Only an empty one goes.
            let _ = std::fs::remove_dir(app.path());
        }
    }

    /// `InstallSync`: the system server started and has kept these sessions.
    pub fn sync(&self, kept: &[KeptInstall]) -> Reply {
        let live: Vec<&KeptInstall> = kept
            .iter()
            .filter(|k| {
                let app = &k.owner.package;
                self.store.get(app).is_some_and(|r| r.uid == k.owner.uid)
                    && (!k.files
                        || self.is_committing(app, k.session)
                        || !staged(&self.session_dir(app, k.session)).is_empty())
            })
            .collect();
        self.sweep(&|package, session| {
            self.is_committing(package, session)
                || live
                    .iter()
                    .any(|k| k.owner.package == package && k.session == session)
        });
        info!(
            "install_sessions_kept",
            told = kept.len(),
            kept = live.len()
        );
        Reply::InstallSessions(live.iter().map(|k| k.session).collect())
    }

    fn session_dir(&self, package: &str, session: u32) -> PathBuf {
        self.dir.join(package).join(format!("{session:08x}"))
    }

    /// The directory of the caller's `session`, made when it is new.
    fn staging(&self, caller: &Caller, session: u32) -> Result<PathBuf, Reply> {
        if self.store.get(&caller.package).is_none() {
            return Err(refuse(
                BrokerError::Denied,
                format!("{} is not installed", caller.package),
            ));
        }
        if self.is_committing(&caller.package, session) {
            return Err(refuse(
                BrokerError::Denied,
                "the session is being installed",
            ));
        }
        let dir = self.session_dir(&caller.package, session);
        if !dir.is_dir() {
            let sessions = std::fs::read_dir(self.dir.join(&caller.package))
                .map(|d| d.count())
                .unwrap_or(0);
            if sessions >= MAX_SESSIONS {
                return Err(refuse(
                    BrokerError::Io,
                    format!("{} has too many open install sessions", caller.package),
                ));
            }
        }
        std::fs::create_dir_all(&dir)
            .map_err(|e| refuse(BrokerError::Io, format!("cannot stage: {e}")))?;
        Ok(dir)
    }

    /// Room for a file that grows from `now` to `end` bytes in a session
    /// whose other files have `others`.
    fn room(&self, others: u64, now: u64, end: u64) -> Result<(), String> {
        if others.saturating_add(end) > self.max_bytes {
            return Err(format!(
                "an install session holds at most {} bytes",
                self.max_bytes
            ));
        }
        let more = end.saturating_sub(now);
        match crate::sys::disk_free(&self.dir) {
            Ok(free) if more > free => Err(format!("{more} bytes needed, {free} are free")),
            _ => Ok(()),
        }
    }

    /// `InstallWrite`: the file `name` of the caller's `session`, created
    /// when it is not there, open for writing from `offset`; `length` bytes
    /// will come, 0 when that is not known.
    pub fn write(
        &self,
        caller: &Caller,
        session: u32,
        name: &str,
        offset: u64,
        length: u64,
    ) -> Result<(File, u64), Reply> {
        if !valid_name(name) {
            return Err(refuse(
                BrokerError::Invalid,
                format!("`{name}` is not a file name for a session"),
            ));
        }
        let dir = self.staging(caller, session)?;
        let path = dir.join(file_name(name));
        let files = staged(&dir);
        if !files.contains(&path) && files.len() >= MAX_FILES {
            return Err(refuse(
                BrokerError::Io,
                "too many files in one install session",
            ));
        }
        let now = size(&path);
        let others = files.iter().filter(|f| **f != path).map(|f| size(f)).sum();
        let end = offset
            .checked_add(length)
            .ok_or_else(|| refuse(BrokerError::Invalid, "an offset past any file"))?;
        if offset > 0 && length > 0 && end < now {
            // The handle appends (below); the rest would be lost.
            return Err(refuse(
                BrokerError::Unsupported,
                "writing in the middle of a staged file",
            ));
        }
        let end = if offset > 0 { end } else { end.max(now) };
        self.room(others, now, end)
            .map_err(|e| refuse(BrokerError::Io, e))?;
        let io = |e: std::io::Error| refuse(BrokerError::Io, format!("cannot stage {name}: {e}"));
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(io)?;
        if offset > 0 {
            // The place to write at does not go with a file handle to
            // another process. One that can only append needs none.
            if now != offset {
                f.set_len(offset).map_err(io)?;
            }
            f = OpenOptions::new().append(true).open(&path).map_err(io)?;
        }
        info!(
            "install_file_staged",
            package = caller.package,
            session = format!("{session:08x}"),
            name = name,
            offset = offset
        );
        Ok((f, if offset > 0 { offset } else { now }))
    }

    /// `InstallCopy`: the APK at the guest path `path`, a file of the
    /// caller's own, as the caller's `session`.
    pub fn copy(&self, caller: &Caller, session: u32, path: &str) -> Reply {
        let Some(app) = self.store.get(&caller.package) else {
            return refuse(
                BrokerError::Denied,
                format!("{} is not installed", caller.package),
            );
        };
        if app.target_sdk >= NO_FILE_URIS_SDK {
            return refuse(
                BrokerError::Denied,
                format!(
                    "an app for API {} gives no file:// addresses",
                    app.target_sdk
                ),
            );
        }
        let (from, len) = match self.host.open_file(&caller.package, path) {
            Ok(f) => f,
            Err(e) => {
                let code = match &e {
                    DocError::Denied | DocError::Invalid(_) => BrokerError::Denied,
                    DocError::NotFound => BrokerError::NotFound,
                    _ => BrokerError::Io,
                };
                return refuse(code, format!("cannot open {path}: {e}"));
            }
        };
        let dir = match self.staging(caller, session) {
            Ok(d) => d,
            Err(r) => return r,
        };
        let to = dir.join(INTENT_FILE);
        let copied = self.room(0, 0, len).and_then(|()| {
            let mut out = File::create(&to).map_err(|e| e.to_string())?;
            // The app can write on meanwhile: one byte more is too many.
            let n = std::io::copy(&mut from.take(self.max_bytes + 1), &mut out)
                .map_err(|e| e.to_string())?;
            self.room(0, n, n)
        });
        match copied {
            Ok(()) => Reply::Done,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                refuse(BrokerError::Io, format!("cannot copy {path}: {e}"))
            }
        }
    }

    /// `InstallAbandon`: deletes what the caller staged in `session`.
    pub fn abandon(&self, caller: &Caller, session: u32) -> Reply {
        if self.is_committing(&caller.package, session) {
            // Its install reads the files; the commit deletes them after.
            return Reply::Done;
        }
        if self.delete(caller, session) {
            info!(
                "install_session_abandoned",
                package = caller.package,
                session = format!("{session:08x}")
            );
        }
        Reply::Done
    }

    /// Deletes the caller's `session`; whether there was one.
    fn delete(&self, caller: &Caller, session: u32) -> bool {
        let dir = self.session_dir(&caller.package, session);
        let there = dir.exists();
        if there && let Err(e) = std::fs::remove_dir_all(&dir) {
            warn!(
                "install_session_not_deleted",
                package = caller.package,
                session = format!("{session:08x}"),
                error = e
            );
        }
        // Only an empty one goes.
        let _ = std::fs::remove_dir(self.dir.join(&caller.package));
        there
    }

    /// `InstallCommit` (see the module documentation).
    pub fn commit(
        &self,
        caller: &Caller,
        session: u32,
        intent: bool,
        parts: &[InstallPart],
    ) -> Reply {
        let mut ids: HashSet<u32> = parts.iter().map(|p| p.session).collect();
        if ids.len() != parts.len() || parts.len() > MAX_SESSIONS {
            return result(status::INTERNAL_ERROR, "", "bad sessions in the commit");
        }
        ids.insert(session);
        let keys: Vec<(String, u32)> = ids.iter().map(|id| (caller.package.clone(), *id)).collect();
        {
            let mut c = self.committing();
            if keys.iter().any(|k| c.contains(k)) {
                return result(
                    status::INTERNAL_ERROR,
                    "",
                    "the session is being committed already",
                );
            }
            c.extend(keys.iter().cloned());
        }
        let _committing = Committing {
            installs: self,
            keys,
        };
        let r = self
            .commit_staged(caller, intent, parts)
            .unwrap_or_else(|r| r);
        for id in ids {
            self.delete(caller, id);
        }
        if let Reply::InstallResult {
            status,
            package,
            message,
            installed,
        } = &r
        {
            info!(
                "app_install_ended",
                requester = caller.package,
                session = format!("{session:08x}"),
                intent = intent,
                package = package,
                installed = installed.join(","),
                status = status,
                message = message
            );
        }
        r
    }

    fn commit_staged(
        &self,
        caller: &Caller,
        intent: bool,
        parts: &[InstallPart],
    ) -> Result<Reply, Reply> {
        if parts.is_empty() {
            return Err(result(
                status::INVALID_APK,
                "",
                "the session has no child sessions",
            ));
        }
        let mut held = Vec::new();
        let mut wanted = Vec::new();
        for p in parts {
            let paths = staged(&self.session_dir(&caller.package, p.session));
            if paths.is_empty() && p.remove.is_empty() {
                return Err(result(
                    status::INVALID_APK,
                    "",
                    "no APK was written to the session",
                ));
            }
            // What is checked now is what is installed later.
            held.extend(hold(&paths).map_err(|e| result(status::INTERNAL_ERROR, "", e))?);
            let bytes: u64 = paths.iter().map(|p| size(p)).sum();
            if bytes > self.max_bytes {
                return Err(result(
                    status::INSUFFICIENT_STORAGE,
                    "",
                    format!(
                        "the session holds {bytes} bytes, more than {}",
                        self.max_bytes
                    ),
                ));
            }
            wanted.push(store::InstallPart {
                paths,
                package: Some(p.package.clone()).filter(|p| !p.is_empty()),
                inherit: p.inherit,
                remove: p.remove.clone(),
                delete_data_of: None,
            });
        }
        self.may_install(caller)?;
        let mut apps: Vec<InstallDialog> = Vec::new();
        for w in &mut wanted {
            let d = self.inspect(w)?;
            if apps.iter().any(|a| a.package == d.package) {
                return Err(result(
                    status::INVALID_APK,
                    "",
                    format!("{} is in the session twice", d.package),
                ));
            }
            // Files of another app than the one the user is asked about
            // are never installed.
            w.package = Some(d.package.clone());
            apps.push(d);
        }
        // The one package an outcome is about.
        let about = match &apps[..] {
            [one] => one.package.clone(),
            _ => String::new(),
        };
        // One question cannot say of which of several apps the data goes.
        if let [_, _, ..] = &apps[..]
            && let Some(a) = apps.iter().find(|a| a.newer_data_version_code != 0)
        {
            return Err(result(
                status::VERSION_DOWNGRADE,
                &a.package,
                format!(
                    "version {} is older than the kept data, which is of {}",
                    a.version_code, a.newer_data_version_code
                ),
            ));
        }
        let data_of = apps[0].newer_data_version_code;
        let names: Vec<String> = apps.iter().map(|a| a.package.clone()).collect();
        let body = match <[InstallDialog; 1]>::try_from(apps) {
            Ok([one]) => DialogBody::Install(one),
            Err(apps) => DialogBody::InstallSet(InstallSetDialog { apps }),
        };
        match self.dialogs.request(&caller.package, body, DIALOG_TIMEOUT) {
            Ok(o) if o.choice == choice::INSTALL && data_of == 0 => {}
            Ok(o) if o.choice == choice::INSTALL_DELETING_DATA && data_of != 0 => {
                wanted[0].delete_data_of = Some(data_of);
            }
            Ok(_) => {
                return Err(result(
                    status::ABORTED,
                    &about,
                    "the user cancelled the install",
                ));
            }
            Err(e) => {
                let (code, why) = match e {
                    RequestError::NoHost => {
                        (status::INTERNAL_ERROR, "no manager showed the confirmation")
                    }
                    RequestError::TimedOut => (status::ABORTED, "the user did not answer"),
                    RequestError::Stopped => (status::INTERNAL_ERROR, "sysd is stopping"),
                    RequestError::Withdrawn => (status::ABORTED, "the requesting app ended"),
                };
                return Err(result(code, &about, why));
            }
        }
        info!(
            "app_install_confirmed",
            requester = caller.package,
            package = names.join(","),
            intent = intent
        );
        for p in parts {
            begun(&self.session_dir(&caller.package, p.session)).map_err(|e| {
                result(
                    status::INTERNAL_ERROR,
                    &about,
                    format!("cannot begin the install: {e}"),
                )
            })?;
        }
        // Android stops an app it replaces, also the one that asked.
        for n in &names {
            if self.store.get(n).is_some() && self.host.running(n) {
                self.host
                    .stop(n)
                    .map_err(|e| result(status::INTERNAL_ERROR, &about, e))?;
            }
        }
        // Asked once no start of the app can come: one that came since the
        // stop above, while another app was prepared, is stopped again.
        let running = |p: &str| {
            if self.host.running(p)
                && let Err(e) = self.host.stop(p)
            {
                warn!("app_install_not_stopped", package = p, error = e);
            }
            self.host.running(p)
        };
        let done = crate::pkg::install_parts(
            &self.store,
            &wanted,
            &running,
            &caller.package,
            &Observer(&*self.host),
        );
        drop(held);
        match done {
            Ok(all) => {
                let installed: Vec<String> = all.into_iter().map(|o| o.package).collect();
                for p in &installed {
                    self.host.installed(p);
                }
                Ok(Reply::InstallResult {
                    status: status::INSTALL_SUCCEEDED,
                    package: about,
                    message: String::new(),
                    installed,
                })
            }
            Err(why) => Err(match *why {
                Response::Error { code, message } => result(legacy_status(code), &about, message),
                other => result(
                    status::INTERNAL_ERROR,
                    &about,
                    format!("unexpected answer {other:?}"),
                ),
            }),
        }
    }

    /// Whether the caller may install: an installed app that requests the
    /// permission and that the user allows to install apps.
    fn may_install(&self, caller: &Caller) -> Result<(), Reply> {
        let no = |why: String| Err(result(status::ABORTED, "", why));
        let Some(requester) = self.store.get(&caller.package) else {
            return no(format!("{} is not installed", caller.package));
        };
        // An app below API 26 never had to request it: it is asked for the
        // access as Android asked it for "unknown sources" (ADR 0211).
        if !andruna_pkg::permissions::requests_access(
            &requester.permissions,
            requester.target_sdk,
            REQUEST_INSTALL_PACKAGES,
        ) {
            return no(format!(
                "{} must request {REQUEST_INSTALL_PACKAGES} to install apps",
                caller.package
            ));
        }
        if !self.host.allows_installs(&caller.package) {
            return no(format!(
                "the user does not allow {} to install apps",
                caller.package
            ));
        }
        Ok(())
    }

    /// Checks one staged app as any install checks it, and what the install
    /// would refuse after the user's "Install"; what the user is asked.
    fn inspect(&self, part: &store::InstallPart) -> Result<InstallDialog, Reply> {
        let loc = crate::locales::first();
        let inspected = self.store.inspect_part(part, &loc).map_err(|e| {
            let code = crate::pkg::error_code(e.code);
            result(legacy_status(code), "", e.to_string())
        })?;
        let m = &inspected.set.base.manifest;
        let package = m.package.clone();
        let installed = self.store.get(&package);
        if let Some(old) = &installed {
            if m.version_code < old.version_code {
                return Err(result(
                    status::VERSION_DOWNGRADE,
                    &package,
                    format!(
                        "version {} is older than the installed {}",
                        m.version_code, old.version_code
                    ),
                ));
            }
            if !inspected.set.base.signing.can_update(&old.signing) {
                return Err(result(
                    status::UPDATE_INCOMPATIBLE,
                    &package,
                    format!("{package} is installed with another signing key"),
                ));
            }
            if old.system {
                return Err(result(
                    status::UPDATE_INCOMPATIBLE,
                    &package,
                    format!("{package} is part of Andruna"),
                ));
            }
        }
        let permissions: Vec<String> = m.permissions.iter().map(|p| p.name.clone()).collect();
        let new_permissions = match &installed {
            Some(old) => permissions
                .iter()
                .filter(|p| !old.permissions.contains(p))
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        Ok(InstallDialog {
            package,
            label: inspected.label.clone(),
            icon_png: inspected
                .icon_png
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            version_name: m.version_name.clone().unwrap_or_default(),
            version_code: m.version_code,
            installed_version_name: installed
                .as_ref()
                .map(|o| o.version_name.clone())
                .unwrap_or_default(),
            installed_version_code: installed.as_ref().map_or(0, |o| o.version_code),
            permissions,
            new_permissions,
            newer_data_version_code: inspected.newer_data.as_ref().map_or(0, |k| k.version_code),
            newer_data_version_name: inspected
                .newer_data
                .map(|k| k.version_name)
                .unwrap_or_default(),
        })
    }

    /// `Uninstall` (see the module documentation).
    pub fn uninstall(&self, caller: &Caller, package: &str) -> Reply {
        if !andruna_ipc::is_valid_package_name(package) {
            return result(
                status::DELETE_FAILED_INTERNAL_ERROR,
                package,
                format!("`{package}` is not a package name"),
            );
        }
        let Some(rec) = self.store.get(package) else {
            return result(
                status::DELETE_FAILED_INTERNAL_ERROR,
                package,
                format!("{package} is not installed"),
            );
        };
        if rec.system {
            return result(
                status::DELETE_FAILED_INTERNAL_ERROR,
                package,
                format!("{package} is part of Andruna"),
            );
        }
        let (label, icon) = crate::pkg::label_and_icon(&self.store, package, "");
        let body = DialogBody::Uninstall(UninstallDialog {
            package: package.to_string(),
            label,
            icon_png: icon,
        });
        let answered = self.dialogs.request(&caller.package, body, DIALOG_TIMEOUT);
        let r = match answered {
            Ok(o) if o.choice == choice::UNINSTALL => match self.host.uninstall(package) {
                Response::Uninstalled => result(status::DELETE_SUCCEEDED, package, ""),
                Response::Error { message, .. } => {
                    result(status::DELETE_FAILED_INTERNAL_ERROR, package, message)
                }
                other => result(
                    status::DELETE_FAILED_INTERNAL_ERROR,
                    package,
                    format!("unexpected answer {other:?}"),
                ),
            },
            Ok(_) => result(
                status::DELETE_FAILED_ABORTED,
                package,
                "the user cancelled the uninstall",
            ),
            Err(RequestError::NoHost) => result(
                status::DELETE_FAILED_INTERNAL_ERROR,
                package,
                "no manager showed the confirmation",
            ),
            Err(_) => result(
                status::DELETE_FAILED_ABORTED,
                package,
                "the confirmation was not answered",
            ),
        };
        if let Reply::InstallResult {
            status, message, ..
        } = &r
        {
            info!(
                "app_uninstall_ended",
                requester = caller.package,
                package = package,
                status = status,
                message = message
            );
        }
        r
    }

    /// `InstallFailed` (see the module documentation): [`Reply::Done`] once
    /// the user closed the message, or at once when no manager shows it.
    pub fn failed(&self, caller: &Caller, status: i32, package: &str) -> Reply {
        // The app is named only when Andruna knows it: a package the APK
        // claimed but that is not installed is shown by its name.
        let package = if andruna_ipc::is_valid_package_name(package) {
            package
        } else {
            ""
        };
        let (label, icon_png) = if !package.is_empty() && self.store.get(package).is_some() {
            crate::pkg::label_and_icon(&self.store, package, "")
        } else {
            (String::new(), String::new())
        };
        info!(
            "app_install_failure_shown",
            requester = caller.package,
            package = package,
            status = status
        );
        let body = DialogBody::InstallFailed(InstallFailedDialog {
            package: package.to_string(),
            label,
            icon_png,
            status,
        });
        if let Err(e) = self.dialogs.request(&caller.package, body, DIALOG_TIMEOUT) {
            warn!(
                "app_install_failure_not_shown",
                requester = caller.package,
                error = format!("{e:?}")
            );
        }
        Reply::Done
    }
}

/// The name a staged file is kept under: the app's, as an APK.
fn file_name(name: &str) -> String {
    if name.to_ascii_lowercase().ends_with(".apk") {
        name.to_string()
    } else {
        format!("{name}.apk")
    }
}

fn size(file: &Path) -> u64 {
    std::fs::metadata(file).map_or(0, |m| m.len())
}

/// Marks the session in `dir`: its install begins.
fn begun(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut f = File::create(dir.join(BEGUN))?;
    f.write_all(b"1")?;
    f.sync_all()
}

/// Opens the staged files so that nobody writes them until these are
/// closed. A file that is still open for writing is an error, as Android's
/// "Files still open".
fn hold(paths: &[PathBuf]) -> Result<Vec<File>, String> {
    /// `FILE_SHARE_READ | FILE_SHARE_DELETE`.
    const NO_WRITERS: u32 = 0x1 | 0x4;
    let end = Instant::now() + CLOSE_WAIT;
    let mut held = Vec::with_capacity(paths.len());
    for p in paths {
        loop {
            match OpenOptions::new().read(true).share_mode(NO_WRITERS).open(p) {
                Ok(f) => {
                    held.push(f);
                    break;
                }
                Err(e) if Instant::now() >= end => {
                    let name = p.file_name().unwrap_or_default().to_string_lossy();
                    return Err(format!("Files still open: {name}: {e}"));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }
    Ok(held)
}

/// The files staged in `dir`, sorted.
fn staged(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.file_name().is_some_and(|n| n != BEGUN))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// [`Host`] of the running sysd.
pub struct SupervisorHost {
    pub supervisor: std::sync::Weak<crate::supervisor::Supervisor>,
    pub store: Arc<Store>,
    pub root: PathBuf,
}

impl Host for SupervisorHost {
    fn allows_installs(&self, package: &str) -> bool {
        let Some(s) = self.supervisor.upgrade() else {
            return false;
        };
        s.request_permissions(package, &[REQUEST_INSTALL_PACKAGES.to_string()])
            .first()
            .copied()
            .unwrap_or(false)
    }

    fn stop(&self, package: &str) -> Result<(), String> {
        let Some(s) = self.supervisor.upgrade() else {
            return Err("sysd is stopping".into());
        };
        match crate::pkg::stop_and_wait_on(&s, package, "updated", crate::exits::StopCause::Stopped)
        {
            None => Ok(()),
            Some(r) => Err(format!("{r:?}")),
        }
    }

    fn running(&self, package: &str) -> bool {
        self.supervisor
            .upgrade()
            .is_some_and(|s| s.is_running(package))
    }

    fn installed(&self, package: &str) {
        if let Some(s) = self.supervisor.upgrade() {
            s.package_installed(package);
        }
    }

    fn data_deleted(&self, package: &str) {
        if let Some(s) = self.supervisor.upgrade() {
            crate::pkg::forget_kept_data(&s, package);
        }
    }

    fn uninstall(&self, package: &str) -> Response {
        match self.supervisor.upgrade() {
            Some(s) => crate::pkg::uninstall_with(&self.store, &s, &self.root, package, false),
            None => Response::error(ErrorCode::Internal, "sysd is stopping"),
        }
    }

    fn open_file(&self, package: &str, path: &str) -> Result<(File, u64), DocError> {
        let s = self.supervisor.upgrade().ok_or(DocError::NotFound)?;
        let _use = s.use_app_data(package)?;
        let data = self.root.join("data").join(package);
        open_own(&data, package, path, &|rel| s.shared_place(package, rel))
    }
}

#[cfg(test)]
mod tests;
