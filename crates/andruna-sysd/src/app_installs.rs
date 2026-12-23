//! Installs and uninstalls that apps ask for (ADR 0211): stores, and apps
//! that update themselves.
//!
//! The system server forwards an app's `PackageInstaller` session, and the
//! APK of an `ACTION_INSTALL_PACKAGE` or `ACTION_VIEW` intent, as broker
//! calls. sysd stages the files itself: [`AppInstalls::write`] creates a
//! file in the session's directory under sysd's root and gives the system
//! server a handle to write it; the app (or the system server, copying the
//! intent's `content://` address as the app) writes through it. Nothing
//! the app names outside that directory is ever read.
//!
//! [`AppInstalls::commit`] then
//! 1. checks that the app requests `REQUEST_INSTALL_PACKAGES` (an app below
//!    API 26 need not, as on Android before 8) and that the
//!    user allows it to install apps (the special app access of ADR 0203,
//!    asked in sysd's dialog when not yet allowed);
//! 2. verifies the staged APKs with andruna-pkg as a manager install does,
//!    and refuses at once what the install would refuse anyway: a
//!    downgrade, or an update signed by another key;
//! 3. asks the user in the manager's window (dialog type 8), in front of
//!    the app;
//! 4. stops the app being replaced when it runs, as Android does, and
//!    installs with the store; the requesting app becomes the installer of
//!    record.
//!
//! Every outcome is one of Android's legacy codes (`INSTALL_SUCCEEDED`,
//! `INSTALL_FAILED_*`), which the system server turns into the status the
//! app receives. The staged files are deleted after a commit, an abandon,
//! and when sysd starts.
//!
//! [`AppInstalls::uninstall`] asks the user (dialog type 9) and then
//! uninstalls as the manager does.
//!
//! [`AppInstalls::failed`] tells the user that an install the app asked
//! for by intent failed (dialog type 10), as Android's "App not installed"
//! does when the app did not ask for the result.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use andruna_ipc::broker::{Caller, ErrorCode as BrokerError, Reply};
use andruna_ipc::{
    DialogBody, ErrorCode, InstallDialog, InstallFailedDialog, Response, UninstallDialog, choice,
};
use andruna_pkg::permissions::REQUEST_INSTALL_PACKAGES;
use andruna_pkg::store::Store;

use crate::dialogs::{Dialogs, RequestError};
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
    /// Uninstalls `package` as the manager does.
    fn uninstall(&self, package: &str) -> Response;
}

/// The installs of one sysd.
pub struct AppInstalls {
    dir: PathBuf,
    store: Arc<Store>,
    dialogs: Arc<Dialogs>,
    host: Box<dyn Host>,
    /// Sessions being committed, by package and session.
    committing: Mutex<HashSet<(String, u32)>>,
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
        ErrorCode::Downgrade => VERSION_DOWNGRADE,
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
    }
}

impl AppInstalls {
    /// Installs staged under `dir` (deleted now: a session does not
    /// outlive sysd).
    pub fn new(
        dir: PathBuf,
        store: Arc<Store>,
        dialogs: Arc<Dialogs>,
        host: Box<dyn Host>,
    ) -> Self {
        let _ = std::fs::remove_dir_all(&dir);
        Self {
            dir,
            store,
            dialogs,
            host,
            committing: Mutex::new(HashSet::new()),
        }
    }

    fn session_dir(&self, package: &str, session: u32) -> PathBuf {
        self.dir.join(package).join(format!("{session:08x}"))
    }

    /// `InstallWrite`: the file `name` of the caller's `session`, created
    /// or emptied, open for writing.
    pub fn write(&self, caller: &Caller, session: u32, name: &str) -> Result<(File, u64), Reply> {
        if !valid_name(name) {
            return Err(Reply::error(
                BrokerError::Invalid,
                format!("`{name}` is not a file name for a session"),
            ));
        }
        if self.store.get(&caller.package).is_none() {
            return Err(Reply::error(
                BrokerError::Denied,
                format!("{} is not installed", caller.package),
            ));
        }
        let dir = self.session_dir(&caller.package, session);
        if !dir.is_dir() {
            let sessions = std::fs::read_dir(self.dir.join(&caller.package))
                .map(|d| d.count())
                .unwrap_or(0);
            if sessions >= MAX_SESSIONS {
                return Err(Reply::error(
                    BrokerError::Io,
                    format!("{} has too many open install sessions", caller.package),
                ));
            }
        }
        std::fs::create_dir_all(&dir)
            .map_err(|e| Reply::error(BrokerError::Io, format!("cannot stage: {e}")))?;
        let path = dir.join(file_name(name));
        if !path.exists() && staged(&dir).len() >= MAX_FILES {
            return Err(Reply::error(
                BrokerError::Io,
                "too many files in one install session",
            ));
        }
        let f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map_err(|e| Reply::error(BrokerError::Io, format!("cannot stage {name}: {e}")))?;
        info!(
            "install_file_staged",
            package = caller.package,
            session = format!("{session:08x}"),
            name = name
        );
        Ok((f, 0))
    }

    /// `InstallAbandon`: deletes what the caller staged in `session`.
    pub fn abandon(&self, caller: &Caller, session: u32) -> Reply {
        if self
            .committing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&(caller.package.clone(), session))
        {
            // Its install reads the files; the commit deletes them after.
            return Reply::Done;
        }
        let dir = self.session_dir(&caller.package, session);
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
            info!(
                "install_session_abandoned",
                package = caller.package,
                session = format!("{session:08x}")
            );
        }
        let _ = std::fs::remove_dir(self.dir.join(&caller.package));
        Reply::Done
    }

    /// `InstallCommit` (see the module documentation).
    pub fn commit(&self, caller: &Caller, session: u32, intent: bool) -> Reply {
        let key = (caller.package.clone(), session);
        if !self
            .committing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone())
        {
            return result(
                status::INTERNAL_ERROR,
                "",
                "the session is being committed already",
            );
        }
        let dir = self.session_dir(&caller.package, session);
        let r = self.commit_staged(caller, &dir, intent);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir(self.dir.join(&caller.package));
        self.committing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        if let Reply::InstallResult {
            status,
            package,
            message,
        } = &r
        {
            info!(
                "app_install_ended",
                requester = caller.package,
                session = format!("{session:08x}"),
                intent = intent,
                package = package,
                status = status,
                message = message
            );
        }
        r
    }

    fn commit_staged(&self, caller: &Caller, dir: &Path, intent: bool) -> Reply {
        let paths = staged(dir);
        if paths.is_empty() {
            return result(status::INVALID_APK, "", "no APK was written to the session");
        }
        let bytes: u64 = paths
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .sum();
        if bytes > MAX_BYTES {
            return result(
                status::INSUFFICIENT_STORAGE,
                "",
                format!("the session holds {bytes} bytes, more than {MAX_BYTES}"),
            );
        }
        // The requester: an installed app that requests the permission and
        // that the user allows to install apps.
        let Some(requester) = self.store.get(&caller.package) else {
            return result(
                status::ABORTED,
                "",
                format!("{} is not installed", caller.package),
            );
        };
        // An app below API 26 never had to request it: it is asked for the
        // access as Android asked it for "unknown sources" (ADR 0211).
        if !andruna_pkg::permissions::requests_access(
            &requester.permissions,
            requester.target_sdk,
            REQUEST_INSTALL_PACKAGES,
        ) {
            return result(
                status::ABORTED,
                "",
                format!(
                    "{} must request {REQUEST_INSTALL_PACKAGES} to install apps",
                    caller.package
                ),
            );
        }
        if !self.host.allows_installs(&caller.package) {
            return result(
                status::ABORTED,
                "",
                format!("the user does not allow {} to install apps", caller.package),
            );
        }
        // What is staged is checked as any install checks it.
        let loc = crate::locales::first();
        let inspected = match self.store.inspect(&paths, &loc) {
            Ok(i) => i,
            Err(e) => {
                let code = crate::pkg::error_code(e.code);
                return result(legacy_status(code), "", e.to_string());
            }
        };
        let m = &inspected.set.base.manifest;
        let package = m.package.clone();
        let installed = self.store.get(&package);
        if let Some(old) = &installed {
            // What the install would refuse after the user's "Install".
            if m.version_code < old.version_code {
                return result(
                    status::VERSION_DOWNGRADE,
                    &package,
                    format!(
                        "version {} is older than the installed {}",
                        m.version_code, old.version_code
                    ),
                );
            }
            if !inspected.set.base.signing.can_update(&old.signing) {
                return result(
                    status::UPDATE_INCOMPATIBLE,
                    &package,
                    format!("{package} is installed with another signing key"),
                );
            }
            if old.system {
                return result(
                    status::UPDATE_INCOMPATIBLE,
                    &package,
                    format!("{package} is part of Andruna"),
                );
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
        let body = DialogBody::Install(InstallDialog {
            package: package.clone(),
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
        });
        match self.dialogs.request(&caller.package, body, DIALOG_TIMEOUT) {
            Ok(o) if o.choice == choice::INSTALL => {}
            Ok(_) => return result(status::ABORTED, &package, "the user cancelled the install"),
            Err(e) => {
                let (code, why) = match e {
                    RequestError::NoHost => {
                        (status::INTERNAL_ERROR, "no manager showed the confirmation")
                    }
                    RequestError::TimedOut => (status::ABORTED, "the user did not answer"),
                    RequestError::Stopped => (status::INTERNAL_ERROR, "sysd is stopping"),
                    RequestError::Withdrawn => (status::ABORTED, "the requesting app ended"),
                };
                return result(code, &package, why);
            }
        }
        info!(
            "app_install_confirmed",
            requester = caller.package,
            package = package,
            intent = intent
        );
        // Android stops an app it replaces, also the one that asked.
        if installed.is_some()
            && self.host.running(&package)
            && let Err(e) = self.host.stop(&package)
        {
            return result(status::INTERNAL_ERROR, &package, e);
        }
        let running = |p: &str| self.host.running(p);
        let resp = crate::pkg::install_observed(
            &self.store,
            &paths,
            &running,
            &andruna_pkg::progress::NoObserver,
        );
        match resp {
            Response::Installed(o) => {
                if let Err(e) =
                    self.store
                        .set_installer(&o.package, o.version_code, Some(&caller.package))
                {
                    warn!("installer_not_recorded", package = o.package, error = e);
                }
                self.host.installed(&o.package);
                result(status::INSTALL_SUCCEEDED, &o.package, "")
            }
            Response::Error { code, message } => result(legacy_status(code), &package, message),
            other => result(
                status::INTERNAL_ERROR,
                &package,
                format!("unexpected answer {other:?}"),
            ),
        }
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

/// The files staged in `dir`, sorted.
fn staged(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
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
            .is_some_and(|s| s.host_pid(package).is_some())
    }

    fn installed(&self, package: &str) {
        if let Some(s) = self.supervisor.upgrade() {
            s.package_installed(package);
        }
    }

    fn uninstall(&self, package: &str) -> Response {
        match self.supervisor.upgrade() {
            Some(s) => crate::pkg::uninstall_with(&self.store, &s, &self.root, package, false),
            None => Response::error(ErrorCode::Internal, "sysd is stopping"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_plain_file_names() {
        for ok in [
            "base.apk",
            "split_config.arm64_v8a.apk",
            "PackageName-12",
            "a",
        ] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in [
            "",
            ".hidden",
            "../x",
            "a/b",
            "a\\b",
            "c:x",
            "a b",
            &"x".repeat(101),
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert_eq!(file_name("base.apk"), "base.apk");
        assert_eq!(file_name("Base.APK"), "Base.APK");
        assert_eq!(file_name("package"), "package.apk");
    }

    #[test]
    fn store_errors_are_android_codes() {
        assert_eq!(legacy_status(ErrorCode::Downgrade), -25);
        assert_eq!(legacy_status(ErrorCode::SignerMismatch), -7);
        assert_eq!(legacy_status(ErrorCode::InvalidSignature), -103);
        assert_eq!(legacy_status(ErrorCode::IncompatibleAbi), -113);
        assert_eq!(legacy_status(ErrorCode::Cancelled), -115);
        assert_eq!(legacy_status(ErrorCode::Busy), -110);
    }
}
