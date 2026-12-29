//! `andruna-sysd`: the Andruna system server.
//!
//! One sysd runs per user and Windows session
//! ([architecture](../../docs/spec/02-architecture.md#processes)). This is
//! the skeleton of the process: lifetime, logging, the launcher pipe, and
//! supervision of host processes. Binder, the system services and the
//! compositor are added in their phases.
//!
//! - Single instance: a named mutex in the session namespace
//!   (`Local\Andruna.sysd.<user SID>.<instance>`); a second sysd exits with
//!   [`EXIT_ALREADY_RUNNING`].
//! - Headless: no console (windows subsystem) and one hidden top-level
//!   window that receives logoff notifications ([`sys::create_control_window`]).
//! - Logs: `%LOCALAPPDATA%\Andruna\logs\sysd.log`, rotated ([`log`]).
//! - Lifetime: exits after [`DEFAULT_IDLE_TIMEOUT`] with no client
//!   connected and no app running; the system server, servicemanager and
//!   andruna_inputd stop with it ([`activity`], ADR 0132).
//! - Pipe: the launcher protocol of `andruna-ipc` ([`server`]).
//! - Apps: `andruna-app --host` per package, created suspended in the
//!   package's AppContainer and a kill-on-close job, with the boot image
//!   view mapped before it runs ([`supervisor`], [`apps`]). The
//!   `--host` mode of sysd itself ([`host`]) is the earlier placeholder
//!   and is no longer started.

pub mod accounts;
pub mod activity;
pub mod alarms;
pub mod app_installs;
pub mod app_network;
pub mod app_proxy;
pub mod appcontainer;
pub mod apps;
pub mod auto_time;
pub mod backup;
pub mod binder;
pub mod bluetooth;
pub mod broker;
pub mod chooser;
pub mod clipboard;

pub mod contacts;
pub mod diagnostics;
pub mod dialogs;
pub mod documents;
pub mod downloads;
pub mod drag;
pub mod drive;

pub mod cacerts;
pub mod calendar;
pub mod camera_source;
pub mod checkin;
pub mod events;
pub mod exits;
pub mod features;
pub mod file_writer;
pub mod framework;
pub mod gms;
pub mod hardening;
pub mod hello;
pub mod host;
pub mod identity;
pub mod ime;
pub mod input;
pub mod installer_source;
pub mod installs;
pub mod keystore;
pub mod l10n;
pub mod links;
pub mod locales;
pub mod location;
pub mod log;
pub mod media;
pub mod memory;
pub mod microg;
pub mod network;
pub mod notifications;
pub mod packages;
pub mod passkey;
pub mod passwords;
pub mod pending_resets;
pub mod permissions;
pub mod pictures;
pub mod pkg;
pub mod power;
pub mod print;
pub mod process_limits;
pub mod processes;
pub mod protection;
pub mod proxy;
pub mod regwatch;
pub mod running;
pub mod runtime;
pub mod secret_file;
pub mod serial;
pub mod server;
pub mod share;
pub mod shared_media;
pub mod shortcuts;
pub mod site_links;
pub mod speech;
pub mod state_file;
pub mod supervisor;
mod sys;
pub mod task_windows;
pub mod uninstall;
pub mod uri;
pub mod user_folders;
pub mod vulkan;
pub mod wifi;
pub mod wifi_join;
pub mod winrt;
pub mod wm;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{DEFAULT_INSTANCE, Endpoint, PipeListener, PipeSecurity};

pub use activity::Activity;
pub use server::{Context, Server};
pub use supervisor::Supervisor;

/// Idle time after which sysd exits: the time after the last app ended
/// (and the last client disconnected) during which the next app still
/// starts with the system server running (ADR 0132).
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

/// Test-only override of the idle timeout, in milliseconds, honored only
/// with a development or test root (`--root`): the launcher starts sysd
/// without `--idle-timeout-ms`, and its tests need a short timeout.
pub const IDLE_TIMEOUT_ENV: &str = "ANDRUNA_TEST_IDLE_TIMEOUT_MS";

pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_ALREADY_RUNNING: i32 = 3;
pub const EXIT_STARTUP_FAILED: i32 = 4;
/// `--prepare-runtime`: too little free disk space for the boot image
/// (installer/andruna.nsi shows `RuntimeNoSpace`).
pub const EXIT_NO_SPACE: i32 = 5;
/// `--prepare-runtime`: too little memory to write the boot image
/// (installer/andruna.nsi shows `RuntimeNoMemory`).
pub const EXIT_NO_MEMORY: i32 = 6;

/// Set by [`Layout::forbid_current_user`].
static CURRENT_USER_FORBIDDEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The data directory tree ([file layout](../../docs/spec/02-architecture.md#data-on-disk)).
#[derive(Clone, Debug)]
pub struct Layout {
    /// `%LOCALAPPDATA%\Andruna`
    pub root: PathBuf,
}

impl Layout {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// `%LOCALAPPDATA%\Andruna` of the current user. Refused in this
    /// crate's unit tests and after [`Layout::forbid_current_user`], so a
    /// test never writes into the user's real data.
    pub fn for_current_user() -> std::io::Result<Self> {
        if cfg!(test) || CURRENT_USER_FORBIDDEN.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "a test may not use the current user's Andruna data; use a private root",
            ));
        }
        Ok(Self::new(sys::local_app_data()?.join("Andruna")))
    }

    /// Makes every later [`Layout::for_current_user`] in this process fail.
    /// Tests call it (through their private-root helper) before anything
    /// else, so nothing they run can reach the user's real data.
    pub fn forbid_current_user() {
        CURRENT_USER_FORBIDDEN.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Installed packages: `app\<package>\`.
    pub fn app_dir(&self) -> PathBuf {
        self.root.join("app")
    }

    /// The icons of apps' own shortcuts ([`crate::shortcuts`]).
    pub fn shortcuts_dir(&self) -> PathBuf {
        self.root.join("shortcuts")
    }

    /// Missing-function counters: `diagnostics\<package>.missing`.
    pub fn diagnostics_dir(&self) -> PathBuf {
        self.root.join("diagnostics")
    }
}

/// How sysd was asked to run.
#[derive(Debug)]
pub enum Mode {
    Server(ServerConfig),
    /// The placeholder host process for one package.
    Host {
        root: Option<PathBuf>,
        package: String,
        /// The activity to start (`--activity`), when not the launcher one.
        activity: Option<String>,
    },
    /// Grants the runtime capability on the install directory and writes the
    /// boot image (the installer's step; [`runtime`]).
    PrepareRuntime {
        root: Option<PathBuf>,
    },
    /// Deletes every keystore key of the current user from the key storage
    /// providers (the uninstaller's step when the user removes Andruna's
    /// data; [`andruna_keystore::backend::remove_all_keys`]).
    RemoveKeystoreKeys,
    /// Deletes every AppContainer profile of the data directory (the
    /// uninstaller's step when the user removes Andruna's data;
    /// [`appcontainer::ledger::remove_all`], ADR 0162).
    RemoveProfiles {
        root: Option<PathBuf>,
    },
    /// Runs the profile ledger's reconcile now
    /// ([`appcontainer::ledger::reconcile`], ADR 0162).
    ReconcileProfiles {
        root: Option<PathBuf>,
    },
    /// Waits for the end of standard input (sysd's end), then puts the PC
    /// back on its own Wi-Fi network if sysd did not ([`wifi_join`], ADR
    /// 0267).
    SettleWifi {
        root: Option<PathBuf>,
    },
    /// Lets Windows' voices speak for the sysd that started it
    /// ([`speech::helper`], ADR 0287).
    Speech,
    /// Ends this user's processes whose executable is in the folder (the
    /// installer's and uninstaller's step; [`uninstall::stop_processes_in`]).
    StopFolder(PathBuf),
    /// Removes the registrations that point into the install folder (the
    /// uninstaller's step; [`uninstall::remove_registrations`]).
    RemoveRegistrations(PathBuf),
}

#[derive(Debug)]
pub struct ServerConfig {
    pub instance: String,
    /// Data root; the user's `%LOCALAPPDATA%\Andruna` when not given.
    pub root: Option<PathBuf>,
    pub idle_timeout: Duration,
    /// Inherited event handle to signal once the pipe accepts clients.
    pub ready_event: Option<usize>,
    /// The app host executable; `andruna-app.exe` next to sysd when not
    /// given.
    pub app_exe: Option<PathBuf>,
    /// The ART root; `art` next to the app host when not given.
    pub art_root: Option<PathBuf>,
    /// `--test-dialogs`: clients may queue system dialogs with
    /// `RequestDialog` (tests and measurements; never in the product).
    pub test_dialogs: bool,
    /// `--drive`: the background driver's pipe (ADR 0164), for
    /// development tools and tests; also `ANDRUNA_DRIVE=1`. Off by
    /// default.
    pub drive: bool,
}

pub const USAGE: &str = "\
usage: andruna-sysd [--instance <name>] [--root <dir>] [--idle-timeout-ms <n>] [--ready-event <handle>]
                    [--app-exe <andruna-app.exe>] [--art-root <dir>] [--test-dialogs] [--drive]
       andruna-sysd --host <package> [--activity <name>] [--root <dir>]
       andruna-sysd --prepare-runtime [--root <dir>]
       andruna-sysd --remove-keystore-keys
       andruna-sysd --remove-profiles [--root <dir>]
       andruna-sysd --reconcile-profiles [--root <dir>]
       andruna-sysd --settle-wifi [--root <dir>]
       andruna-sysd --speech
       andruna-sysd --stop-folder <install dir>
       andruna-sysd --remove-registrations <install dir>";

/// Parses the command line (without the program name).
pub fn parse_args(args: &[String]) -> Result<Mode, String> {
    let mut instance = DEFAULT_INSTANCE.to_string();
    let mut root = None;
    let mut idle_timeout = DEFAULT_IDLE_TIMEOUT;
    let mut ready_event = None;
    let mut host = None;
    let mut activity = None;
    let mut app_exe = None;
    let mut art_root = None;
    let mut prepare_runtime = false;
    let mut profiles: Option<&str> = None;
    let mut test_dialogs = false;
    let mut drive = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("`{a}` needs a value"))
        };
        match a.as_str() {
            "--instance" => {
                instance = value()?;
                if !andruna_ipc::pipe::is_valid_instance(&instance) {
                    return Err(format!("invalid instance name `{instance}`"));
                }
            }
            "--root" => root = Some(PathBuf::from(value()?)),
            "--app-exe" => app_exe = Some(PathBuf::from(value()?)),
            "--art-root" => art_root = Some(PathBuf::from(value()?)),
            "--idle-timeout-ms" => {
                let v = value()?;
                let ms: u64 = v
                    .parse()
                    .map_err(|_| format!("invalid --idle-timeout-ms `{v}`"))?;
                idle_timeout = Duration::from_millis(ms);
            }
            "--ready-event" => {
                let v = value()?;
                ready_event = Some(
                    v.parse()
                        .map_err(|_| format!("invalid --ready-event `{v}`"))?,
                );
            }
            "--host" => {
                let p = value()?;
                if !andruna_ipc::is_valid_package_name(&p) {
                    return Err(format!("invalid package name `{p}`"));
                }
                host = Some(p);
            }
            "--activity" => {
                let a = value()?;
                if !andruna_ipc::is_valid_activity_name(&a) {
                    return Err(format!("invalid activity name `{a}`"));
                }
                activity = Some(a);
            }
            "--prepare-runtime" => prepare_runtime = true,
            "--remove-profiles" | "--reconcile-profiles" | "--settle-wifi" => {
                profiles = Some(a.as_str());
            }
            "--remove-keystore-keys" => {
                if args.len() != 1 {
                    return Err("--remove-keystore-keys takes no other argument".into());
                }
                return Ok(Mode::RemoveKeystoreKeys);
            }
            speech::helper::ARGUMENT => {
                if args.len() != 1 {
                    return Err(format!("{a} takes no other argument"));
                }
                return Ok(Mode::Speech);
            }
            "--stop-folder" | "--remove-registrations" => {
                if args.len() != 2 {
                    return Err(format!("{a} takes only the install folder"));
                }
                let dir = PathBuf::from(value()?);
                if !dir.is_absolute() {
                    return Err(format!("{a} needs an absolute folder"));
                }
                return Ok(if a == "--stop-folder" {
                    Mode::StopFolder(dir)
                } else {
                    Mode::RemoveRegistrations(dir)
                });
            }
            "--test-dialogs" => test_dialogs = true,
            "--drive" => drive = true,
            other => return Err(format!("unexpected argument `{other}`")),
        }
    }
    if let Some(p) = profiles {
        if host.is_some() || prepare_runtime {
            return Err(format!("{p} takes only --root"));
        }
        return Ok(match p {
            "--remove-profiles" => Mode::RemoveProfiles { root },
            "--settle-wifi" => Mode::SettleWifi { root },
            _ => Mode::ReconcileProfiles { root },
        });
    }
    if prepare_runtime {
        if host.is_some() {
            return Err("--prepare-runtime and --host exclude each other".into());
        }
        return Ok(Mode::PrepareRuntime { root });
    }
    Ok(match host {
        Some(package) => Mode::Host {
            root,
            package,
            activity,
        },
        None => Mode::Server(ServerConfig {
            instance,
            root,
            idle_timeout,
            ready_event,
            app_exe,
            art_root,
            test_dialogs,
            drive,
        }),
    })
}

fn layout(root: Option<PathBuf>) -> std::io::Result<Layout> {
    match root {
        Some(r) => Ok(Layout::new(r)),
        None => Layout::for_current_user(),
    }
}

/// Runs sysd with the given command line and returns the exit code.
pub fn main_with_args(args: &[String]) -> i32 {
    std::panic::set_hook(Box::new(|p| {
        error!("panic", detail = p);
    }));
    sys::make_std_handles_private();
    match parse_args(args) {
        Err(e) => {
            eprintln!("andruna-sysd: {e}\n{USAGE}");
            EXIT_USAGE
        }
        Ok(Mode::Host {
            root,
            package,
            activity,
        }) => match layout(root) {
            Ok(l) => host::run(&l, &package, activity.as_deref()),
            Err(_) => EXIT_STARTUP_FAILED,
        },
        Ok(Mode::PrepareRuntime { root }) => prepare_runtime(root),
        Ok(Mode::RemoveKeystoreKeys) => remove_keystore_keys(),
        Ok(Mode::RemoveProfiles { root }) => profiles_command(root, true),
        Ok(Mode::ReconcileProfiles { root }) => profiles_command(root, false),
        Ok(Mode::SettleWifi { root }) => match layout(root) {
            Ok(l) => wifi_join::watch(&l.root),
            Err(_) => EXIT_STARTUP_FAILED,
        },
        Ok(Mode::Speech) => speech::run_helper(),
        Ok(Mode::StopFolder(dir)) => stop_folder(&dir),
        Ok(Mode::RemoveRegistrations(dir)) => remove_registrations(&dir),
        Ok(Mode::Server(cfg)) => run_server(cfg),
    }
}

/// `--stop-folder <dir>`: run by the installer and the uninstaller before
/// they replace or remove the install folder. Writes what it did to
/// stdout; a process that is still there is a failure.
fn stop_folder(dir: &std::path::Path) -> i32 {
    use std::io::Write;
    let mut out = std::io::stdout();
    let stopped = uninstall::stop_processes_in(dir);
    // The watcher of a joined Wi-Fi network was one of them (ADR 0267).
    if let Ok(l) = layout(None)
        && let Err(e) = wifi_join::settle(&l.root)
    {
        let _ = writeln!(out, "Wi-Fi not put back: {e}");
    }
    match stopped {
        Ok(r) => {
            for (pid, image) in &r.stopped {
                let _ = writeln!(out, "stopped: {pid} {}", image.display());
            }
            for (pid, image) in &r.failed {
                let _ = writeln!(out, "still running: {pid} {}", image.display());
            }
            if r.failed.is_empty() {
                EXIT_OK
            } else {
                EXIT_STARTUP_FAILED
            }
        }
        Err(e) => {
            let _ = writeln!(out, "processes not listed: {e}");
            EXIT_STARTUP_FAILED
        }
    }
}

/// `--remove-registrations <dir>`: run by the uninstaller before it
/// removes the install folder. Writes what it removed to stdout; a
/// registration that cannot be removed is a failure.
fn remove_registrations(dir: &std::path::Path) -> i32 {
    use std::io::Write;
    let mut out = std::io::stdout();
    let r = match uninstall::Registrations::for_current_user() {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(out, "no Start menu folder: {e}");
            return EXIT_STARTUP_FAILED;
        }
    };
    let mut removed = uninstall::remove_registrations(dir, &r);
    // The task that starts sysd for alarms (ADR 0234).
    let task = Endpoint::for_current_user(DEFAULT_INSTANCE)
        .and_then(|e| alarms::remove_task(dir, &e.user().to_string_sid()));
    match task {
        Ok(true) => {
            let _ = writeln!(out, "removed: the alarm task");
        }
        Ok(false) => {}
        Err(e) => removed.failed.push(format!("the alarm task: {e}")),
    }
    let _ = writeln!(
        out,
        "removed: {} uninstall entries, {} link schemes, {} shortcuts, {} notification keys",
        removed.uninstall_entries.len(),
        removed.schemes.len(),
        removed.shortcuts.len(),
        removed.notification_keys.len()
    );
    for f in &removed.failed {
        let _ = writeln!(out, "not removed: {f}");
    }
    if removed.failed.is_empty() {
        EXIT_OK
    } else {
        EXIT_STARTUP_FAILED
    }
}

/// `--remove-keystore-keys`: run by the uninstaller when the user removes
/// Andruna's data, after it stopped this user's sysd (which would otherwise
/// create a new wrapping key when it opens the keystore) and before it
/// removes the data folder. Writes what it did to stdout (the uninstaller's
/// details) and not to the log, whose folder goes next. Nothing to remove
/// is success; a key that cannot be deleted is a failure.
fn remove_keystore_keys() -> i32 {
    use std::io::Write;
    let mut out = std::io::stdout();
    match andruna_keystore::backend::remove_all_keys() {
        Ok(r) => {
            let tpm = if r.tpm_present {
                r.tpm.to_string()
            } else {
                "no TPM".to_string()
            };
            let _ = writeln!(
                out,
                "keystore keys removed: TPM {tpm}, software {}",
                r.software
            );
            for (kind, name, e) in &r.failed {
                let _ = writeln!(out, "not removed: {name} ({kind:?}): {e}");
            }
            if r.failed.is_empty() {
                EXIT_OK
            } else {
                EXIT_STARTUP_FAILED
            }
        }
        Err(e) => {
            let _ = writeln!(out, "keystore keys not removed: {e}");
            EXIT_STARTUP_FAILED
        }
    }
}

/// `--remove-profiles`: run by the uninstaller when the user removes
/// Andruna's data, after it stopped sysd and before it removes the data
/// folder: deletes every AppContainer profile of the data directory (its
/// ledger's, and those of its installed packages). `--reconcile-profiles`:
/// the reconcile sysd runs at start (ADR 0162). Both write what they did
/// to stdout; a profile that cannot be deleted is a failure.
fn profiles_command(root: Option<PathBuf>, remove: bool) -> i32 {
    use std::io::Write;
    let mut out = std::io::stdout();
    let layout = match layout(root) {
        Ok(l) => l,
        Err(_) => return EXIT_STARTUP_FAILED,
    };
    let user = match appcontainer::ledger::Ledger::user() {
        Ok(u) => u,
        Err(e) => {
            let _ = writeln!(out, "profile ledger unavailable: {e}");
            return EXIT_STARTUP_FAILED;
        }
    };
    let r = if remove {
        appcontainer::ledger::remove_all(
            &layout.root,
            &user,
            &mut appcontainer::ledger::delete_profile,
        )
    } else {
        let local = appcontainer::ledger::Ledger::local(&layout.root);
        appcontainer::ledger::reconcile(
            &user,
            Some((&layout.root, &local)),
            appcontainer::ledger::GRACE,
            &|_| true,
            &mut appcontainer::ledger::delete_profile,
        )
    };
    let _ = writeln!(
        out,
        "AppContainer profiles of {}: {} deleted, {} kept, {} failed ({:.0} ms)",
        layout.root.display(),
        r.deleted.len(),
        r.kept,
        r.failed.len(),
        r.ms
    );
    for (e, err) in &r.failed {
        let _ = writeln!(out, "not deleted: {} ({}): {err}", e.profile, e.package);
    }
    if r.failed.is_empty() {
        EXIT_OK
    } else {
        EXIT_STARTUP_FAILED
    }
}

/// `--prepare-runtime`: run by the installer after it copied the files.
fn prepare_runtime(root: Option<PathBuf>) -> i32 {
    let layout = match layout(root) {
        Ok(l) => l,
        Err(_) => return EXIT_STARTUP_FAILED,
    };
    let _ = log::init(&layout.logs_dir(), "sysd");
    let Some(rt) = runtime::Runtime::beside_exe() else {
        error!(
            "prepare_runtime_failed",
            error = "andruna-app.exe or art\\ is not next to andruna-sysd.exe"
        );
        return EXIT_STARTUP_FAILED;
    };
    match runtime::prepare(&rt, &layout, runtime::Origin::Installer) {
        Ok(()) => EXIT_OK,
        Err(e) => {
            error!("prepare_runtime_failed", error = e);
            prepare_exit_code(&e)
        }
    }
}

/// The exit code of `--prepare-runtime` for a failure: the installer tells
/// the user about space and memory, which they can do something about.
fn prepare_exit_code(e: &runtime::PrepareError) -> i32 {
    match e {
        runtime::PrepareError::NoSpace(_) => EXIT_NO_SPACE,
        runtime::PrepareError::NoMemory(_) => EXIT_NO_MEMORY,
        _ => EXIT_STARTUP_FAILED,
    }
}

fn run_server(mut cfg: ServerConfig) -> i32 {
    if cfg.root.is_some()
        && let Some(ms) = std::env::var(IDLE_TIMEOUT_ENV)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
    {
        cfg.idle_timeout = Duration::from_millis(ms);
    }
    // Development and tests only, like the idle timeout above: a fixed
    // locale list in place of Windows' languages (scripted app runs).
    let fixed_locales = match std::env::var(locales::TEST_ENV) {
        Ok(v) if cfg.root.is_some() && !v.trim().is_empty() => Some(locales::set_fixed(&v)),
        _ => None,
    };
    let layout = match layout(cfg.root.clone()) {
        Ok(l) => l,
        Err(_) => return EXIT_STARTUP_FAILED,
    };
    let _ = log::init(&layout.logs_dir(), "sysd");
    info!(
        "starting",
        version = env!("CARGO_PKG_VERSION"),
        instance = cfg.instance,
        root = layout.root.display(),
        idle_timeout_ms = cfg.idle_timeout.as_millis()
    );
    match fixed_locales {
        Some(Some(tags)) => info!("locales_fixed", locales = tags.join(",")),
        Some(None) => warn!(
            "locales_not_fixed",
            reason = format!("{} names no locale", locales::TEST_ENV)
        ),
        None => {}
    }
    match serve(&cfg, layout) {
        Ok(code) => code,
        Err(e) => {
            error!("startup_failed", error = e);
            EXIT_STARTUP_FAILED
        }
    }
}

/// Checks that the ART root `system` holds the framework and the system
/// server's code (see `andruna_app::framework`); the error names what is
/// missing.
/// The `NAME=value` entries of `ANDRUNA_APP_ENV` (`;`-separated); entries
/// without a name or `=` are left out.
pub fn app_env_entries(v: &str) -> Vec<&str> {
    v.split(';')
        .map(str::trim)
        .filter(|e| e.find('=').is_some_and(|i| i > 0))
        .collect()
}

pub fn framework_files(system: &std::path::Path) -> Result<(), String> {
    let need = [
        r"bin\andruna_app_process",
        r"lib64\libandroid_runtime.so",
        r"framework\framework.jar",
        r"framework\framework-location.jar",
        r"framework\framework-telecom.jar",
        r"framework\framework-res.apk",
        r"framework\andruna-services.jar",
    ];
    let missing: Vec<&str> = need
        .iter()
        .copied()
        .filter(|f| !system.join(f).is_file())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("{} lacks {}", system.display(), missing.join(", ")))
    }
}

/// Opens the package store. The product (no `--root`) integrates with the
/// user's Start menu and "Installed apps"; a development or test root
/// writes shortcuts to `<root>\start-menu` and `<root>\desktop` and no
/// uninstall entries, so it never touches the user's real Start menu,
/// desktop or registry.
pub fn open_store(layout: &Layout, product: bool) -> std::io::Result<andruna_pkg::store::Store> {
    use andruna_pkg::desktop::{Desktop, JumpLists};
    use andruna_pkg::store::{Store, StoreConfig};
    let exe_dir = std::env::current_exe()?
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let launch_exe = exe_dir.join("andruna-launch.exe");
    let mut cfg = StoreConfig::new(layout.root.clone());
    cfg.compiler.app_exe = Some(exe_dir.join("andruna-app.exe"));
    cfg.hooks = std::sync::Arc::new(pkg::AppContainerHooks {
        layout: layout.clone(),
    });
    // A bundle's modules that require a feature go in when the PC has it
    // (ADR 0149): the measured hardware (ADR 0138) and WebView.
    cfg.features = features::names(&features::detect(Some(&layout.root.join("system"))))
        .into_iter()
        .chain(["android.software.webview"])
        .map(str::to_string)
        .chain(vulkan::features(&exe_dir.join("andruna-app.exe")))
        .collect();
    cfg.ui_locale = locales::first();
    cfg.desktop = if product {
        match Desktop::for_current_user(launch_exe) {
            Ok(d) => Some(d),
            Err(e) => {
                warn!("start_menu_unavailable", error = e);
                None
            }
        }
    } else {
        Some(Desktop {
            shortcuts_dir: layout.root.join("start-menu"),
            desktop_dir: Some(layout.root.join("desktop")),
            uninstall_root: None,
            launch_exe,
            jump_lists: JumpLists::Links,
        })
    };
    Store::open(cfg).map_err(|e| std::io::Error::other(format!("package store: {e}")))
}

/// The manager's file name next to sysd.
const MANAGER_EXE: &str = "Andruna.Manager.exe";

/// How long sysd's end waits for the files of its stores that are not on the
/// disk yet (ADR 0206).
const FILES_LIMIT: Duration = Duration::from_secs(5);

/// At most one manager start per this interval.
const MANAGER_START_INTERVAL: Duration = Duration::from_secs(10);

/// What runs when a system dialog is queued and no manager polls: starts
/// `Andruna.Manager.exe --background` (ADR 0033), at most once every
/// [`MANAGER_START_INTERVAL`] unless a manager polled since the last
/// start (it then ran and ended), and not while the manager's mutex shows
/// that it runs. The product instance uses the manager next to sysd. A
/// development instance only starts the one `ANDRUNA_MANAGER_EXE` names,
/// pointed at this instance (`ANDRUNA_MANAGER_INSTANCE`,
/// `ANDRUNA_MANAGER_ROOT`, which Debug builds of the manager read).
fn manager_starter(
    cfg: &ServerConfig,
    exe_dir: &std::path::Path,
) -> Box<dyn Fn(Option<Instant>) + Send + Sync> {
    let product = cfg.instance == DEFAULT_INSTANCE && cfg.root.is_none();
    let exe = std::env::var_os("ANDRUNA_MANAGER_EXE")
        .map(PathBuf::from)
        .or_else(|| product.then(|| exe_dir.join(MANAGER_EXE)));
    let instance = cfg.instance.clone();
    let root = cfg.root.clone();
    // The mutex the manager holds while it runs (ADR 0033).
    let mutex = Endpoint::for_current_user(&cfg.instance)
        .ok()
        .map(|e| format!("Local\\Andruna.Manager.{}", e.user().to_string_sid()));
    let last = std::sync::Mutex::new(None::<Instant>);
    Box::new(move |last_poll: Option<Instant>| {
        let Some(exe) = exe.as_ref().filter(|e| e.is_file()) else {
            return;
        };
        {
            let mut l = last.lock().unwrap_or_else(|e| e.into_inner());
            if l.is_some_and(|t| {
                t.elapsed() < MANAGER_START_INTERVAL && last_poll.is_none_or(|p| p < t)
            }) {
                return;
            }
            *l = Some(Instant::now());
        }
        if mutex.as_deref().is_some_and(sys::mutex_exists) {
            return;
        }
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--background")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if !product {
            cmd.env("ANDRUNA_MANAGER_INSTANCE", &instance);
            if let Some(r) = &root {
                cmd.env("ANDRUNA_MANAGER_ROOT", r);
            }
        }
        match cmd.spawn() {
            Ok(c) => info!("manager_started", pid = c.id(), reason = "dialog"),
            Err(e) => warn!("manager_start_failed", error = e),
        }
    })
}

/// Starts the manager with arguments, for a reason (logged); the process
/// id of the manager started.
type ManagerOpener = Box<dyn Fn(&[&str], &str) -> Option<u32> + Send + Sync>;

/// Starts the manager with `args` for the user (the manual location
/// choice from a task window's location indicator, ADR 0145); a manager
/// that runs already takes the request over, as it is single-instance.
/// The same manager as [`manager_starter`]'s.
fn manager_opener(cfg: &ServerConfig, exe_dir: &std::path::Path) -> ManagerOpener {
    let product = cfg.instance == DEFAULT_INSTANCE && cfg.root.is_none();
    let exe = std::env::var_os("ANDRUNA_MANAGER_EXE")
        .map(PathBuf::from)
        .or_else(|| product.then(|| exe_dir.join(MANAGER_EXE)));
    let instance = cfg.instance.clone();
    let root = cfg.root.clone();
    Box::new(move |args: &[&str], reason: &str| {
        let Some(exe) = exe.as_ref().filter(|e| e.is_file()) else {
            warn!(
                "manager_start_failed",
                reason = reason,
                error = "no manager"
            );
            return None;
        };
        let mut cmd = std::process::Command::new(exe);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if !product {
            cmd.env("ANDRUNA_MANAGER_INSTANCE", &instance);
            if let Some(r) = &root {
                cmd.env("ANDRUNA_MANAGER_ROOT", r);
            }
        }
        match cmd.spawn() {
            Ok(c) => {
                info!("manager_started", pid = c.id(), reason = reason);
                Some(c.id())
            }
            Err(e) => {
                warn!("manager_start_failed", reason = reason, error = e);
                None
            }
        }
    })
}

/// Opens the manager for a press of the user on the window of `package`;
/// when it cannot be started, `notice` says so over that window (a package
/// and the key of a text), as the press would otherwise do nothing.
fn open_for_press(
    open: &ManagerOpener,
    args: &[&str],
    reason: &str,
    package: &str,
    notice: &dyn Fn(&str, &str),
) -> Option<u32> {
    let pid = open(args, reason);
    if pid.is_none() {
        notice(package, "manager_not_opened");
    }
    pid
}

/// What a due alarm needs of sysd (ADR 0234).
struct AlarmHost {
    supervisor: Arc<Supervisor>,
    activity: Arc<Activity>,
}

impl alarms::Host for AlarmHost {
    fn system_server_runs(&self) -> bool {
        self.supervisor.system_server().is_some()
    }

    fn start_system_server(&self) -> Result<(), String> {
        self.supervisor
            .start_system_server_for_alarm()
            .map_err(|e| e.message)
    }

    fn hold(&self, on: bool) {
        if on {
            self.activity.connection_opened();
        } else {
            self.activity.connection_closed();
        }
    }
}

/// Ends sysd's startup ([`Supervisor::begin_startup`]): as done with
/// [`StartupGuard::done`], as failed when `serve` returns early.
struct StartupGuard<'a>(&'a Supervisor);

impl StartupGuard<'_> {
    fn done(self) {
        self.0.finish_startup(true);
        std::mem::forget(self);
    }
}

impl Drop for StartupGuard<'_> {
    fn drop(&mut self) {
        self.0.finish_startup(false);
    }
}

fn serve(cfg: &ServerConfig, layout: Layout) -> std::io::Result<i32> {
    let endpoint = Endpoint::for_current_user(&cfg.instance)?;
    let Some(instance_mutex) = sys::create_single_instance_mutex(&endpoint.mutex_name())? else {
        info!("already_running", mutex = endpoint.mutex_name());
        return Ok(EXIT_ALREADY_RUNNING);
    };
    let listener = PipeListener::bind(&endpoint, &PipeSecurity::current_user_only(&endpoint))
        .map_err(|e| {
            std::io::Error::new(
                e.kind(),
                format!("cannot create pipe {}: {e}", endpoint.pipe_name()),
            )
        })?;
    let window = sys::create_control_window()?;
    let activity = Arc::new(Activity::new(cfg.idle_timeout));
    let exe_dir = std::env::current_exe()?
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let mut host = apps::HostConfig::beside(&exe_dir);
    // Development overrides, the same variables andruna-app reads: an app
    // host and an ART root outside the install directory.
    let env_path = |v: &str| std::env::var_os(v).map(PathBuf::from);
    if let Some(e) = cfg.app_exe.clone().or_else(|| env_path("ANDRUNA_APP_EXE")) {
        host.exe = std::path::absolute(&e)?;
        if let Some(d) = host.exe.parent() {
            host.art_root = d.join("art");
        }
    }
    if let Some(a) = cfg
        .art_root
        .clone()
        .or_else(|| env_path("ANDRUNA_ART_ROOT"))
    {
        host.art_root = std::path::absolute(a)?;
    }
    // Diagnostics for every app of a development or test root (`--root`):
    // `NAME=value` entries, `;`-separated, added to the apps' environment
    // (for example `ANDRUNA_LOG_EVENTS=1`, read by the app sweep). The
    // product's apps never get sysd's environment.
    if cfg.root.is_some()
        && let Ok(v) = std::env::var("ANDRUNA_APP_ENV")
    {
        host.environment
            .extend(app_env_entries(&v).into_iter().map(String::from));
    }
    info!(
        "app_host",
        exe = host.exe.display(),
        art_root = host.art_root.display()
    );
    let layout_root = layout.root.clone();
    camera_source::clean(&layout.root.join("system"));
    let store = Arc::new(open_store(&layout, cfg.root.is_none())?);
    // An app's data whose restore was cut off is whole again before an app
    // can start (ADR 0263).
    backup::settle_at_start(&layout);
    let packages = Box::new(apps::store::DatabaseStore::new(
        store.clone(),
        apps::store::RecordStore::new(layout.clone()),
    ));
    let supervisor = Arc::new(Supervisor::with(
        host,
        layout.clone(),
        packages,
        activity.clone(),
    )?);
    runtime::prepare_in_background(&layout, &store);
    // Links from Windows to apps (ADR 0199): the registered schemes follow
    // the installed apps, also what changed while sysd did not run.
    let app_links = Arc::new(links::AppLinks::new(
        &layout,
        store.clone(),
        links::Classes::for_server(
            &exe_dir.join("andruna-launch.exe"),
            &cfg.instance,
            cfg.root.as_deref(),
        ),
    ));
    supervisor.set_app_links(app_links.clone());
    // Which links of the web open the apps, as their sites say (ADR 0249).
    let site_links = supervisor.set_up_site_links(
        layout.root.join("system").join("site-links.json"),
        store.clone(),
        Arc::new(passkey::fetch::Https),
    );
    // Only the installed product writes to the user's own folders (ADR
    // 0236).
    if cfg.root.is_none() && cfg.instance == DEFAULT_INSTANCE {
        supervisor.set_user_folders(user_folders::UserFolders::new(
            user_folders::Base::Windows,
            &layout.root.join("system"),
        ));
    }
    // Apps' alarms while Andruna is stopped (ADR 0234).
    let alarms = Arc::new(alarms::Alarms::load(&layout.root));
    supervisor.set_alarms(alarms.clone());
    // Installs and uninstalls apps ask for (ADR 0211).
    supervisor.set_app_installs(Arc::new(app_installs::AppInstalls::new(
        layout.root.join("system").join("app-installs"),
        store.clone(),
        supervisor.dialogs().clone(),
        Box::new(app_installs::SupervisorHost {
            supervisor: Arc::downgrade(&supervisor),
            store: store.clone(),
            root: layout.root.clone(),
        }),
    )));
    {
        let store = store.clone();
        let sup = supervisor.clone();
        let _ = std::thread::Builder::new()
            .name("app-links".into())
            .spawn(move || {
                if store.write_missing_links() > 0 {
                    // A system server that started meanwhile learns what an
                    // app no longer holds.
                    sup.announce_changed_grants();
                }
                // For an uninstall that was cut off.
                sup.accounts().forget_uninstalled();
                app_links.reconcile();
                site_links.sync();
            });
    }
    // microG as system packages (ADR 0178), from the install folder, off
    // the start path: installed at the first start and after an update
    // that brings a newer version; on by default, hidden from the
    // framework only while the user turned Google services off (ADR 0182).
    // A system server that started meanwhile learns them now.
    {
        let store = store.clone();
        let sup = supervisor.clone();
        let exe_dir = exe_dir.clone();
        let _ = std::thread::Builder::new()
            .name("microg-install".into())
            .spawn(move || {
                let running = |p: &str| sup.is_running(p);
                if microg::install_at_start(&store, &exe_dir, &running) {
                    sup.announce_microg();
                }
            });
    }
    {
        // The starting windows of packages installed before ADR 0165.
        let store = store.clone();
        let _ = std::thread::Builder::new()
            .name("starting-windows".into())
            .spawn(move || {
                let t = Instant::now();
                let n = store.write_missing_starting_windows();
                if n > 0 {
                    info!(
                        "starting_windows_written",
                        packages = n,
                        ms = format!("{:.1}", t.elapsed().as_secs_f64() * 1000.0)
                    );
                }
            });
    }
    // Profiles that lost their package or their data directory (ADR 0162),
    // off the start path.
    {
        let root = layout.root.clone();
        let _ = std::thread::Builder::new()
            .name("profile-ledger".into())
            .spawn(move || appcontainer::ledger::reconcile_at_start(&root));
    }
    // App secrets (ADR 0091). A development or test root opens its keystore
    // at the first keystore call, so that runs without one make no wrapping
    // key. App data is never encrypted (ADR 0092).
    if cfg.root.is_none() {
        supervisor.keystore().start();
    }
    let layout_diagnostics = layout.diagnostics_dir();
    let ctx = Arc::new(Context {
        layout,
        activity: activity.clone(),
        supervisor: supervisor.clone(),
        store,
        started: Instant::now(),
        test_dialogs: cfg.test_dialogs,
        test_automation: cfg.root.is_some(),
        installs: Default::default(),
    });
    supervisor
        .dialogs()
        .set_no_host_handler(manager_starter(cfg, &exe_dir));
    // A task window's location indicator opens the manual location choice
    // in the manager (ADR 0136, ADR 0145). The click is the user's, in the
    // app's window or sysd's: the right to the foreground goes with it to
    // the manager, as for a permission dialog (ADR 0172), so the choice
    // comes up in front of the app. An app-owned window's app passes it to
    // sysd first; the manager that runs already gets it too, as the new
    // one hands the request over to it.
    let open_manager = manager_opener(cfg, &exe_dir);
    let for_choice = supervisor.clone();
    supervisor.windows().set_location_choice_handler(Box::new(
        move |package: &str, label: &str| {
            for_choice.windows().take_foreground();
            for pid in for_choice.dialogs().hosts() {
                sys::allow_foreground(pid);
            }
            if let Some(pid) = open_for_press(
                &open_manager,
                &["--choose-location", package, "--label", label],
                "location_choice",
                package,
                &|package, key| for_choice.settings_notice(package, key),
            ) {
                sys::allow_foreground(pid);
            }
        },
    ));
    // "Report a problem" on a task window opens the manager's report page
    // with a picture of that window (ADR 0261), taken before the manager
    // comes up; the foreground goes to it as above.
    let open_manager = manager_opener(cfg, &exe_dir);
    let for_report = Arc::downgrade(&supervisor);
    let captures = layout_diagnostics.join(wm::REPORT_CAPTURES);
    wm::clear_report_captures(&captures);
    supervisor
        .windows()
        .set_report_handler(Box::new(move |package: &str, window| {
            let Some(sup) = for_report.upgrade() else {
                return;
            };
            let capture = sup.windows().report_capture(package, window, &captures);
            sup.windows().take_foreground();
            for pid in sup.dialogs().hosts() {
                sys::allow_foreground(pid);
            }
            let manager = open_for_press(
                &open_manager,
                &["--report", package, "--capture", &capture],
                "report_problem",
                package,
                &|package, key| sup.settings_notice(package, key),
            );
            if let Some(pid) = manager {
                sys::allow_foreground(pid);
            }
            // On this thread, which is the request's own.
            drop(sup);
            wm::drop_report_capture(&captures, &capture, manager.is_some());
        }));
    // The background driver (ADR 0164): only when asked for.
    let _drive = if drive::enabled(cfg.drive) {
        match drive::DriveServer::start(&endpoint, drive::DriveTarget::of(&supervisor)) {
            Ok(s) => {
                info!(
                    "drive_enabled",
                    pipe = andruna_ipc::drive::pipe_name(&endpoint)
                );
                Some(s)
            }
            Err(e) => {
                warn!("drive_failed", error = e);
                None
            }
        }
    } else {
        None
    };
    // The pipe answers from here on, while Binder, servicemanager and the
    // framework are still being set up below: starts wait for that (and
    // are refused if it fails) instead of running an app without them.
    supervisor.begin_startup(supervisor::STARTUP_WAIT);
    let startup = StartupGuard(&supervisor);
    let server = Server::spawn(listener, ctx)?;

    // Binder: the broker, and servicemanager when configured.
    let binder = binder::Binder::start(&binder::pipe_name(&cfg.instance))?;
    info!("binder_ready", pipe = binder.pipe_name());
    let _servicemanager = match binder.start_servicemanager_from_env(&layout_root) {
        Some(Ok(c)) => {
            info!("servicemanager_started", pid = c.id());
            Some(c)
        }
        Some(Err(e)) => {
            warn!("servicemanager_failed", error = e);
            None
        }
        None => None,
    };
    // The input services (ADR 0054), beside servicemanager; IME text and
    // keyboard layout changes from the task windows go to them.
    if binder.servicemanager_ready() {
        match input::InputServices::start_from_env(&binder, &layout_root) {
            Some(Ok(s)) => supervisor
                .windows()
                .set_input_services(Some(std::sync::Arc::new(s))),
            Some(Err(e)) => warn!("inputd_failed", error = e),
            None => {}
        }
    }
    // The framework (ADR 0051): with servicemanager and a system root that
    // holds it, framework packages start through the system server. The
    // framework is in the ART root (ADR 0024); libbinder and its libraries
    // in the system root servicemanager runs from.
    let system_root = env_path("ANDRUNA_SYSTEM_ROOT").unwrap_or_else(|| exe_dir.join("system"));
    let art_root = supervisor.config().art_root.clone();
    match (&_servicemanager, framework_files(&art_root)) {
        (Some(_), Ok(())) => supervisor.enable_framework(supervisor::FrameworkRuntime::new(
            binder.server().clone(),
            system_root
                .join("lib64")
                .is_dir()
                .then(|| std::path::absolute(&system_root))
                .transpose()?,
            vec!["servicemanager.ready=true".into()],
        )),
        (None, _) => info!(
            "framework_unavailable",
            reason = "servicemanager is not running"
        ),
        (_, Err(missing)) => info!("framework_unavailable", reason = missing),
    }
    startup.done();
    supervisor.recover_wifi();
    // Only the product has Windows start it: a development or test root is
    // not what a task would find again.
    let timer: Box<dyn alarms::Timer> = if cfg.root.is_none() && cfg.instance == DEFAULT_INSTANCE {
        Box::new(alarms::TaskTimer::new(
            std::env::current_exe()?,
            endpoint.user().to_string_sid(),
        ))
    } else {
        Box::new(alarms::NoTimer)
    };
    alarms.watch(
        Box::new(AlarmHost {
            supervisor: supervisor.clone(),
            activity: activity.clone(),
        }),
        timer,
    )?;
    if let Err(e) = memory::watch(&supervisor) {
        warn!("memory_not_watched", error = e);
    }

    // An app's own code may open the microphone past sysd: it is ended
    // (ADR 0254).
    let guarded = Arc::downgrade(&supervisor);
    let _capture_guard = andruna_media::capture_guard::watch(move |pid| {
        if let Some(s) = guarded.upgrade() {
            s.sound_input_opened(pid);
        }
    })
    .inspect_err(|e| warn!("sound_inputs_not_watched", error = e));

    let idle = activity.clone();
    std::thread::Builder::new()
        .name("idle-watch".into())
        .spawn(move || {
            if idle.wait_idle() {
                info!("idle_shutdown", idle_ms = idle.timeout().as_millis());
                window.post_close();
            }
        })?;

    if let Some(ev) = cfg.ready_event
        && let Err(e) = sys::signal_inherited_event(ev)
    {
        warn!("ready_event_failed", error = e);
    }
    info!("ready", pipe = endpoint.pipe_name());

    sys::run_message_loop();

    activity.stop();
    server.stop();
    // The apps and the system server, then andruna_inputd and
    // servicemanager. All of them are also in kill-on-close jobs, so none
    // outlives sysd even when it ends abruptly.
    supervisor.shutdown();
    // The system server has said its last: Windows gets the next alarm.
    alarms.finish();
    supervisor.windows().set_input_services(None);
    // Nobody changes the stores any more.
    for f in file_writer::writer().flush(FILES_LIMIT) {
        warn!("file_lost", file = f.display());
    }
    // servicemanager is sysd's child (andruna-elf); dropping the handle
    // does not end it, and it would outlive sysd and keep the install
    // folder's andruna-elf.exe in use.
    if let Some(mut c) = _servicemanager {
        let _ = c.kill();
        let _ = c.wait();
    }
    info!("stopped");
    drop(instance_mutex);
    Ok(EXIT_OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_press_that_opens_no_manager_says_so() {
        let Mode::Server(cfg) = parse_args(&args(&[])).unwrap() else {
            panic!("no server");
        };
        let said = std::cell::RefCell::new(Vec::new());
        let notice = |package: &str, key: &str| {
            let shown = l10n::text(l10n::Lang::En, key, &[]);
            assert_ne!(shown, key, "no text for {key}");
            said.borrow_mut().push((package.to_string(), shown));
        };
        // The product's opener, in a folder without the manager.
        let none = manager_opener(&cfg, std::path::Path::new(r"C:\andruna-no-such-folder"));
        assert_eq!(
            open_for_press(
                &none,
                &["--report", "a.b"],
                "report_problem",
                "a.b",
                &notice
            ),
            None
        );
        assert_eq!(said.borrow().len(), 1);
        assert_eq!(said.borrow()[0].0, "a.b");
        // A manager that opened answers the press itself.
        let opened: ManagerOpener = Box::new(|_, _| Some(7));
        assert_eq!(
            open_for_press(
                &opened,
                &["--report", "a.b"],
                "report_problem",
                "a.b",
                &notice
            ),
            Some(7)
        );
        assert_eq!(said.borrow().len(), 1);
    }

    #[test]
    fn app_env_entries_need_a_name() {
        assert_eq!(
            app_env_entries("ANDRUNA_LOG_EVENTS=1; =x;novalue;A=b=c;"),
            ["ANDRUNA_LOG_EVENTS=1", "A=b=c"]
        );
    }

    #[test]
    fn parses_server_and_host_modes() {
        match parse_args(&args(&[])).unwrap() {
            Mode::Server(c) => {
                assert_eq!(c.instance, DEFAULT_INSTANCE);
                assert_eq!(c.idle_timeout, DEFAULT_IDLE_TIMEOUT);
                assert!(c.root.is_none() && c.ready_event.is_none());
            }
            m => panic!("{m:?}"),
        }
        match parse_args(&args(&[
            "--instance",
            "t1",
            "--root",
            "C:\\x",
            "--idle-timeout-ms",
            "250",
            "--ready-event",
            "1234",
        ]))
        .unwrap()
        {
            Mode::Server(c) => {
                assert_eq!(c.instance, "t1");
                assert_eq!(c.root, Some(PathBuf::from("C:\\x")));
                assert_eq!(c.idle_timeout, Duration::from_millis(250));
                assert_eq!(c.ready_event, Some(1234));
            }
            m => panic!("{m:?}"),
        }
        match parse_args(&args(&["--prepare-runtime", "--root", "C:\\x"])).unwrap() {
            Mode::PrepareRuntime { root } => assert_eq!(root, Some(PathBuf::from("C:\\x"))),
            m => panic!("{m:?}"),
        }
        assert!(parse_args(&args(&["--prepare-runtime", "--host", "com.example.app"])).is_err());
        assert!(matches!(
            parse_args(&args(&["--remove-keystore-keys"])).unwrap(),
            Mode::RemoveKeystoreKeys
        ));
        assert!(parse_args(&args(&["--remove-keystore-keys", "--root", "C:\\x"])).is_err());
        assert!(matches!(
            parse_args(&args(&["--speech"])).unwrap(),
            Mode::Speech
        ));
        assert!(parse_args(&args(&["--speech", "--root", "C:\\x"])).is_err());
        assert!(parse_args(&args(&["--root", "C:\\x", "--remove-keystore-keys"])).is_err());
        match parse_args(&args(&["--stop-folder", "C:\\P\\Andruna"])).unwrap() {
            Mode::StopFolder(d) => assert_eq!(d, PathBuf::from("C:\\P\\Andruna")),
            m => panic!("{m:?}"),
        }
        match parse_args(&args(&["--remove-registrations", "C:\\P\\Andruna"])).unwrap() {
            Mode::RemoveRegistrations(d) => assert_eq!(d, PathBuf::from("C:\\P\\Andruna")),
            m => panic!("{m:?}"),
        }
        for bad in [
            &["--stop-folder"][..],
            &["--stop-folder", "relative"],
            &["--stop-folder", "C:\\x", "--root", "C:\\y"],
            &["--remove-registrations", "C:\\x", "--drive"],
        ] {
            assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
        }
        match parse_args(&args(&["--host", "com.example.app"])).unwrap() {
            Mode::Host { package, .. } => assert_eq!(package, "com.example.app"),
            m => panic!("{m:?}"),
        }
    }

    #[test]
    fn rejects_bad_arguments() {
        for bad in [
            &["--host", "not valid"][..],
            &["--instance", "a b"],
            &["--idle-timeout-ms", "x"],
            &["--root"],
            &["stray"],
        ] {
            assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn prepare_runtime_exit_codes_name_space_and_memory() {
        use runtime::PrepareError as E;
        assert_eq!(prepare_exit_code(&E::NoSpace(String::new())), EXIT_NO_SPACE);
        assert_eq!(
            prepare_exit_code(&E::NoMemory(String::new())),
            EXIT_NO_MEMORY
        );
        assert_eq!(prepare_exit_code(&E::Busy), EXIT_STARTUP_FAILED);
        assert_eq!(
            prepare_exit_code(&E::Failed(String::new())),
            EXIT_STARTUP_FAILED
        );
        // installer/andruna.nsi compares these numbers.
        assert_eq!((EXIT_NO_SPACE, EXIT_NO_MEMORY), (5, 6));
    }
}
