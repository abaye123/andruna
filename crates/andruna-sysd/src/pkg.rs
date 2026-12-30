//! The package manager requests, served by andruna-pkg's store.

use andruna_pkg::held::HeldDir;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use andruna_ipc::{
    CompileStatus, ErrorCode, InstallOutcome, PackageDetails, PackageInfo, Response,
    is_valid_package_name,
};
use andruna_pkg::Code;
use andruna_pkg::compile::Outcome;
use andruna_pkg::db::PackageRecord;
use andruna_pkg::desktop::app_user_model_id;
use andruna_pkg::progress::{InstallObserver, NoObserver};
use andruna_pkg::store::{InstallPart, InstallReport, Store};

use crate::backup::Purpose;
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
        Code::KeptDataNewer => ErrorCode::KeptDataNewer,
        Code::PermissionDowngrade => ErrorCode::PermissionDowngrade,
        Code::NotInstalled => ErrorCode::NotInstalled,
        Code::Io | Code::Database | Code::CompileFailed | Code::Desktop => ErrorCode::InstallFailed,
        Code::Busy => ErrorCode::Busy,
        Code::DataNotSettled => ErrorCode::AppDataNotSettled,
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
                newer_data_version_code: i.newer_data.as_ref().map_or(0, |k| k.version_code),
                newer_data_version_name: i.newer_data.map(|k| k.version_name).unwrap_or_default(),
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
    let running = |p: &str| ctx.supervisor.is_running(p);
    let part = InstallPart::full(&paths);
    let resp = install_observed(&ctx.store, &part, &running, &NoObserver);
    if let Response::Installed(o) = &resp {
        ctx.supervisor.package_installed(&o.package);
    }
    resp
}

/// Installs `part`, reporting to `observer` (which may cancel), and
/// gives the answer of `InstallPackage`.
pub fn install_observed(
    store: &Store,
    part: &InstallPart,
    running: &dyn Fn(&str) -> bool,
    observer: &dyn InstallObserver,
) -> Response {
    info!("install_started", apks = part.paths.len());
    let parts = std::slice::from_ref(part);
    match store.install_parts_observed(parts, running, None, observer) {
        Ok(all) => match &all[..] {
            [r] => Response::Installed(installed(r)),
            _ => Response::error(ErrorCode::Internal, "not one package was installed"),
        },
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
    observer: &dyn InstallObserver,
) -> Result<Vec<InstallOutcome>, Box<Response>> {
    info!("install_started", packages = parts.len());
    match store.install_parts_observed(parts, running, Some(installer), observer) {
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
    let r = uninstall_with(
        &ctx.store,
        &ctx.supervisor,
        &ctx.layout.root,
        package,
        keep_data,
    );
    if matches!(r, Response::Uninstalled) {
        crate::microg::install_after_removal(&ctx.store, &ctx.supervisor, package);
    }
    r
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
    // Not while its data is being saved or restored; and what a restore that
    // was cut off left goes with the data (ADR 0263).
    let _claim = match supervisor.backups().claim(package, Purpose::Change) {
        Ok(c) => c,
        Err((code, message)) => return Response::error(code, message),
    };
    let layout = crate::Layout::new(root.to_path_buf());
    if let Err((code, message)) = crate::backup::settle(&layout, package) {
        return Response::error(code, message);
    }
    // Android stops an app it uninstalls.
    if let Some(r) = stop_and_wait_on(supervisor, package, "uninstalled", StopCause::Stopped) {
        return r;
    }
    let started = std::time::Instant::now();
    // No start gets in between any more: one that did before is stopped.
    let end = |record: &PackageRecord| {
        if supervisor.is_running(package)
            && let Some(Response::Error { message, .. }) =
                stop_and_wait_on(supervisor, package, "uninstalled", StopCause::Stopped)
        {
            return Err(andruna_pkg::Error::new(Code::Busy, message));
        }
        // Data that is kept is worth the time a browser takes to save it.
        let grace = if keep_data {
            BROWSER_SAVES
        } else {
            Duration::ZERO
        };
        if let Err((_, e)) = crate::backup::end_container(record, grace) {
            // What it holds goes later.
            warn!("uninstall_process_left", package = package, error = e);
        }
        Ok(())
    };
    match store.uninstall_after(package, keep_data, end) {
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
            if !keep_data && store.data_dir(package).exists() {
                warn!(
                    "uninstall_data_left",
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
                forget_window_and_missing(supervisor, &layout, package);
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

/// What an uninstall that kept the data of `package` left elsewhere goes with
/// that data, when the user has it deleted for an older version. Done when
/// it returns: the new app may make keys of its own at once.
pub fn forget_kept_data(supervisor: &crate::supervisor::Supervisor, package: &str) {
    info!("kept_data_deleted", package = package);
    forget_window_and_missing(supervisor, supervisor.layout(), package);
    supervisor.keystore().forget_package(package);
}

fn forget_window_and_missing(
    supervisor: &crate::supervisor::Supervisor,
    layout: &crate::Layout,
    package: &str,
) {
    if let Err(e) = supervisor.windows().forget_settings(package) {
        warn!(
            "window_settings_not_forgotten",
            package = package,
            error = e
        );
    }
    forget_missing(layout, package);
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
    if supervisor.stop_for(package, cause).is_err() {
        // Nothing to stop.
        return None;
    }
    let until = Instant::now() + STOP_WAIT;
    while supervisor.is_running(package) {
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

/// How long the browser of an app may save what it has when the app is
/// uninstalled and its data kept.
const BROWSER_SAVES: Duration = Duration::from_secs(5);

/// How long files that something still holds are tried again when data is
/// cleared: a virus scanner or the search index lets go of them soon.
const CLEAR_WAIT: Duration = Duration::from_secs(3);

/// [`empty_dir`] of all of `data`, again and again for [`CLEAR_WAIT`] while
/// something stays.
fn empty_all(data: &Path) -> Emptied {
    let until = Instant::now() + CLEAR_WAIT;
    let mut freed = 0;
    loop {
        let r = empty_dir(data, data);
        freed += r.freed;
        if r.failed == 0 || Instant::now() > until {
            return Emptied { freed, ..r };
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The app's shared storage in its data directory: where
/// `Environment.getExternalStorageDirectory()` leads, and where apps that
/// write by the fixed path wrote.
const EXTERNAL_STORAGE: [&str; 2] = [crate::documents::shared::DIR, "storage/emulated/0"];

/// The cache directories of `package` in its data directory (the guest
/// tree mounted as `/`): `cache` and `code_cache` of its credential and
/// device protected data (`/data/user/0`, `/data/user_de/0`, as
/// java/services `Packages` sets them) and its external cache
/// (`getExternalCacheDir()`).
pub fn cache_dirs(data: &Path, package: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for base in ["user", "user_de"] {
        let app = data.join("data").join(base).join("0").join(package);
        out.push(app.join("cache"));
        out.push(app.join("code_cache"));
    }
    for shared in EXTERNAL_STORAGE {
        let app = data.join(shared).join("Android").join("data").join(package);
        out.push(app.join("cache"));
    }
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

/// Deletes the contents of `dir`, which is an app's `data` directory or in
/// it, not `dir` itself (it keeps its security descriptor; what is created
/// in it later inherits it). Links are deleted, never followed, and when
/// `dir` or a directory above it is one, nothing is deleted ([`HeldDir`]).
/// A missing `dir` is empty.
pub fn empty_dir(data: &Path, dir: &Path) -> Emptied {
    let mut r = Emptied::default();
    let held = match HeldDir::open(data, dir) {
        Ok(Some(h)) => h,
        Ok(None) => return r,
        Err(e) => {
            r.failed = 1;
            r.first_error = Some(format!("{}: {e}", dir.display()));
            return r;
        }
    };
    let fail = |r: &mut Emptied, at: &Path, e: std::io::Error| {
        r.failed += 1;
        r.first_error
            .get_or_insert_with(|| format!("{}: {e}", at.display()));
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            fail(&mut r, dir, e);
            return r;
        }
    };
    for e in entries {
        let e = match e {
            Ok(e) => e,
            Err(e) => {
                fail(&mut r, dir, e);
                break;
            }
        };
        if e.file_name() == held.name() {
            continue;
        }
        let p = e.path();
        let meta = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                fail(&mut r, &p, e);
                continue;
            }
        };
        let size = if meta.is_dir() && !meta.is_symlink() {
            tree_size(&p)
        } else {
            meta.len()
        };
        let res = if meta.is_dir() && !meta.is_symlink() {
            std::fs::remove_dir_all(&p)
        } else if std::os::windows::fs::FileTypeExt::is_symlink_dir(&meta.file_type()) {
            // A directory link: remove the link only.
            std::fs::remove_dir(&p)
        } else {
            std::fs::remove_file(&p)
        };
        match res {
            Ok(()) => r.freed += size,
            Err(e) => fail(&mut r, &p, e),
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

/// The package's missing-function counters go with its data. After
/// `reset_package_in_framework`, from which on the system server's counts of
/// before are not taken any more.
fn forget_missing(layout: &crate::Layout, package: &str) {
    if let Err(e) = crate::diagnostics::forget(&layout.diagnostics_dir(), package) {
        warn!(
            "missing_functions_not_forgotten",
            package = package,
            error = e
        );
    }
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
    let Some(record) = ctx.store.get(package) else {
        return Response::error(
            ErrorCode::NotInstalled,
            format!("{package} is not installed"),
        );
    };
    let _claim = match ctx.supervisor.backups().claim(package, Purpose::Change) {
        Ok(c) => c,
        Err((code, message)) => return Response::error(code, message),
    };
    if let Err((code, message)) = crate::backup::settle(&ctx.layout, package) {
        return Response::error(code, message);
    }
    let started = Instant::now();
    let data = ctx.store.data_dir(package);
    let result = if cache_only {
        let mut all = Emptied::default();
        for d in cache_dirs(&data, package) {
            let r = empty_dir(&data, &d);
            all.freed += r.freed;
            all.failed += r.failed;
            all.first_error = all.first_error.or(r.first_error);
        }
        all
    } else {
        // From before the stop until the data is gone: a process that
        // started in between would keep some of it (ADR 0262).
        let _held = ctx.store.hold_starts(package);
        if let Some(r) = stop_and_wait(ctx, package, "cleared", StopCause::DataCleared) {
            return r;
        }
        // Its browser outlives it for a moment and holds files of the data;
        // nothing it would save is wanted.
        if let Err((code, message)) = crate::backup::end_container(&record, Duration::ZERO) {
            return Response::error(code, message);
        }
        let r = empty_all(&data);
        ctx.supervisor.documents().forget_package(package);
        ctx.supervisor.reset_package_in_framework(package, false);
        forget_missing(&ctx.layout, package);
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
    /// What a restore that was cut off left is settled first (ADR 0263).
    fn before_change(&self, package: &str) -> Result<(), String> {
        crate::backup::settle(&self.layout, package).map_err(|(_, m)| m)
    }

    fn installed(&self, p: &andruna_pkg::hooks::InstalledPackage<'_>) -> Result<(), String> {
        let salt =
            crate::appcontainer::Salt::parse(&p.record.install_salt).map_err(|e| e.to_string())?;
        crate::appcontainer::install(&self.layout, &p.record.package, &salt)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn removed(&self, record: &PackageRecord, _keep_data: bool) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str) -> Self {
            let d =
                std::env::temp_dir().join(format!("andruna-clear-{name}-{}", std::process::id()));
            fs::create_dir_all(d.join("data/a.b/data/user/0/a.b/cache/sub")).unwrap();
            fs::create_dir_all(d.join("other/a.b/cache")).unwrap();
            fs::write(d.join("other/keep.txt"), b"keep").unwrap();
            fs::write(d.join("other/a.b/cache/keep.txt"), b"keep").unwrap();
            Self(d)
        }

        fn data(&self) -> PathBuf {
            self.0.join("data").join("a.b")
        }

        fn cache(&self) -> PathBuf {
            cache_dirs(&self.data(), "a.b").remove(0)
        }

        /// A junction needs no privilege, so an app could have made it.
        fn link(&self, at: &Path, to: &str) {
            let o = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(at.to_str().unwrap().replace('/', "\\"))
                .arg(self.0.join(to).to_str().unwrap().replace('/', "\\"))
                .output()
                .unwrap();
            assert!(o.status.success(), "{o:?}");
        }

        fn others_are_there(&self) {
            assert!(self.0.join("other/keep.txt").exists());
            assert!(self.0.join("other/a.b/cache/keep.txt").exists());
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_directory_is_emptied_and_stays() {
        let t = Tree::new("empty");
        let c = t.cache();
        assert_eq!(empty_dir(&t.data(), &c.join("none")), Emptied::default());
        fs::write(c.join("a"), [0; 10]).unwrap();
        fs::write(c.join("sub/b"), [0; 5]).unwrap();
        // A link in it goes, not what it leads to.
        t.link(&c.join("link"), "other");
        let r = empty_dir(&t.data(), &c);
        assert_eq!((r.failed, r.first_error), (0, None));
        assert!(r.freed >= 15);
        assert_eq!(fs::read_dir(&c).unwrap().count(), 0);
        // Again, with nothing in it; then all of the data.
        assert_eq!(empty_dir(&t.data(), &c), Emptied::default());
        assert_eq!(empty_dir(&t.data(), &t.data()).failed, 0);
        assert_eq!(fs::read_dir(t.data()).unwrap().count(), 0);
        t.others_are_there();
    }

    #[test]
    fn the_external_cache_is_cleared_and_files_beside_it_stay() {
        let t = Tree::new("external");
        let mut files = Vec::new();
        // By name, as apps see them: a changed constant must not pass.
        for shared in ["sdcard", "storage/emulated/0"] {
            let app = t.data().join(shared).join("Android/data/a.b");
            fs::create_dir_all(app.join("cache/images")).unwrap();
            fs::create_dir_all(app.join("files")).unwrap();
            fs::write(app.join("cache/images/1.jpg"), [0; 7]).unwrap();
            fs::write(app.join("files/keep"), b"keep").unwrap();
            files.push(app);
        }
        let freed: u64 = cache_dirs(&t.data(), "a.b")
            .iter()
            .map(|d| empty_dir(&t.data(), d).freed)
            .sum();
        assert_eq!(freed, 14);
        for app in files {
            assert!(!app.join("cache/images").exists(), "{app:?}");
            assert!(app.join("files/keep").exists(), "{app:?}");
        }
    }

    #[test]
    fn a_link_in_the_place_of_a_directory_is_not_followed() {
        // The cache itself, the app's directory above it, the data.
        let t = Tree::new("links");
        let cache = t.cache();
        let app = cache.parent().unwrap().to_path_buf();
        for (at, to) in [
            (cache.clone(), "other"),
            (app.parent().unwrap().to_path_buf(), "other"),
            (t.data(), "other"),
        ] {
            fs::remove_dir_all(&at).unwrap();
            t.link(&at, to);
            let dir = if at == t.data() {
                t.data()
            } else {
                cache.clone()
            };
            let r = empty_dir(&t.data(), &dir);
            assert_eq!((r.freed, r.failed), (0, 1), "{at:?}: {r:?}");
            t.others_are_there();
            assert_eq!(fs::read_dir(t.0.join("other")).unwrap().count(), 2);
            fs::remove_dir(&at).unwrap();
            fs::create_dir_all(&cache).unwrap();
        }
    }

    /// The links apps make through lx (ADR 0275), which Windows does not
    /// follow and reports with an error of its own.
    #[test]
    fn a_link_of_lx_is_deleted_and_never_followed() {
        use andruna_lx::fs::{mount, symlinkat};
        use andruna_lx::linux::fcntl::AT_FDCWD;
        let t = Tree::new("lx-links");
        mount::mount("/lx-links", &t.0).unwrap();
        let link = |at: &Path, to: &str| {
            let at = at.strip_prefix(&t.0).unwrap().to_str().unwrap();
            let at = format!("/lx-links/{}", at.replace('\\', "/"));
            symlinkat(to.as_bytes(), AT_FDCWD, at.as_bytes()).unwrap();
        };
        let c = t.cache();
        link(&c.join("dir"), "/lx-links/other");
        link(&c.join("sub/file"), "/lx-links/other/keep.txt");
        link(&c.join("none"), "missing");
        let r = empty_dir(&t.data(), &c);
        assert_eq!((r.failed, r.first_error), (0, None));
        assert_eq!(fs::read_dir(&c).unwrap().count(), 0);
        t.others_are_there();
        // A backup counts one, saves the file beside it and goes on.
        struct Saved(Vec<String>);
        impl andruna_backup::walk::Visitor for Saved {
            fn dir(&mut self, _: &andruna_backup::archive::Entry) -> andruna_backup::Result<()> {
                Ok(())
            }
            fn file(
                &mut self,
                e: &andruna_backup::archive::Entry,
                _: u64,
                _: &mut fs::File,
            ) -> andruna_backup::Result<()> {
                self.0.push(e.path.join("/"));
                Ok(())
            }
        }
        let files = c.with_file_name("files");
        fs::create_dir(&files).unwrap();
        fs::write(files.join("own"), b"own").unwrap();
        link(&files.join("current"), "/lx-links/other");
        let choice = andruna_backup::walk::Choice {
            package: "a.b",
            rules: &andruna_pkg::backup_rules::Rules::default(),
        };
        let mut saved = Saved(Vec::new());
        let none = &andruna_backup::NoObserver;
        let w = andruna_backup::walk::walk(&t.data(), choice, &mut saved, none).unwrap();
        assert_eq!((w.skipped, saved.0), (1, vec!["files/own".to_string()]));
        // In the place of the directory, and of the one above it.
        for at in [c.clone(), c.parent().unwrap().to_path_buf()] {
            fs::remove_dir_all(&at).unwrap();
            link(&at, "/lx-links/other/a.b");
            let r = empty_dir(&t.data(), &c);
            assert_eq!((r.freed, r.failed), (0, 1), "{at:?}: {r:?}");
            let e = HeldDir::open(&t.data(), &c).err().unwrap();
            assert!(andruna_pkg::held::leads_out(&e), "{e}");
            assert!(HeldDir::create(&t.data(), &c).is_err());
            t.others_are_there();
            fs::remove_file(&at).unwrap();
            fs::create_dir_all(&c).unwrap();
        }
    }

    #[test]
    fn a_directory_being_emptied_cannot_be_replaced() {
        let t = Tree::new("held");
        let c = t.cache();
        fs::remove_dir(c.join("sub")).unwrap();
        let held = HeldDir::open(&t.data(), &c).unwrap().unwrap();
        let app = c.parent().unwrap();
        assert!(fs::rename(&c, app.join("moved")).is_err());
        assert!(fs::rename(app, app.with_file_name("moved")).is_err());
        assert!(fs::remove_dir(&c).is_err());
        assert!(fs::remove_file(c.join(held.name())).is_err());
        drop(held);
        assert_eq!(fs::read_dir(&c).unwrap().count(), 0);
    }
}
