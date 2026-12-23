//! The package manager requests, served by andruna-pkg's store.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use andruna_ipc::{
    CompileStatus, ErrorCode, InstallOutcome, PackageDetails, PackageInfo, Response,
    is_valid_package_name,
};
use andruna_pkg::Code;
use andruna_pkg::compile::Outcome;
use andruna_pkg::desktop::app_user_model_id;
use andruna_pkg::progress::{InstallObserver, NoObserver};
use andruna_pkg::store::{InstallPart, InstallReport, Store};

use crate::exits::StopCause;
use crate::server::Context;
use crate::{info, warn};

/// The pipe error code for a package manager error code.
pub fn error_code(c: Code) -> ErrorCode {
    match c {
        Code::InvalidArchive | Code::Alignment | Code::InvalidManifest | Code::InvalidResources => {
            ErrorCode::InvalidPackage
        }
        Code::NoSignature | Code::InvalidSignature | Code::UnsupportedSignature => {
            ErrorCode::InvalidSignature
        }
        Code::SignerMismatch => ErrorCode::SignerMismatch,
        Code::InvalidSplits => ErrorCode::InvalidSplits,
        Code::EncryptedBundle => ErrorCode::EncryptedBundle,
        Code::MixedPackages => ErrorCode::MixedPackages,
        Code::MixedSigners => ErrorCode::MixedSigners,
        Code::MissingBase => ErrorCode::MissingBase,
        Code::MissingSplits => ErrorCode::MissingSplits,
        Code::SdkTooNew => ErrorCode::SdkTooNew,
        Code::IncompatibleAbi => ErrorCode::IncompatibleAbi,
        Code::Downgrade => ErrorCode::Downgrade,
        Code::DuplicatePermission => ErrorCode::DuplicatePermission,
        Code::PermissionDowngrade => ErrorCode::PermissionDowngrade,
        Code::NotInstalled => ErrorCode::NotInstalled,
        Code::Io | Code::Database | Code::CompileFailed | Code::Desktop => ErrorCode::InstallFailed,
        Code::Cancelled => ErrorCode::Cancelled,
    }
}

fn refuse(e: andruna_pkg::Error) -> Response {
    Response::error(error_code(e.code), e.to_string())
}

/// Paths from a client must be absolute: sysd's working directory is not
/// the client's.
pub fn paths(raw: &[String]) -> Result<Vec<PathBuf>, Box<Response>> {
    if raw.is_empty() {
        return Err(Box::new(Response::error(
            ErrorCode::InvalidSplits,
            "no APK was given",
        )));
    }
    raw.iter()
        .map(|p| {
            let pb = PathBuf::from(p);
            if pb.is_absolute() {
                Ok(pb)
            } else {
                Err(Box::new(Response::error(
                    ErrorCode::Malformed,
                    format!("`{p}` is not an absolute path"),
                )))
            }
        })
        .collect()
}

/// The locale for labels: the client's, else the first of the user's
/// languages, as an app's label on a phone.
fn locale(l: &str) -> String {
    if l.is_empty() {
        crate::locales::first()
    } else {
        l.to_string()
    }
}

fn label_of(labels: &[(String, String)], locale: &str, package: &str) -> String {
    andruna_pkg::apk::label_for(labels, locale).unwrap_or_else(|| package.to_string())
}

/// The label of an installed package in `loc` and its icon PNG (empty
/// when it has none); the package name and no icon when it is not
/// installed.
pub fn label_and_icon(store: &Store, package: &str, loc: &str) -> (String, String) {
    match store.get(package) {
        Some(r) => {
            let icon = if r.has_icon {
                store
                    .app_dir(package)
                    .join("icon.png")
                    .display()
                    .to_string()
            } else {
                String::new()
            };
            (label_of(&r.labels, &locale(loc), package), icon)
        }
        None => (package.to_string(), String::new()),
    }
}

/// What an installed package calls one of its activities, in `loc`.
pub fn activity_label(store: &Store, package: &str, activity: &str, loc: &str) -> Option<String> {
    store.activity_label(package, activity, &locale(loc))
}

pub fn inspect(store: &Store, raw: &[String], loc: &str) -> Response {
    let paths = match paths(raw) {
        Ok(p) => p,
        Err(r) => return *r,
    };
    match store.inspect(&paths, &locale(loc)) {
        Ok(i) => {
            let m = &i.set.base.manifest;
            Response::PackageDetails(PackageDetails {
                package: m.package.clone(),
                version_code: m.version_code,
                version_name: m.version_name.clone().unwrap_or_default(),
                label: i.label,
                min_sdk: m.min_sdk,
                target_sdk: m.target_sdk,
                signer_sha256: i
                    .set
                    .base
                    .signing
                    .signers
                    .first()
                    .cloned()
                    .unwrap_or_default(),
                signature_scheme: i.set.base.signing.scheme.number(),
                permissions: m.permissions.iter().map(|p| p.name.clone()).collect(),
                native_abis: i.set.abis(),
                selected_abi: i.set.abi.clone().unwrap_or_default(),
                installed_version_code: i.installed_version_code.unwrap_or(0),
                icon_png: i
                    .icon_png
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
                link_schemes: crate::links::link_schemes(&i.links),
            })
        }
        Err(e) => {
            info!(
                "inspect_refused",
                code = e.code.as_str(),
                reason = e.message
            );
            refuse(e)
        }
    }
}

pub fn install(ctx: &Context, raw: &[String]) -> Response {
    let paths = match paths(raw) {
        Ok(p) => p,
        Err(r) => return *r,
    };
    let running = |p: &str| ctx.supervisor.host_pid(p).is_some();
    let resp = install_observed(&ctx.store, &paths, &running, &NoObserver);
    if let Response::Installed(o) = &resp {
        ctx.supervisor.package_installed(&o.package);
    }
    resp
}

/// Installs `paths`, reporting to `observer` (which may cancel), and
/// gives the answer of `InstallPackage`.
pub fn install_observed(
    store: &Store,
    paths: &[PathBuf],
    running: &dyn Fn(&str) -> bool,
    observer: &dyn InstallObserver,
) -> Response {
    info!("install_started", apks = paths.len());
    match store.install_observed(paths, running, observer) {
        Ok(r) => Response::Installed(installed(&r)),
        Err(e) => refused(e),
    }
}

/// Installs the packages of `parts` for the app `installer`, all or none
/// ([`Store::install_parts`]); an error is an `Error` response.
pub fn install_parts(
    store: &Store,
    parts: &[InstallPart],
    running: &dyn Fn(&str) -> bool,
    installer: &str,
) -> Result<Vec<InstallOutcome>, Box<Response>> {
    info!("install_started", packages = parts.len());
    match store.install_parts(parts, running, Some(installer)) {
        Ok(all) => Ok(all.iter().map(installed).collect()),
        Err(e) => Err(Box::new(refused(e))),
    }
}

/// Logs an install that ended and gives its outcome.
fn installed(r: &InstallReport) -> InstallOutcome {
    for w in &r.warnings {
        warn!("install_warning", package = r.record.package, detail = w);
    }
    info!(
        "installed",
        package = r.record.package,
        version_code = r.record.version_code,
        updated = r.updated,
        abi = r.record.abi.as_deref().unwrap_or("none"),
        splits = r.record.splits.join(","),
        compile = r.compile.as_str(),
        compile_detail = r.compile.message(),
        shortcuts = r.shortcuts,
        obbs = r.obbs,
        total_ms = format!("{:.1}", r.timings.total().as_secs_f64() * 1000.0),
        steps_ms = r.timings.summary()
    );
    InstallOutcome {
        package: r.record.package.clone(),
        version_code: r.record.version_code,
        version_name: r.record.version_name.clone(),
        updated: r.updated,
        compile: match r.compile {
            Outcome::Compiled => CompileStatus::Compiled,
            Outcome::NoCode => CompileStatus::NoCode,
            Outcome::Unavailable(_) => CompileStatus::Unavailable,
            Outcome::Failed(_) => CompileStatus::Failed,
        },
        compile_message: r.compile.message().to_string(),
        shortcuts: r.shortcuts as u32,
    }
}

/// Logs an install the store refused and gives the answer.
fn refused(e: andruna_pkg::Error) -> Response {
    info!(
        "install_refused",
        code = e.code.as_str(),
        reason = e.message
    );
    if e.code == Code::Io
        && (e.message.contains("is the app running")
            || e.message.contains(andruna_pkg::store::HELD_FILES))
    {
        return Response::error(ErrorCode::Busy, e.to_string());
    }
    refuse(e)
}

pub fn uninstall(ctx: &Context, package: &str, keep_data: bool) -> Response {
    uninstall_with(
        &ctx.store,
        &ctx.supervisor,
        &ctx.layout.root,
        package,
        keep_data,
    )
}

/// `GetDesktopShortcut` and `SetDesktopShortcut` (`on` given, ADR 0243).
pub fn desktop_shortcut(store: &Store, package: &str, on: Option<bool>) -> Response {
    if !is_valid_package_name(package) {
        return Response::error(
            ErrorCode::InvalidPackageName,
            format!("`{package}` is not a valid package name"),
        );
    }
    let state = match on {
        Some(on) => store.set_desktop_shortcut(package, on),
        None => store.desktop_shortcut(package),
    };
    match state {
        Ok(present) => Response::DesktopShortcut {
            available: present.is_some(),
            present: present.unwrap_or(false),
        },
        Err(e) if e.code == Code::NotInstalled => {
            Response::error(ErrorCode::NotInstalled, e.to_string())
        }
        Err(e) => {
            warn!("desktop_shortcut_failed", package = package, error = e);
            Response::error(ErrorCode::Internal, e.to_string())
        }
    }
}

/// `UninstallPackage` with the store, the supervisor and sysd's root
/// directory: also for an uninstall an app asked for (ADR 0211).
pub fn uninstall_with(
    store: &Store,
    supervisor: &std::sync::Arc<crate::supervisor::Supervisor>,
    root: &Path,
    package: &str,
    keep_data: bool,
) -> Response {
    if !is_valid_package_name(package) {
        return Response::error(
            ErrorCode::InvalidPackageName,
            format!("`{package}` is not a valid package name"),
        );
    }
    // Android refuses for a package of its system image; nothing stops.
    if store.get(package).is_some_and(|r| r.system) {
        info!(
            "uninstall_refused",
            package = package,
            code = "system_package"
        );
        return Response::error(
            ErrorCode::SystemPackage,
            format!("{package} is part of Andruna"),
        );
    }
    // Android stops an app it uninstalls.
    if let Some(r) = stop_and_wait_on(supervisor, package, "uninstalled", StopCause::Stopped) {
        return r;
    }
    let started = std::time::Instant::now();
    match store.uninstall(package, keep_data) {
        Ok(_) => {
            info!(
                "uninstalled",
                package = package,
                keep_data = keep_data,
                ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0)
            );
            if store.app_dir(package).exists() {
                warn!(
                    "uninstall_code_left",
                    package = package,
                    detail = "another program holds some of its files; removed later"
                );
            }
            // Android revokes an uninstalled app's URI grants, and drops
            // what the system services held for it.
            supervisor.documents().forget_package(package);
            supervisor.reset_package_in_framework(package, true);
            // Its "installed from Google Play" setting goes on every
            // uninstall (ADR 0174); the system server forgets its copy on
            // the package-reset line above.
            let sources = crate::installer_source::InstallerSources::new(&root.join("system"));
            if let Err(e) = sources.forget(package) {
                warn!(
                    "installer_source_not_forgotten",
                    package = package,
                    error = e
                );
            }
            // So do the links it took from Windows (ADR 0199).
            if let Some(l) = supervisor.app_links() {
                l.forget(package);
            }
            // And what the sites said about it (ADR 0249).
            if let Some(l) = supervisor.site_links() {
                l.forget(package);
            }
            // And the proxy and the adapter it had (ADR 0250).
            supervisor.app_networks().forget(package);
            supervisor.app_network_changed(package);
            // Nothing opens with it by itself any more (ADR 0187).
            if let Err(e) = supervisor.defaults().forget(package) {
                warn!(
                    "chooser_defaults_not_forgotten",
                    package = package,
                    error = e
                );
            }
            // A package of the same name is not the app the user chose
            // their account for (ADR 0238).
            if let Err(e) = supervisor.forget_account_of(package) {
                warn!("account_not_forgotten", package = package, error = e);
            }
            // Its keystore keys go with its data (kept with the data, so
            // a reinstall can still decrypt what the app encrypted), and
            // so do its window size choices (ADR 0109).
            if !keep_data {
                if let Err(e) = supervisor.windows().forget_settings(package) {
                    warn!(
                        "window_settings_not_forgotten",
                        package = package,
                        error = e
                    );
                }
                let ks = supervisor.keystore().clone();
                let p = package.to_string();
                let _ = std::thread::Builder::new()
                    .name("keystore-forget".into())
                    .spawn(move || ks.forget_package(&p));
            }
            Response::Uninstalled
        }
        Err(e) => {
            info!(
                "uninstall_refused",
                package = package,
                code = e.code.as_str(),
                reason = e.message
            );
            refuse(e)
        }
    }
}

/// How long uninstalling or clearing an app's data waits for its process to
/// end.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// Stops `package` when it runs and waits until its process has ended;
/// the error answer when it does not end in time (`what` is what did not
/// happen to it).
pub(crate) fn stop_and_wait(
    ctx: &Context,
    package: &str,
    what: &str,
    cause: StopCause,
) -> Option<Response> {
    stop_and_wait_on(&ctx.supervisor, package, what, cause)
}

/// [`stop_and_wait`] with the supervisor alone.
pub(crate) fn stop_and_wait_on(
    supervisor: &crate::supervisor::Supervisor,
    package: &str,
    what: &str,
    cause: StopCause,
) -> Option<Response> {
    // Not running: nothing to stop.
    supervisor.host_pid(package)?;
    let _ = supervisor.stop_for(package, cause);
    let until = Instant::now() + STOP_WAIT;
    while supervisor.host_pid(package).is_some() {
        if Instant::now() > until {
            return Some(Response::error(
                ErrorCode::Busy,
                format!("{package} did not stop; it was not {what}"),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// The cache directories of `package` in its data directory (the guest
/// tree mounted as `/`): `cache` and `code_cache` of its credential and
/// device protected data (`/data/user/0`, `/data/user_de/0`, as
/// java/services `Packages` sets them) and its external cache.
pub fn cache_dirs(data: &Path, package: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for base in ["user", "user_de"] {
        let app = data.join("data").join(base).join("0").join(package);
        out.push(app.join("cache"));
        out.push(app.join("code_cache"));
    }
    out.push(
        data.join("storage")
            .join("emulated")
            .join("0")
            .join("Android")
            .join("data")
            .join(package)
            .join("cache"),
    );
    out
}

/// What emptying a directory did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Emptied {
    /// Bytes of the files deleted.
    pub freed: u64,
    /// Entries that could not be deleted (in use, or access denied), with
    /// the error of the first.
    pub failed: u32,
    pub first_error: Option<String>,
}

/// Deletes the contents of `dir`, not `dir` itself (it keeps its security
/// descriptor; what is created in it later inherits it). Links are deleted,
/// never followed. A missing `dir` is empty.
pub fn empty_dir(dir: &Path) -> Emptied {
    let mut r = Emptied::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return r;
    };
    for e in entries.flatten() {
        let p = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        let size = if meta.is_dir() && !meta.is_symlink() {
            tree_size(&p)
        } else {
            meta.len()
        };
        let res = if meta.is_dir() && !meta.is_symlink() {
            std::fs::remove_dir_all(&p)
        } else if meta.is_dir() {
            // A directory link: remove the link only.
            std::fs::remove_dir(&p)
        } else {
            std::fs::remove_file(&p)
        };
        match res {
            Ok(()) => r.freed += size,
            Err(err) => {
                r.failed += 1;
                if r.first_error.is_none() {
                    r.first_error = Some(format!("{}: {err}", p.display()));
                }
            }
        }
    }
    r
}

fn tree_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match std::fs::symlink_metadata(e.path()) {
            Ok(m) if m.is_dir() && !m.is_symlink() => tree_size(&e.path()),
            Ok(m) if !m.is_dir() => m.len(),
            _ => 0,
        })
        .sum()
}

/// `ClearPackageData`: Android's "Clear cache" (`cache_only`) and "Clear
/// storage". Clearing all data stops the app first, as Android does, then
/// empties its data directory and deletes its keystore keys and URI
/// grants; the next start begins as after a fresh install.
pub fn clear_data(ctx: &Context, package: &str, cache_only: bool) -> Response {
    if !is_valid_package_name(package) {
        return Response::error(
            ErrorCode::InvalidPackageName,
            format!("`{package}` is not a valid package name"),
        );
    }
    if ctx.store.get(package).is_none() {
        return Response::error(
            ErrorCode::NotInstalled,
            format!("{package} is not installed"),
        );
    }
    let started = Instant::now();
    let data = ctx.store.data_dir(package);
    let result = if cache_only {
        let mut all = Emptied::default();
        for d in cache_dirs(&data, package) {
            let r = empty_dir(&d);
            all.freed += r.freed;
            all.failed += r.failed;
            all.first_error = all.first_error.or(r.first_error);
        }
        all
    } else {
        if let Some(r) = stop_and_wait(ctx, package, "cleared", StopCause::DataCleared) {
            return r;
        }
        let r = empty_dir(&data);
        ctx.supervisor.documents().forget_package(package);
        ctx.supervisor.reset_package_in_framework(package, false);
        let ks = ctx.supervisor.keystore().clone();
        let p = package.to_string();
        let _ = std::thread::Builder::new()
            .name("keystore-forget".into())
            .spawn(move || ks.forget_package(&p));
        r
    };
    info!(
        "data_cleared",
        package = package,
        cache_only = cache_only,
        freed = result.freed,
        failed = result.failed,
        ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0)
    );
    match result.first_error {
        // Clearing everything must leave nothing behind; a cache file in
        // use by the running app stays until its next clear (Android
        // skips such files too).
        Some(e) if !cache_only => Response::error(
            ErrorCode::Internal,
            format!(
                "{} entries of {package}'s data could not be deleted ({e})",
                result.failed
            ),
        ),
        Some(e) => {
            warn!("cache_not_all_cleared", package = package, error = e);
            Response::DataCleared {
                freed_bytes: result.freed,
            }
        }
        None => Response::DataCleared {
            freed_bytes: result.freed,
        },
    }
}

pub fn list_info(store: &Store, loc: &str) -> Response {
    let loc = locale(loc);
    let packages = store
        .list()
        .into_iter()
        // System packages Andruna ships (microG, ADR 0178) are not among
        // the user's apps.
        .filter(|r| !r.system)
        .map(|r| {
            let dir = store.app_dir(&r.package);
            let icon = |name: &str| {
                if r.has_icon {
                    dir.join(name).display().to_string()
                } else {
                    String::new()
                }
            };
            PackageInfo {
                label: label_of(&r.labels, &loc, &r.package),
                version_code: r.version_code,
                version_name: r.version_name.clone(),
                icon_ico: icon("icon.ico"),
                icon_png: icon("icon.png"),
                launcher_activities: r.launchers.iter().map(|l| l.activity.clone()).collect(),
                installed_ms: r.updated_ms,
                size_bytes: r.size_bytes,
                app_user_model_id: app_user_model_id(&r.package),
                package: r.package,
            }
        })
        .collect();
    Response::PackageInfos { packages }
}

/// The package manager's install hooks: each package gets its AppContainer
/// profile and directory security at install ([`crate::appcontainer`]),
/// from the per-install salt stored in its record; the profile is deleted
/// at uninstall.
pub struct AppContainerHooks {
    pub layout: crate::Layout,
}

impl andruna_pkg::hooks::InstallHooks for AppContainerHooks {
    fn installed(&self, p: &andruna_pkg::hooks::InstalledPackage<'_>) -> Result<(), String> {
        let salt =
            crate::appcontainer::Salt::parse(&p.record.install_salt).map_err(|e| e.to_string())?;
        crate::appcontainer::install(&self.layout, &p.record.package, &salt)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn removed(&self, record: &andruna_pkg::db::PackageRecord, _keep_data: bool) {
        // With keep_data the profile goes too: a reinstall gets a new salt
        // and so a new identity, and re-secures the kept data directory
        // for it.
        let result = crate::appcontainer::Salt::parse(&record.install_salt)
            .and_then(|salt| crate::appcontainer::uninstall(&self.layout, &record.package, &salt));
        if let Err(e) = result {
            warn!(
                "appcontainer_delete_failed",
                package = record.package,
                error = e
            );
        }
    }
}

pub fn list_names(store: &Store) -> Response {
    Response::Packages {
        packages: store.list().into_iter().map(|r| r.package).collect(),
    }
}
