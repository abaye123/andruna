//! Host process supervision: start a package's app process, track it,
//! focus its window, stop it, notice how it ended.
//!
//! Each app process is known by its [`ProcessKey`] (ADR 0262): the
//! package's main one, which has its window, and those its manifest names
//! for services, receivers and providers. Each is `andruna-app --host`, created
//! suspended inside the package's AppContainer and sysd's kill-on-close
//! job, with the boot image view mapped before it runs ([`crate::apps`],
//! ADR 0035, ADR 0036). Packages come from a [`PackageStore`]. A process
//! that ends with a crash (not stopped by sysd) is published as an
//! `AppCrashed` event with the crash summary.
//!
//! A package with a window ([`crate::apps::store::Presentation`]) gets a
//! task window from [`crate::wm`] before its process starts: the splash
//! shows while the app starts, the window channel goes to the process, and
//! the main surface is handed over once it runs. Closing the window stops
//! the app; the app ending (or crashing) closes the window.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

use andruna_ipc::{
    ErrorCode, EventKind, MissingFunction, PermissionSetting, RunState, RunningApp,
    is_valid_activity_name, is_valid_package_name,
};

use crate::activity::Activity;
use crate::apps::bootimage::BootImage;
use crate::apps::isolated::IsolatedRun;
use crate::apps::store::{InstalledPackage, Launchable, PackageStore, Presentation, RecordStore};
use crate::apps::{
    self, ExitReport, FrameworkStart, HostConfig, HostProcess, StartContext, StartError,
};
use crate::broker::Broker;
use crate::clipboard::Clipboard;
use crate::dialogs::Dialogs;
use crate::documents::Documents;
use crate::pending_resets::PendingResets;
use crate::process_limits::ProcessLimits;
use crate::processes::{Added, Asked, InUseBy, ProcessKey, Processes, Run};
use crate::task_windows::{Latest, WindowRun};

use crate::events::Events;
use crate::exits::{self, End, StopCause};
use crate::framework::{self, Resumed, SystemServer};
use crate::sys::{self, Job};
use crate::wm::{TaskSpec, WindowManager};
use crate::{Layout, diagnostics, error, info, warn};
use andruna_compositor::compositor::WindowId;

mod failed_start;

/// The id of a child input channel without a window: the compositor counts
/// from 1.
const NO_CHILD_INPUT: u64 = 0;

/// How long a start waits for sysd's own startup before it is refused
/// ([`Supervisor::begin_startup`]): servicemanager alone may take
/// [`crate::binder::SERVICEMANAGER_WAIT`].
pub const STARTUP_WAIT: Duration = Duration::from_secs(60);

/// How long a stopped app may take to end before it is killed.
pub const STOP_GRACE: Duration = Duration::from_secs(2);

/// How long the end of an app's browser is waited for.
const BROWSER_END: Duration = Duration::from_secs(5);
/// How long an app may take after the user closed its window: its
/// activities are destroyed in 2 s at most (the system server's limit).
/// After this it is killed.
const CLOSE_LIMIT: Duration = Duration::from_secs(3);

/// How long a running process may take to open the window it was given.
const WINDOW_OPEN_LIMIT: Duration = Duration::from_secs(10);

/// How long [`Supervisor::shutdown`] waits for the apps it killed.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(1);
/// How long it then waits for the system server, which writes what its
/// services keep (ADR 0204) and gives up by itself before (Control.END_MS).
/// It is done in milliseconds unless the disk is busy.
const SERVER_WAIT: Duration = Duration::from_secs(5);

/// How long the system server may take to find a link's activity and give
/// the link to it.
const LINK_TIMEOUT: Duration = Duration::from_secs(15);

/// A failed supervision request: the protocol error code and a message.
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: ErrorCode,
    pub message: String,
    /// The app's window opened for the start, and closed when it failed.
    pub window_shown: bool,
}

impl Failure {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            window_shown: false,
        }
    }
}

/// The boot image section, prepared at the first start.
enum Boot {
    Unprepared,
    Ready(Option<Arc<BootImage>>),
}

pub struct Supervisor {
    config: HostConfig,
    layout: Layout,
    store: Box<dyn PackageStore>,
    /// Resets the system server does not have on disk yet.
    resets: PendingResets,
    job: Job,
    /// The running hosts and the ends of the last ones.
    processes: Mutex<Processes>,
    /// Serializes starts, so a process never runs twice.
    starting: Mutex<()>,
    boot: Mutex<Boot>,
    /// Runtime files granted to the `andrunaRuntime` capability once.
    granted: AtomicBool,
    /// A process ended (of [`Self::processes`]).
    exited: Condvar,
    activity: Arc<Activity>,
    /// Crash reports go here.
    events: Arc<Events>,
    /// The crash dialog goes here.
    dialogs: Arc<Dialogs>,
    /// Grants of the user's files (Storage Access Framework, ADR 0074).
    documents: Arc<Documents>,
    /// The Windows clipboard for apps (ADR 0073); its focus rule is set
    /// on first use ([`Supervisor::clipboard`]).
    clipboard: Arc<Clipboard>,
    clipboard_wired: Once,
    /// Drags from Windows onto apps' windows (ADR 0241); watched for from
    /// first use ([`Supervisor::drags`]).
    drags: std::sync::OnceLock<Arc<crate::drag::Drags>>,
    /// The Android Keystore (ADR 0091), opened by [`Supervisor::keystore`]'s
    /// `start` at sysd start.
    keystore: Arc<crate::keystore::KeystoreService>,
    /// Saving and restoring the apps' data (ADR 0263).
    backups: Arc<crate::backup::Backups>,
    /// Windows' handlers for intents no Android app handles (ADR 0160).
    uri_handoff: Arc<crate::uri::UriHandoff>,
    /// The links Windows hands to apps (ADR 0199), set by sysd's start.
    app_links: std::sync::OnceLock<Arc<crate::links::AppLinks>>,
    app_networks: std::sync::OnceLock<crate::app_network::AppNetworks>,
    /// How many connections each app has through sysd now.
    app_ways: Mutex<HashMap<String, Arc<std::sync::atomic::AtomicUsize>>>,
    site_links: std::sync::OnceLock<Arc<crate::site_links::SiteLinks>>,
    /// The apps' folders in the user's folders (ADR 0236).
    user_folders: std::sync::OnceLock<crate::user_folders::UserFolders>,
    /// Apps' alarms while Andruna is stopped (ADR 0234).
    alarms: std::sync::OnceLock<Arc<crate::alarms::Alarms>>,
    /// Installs and uninstalls apps ask for (ADR 0211).
    app_installs: std::sync::OnceLock<Arc<crate::app_installs::AppInstalls>>,
    /// Set by [`Supervisor::shutdown`]: hosts ending after it did not crash.
    stopping: AtomicBool,
    /// Windows' media controls of the packages' sessions (ADR 0133).
    media: std::sync::OnceLock<Arc<crate::media::MediaControls>>,
    /// Passkeys for the apps (ADR 0177), made on first use
    /// ([`Supervisor::passkeys`]).
    passkeys: std::sync::OnceLock<Arc<crate::passkey::PasskeyService>>,
    /// Task windows.
    windows: Arc<WindowManager>,
    /// Whether the close handler of `windows` is set.
    close_wired: AtomicBool,
    /// The framework, once enabled ([`Supervisor::enable_framework`]).
    framework: Mutex<Option<Arc<FrameworkRuntime>>>,
    /// The processes started with the framework entry: their task windows
    /// are told to the window service (ADR 0085).
    framework_apps: Mutex<HashSet<ProcessKey>>,
    /// A process of [`Self::processes`] is no longer closing its window.
    closed: Condvar,
    /// Which packages use the microphone now, and the number of the last
    /// run that got a capture channel.
    microphone: Mutex<(InUseBy, u64)>,
    /// The framework processes nobody needs, by process id (ADR 0187,
    /// stage 8).
    cached: Mutex<HashSet<u32>>,
    /// Titles and icons of task windows on their way (ADR 0270).
    task_titles: Latest<WindowRun, (Option<String>, Option<Vec<u8>>)>,
    /// Which activity's window has the focus, on its way to the window.
    input_focus: Latest<WindowRun, Option<u64>>,
    touch_mode: Latest<(), bool>,
    /// The PC is short of memory.
    low_memory: AtomicBool,
    /// The CA stores apps trust (`system\cacerts` and
    /// `system\cacerts-added`, ADR 0127, ADR 0148), written before the
    /// first app starts and kept current; None when that failed.
    cacerts: std::sync::OnceLock<Option<Arc<crate::cacerts::CaStore>>>,
    /// The certificate stores they are built from ([`Supervisor::set_ca_stores`]).
    ca_stores: Mutex<Option<crate::cacerts::StoreSet>>,
    limits: Mutex<ProcessLimits>,
    /// Whether proxy changes are passed on (ADR 0148).
    proxy_wired: AtomicBool,
    /// Per package, one question about the local network at a time, and the
    /// processes whose question was closed without an answer.
    local_turns: Mutex<HashMap<String, Arc<Mutex<Vec<u32>>>>>,
    /// Keeps what processes are told about the local network in order.
    local_told: Mutex<()>,
    /// `while-in-use` lines of processes whose start is not finished here.
    early_uses: crate::apps::in_use::Early,
    /// The user ids of the isolated processes that run.
    isolated_uids: Arc<crate::apps::isolated::Uids>,
    /// Whether changes of the user's languages are passed on (ADR 0139).
    locales_wired: AtomicBool,
    /// The PC's network, followed from the first system server start on
    /// (ADR 0188), and where it is read ([`Supervisor::set_network_source`]).
    network: std::sync::OnceLock<Arc<crate::network::Monitor>>,
    network_source: Mutex<Option<Arc<dyn crate::network::Source>>>,
    /// sysd's own startup; starts wait for it
    /// ([`Supervisor::begin_startup`]).
    startup: Startup,
    /// Windows' location and the manual locations (ADR 0136).
    location: Arc<crate::location::LocationService>,
    /// Windows' contacts (ADR 0231).
    contacts: Arc<crate::contacts::ContactsService>,
    /// The voices installed in Windows (ADR 0239).
    speech: Arc<crate::speech::SpeechService>,
    defaults: crate::chooser::Defaults,
    /// Overrides whether app processes start in a job of their package
    /// ([`Supervisor::set_package_jobs`]); `None`: the window owner setting
    /// decides ([`WindowManager::package_jobs`]).
    package_jobs: Mutex<Option<bool>>,
    /// The jobs of each package's processes, for as long as something runs
    /// in them: a browser may outlive the process that started it.
    jobs: Mutex<HashMap<String, Vec<std::sync::Weak<crate::hardening::job::PackageJob>>>>,
    /// Held while an app's proxy is chosen ([`Self::set_app_proxy`]).
    choosing_proxy: Mutex<()>,
    /// The cameras of app processes ([`Supervisor::set_cameras`]).
    cameras: Mutex<Arc<dyn andruna_media::camera_remote::Opener>>,
    /// The card readers of the NFC service (ADR 0230;
    /// [`Supervisor::set_nfc_readers`]).
    nfc_readers: Mutex<Arc<dyn andruna_nfc::pcsc::Readers>>,
    /// The classic Bluetooth radio (ADR 0268; [`Supervisor::set_bluetooth`]).
    bluetooth: Mutex<Option<Arc<dyn andruna_bluetooth::classic::Classic>>>,
    /// The PC's Wi-Fi for apps (ADR 0267), made on first use, and what it
    /// is made of ([`Supervisor::set_wifi`]).
    wifi: std::sync::OnceLock<Arc<andruna_wifi::service::Service>>,
    wifi_parts: Mutex<Option<crate::wifi_join::Parts>>,
    /// The Google account and the tier (ADR 0181), made on first use
    /// ([`Supervisor::google`]).
    google: std::sync::OnceLock<Arc<crate::gms::GoogleServices>>,
    accounts: std::sync::OnceLock<Arc<crate::accounts::Accounts>>,
    /// The shared storage of all apps (ADR 0255).
    shared_media: std::sync::OnceLock<Arc<crate::shared_media::SharedMedia>>,
    /// Tells the system server that it changed.
    media_sink: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// The old apps whose user is being asked about shared storage.
    asking_storage: Mutex<std::collections::HashSet<String>>,
    /// Windows Hello (ADR 0169), made on first use ([`Supervisor::hello`]).
    hello: std::sync::OnceLock<Arc<crate::hello::HelloService>>,
    /// The saved passwords (ADR 0208), made on first use
    /// ([`Supervisor::passwords`]).
    passwords: std::sync::OnceLock<Arc<crate::passwords::PasswordService>>,
    /// Downloads apps ask DownloadManager for (ADR 0220).
    downloads: std::sync::OnceLock<Arc<crate::downloads::Downloads>>,
    /// What apps share with Windows (ADR 0229).
    share: std::sync::OnceLock<Arc<crate::share::Share>>,
    /// What apps print (ADR 0242).
    print: std::sync::OnceLock<Arc<crate::print::Print>>,
    /// Pictures taken for apps (ADR 0240).
    pictures: std::sync::OnceLock<Arc<crate::pictures::Pictures>>,
}

/// Where sysd's startup is ([`Supervisor::begin_startup`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum StartupState {
    /// No startup to wait for (a supervisor made outside sysd's `serve`).
    #[default]
    Ready,
    /// Binder, servicemanager and the framework are being set up; a start
    /// waits at most `limit` from its request.
    Starting { limit: Duration },
    /// The startup failed; sysd is going down.
    Failed,
}

#[derive(Default)]
struct Startup {
    state: Mutex<StartupState>,
    changed: Condvar,
}

/// What framework processes need (ADR 0051).
pub struct FrameworkRuntime {
    /// The broker every framework process gets a channel to.
    pub binder: Arc<andruna_binder::host::Server>,
    /// The system root whose `lib64` holds libbinder and its libraries
    /// (searched before the ART root's); `None` when the ART root has them.
    pub system_root: Option<PathBuf>,
    /// Properties defined for every framework process.
    pub properties: Vec<String>,
    /// The running system server, if any.
    server: Mutex<Option<Arc<SystemServer>>>,
    next_seq: AtomicU64,
}

impl FrameworkRuntime {
    pub fn new(
        binder: Arc<andruna_binder::host::Server>,
        system_root: Option<PathBuf>,
        properties: Vec<String>,
    ) -> Self {
        Self {
            binder,
            system_root,
            properties,
            server: Mutex::new(None),
            next_seq: AtomicU64::new(1),
        }
    }
}

/// Whether a host process of `package` keeps sysd running
/// ([`crate::Activity`]): every app does; the system server does not, so sysd
/// stops the idle timeout after the last app ends (ADR 0132).
fn counts_as_activity(package: &str) -> bool {
    package != framework::SYSTEM_PACKAGE
}

/// Where a start request came from: `source` names it (the pipe request,
/// `pending_intent`, `system_server:<reason>`, `api` for sysd's own
/// callers), `client_pid` is the pipe client's process when known.
#[derive(Clone, Copy, Debug)]
pub struct StartOrigin<'a> {
    pub source: &'a str,
    pub client_pid: Option<u32>,
}

/// The [`StartOrigin`] source of a start the system server asked for.
const PENDING_INTENT: &str = "pending_intent";
/// The [`StartOrigin`] source of a link from Windows (ADR 0199).
pub(crate) const OPEN_LINK: &str = "OpenLink";

impl<'a> StartOrigin<'a> {
    /// Whether the activity waits in the system server for the process.
    fn server_has_activity(&self) -> bool {
        [PENDING_INTENT, OPEN_LINK].contains(&self.source)
    }

    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            client_pid: None,
        }
    }

    pub fn client(source: &'a str, pid: Option<u32>) -> Self {
        Self {
            source,
            client_pid: pid,
        }
    }
}

/// Logs a start request as it arrives, before anything can refuse it: a
/// start that never reaches an app still leaves its trace.
fn log_start_request(
    package: &str,
    activity: Option<&str>,
    origin: &StartOrigin<'_>,
    background: bool,
) {
    let client = origin.client_pid.map(|p| p.to_string()).unwrap_or_default();
    info!(
        "start_request",
        package = package,
        activity = activity.unwrap_or(""),
        source = origin.source,
        client_pid = client,
        background = background
    );
}

/// The run a task window belongs to: of `key`, whose process is not there
/// yet without a `pid`.
impl Supervisor {
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// A supervisor that starts `host_exe` with the ART root next to it
    /// (`art\`), packages from the [`RecordStore`] of `layout`.
    pub fn new(host_exe: PathBuf, layout: Layout, activity: Arc<Activity>) -> io::Result<Self> {
        let dir = host_exe.parent().map(Path::to_path_buf).unwrap_or_default();
        let config = HostConfig {
            exe: host_exe,
            ..HostConfig::beside(&dir)
        };
        let store = Box::new(RecordStore::new(layout.clone()));
        Self::with(config, layout, store, activity)
    }

    pub fn with(
        config: HostConfig,
        layout: Layout,
        store: Box<dyn PackageStore>,
        activity: Arc<Activity>,
    ) -> io::Result<Self> {
        crate::winrt::keep();
        let layout_root = layout.root.clone();
        let sysd = crate::speech::helper::sysd(&config.exe);
        let dialogs = Arc::new(Dialogs::default());
        let documents = Arc::new(Documents::new(
            layout.root.join("documents"),
            dialogs.clone(),
        ));
        // "Only this time" grants do not outlive a process; sysd's own end
        // ended them all (ADR 0134).
        for name in store.names() {
            crate::permissions::end_once(&*store, &name);
        }
        crate::apps::isolated::clean(&layout);
        Ok(Self {
            config,
            resets: PendingResets::new(&layout_root.join("system")),
            layout,
            store,
            job: Job::new()?,
            processes: Mutex::default(),
            starting: Mutex::new(()),
            boot: Mutex::new(Boot::Unprepared),
            granted: AtomicBool::new(false),
            exited: Condvar::new(),
            activity,
            events: Arc::new(Events::new()),
            dialogs,
            documents,
            clipboard: Arc::new(Clipboard::windows(
                layout_root.join("cache").join("clipboard"),
            )),
            clipboard_wired: Once::new(),
            drags: std::sync::OnceLock::new(),
            uri_handoff: Arc::new(
                crate::uri::UriHandoff::default()
                    .with_events(layout_root.join("cache").join("events")),
            ),
            app_links: std::sync::OnceLock::new(),
            app_networks: std::sync::OnceLock::new(),
            app_ways: Mutex::default(),
            site_links: std::sync::OnceLock::new(),
            user_folders: std::sync::OnceLock::new(),
            alarms: std::sync::OnceLock::new(),
            app_installs: std::sync::OnceLock::new(),
            backups: Default::default(),
            keystore: crate::keystore::KeystoreService::new(crate::Layout::new(
                layout_root.clone(),
            )),
            stopping: AtomicBool::new(false),
            media: std::sync::OnceLock::new(),
            passkeys: std::sync::OnceLock::new(),
            windows: {
                // Window sizes: the manager's choices and the remembered
                // placements in system\ (ADR 0109).
                let w = WindowManager::new();
                w.set_window_settings(Some(crate::wm::WindowSettings::new(
                    layout_root.join("system"),
                )));
                w
            },
            close_wired: AtomicBool::new(false),
            framework: Mutex::new(None),
            framework_apps: Mutex::default(),
            microphone: Mutex::default(),
            closed: Condvar::new(),
            cached: Mutex::new(HashSet::new()),
            task_titles: Latest::default(),
            input_focus: Latest::default(),
            touch_mode: Latest::default(),
            low_memory: AtomicBool::new(false),
            cacerts: std::sync::OnceLock::new(),
            ca_stores: Mutex::new(None),
            limits: Mutex::new(ProcessLimits::DEFAULT),
            proxy_wired: AtomicBool::new(false),
            local_turns: Mutex::new(HashMap::new()),
            local_told: Mutex::new(()),
            early_uses: Default::default(),
            isolated_uids: Arc::default(),
            locales_wired: AtomicBool::new(false),
            network: std::sync::OnceLock::new(),
            network_source: Mutex::new(None),
            startup: Startup::default(),
            location: Arc::new(crate::location::LocationService::windows(&layout_root)),
            contacts: Arc::new(crate::contacts::ContactsService::windows()),
            speech: Arc::new(crate::speech::SpeechService::windows(&sysd)),
            defaults: crate::chooser::Defaults::new(&layout_root.join("system")),
            package_jobs: Mutex::new(None),
            jobs: Mutex::default(),
            choosing_proxy: Mutex::default(),
            cameras: Mutex::new(Arc::new(andruna_media::camera_remote::MediaFoundation)),
            nfc_readers: Mutex::new(andruna_nfc::system_readers()),
            bluetooth: Mutex::new(None),
            wifi: std::sync::OnceLock::new(),
            wifi_parts: Mutex::new(None),
            google: std::sync::OnceLock::new(),
            accounts: std::sync::OnceLock::new(),
            shared_media: std::sync::OnceLock::new(),
            media_sink: Mutex::default(),
            asking_storage: Mutex::default(),
            hello: std::sync::OnceLock::new(),
            passwords: std::sync::OnceLock::new(),
            downloads: std::sync::OnceLock::new(),
            share: std::sync::OnceLock::new(),
            print: std::sync::OnceLock::new(),
            pictures: std::sync::OnceLock::new(),
        })
    }

    /// Whether app processes start in a job of their package
    /// ([`crate::hardening::job::launch`]): with `window_owner=app` (the
    /// window settings file or `ANDRUNA_WINDOW_OWNER`), unless
    /// [`Supervisor::set_package_jobs`] overrides it. Off on the default
    /// `window_owner=sysd` path.
    pub fn package_jobs(&self) -> bool {
        let forced = *self.package_jobs.lock().unwrap_or_else(|e| e.into_inner());
        forced.unwrap_or_else(|| self.windows.package_jobs())
    }

    /// Forces package jobs on or off for the processes started from now
    /// on; `None` lets the window owner setting decide again.
    pub fn set_package_jobs(&self, on: Option<bool>) {
        *self.package_jobs.lock().unwrap_or_else(|e| e.into_inner()) = on;
    }

    /// Where app processes started from now on get their cameras, in place
    /// of Media Foundation (tests give synthetic devices, so they do not
    /// turn the PC's camera on).
    pub fn set_cameras(&self, cameras: Arc<dyn andruna_media::camera_remote::Opener>) {
        *self.cameras.lock().unwrap_or_else(|e| e.into_inner()) = cameras;
    }

    /// The card readers of system servers started from now on, in place of
    /// the PC's (tests bring a synthetic reader).
    pub fn set_nfc_readers(&self, readers: Arc<dyn andruna_nfc::pcsc::Readers>) {
        *self.nfc_readers.lock().unwrap_or_else(|e| e.into_inner()) = readers;
    }

    /// The Bluetooth radio of system servers started from now on, in place
    /// of the PC's (tests bring a synthetic one; its LE part stays the PC's).
    pub fn set_bluetooth(&self, radio: Arc<dyn andruna_bluetooth::classic::Classic>) {
        *self.bluetooth.lock().unwrap_or_else(|e| e.into_inner()) = Some(radio);
    }

    fn bluetooth(&self) -> Arc<dyn andruna_bluetooth::classic::Classic> {
        self.bluetooth
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(crate::bluetooth::default_radio)
    }

    /// The Wi-Fi of apps, in place of the PC's (tests bring a synthetic
    /// radio). Takes effect only before the first app starts.
    pub fn set_wifi(&self, parts: crate::wifi_join::Parts) {
        *self.wifi_parts.lock().unwrap_or_else(|e| e.into_inner()) = Some(parts);
    }

    /// The PC's Wi-Fi for apps (ADR 0267).
    pub fn wifi(self: &Arc<Self>) -> &Arc<andruna_wifi::service::Service> {
        self.wifi.get_or_init(|| {
            let parts = self
                .wifi_parts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap_or_else(|| crate::wifi_join::default_parts(&self.layout.root));
            andruna_wifi::service::Service::new(
                parts.radio,
                crate::wifi_join::journal(&self.layout.root),
                crate::wifi_join::SysdHooks::new(Arc::downgrade(self), parts.watcher),
                parts.timing,
            )
        })
    }

    /// Puts the PC back on its own Wi-Fi network if an earlier run could
    /// not; does not wait for it.
    pub fn recover_wifi(self: &Arc<Self>) {
        if !crate::wifi_join::journal(&self.layout.root).exists() {
            return;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("wifi-recover".into())
            .spawn(move || me.wifi().recover());
        if let Err(e) = spawned {
            warn!("wifi_not_recovered", error = e);
        }
    }

    fn nfc_readers(&self) -> Arc<dyn andruna_nfc::pcsc::Readers> {
        self.nfc_readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Marks sysd's own startup as in progress: from now until
    /// [`Supervisor::finish_startup`], a start waits for it, at most
    /// `limit`, and is then refused with [`ErrorCode::Busy`]. sysd answers
    /// on its pipe before Binder, servicemanager and the framework are set
    /// up; without the wait, a start in that window ran a framework app
    /// without the framework (no `/dev/binder`). A supervisor that never
    /// calls this (tests) starts at once.
    pub fn begin_startup(&self, limit: Duration) {
        let mut s = self.startup.state.lock().unwrap_or_else(|e| e.into_inner());
        *s = StartupState::Starting { limit };
    }

    /// Ends the startup [`Supervisor::begin_startup`] began: waiting starts
    /// go on. With `ok` false (the startup failed and sysd is going down)
    /// they are refused instead.
    pub fn finish_startup(&self, ok: bool) {
        let mut s = self.startup.state.lock().unwrap_or_else(|e| e.into_inner());
        *s = if ok {
            StartupState::Ready
        } else {
            StartupState::Failed
        };
        self.startup.changed.notify_all();
    }

    /// Waits for sysd's startup before a start of `package`.
    fn wait_startup(&self, package: &str) -> Result<(), Failure> {
        let t = Instant::now();
        let mut s = self.startup.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut waited = false;
        loop {
            match *s {
                StartupState::Ready => break,
                StartupState::Failed => {
                    return Err(Failure::new(
                        ErrorCode::Internal,
                        "sysd's startup failed; it is shutting down",
                    ));
                }
                StartupState::Starting { limit } => {
                    let left = limit.saturating_sub(t.elapsed());
                    if left.is_zero() {
                        warn!(
                            "start_refused_starting",
                            package = package,
                            waited_ms = t.elapsed().as_millis()
                        );
                        return Err(Failure::new(
                            ErrorCode::Busy,
                            format!(
                                "sysd is still starting: Binder and the framework were not \
                                 ready after {} ms",
                                limit.as_millis()
                            ),
                        ));
                    }
                    waited = true;
                    s = self
                        .startup
                        .changed
                        .wait_timeout(s, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            }
        }
        if waited {
            info!(
                "start_waited_for_startup",
                package = package,
                ms = t.elapsed().as_millis()
            );
        }
        Ok(())
    }

    /// Starts framework packages through the system server from now on
    /// (ADR 0051). Without it, the host refuses the framework entry.
    pub fn enable_framework(&self, rt: FrameworkRuntime) {
        info!(
            "framework_enabled",
            system_root = rt
                .system_root
                .as_ref()
                .map_or("-".to_string(), |p| p.display().to_string())
        );
        *self.framework.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(rt));
    }

    fn framework(&self) -> Option<Arc<FrameworkRuntime>> {
        self.framework
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The running system server.
    pub fn system_server(&self) -> Option<Arc<SystemServer>> {
        let fw = self.framework()?;
        let s = fw
            .server
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        self.main_host(framework::SYSTEM_PACKAGE).map(|_| s)
    }

    /// Gives a running system server the user's installer choice for
    /// `package` (ADR 0174); one started later reads every choice at its
    /// start.
    pub fn set_installer_source(&self, package: &str, choice: u8) {
        if let Some(s) = self.system_server()
            && let Err(e) = s.set_installer_source(package, choice)
        {
            warn!("installer_source_failed", package = package, error = e);
        }
    }

    /// Tells the system server, when it runs, to forget `package`'s
    /// notifications, alarms, jobs, shortcuts, pending intents and
    /// receivers: its data was cleared, or it was uninstalled (`removed`).
    /// The next system server is told when none runs, and again when this
    /// one ends before its services have it on disk.
    pub fn reset_package_in_framework(&self, package: &str, removed: bool) {
        self.location.forget_uses(package);
        let server = self.system_server();
        if let Err(e) = self.resets.add(package, removed, server.is_some()) {
            warn!("package_reset_not_noted", package = package, error = e);
        }
        if let Some(s) = server
            && let Err(e) = s.reset_package(package, removed)
        {
            warn!("package_reset_failed", package = package, error = e);
        }
        if removed {
            self.announce_changed_grants();
        }
    }

    /// Tells the running system server about the packages whose granted
    /// permissions changed with another package: one that declares a
    /// permission they request was installed, updated or removed (ADR
    /// 0196).
    pub fn announce_changed_grants(&self) {
        let Some(server) = self.system_server() else {
            return;
        };
        for name in self.store.names() {
            if let Ok(Some(p)) = self.store.get(&name)
                && server.grants_changed(&name, &p.permissions)
            {
                info!("grants_changed", package = name);
                self.announce_package(&name);
            }
        }
    }

    /// Waits until an activity of `package` resumed after its last start.
    pub fn wait_resumed(&self, package: &str, timeout: Duration) -> Result<Resumed, String> {
        self.system_server()
            .ok_or_else(|| "the system server is not running".to_string())?
            .wait_resumed(package, timeout)
    }

    /// The system server's package: its AppContainer salt is made once and
    /// kept in `system\android.salt`.
    fn system_package(&self) -> Result<InstalledPackage, Failure> {
        let fail = |m: String| Failure::new(ErrorCode::HostStartFailed, m);
        let path = self.layout.root.join("system").join("android.salt");
        let salt = match std::fs::read_to_string(&path) {
            Ok(s) => crate::appcontainer::Salt::parse(s.trim()).map_err(|e| fail(e.to_string()))?,
            Err(_) => {
                let s = crate::appcontainer::Salt::generate().map_err(|e| fail(e.to_string()))?;
                if let Some(d) = path.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                std::fs::write(&path, s.as_str())
                    .map_err(|e| fail(format!("{}: {e}", path.display())))?;
                s
            }
        };
        Ok(InstalledPackage {
            name: framework::SYSTEM_PACKAGE.into(),
            salt,
            launch: Launchable::System,
            mode: "jit".into(),
            // system_server is in the `inet` group on a device; its
            // container gets the network capabilities (ADR 0100).
            permissions: vec!["android.permission.INTERNET".into()],
            uid: Some(framework::SYSTEM_UID),
        })
    }

    /// The system server, started when it does not run. Called with
    /// `starting` held.
    fn ensure_system_server(
        self: &Arc<Self>,
        fw: &Arc<FrameworkRuntime>,
    ) -> Result<Arc<SystemServer>, Failure> {
        if let Some(s) = self.system_server() {
            return Ok(s);
        }
        let ending = || Failure::new(ErrorCode::HostStartFailed, "sysd is stopping");
        if self.stopping.load(Ordering::SeqCst) {
            return Err(ending());
        }
        let pkg = self.system_package()?;
        let (stdin_r, stdin_w) =
            std::io::pipe().map_err(|e| Failure::new(ErrorCode::HostStartFailed, e.to_string()))?;
        let server = Arc::new(
            SystemServer::with_image_camera(
                std::fs::File::from(std::os::windows::io::OwnedHandle::from(stdin_w)),
                self.missing_sink(),
                Some(&self.layout.root.join("system")),
                crate::camera_source::image_in_place(&self.layout.root.join("system")),
                &*self.nfc_readers(),
                &*self.bluetooth(),
                &crate::vulkan::for_apps(&self.config.exe, &self.layout.root.join("system")),
            )
            .map_err(|e| Failure::new(ErrorCode::HostStartFailed, e.to_string()))?,
        );
        // From here on it hears of every stop, before a process ends for it.
        let told = Arc::downgrade(&server);
        let known = self
            .processes()
            .tell_stops(Box::new(move |package, number, cause| {
                if let Some(told) = told.upgrade()
                    && let Err(e) = told.package_stopped(package, number, cause)
                {
                    warn!("package_stop_not_told", package = package, error = e);
                }
            }));
        let _ = server.stops_known(known);
        let _ = self
            .network()
            .with_current(|w, n, o| server.network_now(w, n, o));
        // The launched activity's window attributes go to its task window;
        // the system server gets the window's monitor and configuration
        // back before it launches the activity (ADR 0088).
        let me = Arc::downgrade(self);
        let srv = Arc::downgrade(&server);
        server.set_activity_handler(Box::new(move |run, spec| {
            let package = run.package();
            let sup = me.upgrade().filter(|sup| !sup.is_over(run));
            let Some(sup) = sup else {
                return framework::ActivityApplied::NoWindow;
            };
            let Some(window) = sup.windows.window_of_run(run) else {
                return framework::ActivityApplied::NoWindow;
            };
            let applied = sup
                .windows
                .set_activity(window, spec)
                .inspect_err(|e| warn!("activity_window_failed", package = package, error = e))
                .unwrap_or(framework::ActivityApplied::NoWindow);
            if let (Some((_, Some(d))), Some(s)) =
                (sup.windows.window_task_state(window), srv.upgrade())
            {
                let _ = s.task_changed(run, &crate::wm::TaskChange::Display(d));
            }
            applied
        }));
        // The system server's notifications go to the event stream, which
        // the manager shows as Windows notifications (ADR 0033, 0096).
        let me = Arc::downgrade(self);
        let notifications = crate::notifications::Presenter::start(
            self.layout.app_dir(),
            self.config
                .art_root
                .join("framework")
                .join("framework-res.apk"),
            move |event| {
                if let Some(sup) = me.upgrade() {
                    sup.events.publish(event);
                }
            },
        )
        .map_err(|e| Failure::new(ErrorCode::HostStartFailed, e.to_string()))?;
        server.set_notification_handler(Box::new(move |change| notifications.apply(change)));
        // The apps' own shortcuts in their jump lists (ADR 0251).
        let me = Arc::downgrade(self);
        let shortcuts = crate::shortcuts::Presenter::start(
            self.layout.app_dir(),
            self.config
                .art_root
                .join("framework")
                .join("framework-res.apk"),
            self.layout.shortcuts_dir(),
            Box::new(move |package, items| {
                me.upgrade()
                    .map_or(Ok(false), |sup| sup.store.set_jump_list(package, items))
            }),
        )
        .map_err(|e| Failure::new(ErrorCode::HostStartFailed, e.to_string()))?;
        server.set_shortcuts_handler(Box::new(move |shown| shortcuts.apply(shown)));
        // The packages' media sessions on Windows' media transport
        // controls; Windows' buttons go back to the session as media keys
        // (ADR 0133).
        let me = Arc::downgrade(self);
        server.set_media_handler(Box::new(move |update| {
            if let Some(sup) = me.upgrade() {
                sup.media().update(update);
            }
        }));
        if let Some(alarms) = self.alarms.get().cloned() {
            server.set_alarms_handler(Box::new(move |next| alarms.report(next)));
        }
        // Text toasts: the bubble over the app's window (ADR 0096).
        let me = Arc::downgrade(self);
        server.set_toast_handler(Box::new(move |package, text, ms| {
            if let Some(sup) = me.upgrade() {
                match text {
                    Some(text) => {
                        sup.windows
                            .show_toast(package, text, Duration::from_millis(ms as u64))
                    }
                    None => sup.windows.cancel_toast(package),
                }
            }
        }));
        // Pending intents that start an activity of a package whose
        // process is not running (ADR 0104) take the user's start path. It
        // runs on its own thread: a start waits for the system server,
        // whose output thread this is.
        let me = Arc::downgrade(self);
        server.set_start_handler(Box::new(move |key, activity, asked| {
            let (me, key, activity) = (me.clone(), key.clone(), activity.to_string());
            let _ = std::thread::Builder::new()
                .name("pending-start".into())
                .spawn(move || {
                    let Some(sup) = me.upgrade() else {
                        return;
                    };
                    let package = key.package.as_str();
                    sup.windows.take_foreground();
                    let started = sup.show_in(&key, &activity, asked);
                    if let Err(e) = started {
                        warn!(
                            "pending_intent_start_failed",
                            package = package,
                            error = e.message
                        );
                        sup.tell_start_failed(&key, asked, &e);
                        if e.window_shown {
                            // The caller is an app: nobody else tells the
                            // user, who saw the window open.
                            sup.tell_not_opened(package, &e.message, None);
                        }
                    }
                });
        }));
        let me = Arc::downgrade(self);
        server.set_process_handler(Box::new(move |r| {
            let me = me.clone();
            let mut windowed = false;
            // Marked at once: a start asked for after this line waits for
            // the process to end instead of finding it running.
            let ending = match &r {
                framework::ProcessRequest::Kill { run, unused } => {
                    let Some(h) = me.upgrade().and_then(|s| s.host_to_end(run, *unused)) else {
                        return;
                    };
                    Some(h)
                }
                framework::ProcessRequest::State { run, cached } => {
                    // In the order of the lines.
                    if let Some(s) = me.upgrade() {
                        s.set_cached(run, *cached);
                    }
                    return;
                }
                framework::ProcessRequest::Uses { run, uses } => {
                    if let Some(s) = me.upgrade() {
                        s.set_uses(run, *uses);
                    }
                    return;
                }
                framework::ProcessRequest::Refused { key, .. } => {
                    // Asked in the order of the lines: the system server
                    // may close the window with its next one.
                    let run = Run {
                        key: key.clone(),
                        pid: 0,
                    };
                    windowed = me.upgrade().is_some_and(|s| {
                        // Of its next run already, or of the one that asked.
                        let pid = s.processes().host(key).map_or(0, |h| h.pid);
                        s.windows
                            .window_of_run(&WindowRun::first(Run { pid, ..run }))
                            .is_some()
                    });
                    None
                }
                framework::ProcessRequest::Start { .. } => None,
            };
            // Off the system server's output thread: a start waits for
            // sysd's startup and the process, an end for the process.
            let _ = std::thread::Builder::new()
                .name("background-process".into())
                .spawn(move || {
                    let Some(sup) = me.upgrade() else { return };
                    match r {
                        framework::ProcessRequest::Start {
                            key,
                            asked,
                            reason,
                            isolated,
                        } => {
                            if let Err(e) = sup.start_process(&key, &reason, asked, isolated) {
                                warn!(
                                    "background_start_failed",
                                    package = key.package,
                                    reason = reason,
                                    error = e.message,
                                    process = key
                                );
                                sup.tell_start_failed(&key, asked, &e);
                            }
                        }
                        framework::ProcessRequest::Kill { .. } => {
                            if let Some(h) = ending {
                                h.stop(STOP_GRACE, StopCause::Requested);
                            }
                        }
                        framework::ProcessRequest::Refused {
                            key,
                            seq,
                            attached,
                            reason,
                        } => sup.start_refused(&key, seq, attached, windowed, &reason),
                        framework::ProcessRequest::State { .. }
                        | framework::ProcessRequest::Uses { .. } => {}
                    }
                });
        }));
        let lines = server.clone();
        let t = Instant::now();
        let fs = FrameworkStart {
            binder: &fw.binder,
            uid: framework::SYSTEM_UID,
            system_root: fw.system_root.as_deref(),
            mounts: vec![andruna_ipc::host::Mount {
                guest: "/data/app".into(),
                host: self.layout.app_dir().display().to_string(),
            }],
            properties: fw.properties.clone(),
            stdin: Some(std::os::windows::io::AsHandle::as_handle(&stdin_r)),
            on_stdout: Some(Arc::new(move |l: &str| lines.on_line(l))),
            start_seq: 0,
            google_sign_in: None,
        };
        let closer = server.clone();
        let server_number = self.windows.forget_secure();
        self.start_host_locked(
            &pkg,
            &self.main_key(&pkg)?,
            true,
            None,
            Some(fs),
            Some(Box::new(move || closer.closed())),
            false,
            None,
        )?;
        drop(stdin_r);
        if self.stopping.load(Ordering::SeqCst) {
            // `shutdown` may have looked for it before it was there.
            if let Some(h) = self.main_host(framework::SYSTEM_PACKAGE) {
                h.kill(StopCause::Shutdown);
            }
            return Err(ending());
        }
        // Written only now that the system server runs and reads its control
        // channel: with many packages these lines are larger than the pipe's
        // buffer. A write before the start once blocked this thread, which
        // holds `starting`, so that no app could start; the control channel
        // now queues its lines (framework::Control), and the order is kept
        // so that they are not held in sysd's memory longer than needed.
        // Every installed package, so that package queries (installed
        // packages, intent resolution) answer about all of them, as the
        // package manager does; the system server may read their code.
        // The curated installer list first, then each package's signer
        // digests, which its entries are bound to (ADR 0174).
        if let Err(e) = server.send_installer_list() {
            warn!("installer_list_failed", error = e);
        }
        let system = self.layout.root.join("system");
        // First the resets: a package may be installed again, with choices.
        for (package, removed) in self.resets.resend() {
            let _ = server.reset_package(&package, removed);
        }
        for (package, choice) in crate::installer_source::InstallerSources::new(&system).all() {
            let _ = server.set_installer_source(&package, choice);
        }
        for name in self.store.names() {
            if let Ok(Some(p)) = self.store.get(&name)
                && let Some(uid) = p.uid
            {
                let code = self.layout.app_dir().join(&p.name);
                if let Err(e) = crate::appcontainer::grant_system(&code) {
                    warn!("grant_system_failed", dir = code.display(), error = e);
                }
                let rationale = crate::permissions::rationale(&*self.store, &p.name);
                let ops = crate::permissions::allowed_ops(&*self.store, &p.name);
                let _ = server.announce(&p.name, uid, &p.permissions, &rationale, &ops);
                let _ = server.announce_signers(&p.name, &self.store.signers(&p.name));
            }
        }
        let _ = server.packages_known();
        if let Err(e) = self.connect_broker(&server) {
            // The services that need sysd (clipboard, documents) answer as
            // with an empty clipboard and no picker; the rest run.
            warn!("broker_channel_failed", error = e);
        }
        let me = Arc::downgrade(self);
        server.set_request_handler(Some(Arc::new(move |r| {
            if let Some(sup) = me.upgrade() {
                if let framework::Request::Secure { run, secure } = &r {
                    // Here, in the order of the lines: a later "secure" must
                    // not be overtaken by the "not secure" before it.
                    if !sup.is_over(run) {
                        sup.windows.set_secure(server_number, run, *secure);
                    }
                    return;
                }
                sup.server_request(r);
            }
        })));
        *fw.server.lock().unwrap_or_else(|e| e.into_inner()) = Some(server.clone());
        // From here on a change reaches it; one before is in these lines.
        for name in self.store.names() {
            self.announce_links(&server, &name);
        }
        // Network changes reach it from here on; one since its first lines
        // is in this one (the same networks again change nothing).
        let _ = self
            .network()
            .with_current(|w, n, o| server.network_now(w, n, o));
        self.network().with_all(|all| {
            for name in self.app_networks().packages() {
                self.announce_app_network(&server, &name, all);
            }
        });
        self.wire_locales();
        let _ = server.locales_changed(&crate::locales::current());
        let _ = server.clock_changed(crate::locales::clock());
        let _ = server.auto_time_changed(crate::auto_time::current());
        if !server.wait_ready(framework::READY_TIMEOUT) {
            if let Some(h) = self.main_host(framework::SYSTEM_PACKAGE) {
                h.kill(StopCause::StartFailed);
            }
            return Err(Failure::new(
                ErrorCode::HostStartFailed,
                "the system server did not register its services",
            ));
        }
        if self.low_memory.load(Ordering::SeqCst)
            && let Err(e) = server.memory(true)
        {
            warn!("low_memory_not_told", error = e);
        }
        if let Err(e) = server.process_limits(&self.process_limits()) {
            warn!("process_limits_not_told", error = e);
        }
        if let Err(e) = server.process_windows(self.own_windows()) {
            warn!("process_windows_not_told", error = e);
        }
        info!("system_server_started", ready_ms = t.elapsed().as_millis());
        Ok(server)
    }

    /// Gives the system server its broker channel (ADR 0073, ADR 0074): a
    /// sequenced-packet pipe whose end is duplicated into its process and
    /// named on the control channel (`broker <handle>`, ADR 0089); sysd
    /// serves the other end, duplicating file handles into the same
    /// process.
    fn connect_broker(self: &Arc<Self>, server: &SystemServer) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        let host = self
            .main_host(framework::SYSTEM_PACKAGE)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no system server process"))?;
        let process = host.process().try_clone_to_owned()?;
        let (ours, theirs) = andruna_seqpacket::SeqPacket::pair()?;
        let value = theirs.duplicate_into(process.as_raw_handle(), false)? as u64;
        drop(theirs);
        self.broker()
            .serve(ours, crate::broker::Peer::new(process))?;
        server.give_broker(value)?;
        info!("broker_channel", handle = value);
        Ok(())
    }

    fn missing_sink(&self) -> apps::MissingSink {
        let diag_dir = self.layout.diagnostics_dir();
        Arc::new(move |package: &str, entries: &[(String, u64)]| {
            let entries: Vec<MissingFunction> = entries
                .iter()
                .map(|(name, calls)| MissingFunction {
                    name: name.clone(),
                    calls: *calls,
                })
                .collect();
            if let Err(e) = diagnostics::add(&diag_dir, package, &entries) {
                warn!("missing_functions_failed", package = package, error = e);
            }
        })
    }

    /// The task windows (the window service builds on them).
    pub fn windows(&self) -> &Arc<WindowManager> {
        &self.windows
    }

    /// The SHA-256 digests (lowercase hex) of `package`'s signing
    /// certificates.
    pub fn signers(&self, package: &str) -> Vec<String> {
        self.store.signers(package)
    }

    /// Passkeys for the apps (ADR 0177): Windows' WebAuthn API over the
    /// app's task window, relying parties checked against their asset
    /// links on the network and the package's signing certificates.
    pub fn passkeys(self: &Arc<Self>) -> Arc<crate::passkey::PasskeyService> {
        self.passkeys
            .get_or_init(|| {
                let me = Arc::downgrade(self);
                let windows = self.windows.clone();
                crate::passkey::PasskeyService::new(
                    Box::new(crate::passkey::WindowsAuthenticator),
                    Arc::new(crate::passkey::fetch::Https),
                    Box::new(move |package| {
                        me.upgrade()
                            .map(|s| s.store.signers(package))
                            .unwrap_or_default()
                    }),
                    Box::new(move |package| {
                        windows
                            .window_of(package)
                            .and_then(|w| windows.native_window(w))
                    }),
                )
            })
            .clone()
    }

    /// Windows' media controls of the packages' media sessions: Windows'
    /// buttons go to the session through the system server (ADR 0133).
    pub fn media(self: &Arc<Self>) -> Arc<crate::media::MediaControls> {
        self.media
            .get_or_init(|| {
                let me = Arc::downgrade(self);
                Arc::new(crate::media::MediaControls::new(Arc::new(
                    move |package: &str, code: i32| {
                        let Some(server) = me.upgrade().and_then(|s| s.system_server()) else {
                            return;
                        };
                        match server.media_button(package, code) {
                            Ok(()) => info!("media_button", package = package, key_code = code),
                            Err(e) => warn!("media_button_failed", package = package, error = e),
                        }
                    },
                )))
            })
            .clone()
    }

    /// Closing a task window stops its app; the window service hears
    /// about task windows of framework apps, and their configuration and
    /// display changes go to the system server (ADR 0088).
    fn wire_close(self: &Arc<Self>) {
        if self.close_wired.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::downgrade(self);
        self.windows
            .set_listener(Some(Box::new(move |n: crate::wm::WindowNotice| {
                let Some(sup) = me.upgrade() else { return };
                sup.window_notice(n);
            })));
        let me = Arc::downgrade(self);
        self.windows
            .set_task_handler(Box::new(move |window: &WindowRun, change| {
                let Some(sup) = me.upgrade() else { return };
                let package = window.package();
                let Some(s) = sup.system_server() else {
                    warn!(
                        "task_change_lost",
                        package = package,
                        error = "no system server"
                    );
                    return;
                };
                match s.task_changed(window, &change) {
                    Ok(()) => {
                        if let crate::wm::TaskChange::Configuration { layout, changes } = &change {
                            info!(
                                "task_config_sent",
                                package = package,
                                changes = format!("{changes:#x}"),
                                width_dp = layout.config.screen_width_dp,
                                height_dp = layout.config.screen_height_dp
                            );
                        }
                    }
                    Err(e) => warn!("task_change_lost", package = package, error = e),
                }
            }));
        let me = Arc::downgrade(self);
        self.windows
            .set_close_handler(Box::new(move |window: &WindowRun| {
                let Some(sup) = me.upgrade() else { return };
                sup.window_close_requested(window);
            }));
    }

    /// The user closed the task window `w`. Its activities are paused,
    /// stopped and destroyed behind a hidden window, and the process goes on
    /// without it, for its other windows, for what it runs or cached; an
    /// app that never showed anything, or that the system server cannot
    /// reach, is stopped at once when it was its last window. Not while
    /// another one still closes: its activities may be saving what they have.
    fn window_close_requested(self: &Arc<Self>, w: &WindowRun) {
        let package = w.package();
        let pid = Some(w.pid).filter(|pid| *pid != 0);
        let host = match pid {
            Some(pid) => self.processes().host_of(package, pid),
            None => self.processes().host(&w.key),
        };
        let Some(h) = host else {
            match pid {
                Some(pid) => self.windows.close_package(package, Some(pid)),
                // Its process is still starting: the splash goes, and the
                // windows of the app's other processes stay.
                None => self.windows.close_starting(&w.key),
            }
            return;
        };
        let w = WindowRun {
            run: h.run(),
            number: w.number,
        };
        // Read at each close: a change applies from the next one on.
        let ends = self.close_ends_app();
        let at = Instant::now();
        let server = self
            .is_framework_app(package)
            .then(|| self.system_server())
            .flatten();
        let window = self.windows.window_of_run(&w);
        if self.windows.begin_close(&w) {
            self.close_one_window(server.as_deref(), &w, window, ends);
            return;
        }
        // Before the window hides: a start that follows waits until it is
        // closed, instead of bringing it forward and being lost with it.
        self.processes().set_closing(h.pid, true);
        if server.is_some() && self.windows.others_closing(&w) {
            self.close_one_window(server.as_deref(), &w, window, ends);
            return;
        }
        if let Some(server) = server
            && window.is_some_and(|window| self.windows.hide_for_close(window))
        {
            if server.close_request(&w, ends).is_ok() && self.wait_closed(h.pid, CLOSE_LIMIT) {
                info!(
                    "task_window_app_closed",
                    package = package,
                    pid = h.pid,
                    ms = at.elapsed().as_millis()
                );
                return;
            }
            warn!("close_not_answered", package = package, pid = h.pid);
            if self.windows.has_others(&w) {
                // The app opened another one meanwhile.
                self.window_ended(&server, &w, window);
            } else {
                h.kill(StopCause::WindowClosed);
            }
            return;
        }
        self.windows.close_package(package, Some(h.pid));
        if pid.is_none() {
            self.windows.close_starting(&w.key);
        }
        self.stop_host(&h, StopCause::WindowClosed);
    }

    /// The user closed the window `w` of a process that has others (ADR
    /// 0270), which stay or still close: its activities end, and the process
    /// goes on whatever they do, until the last one closed.
    fn close_one_window(
        &self,
        server: Option<&SystemServer>,
        w: &WindowRun,
        window: Option<WindowId>,
        ends: bool,
    ) {
        let Some(server) = server else {
            if let Some(id) = window {
                self.windows.close(id);
            }
            return;
        };
        let Some(id) = window else {
            // It is gone already: the user closed its splash.
            let _ = server.close_request(w, ends);
            self.window_ended(server, w, None);
            return;
        };
        // The system server hears of it in any case: a task that has not
        // shown anything yet ends too, and nothing waits for the window.
        let shown = self.windows.hide_for_close(id);
        let asked = server.close_request(w, ends).is_ok() && shown;
        if asked && self.windows.wait_closed(id, CLOSE_LIMIT) {
            info!(
                "task_window_app_closed",
                package = w.package(),
                pid = w.pid,
                window = w.number
            );
            return;
        }
        if asked {
            warn!(
                "close_not_answered",
                package = w.package(),
                pid = w.pid,
                window = w.number
            );
        }
        self.window_ended(server, w, window);
    }

    /// Closes the window `w` without its app's word, and tells the system
    /// server, which ends what it has there. The process ends when the others
    /// closed meanwhile: it had 3 s to end its activities. With one that
    /// stays and none that still closes, starts wait no longer.
    fn window_ended(&self, server: &SystemServer, w: &WindowRun, window: Option<WindowId>) {
        let left = self.windows.give_up(w);
        if let Some(id) = window {
            self.windows.close(id);
        }
        if let Err(e) = server.window_closed(w) {
            warn!(
                "window_service_unreachable",
                package = w.package(),
                error = e
            );
        }
        if left.last() {
            let host = self.processes().host_of_run(w);
            if let Some(h) = host {
                h.kill(StopCause::WindowClosed);
            }
        } else if !left.others_closing {
            self.close_done(w.package(), w.pid);
        }
    }

    /// Whether an app ends when the user closes its last window (ADR 0291),
    /// instead of being kept for a while.
    fn close_ends_app(&self) -> bool {
        self.windows
            .window_settings()
            .is_some_and(|s| s.choices().close_ends_app)
    }

    /// Whether `package`'s tasks get windows of their own (ADR 0270): the
    /// user's choice, for apps that own their windows.
    fn several_windows(&self, package: &str) -> bool {
        self.own_windows()
            && self
                .windows
                .window_settings()
                .is_none_or(|s| s.several_windows(package))
    }

    /// The system server wants the further window `w` for a task: the
    /// running process gets it, or the system server hears why not.
    fn open_further_window(self: &Arc<Self>, w: &WindowRun) {
        let at = Instant::now();
        let package = w.package();
        let Some(server) = self.system_server() else {
            self.windows.unreserve(w);
            return;
        };
        let opened = self.further_window(w).inspect_err(|(why, e)| {
            warn!(
                "window_not_given",
                package = package,
                pid = w.pid,
                window = w.number,
                reason = why,
                error = e
            );
        });
        let told = match opened {
            Ok(id) => {
                self.window_attached(w, id);
                info!(
                    "window_given",
                    package = package,
                    pid = w.pid,
                    window = w.number,
                    ms = at.elapsed().as_millis()
                );
                server.window_opened(w, None)
            }
            Err((why, _)) => {
                self.windows.unreserve(w);
                server.window_refused(w, why)
            }
        };
        if let Err(e) = told {
            warn!("window_service_unreachable", package = package, error = e);
        }
    }

    fn further_window(&self, w: &WindowRun) -> Result<WindowId, (&'static str, String)> {
        let package = w.package();
        let no = |why: &'static str| move |e: String| (why, e);
        if !self.several_windows(package) {
            // Turned off since the app started.
            return Err(no("one-window")("the user chose one window".into()));
        }
        let h = self
            .processes()
            .host_of_run(w)
            .ok_or_else(|| no("over")("the process ended".into()))?;
        let pkg = self
            .store
            .get(package)
            .ok()
            .flatten()
            .ok_or_else(|| no("over")("the package is gone".into()))?;
        let mut spec = self.task_spec(&pkg, &h.key, None, &self.store.presentation(&pkg));
        spec.further = Some((w.pid, w.number));
        let task = self
            .windows
            .open_task(&spec)
            .map_err(|e| no("not-opened")(e.to_string()))?;
        sys::allow_foreground(h.pid);
        h.give_window(&task, pkg.uid.unwrap_or(0))
            .and_then(|()| {
                self.windows
                    .wait_open(task.window, WINDOW_OPEN_LIMIT)
                    .ok_or_else(|| io::Error::other("the window did not open"))
            })
            .map_err(|e| {
                self.windows.close(task.window);
                no("not-opened")(e.to_string())
            })?;
        // Cached or not, it works for the user from here on.
        self.set_cached(w, false);
        Ok(task.window)
    }

    /// Waits up to `limit` until the process `pid` does not close its window
    /// any more: it did, or it ended.
    fn wait_closed(&self, pid: u32, limit: Duration) -> bool {
        let (p, _) = self
            .closed
            .wait_timeout_while(self.processes(), limit, |p| p.is_closing(pid))
            .unwrap_or_else(|e| e.into_inner());
        !p.is_closing(pid)
    }

    /// `package`'s process `pid` closed its window.
    fn close_done(&self, package: &str, pid: u32) {
        let mut p = self.processes();
        if p.host_of(package, pid).is_some() {
            p.set_closing(pid, false);
            self.closed.notify_all();
        }
    }

    /// The system server says that nobody needs `package`'s process `pid`
    /// (`cached`), or that somebody does: a cached one does not keep sysd
    /// running, and runs in Windows' efficiency mode.
    fn set_cached(&self, run: &Run, cached: bool) {
        let (package, pid) = (run.package(), run.pid);
        // Held to the end: the process may end meanwhile (`ended`).
        let mut set = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        let Some(h) = self.processes().host_of_run(run) else {
            return;
        };
        let changed = if cached {
            set.insert(pid)
        } else {
            set.remove(&pid)
        };
        if !changed {
            return;
        }
        if counts_as_activity(package) {
            if cached {
                self.activity.host_cached();
            } else {
                self.activity.host_not_cached();
            }
        }
        if let Err(e) = sys::set_efficiency_mode(h.process(), cached) {
            warn!(
                "efficiency_mode_failed",
                package = package,
                pid = pid,
                error = e
            );
        }
        drop(set);
        // What the limit on their memory counts (ADR 0262); a package's main
        // process is not among them.
        if cached && !h.main {
            let told = h.memory().and_then(|m| match self.system_server() {
                Some(s) => s.process_memory(run, m.private_commit as u64),
                None => Ok(()),
            });
            if let Err(e) = told {
                warn!(
                    "process_memory_not_told",
                    package = package,
                    pid = pid,
                    error = e
                );
            }
        }
    }

    /// How many app processes there may be.
    fn process_limits(&self) -> ProcessLimits {
        *self.limits.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Other limits than [`ProcessLimits::DEFAULT`] (tests). The system
    /// server learns them at its start, or now when it runs.
    pub fn set_process_limits(&self, limits: ProcessLimits) {
        *self.limits.lock().unwrap_or_else(|e| e.into_inner()) = limits;
        let server = self
            .framework()
            .and_then(|fw| fw.server.lock().unwrap_or_else(|e| e.into_inner()).clone());
        if let Some(s) = server {
            let _ = s.process_limits(&limits);
        }
    }

    /// What `package`'s main process may use of the camera, the microphone
    /// and the location now (ADR 0248).
    pub fn uses_now(&self, package: &str) -> Option<crate::apps::in_use::Uses> {
        self.main_host(package).map(|h| h.in_use.get())
    }

    /// Whether `package` runs and nobody needs any of its processes.
    pub fn is_cached(&self, package: &str) -> bool {
        let hosts = self.hosts_of(package);
        let cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        !hosts.is_empty() && hosts.iter().all(|h| cached.contains(&h.pid))
    }

    /// The PC is short of memory, with `available` bytes left, or has
    /// enough again.
    pub fn set_low_memory(&self, low: bool, available: u64) {
        self.low_memory.store(low, Ordering::SeqCst);
        info!(
            "low_memory",
            low = low,
            available_mb = available / (1 << 20)
        );
        if let Some(s) = self.system_server()
            && let Err(e) = s.memory(low)
        {
            warn!("low_memory_not_told", error = e);
        }
    }

    /// Whether `package` runs with the framework: any process of it does
    /// then.
    fn is_framework_app(&self, package: &str) -> bool {
        self.framework_apps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|k| k.package == package)
    }

    /// Passes a task window's change to the window service (ADR 0085).
    fn window_notice(&self, n: crate::wm::WindowNotice) {
        use crate::wm::WindowNotice;
        let package = match &n {
            WindowNotice::Layout { run, .. }
            | WindowNotice::Closed { run }
            | WindowNotice::Keyboard { run, .. } => run.package(),
        };
        if !self.is_framework_app(package) {
            return;
        }
        let Some(server) = self.system_server() else {
            return;
        };
        let r = match &n {
            WindowNotice::Layout {
                run,
                surface,
                layout,
            } => server.window(run, &framework::WindowInfo::from_layout(surface.0, layout)),
            WindowNotice::Closed { run } => server.window_closed(run),
            WindowNotice::Keyboard { run, asked, cover } => server.keyboard(run, *asked, *cover),
        };
        if let Err(e) = r {
            warn!("window_service_unreachable", package = package, error = e);
        }
    }

    /// Tells the window service that the process `run` has the main surface
    /// of its task window.
    fn window_attached(&self, run: &WindowRun, window: WindowId) {
        let (package, pid) = (run.package(), run.pid);
        if !self.is_framework_app(package) {
            return;
        }
        let (Some(server), Some((sid, layout))) =
            (self.system_server(), self.windows.surface_of(window))
        else {
            return;
        };
        let w = framework::WindowInfo::from_layout(sid.0, &layout);
        match server.window(run, &w) {
            Ok(()) => info!(
                "window_announced",
                package = package,
                pid = pid,
                surface = sid.0,
                width = w.width,
                height = w.height,
                density = w.density
            ),
            Err(e) => warn!("window_service_unreachable", package = package, error = e),
        }
    }

    /// Whether `run` is over ([`Processes::is_over`]).
    fn is_over(&self, run: &Run) -> bool {
        self.processes().is_over(run)
    }

    /// Answers a request about the window of a run that is over: there is
    /// nothing for it.
    fn refuse_request(&self, r: &framework::Request) {
        use framework::Request;
        let Some(server) = self.system_server() else {
            return;
        };
        let _ = match r {
            Request::InputChannel { token, .. } => server.input_channel_reply(*token, None),
            Request::Surface { token, .. } => server.surface_reply(*token, None),
            Request::ChildInput { token, .. } => server.child_input_reply(*token, None),
            _ => Ok(()),
        };
    }

    /// Answers the window service's requests (ADR 0086), off the system
    /// server's output thread.
    fn server_request(self: &Arc<Self>, r: framework::Request) {
        // The window of a run that is over can be its successor's by now.
        // Its `task-empty` finds its own windows only.
        if let Some(run) = r.run()
            && !matches!(r, framework::Request::TaskEmpty { .. })
            && self.is_over(run)
        {
            info!("late_request", process = run.key, pid = run.pid);
            self.refuse_request(&r);
            return;
        }
        // At once, in the order of the system server's lines: a start that
        // follows gives the process a new window instead of bringing one
        // forward that is about to close, and a further window keeps the
        // process in use although its first one closes with the next line.
        // Closed is what the process has now: one that a start opens
        // meanwhile stays, and so does the window of the process that came
        // after it (the line can come after the process has ended).
        let emptied = match &r {
            framework::Request::TaskEmpty { run } => {
                let emptied = self.windows.give_up(run);
                if emptied.last() {
                    self.window_given_up(run);
                } else if !emptied.others {
                    // Only windows that the user closed are left: a start
                    // waits for them. The end of the last one, here or in
                    // `window_ended`, or of the process ends the wait, also
                    // when the app opens another window meanwhile.
                    self.processes().set_closing(run.pid, true);
                }
                emptied
            }
            _ => Default::default(),
        };
        if let framework::Request::OpenWindow { run } = &r
            && let Err(why) = self.windows.reserve(run)
        {
            warn!(
                "window_not_given",
                package = run.package(),
                pid = run.pid,
                window = run.number,
                reason = why
            );
            if let Some(s) = self.system_server() {
                let _ = s.window_refused(run, why);
            }
            return;
        }
        // In the order of the lines too: the last title stays.
        if let framework::Request::TaskTitle { run, label, icon } = &r {
            self.task_titles
                .put(run.clone(), (label.clone(), icon.clone()));
        }
        if let framework::Request::InputFocus { run, channel } = &r {
            self.input_focus.put(run.clone(), *channel);
        }
        if let framework::Request::TouchMode { on } = &r {
            self.touch_mode.put((), *on);
        }
        let me = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("window-service".into())
            .spawn(move || {
                let Some(sup) = me.upgrade() else { return };
                match r {
                    // Answered by the system server's connection itself.
                    framework::Request::NetStats { .. } => {}
                    framework::Request::ProxyResolve { token, url } => {
                        let answer = crate::proxy::resolve(&url);
                        if let Some(s) = sup.system_server() {
                            let _ = s.proxy_reply(token, &answer);
                        }
                    }
                    framework::Request::InputChannel { token, run } => {
                        let handle = sup
                            .input_channel_for(&run, token)
                            .inspect_err(|e| {
                                warn!("input_channel_failed", package = run.key.package, error = e)
                            })
                            .ok();
                        if let Some(s) = sup.system_server() {
                            let _ = s.input_channel_reply(token, handle);
                        }
                    }
                    framework::Request::Surface {
                        token,
                        run,
                        z,
                        translucent,
                        rect,
                    } => {
                        let id = sup
                            .child_surface_for(&run, z, translucent, rect)
                            .inspect_err(|e| {
                                warn!("surface_failed", package = run.key.package, error = e)
                            })
                            .ok();
                        if let Some(s) = sup.system_server() {
                            let _ = s.surface_reply(token, id.and_then(|id| run.surface_id(id)));
                        }
                    }
                    framework::Request::SurfaceLayout { run, surface, rect } => {
                        if let Some(w) = sup.windows.window_of_run(&run)
                            && let Err(e) = sup.windows.layout_child_surface(
                                w,
                                andruna_compositor::compositor::SurfaceId(surface),
                                rect,
                            )
                        {
                            warn!(
                                "surface_layout_failed",
                                package = run.key.package,
                                error = e
                            );
                        }
                    }
                    framework::Request::SurfaceDim {
                        run,
                        surface,
                        per_mille,
                    } => {
                        if let Some(w) = sup.windows.window_of_run(&run)
                            && let Err(e) = sup.windows.dim_child_surface(
                                w,
                                andruna_compositor::compositor::SurfaceId(surface),
                                per_mille as f32 / 1000.0,
                            )
                        {
                            warn!("surface_dim_failed", package = run.key.package, error = e);
                        }
                    }
                    framework::Request::ChildInput { token, run } => {
                        let channel = sup
                            .child_input_for(&run)
                            .inspect_err(|e| {
                                warn!("child_input_failed", package = run.key.package, error = e)
                            })
                            .ok();
                        if let Some(s) = sup.system_server() {
                            let _ = s.child_input_reply(token, channel);
                        }
                    }
                    framework::Request::ChildInputBind {
                        run,
                        id,
                        surface,
                        rect,
                        flags,
                    } => {
                        if let Some(w) = sup.windows.window_of_run(&run)
                            && let Err(e) = sup.windows.bind_child_input(
                                w,
                                id,
                                andruna_compositor::compositor::SurfaceId(surface),
                                rect,
                                flags,
                            )
                        {
                            warn!(
                                "child_input_bind_failed",
                                package = run.key.package,
                                error = e
                            );
                        }
                    }
                    framework::Request::ChildInputRemove { run, id } => {
                        if let Some(w) = sup.windows.window_of_run(&run) {
                            let _ = sup.windows.remove_child_input(w, id);
                        }
                    }
                    framework::Request::ChildInputHide { run, id } => {
                        if let Some(w) = sup.windows.window_of_run(&run) {
                            let _ = sup.windows.unplace_child_input(w, id);
                        }
                    }
                    framework::Request::TouchMode { .. } => {
                        sup.touch_mode
                            .apply(&(), |on| sup.windows.set_touch_mode(on));
                    }
                    framework::Request::InputFocus { run, .. } => {
                        sup.input_focus.apply(&run, |channel| {
                            if let Some(w) = sup.windows.window_of_run(&run)
                                && let Err(e) = sup.windows.focus_input_channel(w, channel)
                            {
                                warn!("input_focus_failed", package = run.key.package, error = e);
                            }
                        });
                    }
                    framework::Request::Focus { run } => {
                        sup.windows.take_foreground();
                        let done = sup
                            .windows
                            .window_of_run(&run)
                            .and_then(|w| sup.windows.focus_window(w));
                        info!(
                            "focus_task",
                            package = run.key.package,
                            focused = done == Some(true)
                        );
                    }
                    framework::Request::PackageKept { package } => {
                        if let Err(e) = sup.resets.kept(&package) {
                            // Reset once more at the next start.
                            warn!("pending_resets_failed", package = package, error = e);
                        }
                    }
                    framework::Request::TaskToBack { run } => {
                        let done = sup
                            .windows
                            .window_of_run(&run)
                            .is_some_and(|w| sup.windows.minimize_window(w));
                        info!("task_to_back", package = run.key.package, minimized = done);
                    }
                    framework::Request::TaskEmpty { run } => {
                        info!(
                            "task_empty",
                            package = run.key.package,
                            window = run.number,
                            pid = run.pid
                        );
                        for w in emptied.windows {
                            sup.windows.close(w);
                        }
                        // After the user's close: a start that waited for
                        // it gives the process a new window.
                        if !emptied.others_closing {
                            sup.close_done(run.package(), run.pid);
                        }
                    }
                    framework::Request::OpenWindow { run } => sup.open_further_window(&run),
                    framework::Request::TaskTitle { run, .. } => {
                        sup.task_titles.apply(&run, |(label, icon)| {
                            if let Some(w) = sup.windows.window_of_run(&run) {
                                sup.windows
                                    .set_task_title(w, label.as_deref(), icon.as_deref());
                            }
                        });
                    }
                    framework::Request::ComponentsChanged { package } => {
                        info!("components_changed", package = package);
                        if let Some(l) = sup.app_links() {
                            l.reconcile();
                        }
                    }
                    framework::Request::Caption { run, color } => {
                        if let Some(w) = sup.windows.window_of_run(&run) {
                            sup.windows.set_app_color(w, color);
                        }
                    }
                    framework::Request::Keyboard { run, asked, show } => {
                        sup.windows.keyboard(&run, asked, show);
                    }
                    // Taken in the order of the lines, before this.
                    framework::Request::Secure { .. } => {}
                    framework::Request::SurfaceRemove { run, surface } => {
                        if let Some(w) = sup.windows.window_of_run(&run)
                            && let Err(e) = sup.windows.remove_child_surface(
                                w,
                                andruna_compositor::compositor::SurfaceId(surface),
                            )
                        {
                            warn!(
                                "surface_remove_failed",
                                package = run.key.package,
                                error = e
                            );
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            warn!("window_service_request_failed", error = e);
        }
    }

    /// The task window's `InputChannel` of `run`: the app's end of the
    /// pipe duplicated into the system server, which opens it as
    /// `/dev/andruna-handle/<value>` (ADR 0089). The system server owns the
    /// duplicate from the answer on.
    fn input_channel_for(&self, run: &WindowRun, token: u64) -> io::Result<u64> {
        use std::os::windows::io::AsRawHandle;
        let package = run.package();
        let pipe = match self.windows.window_of_run(run) {
            Some(window) => self
                .windows
                .input_channel(window, token)
                .or_else(|e| self.closed_input_channel(run, e))?,
            None => self.closed_input_channel(run, io::Error::other("no task window"))?,
        };
        let server = self
            .main_host(framework::SYSTEM_PACKAGE)
            .ok_or_else(|| io::Error::other("the system server is not running"))?;
        let value = pipe.duplicate_into(server.process().as_raw_handle(), false)?;
        info!("input_channel_given", package = package, handle = value);
        Ok(value as u64)
    }

    /// What an app gets that adds a window after its task window closed (it
    /// was still starting): a channel whose other end is closed, as Android's
    /// is for a window that was removed. Without one the app would crash.
    /// Fails with `why` when the task window is there.
    fn closed_input_channel(
        &self,
        run: &WindowRun,
        why: io::Error,
    ) -> io::Result<andruna_seqpacket::SeqPacket> {
        let window = self.windows.window_of_run(run);
        if window.is_some() {
            return Err(why);
        }
        info!("input_channel_closed", package = run.key.package, why = why);
        Ok(andruna_seqpacket::SeqPacket::pair()?.0)
    }

    /// An InputChannel for another window of `run` (ADR 0108): its id
    /// and the app's end duplicated into the system server, which opens it
    /// as `/dev/andruna-handle/<value>` (ADR 0089).
    fn child_input_for(&self, run: &WindowRun) -> io::Result<(u64, u64)> {
        use std::os::windows::io::AsRawHandle;
        let package = run.package();
        let (id, pipe) = match self.windows.window_of_run(run) {
            Some(window) => self.windows.child_input(window).or_else(|e| {
                self.closed_input_channel(run, e)
                    .map(|pipe| (NO_CHILD_INPUT, pipe))
            })?,
            None => (
                NO_CHILD_INPUT,
                self.closed_input_channel(run, io::Error::other("no task window"))?,
            ),
        };
        let server = self
            .main_host(framework::SYSTEM_PACKAGE)
            .ok_or_else(|| io::Error::other("the system server is not running"))?;
        let value = pipe.duplicate_into(server.process().as_raw_handle(), false)?;
        info!(
            "child_input_given",
            package = package,
            id = id,
            handle = value
        );
        Ok((id, value as u64))
    }

    /// A surface for another window of `run` in its task window (ADR 0108),
    /// handed to that process.
    fn child_surface_for(
        &self,
        run: &WindowRun,
        z: i32,
        translucent: bool,
        rect: andruna_compositor::geom::Rect,
    ) -> io::Result<u64> {
        let package = run.package();
        let window = self
            .windows
            .window_of_run(run)
            .ok_or_else(|| io::Error::other(format!("{package} has no task window")))?;
        let host = self
            .processes()
            .host_of_run(run)
            .ok_or_else(|| io::Error::other(format!("{package} is not running")))?;
        let sid = self
            .windows
            .add_child_surface(window, z, rect, translucent, host.process())?;
        info!(
            "child_surface",
            package = package,
            surface = sid.0,
            z = z,
            width = rect.width(),
            height = rect.height()
        );
        Ok(sid.0)
    }

    /// Brings the window of the package's process `pid` forward: its task
    /// window, else another window of it.
    fn focus_window(&self, package: &str, pid: u32) -> bool {
        let mine = self.windows.windows_of_process(package, pid);
        let front = self.windows.window_of(package);
        let window = front
            .filter(|w| mine.contains(w))
            .or(mine.first().copied())
            .or(front);
        match window.and_then(|w| self.windows.focus_window(w)) {
            Some(focused) => {
                if !focused {
                    info!("focus_refused", package = package);
                }
                true
            }
            None => sys::focus_process_window(pid),
        }
    }

    pub fn config(&self) -> &HostConfig {
        &self.config
    }

    /// The event stream that host crashes are published to.
    pub fn events(&self) -> &Arc<Events> {
        &self.events
    }

    /// The system dialogs the manager shows.
    pub fn dialogs(&self) -> &Arc<Dialogs> {
        &self.dialogs
    }

    /// The documents service (file pickers and grants).
    pub fn documents(&self) -> &Arc<Documents> {
        &self.documents
    }

    /// The package whose window has the focus: one of sysd's task
    /// windows, or a window of an app process (the earlier path).
    pub fn focused_package(&self) -> Option<String> {
        let (hwnd, pid) = crate::sys::foreground_window()?;
        if pid == std::process::id() {
            return self.windows.package_of_native(hwnd);
        }
        self.package_for_pid(pid)
    }

    /// Drags over apps' windows, whoever owns those: from Windows (ADR
    /// 0241) and the apps' own (ADR 0274).
    pub fn drags(self: &Arc<Self>) -> &Arc<crate::drag::Drags> {
        self.drags.get_or_init(|| {
            let drags = crate::drag::Drags::new(self.documents.clone());
            let own = Arc::downgrade(&drags);
            self.windows
                .set_drag_handler(Arc::new(move |drag, process, step| {
                    if let Some(d) = own.upgrade() {
                        d.own(drag, process, step);
                    }
                }));
            let shown: std::sync::Weak<crate::wm::WindowManager> = Arc::downgrade(&self.windows);
            drags.set_windows(shown);
            let watched = drags.clone();
            let windows = Arc::downgrade(&self.windows);
            let started = std::thread::Builder::new()
                .name("drags".into())
                .spawn(move || {
                    let targets = Box::new(move || {
                        windows
                            .upgrade()
                            .map(|w| w.drop_targets())
                            .unwrap_or_default()
                    });
                    if let Err(e) = crate::drag::win::run(watched, targets, || {}) {
                        warn!("drags_not_watched", error = e);
                    }
                });
            if let Err(e) = started {
                warn!("drags_not_watched", error = e);
            }
            drags
        })
    }

    /// The clipboard service. Apps read it only while their window has
    /// the focus.
    pub fn clipboard(self: &Arc<Self>) -> &Arc<Clipboard> {
        self.clipboard_wired.call_once(|| {
            let me = Arc::downgrade(self);
            self.clipboard.set_focus(Box::new(move |package| {
                me.upgrade()
                    .and_then(|s| s.focused_package())
                    .is_some_and(|p| p == package)
            }));
        });
        &self.clipboard
    }

    /// The Android Keystore service (ADR 0091).
    pub fn keystore(&self) -> &Arc<crate::keystore::KeystoreService> {
        &self.keystore
    }

    /// Saving and restoring the apps' data (ADR 0263).
    pub fn backups(&self) -> &Arc<crate::backup::Backups> {
        &self.backups
    }

    /// Waits until the start of an app that goes on now has ended. A start
    /// after it sees what was claimed before this call.
    pub fn finish_starts(&self) {
        drop(self.starting.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// Refuses the start of an app whose data is being saved or restored
    /// (ADR 0263).
    fn refuse_during_backup(&self, package: &str) -> Result<(), Failure> {
        if self.backups.is_working_on(package) {
            info!("start_refused_backup", package = package);
            return Err(Failure::new(
                ErrorCode::Busy,
                format!("the data of {package} is being saved or restored"),
            ));
        }
        Ok(())
    }

    /// Sets up the links from Windows to apps (once, at sysd's start).
    /// Serves the installs apps ask for (ADR 0211) on the broker channels
    /// opened from now on.
    pub fn set_app_installs(&self, i: Arc<crate::app_installs::AppInstalls>) {
        let _ = self.app_installs.set(i);
    }

    /// Where the system server's next alarms go (ADR 0234).
    pub fn set_alarms(&self, alarms: Arc<crate::alarms::Alarms>) {
        let _ = self.alarms.set(alarms);
    }

    /// Starts the system server for an alarm that is due, without an app: it
    /// delivers the alarm, which starts the app's process (ADR 0234).
    pub fn start_system_server_for_alarm(self: &Arc<Self>) -> Result<(), Failure> {
        self.start_system_server().map(|_| ())
    }

    fn start_system_server(self: &Arc<Self>) -> Result<Arc<SystemServer>, Failure> {
        self.wait_startup(framework::SYSTEM_PACKAGE)?;
        let fw = self
            .framework()
            .ok_or_else(|| Failure::new(ErrorCode::HostStartFailed, "the framework is missing"))?;
        let _starting = self.starting.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_system_server(&fw)
    }

    pub fn set_app_links(&self, links: Arc<crate::links::AppLinks>) {
        let _ = self.app_links.set(links);
    }

    /// Where the apps' folders for shared storage are; at sysd's start.
    pub fn set_user_folders(&self, folders: crate::user_folders::UserFolders) {
        let _ = self.user_folders.set(folders);
    }

    /// Below sysd's root unless [`Supervisor::set_user_folders`] was called.
    pub fn user_folders(&self) -> &crate::user_folders::UserFolders {
        self.user_folders.get_or_init(|| {
            crate::user_folders::UserFolders::new(
                crate::user_folders::Base::Below(self.layout.root.join("user-folders")),
                &self.layout.root.join("system"),
            )
        })
    }

    /// Runs `f` with what the user's folders need to know of `pkg`.
    fn with_folder_app<R>(
        &self,
        pkg: &InstalledPackage,
        f: impl FnOnce(&crate::user_folders::App) -> R,
    ) -> Result<R, crate::appcontainer::SandboxError> {
        let sb = crate::appcontainer::sandbox(&pkg.name, &pkg.salt)?;
        let label = self.store.presentation(pkg).label;
        Ok(f(&crate::user_folders::App {
            package: &pkg.name,
            label: label.as_deref().unwrap_or(&pkg.name),
            sid: &sb.sid,
            signers: self.store.signers(&pkg.name),
            rotated_from: &|signers| self.store.rotated_from(&pkg.name, signers),
            data: crate::appcontainer::data_dir(&self.layout, &pkg.name),
        }))
    }

    /// Keeps the data of `package` from being saved or restored until the
    /// answer is dropped; an error while that goes on (ADR 0263). For all
    /// that reads or writes in an app's data directory outside of the app.
    pub(crate) fn use_app_data(
        &self,
        package: &str,
    ) -> Result<crate::backup::DataUse, crate::documents::DocError> {
        self.backups.use_data(&self.layout, package).map_err(|n| {
            crate::documents::DocError::Io(std::io::Error::new(
                std::io::ErrorKind::ResourceBusy,
                n.why,
            ))
        })
    }

    /// [`Supervisor::use_app_data`] for the services that have work there.
    fn data_holder(self: &Arc<Self>) -> crate::backup::HoldData {
        let me = Arc::downgrade(self);
        Box::new(move |package| {
            // Without the supervisor no backup runs.
            let Some(s) = me.upgrade() else {
                return Ok(Box::new(()));
            };
            Ok(Box::new(s.backups.use_data(&s.layout, package)?))
        })
    }

    /// Where `path` of the shared storage of `package` is. The app's data is
    /// neither saved nor restored while the place is held.
    pub(crate) fn shared_place(
        &self,
        package: &str,
        path: &str,
    ) -> Result<crate::documents::shared::Place, crate::documents::DocError> {
        use crate::documents::DocError;
        let pkg = self
            .store
            .get_installed(package)?
            .ok_or(DocError::NotFound)?;
        let data_use = self.use_app_data(package)?;
        self.with_folder_app(&pkg, |app| self.user_folders().place(app, path))
            .map_err(|e| DocError::Io(std::io::Error::other(e.to_string())))?
            .map(|p| p.holding(data_use))
    }

    pub fn site_links(&self) -> Option<Arc<crate::site_links::SiteLinks>> {
        self.site_links.get().cloned()
    }

    /// Verifies which links of the web open the apps (ADR 0249), and keeps
    /// the result at `path`.
    pub fn set_up_site_links(
        self: &Arc<Self>,
        path: std::path::PathBuf,
        store: Arc<andruna_pkg::store::Store>,
        sites: Arc<dyn crate::site_links::Sites>,
    ) -> Arc<crate::site_links::SiteLinks> {
        let me = Arc::downgrade(self);
        let links = crate::site_links::SiteLinks::new(
            path,
            Box::new(move || {
                store
                    .list()
                    .iter()
                    .map(crate::site_links::App::of)
                    .collect()
            }),
            sites,
            Box::new(move |package| {
                if let Some(s) = me.upgrade()
                    && let Some(server) = s.system_server()
                {
                    s.announce_links(&server, package);
                }
            }),
        );
        let _ = self.site_links.set(links.clone());
        links
    }

    /// Tells `server` which links of the web open `package`.
    fn announce_links(&self, server: &SystemServer, package: &str) {
        let Some(links) = self.site_links() else {
            return;
        };
        links.tell(package, |v| {
            if let Err(e) = server.announce_links(package, v) {
                warn!("links_not_announced", package = package, error = e);
            }
        });
    }

    pub fn app_links(&self) -> Option<Arc<crate::links::AppLinks>> {
        self.app_links.get().cloned()
    }

    /// Gives a link from Windows (ADR 0199; `uri` is checked) to the
    /// activity of one of `packages` that takes it. A running app gets it
    /// as Android delivers it, and its window comes to the front; else the
    /// app starts with that activity. The system server starts first when
    /// it does not run.
    pub fn open_link(
        self: &Arc<Self>,
        packages: &[String],
        uri: &str,
        origin: &StartOrigin<'_>,
    ) -> Result<crate::links::LinkAnswer, Failure> {
        use crate::links::LinkAnswer;
        self.wait_startup(framework::SYSTEM_PACKAGE)?;
        let fw = self
            .framework()
            .ok_or_else(|| Failure::new(ErrorCode::HostStartFailed, "the framework is missing"))?;
        let server = {
            let _starting = self.starting.lock().unwrap_or_else(|e| e.into_inner());
            self.ensure_system_server(&fw)?
        };
        let answer = server
            .open_link(packages, uri, LINK_TIMEOUT)
            .map_err(|e| Failure::new(ErrorCode::Internal, e))?;
        match &answer {
            // The system server brings the window forward that shows it.
            LinkAnswer::Delivered { .. } => {}
            LinkAnswer::Start { package, activity } => {
                self.start_from(package, Some(activity), origin)?;
            }
            LinkAnswer::Choose(_) | LinkAnswer::Nobody => {}
        }
        Ok(answer)
    }

    /// The URI handoff to Windows' handlers (ADR 0160).
    pub fn uri_handoff(&self) -> &Arc<crate::uri::UriHandoff> {
        &self.uri_handoff
    }

    /// Andruna's own answers to settings intents (ADR 0202).
    fn settings_screens(self: &Arc<Self>) -> crate::uri::Screens {
        let (a, b, c) = (
            Arc::downgrade(self),
            Arc::downgrade(self),
            Arc::downgrade(self),
        );
        crate::uri::Screens {
            can_add_account: Box::new(move || {
                a.upgrade().is_some_and(|s| s.google().can_sign_in())
            }),
            add_account: Box::new(move |package| {
                use andruna_ipc::proto::SignInOutcome;
                let Some(s) = b.upgrade() else {
                    return false;
                };
                // One Google account at a time.
                if s.google().has_account() {
                    s.settings_notice(package, "settings_account_exists");
                    return false;
                }
                match s.google().sign_in_and_wait() {
                    SignInOutcome::SignedIn => true,
                    SignInOutcome::Cancelled => false,
                    _ => {
                        s.settings_notice(package, "settings_account_failed");
                        false
                    }
                }
            }),
            notice: Box::new(move |package, key| {
                if let Some(s) = c.upgrade() {
                    s.settings_notice(package, key);
                }
            }),
        }
    }

    /// A text of sysd's over the window of `package`, long enough to read.
    pub(crate) fn settings_notice(&self, package: &str, key: &str) {
        let text = crate::l10n::text(crate::l10n::Lang::current(), key, &[]);
        self.windows
            .show_toast(package, text, Duration::from_secs(6));
    }

    /// Forgets that `package`, now uninstalled, sees the user's accounts,
    /// its tokens, and the accounts of its own types.
    pub(crate) fn forget_account_of(self: &Arc<Self>, package: &str) -> std::io::Result<()> {
        self.accounts().forget_uninstalled();
        // Not through the file: a second store of it would race with this one.
        self.google().forget_package(package)
    }

    /// Asks the user which of the accounts `names`, of the apps `apps`
    /// (empty for a Google account), `package` gets.
    fn ask_account(&self, package: &str, names: Vec<String>, apps: Vec<String>) -> Option<usize> {
        let body = andruna_ipc::DialogBody::Accounts(andruna_ipc::AccountsDialog { names, apps });
        usize::from(self.ask_about_account(package, body)?).checked_sub(1)
    }

    fn ask_about_account(&self, package: &str, body: andruna_ipc::DialogBody) -> Option<u16> {
        let timeout = crate::permissions::DIALOG_TIMEOUT;
        match self.dialogs.request(package, body, timeout) {
            Ok(o) => Some(o.choice),
            Err(e) => {
                warn!(
                    "account_dialog_failed",
                    package = package,
                    error = format!("{e:?}")
                );
                None
            }
        }
    }

    /// The accounts of apps beside the Google account (ADR 0245).
    pub fn accounts(self: &Arc<Self>) -> &Arc<crate::accounts::Accounts> {
        self.accounts.get_or_init(|| {
            let me = Arc::downgrade(self);
            let (b, c, d) = (me.clone(), me.clone(), me.clone());
            crate::accounts::Accounts::new(
                &self.layout.root.join("system"),
                self.google().clone(),
                crate::accounts::Hooks {
                    packages: Box::new(move || {
                        me.upgrade().map(|s| s.store.records()).unwrap_or_default()
                    }),
                    label: Box::new(move |package| {
                        let label = b.upgrade().and_then(|s| {
                            let p = s.store.get_installed(package).ok()??;
                            s.store.presentation(&p).label
                        });
                        label.unwrap_or_else(|| package.to_string())
                    }),
                    choose: Box::new(move |package, names, apps| {
                        c.upgrade()?
                            .ask_account(package, names.to_vec(), apps.to_vec())
                    }),
                    grant: Box::new(move |package, account, app| {
                        let body = andruna_ipc::DialogBody::AccountAccess(
                            andruna_ipc::AccountAccessDialog {
                                account: account.into(),
                                app: app.into(),
                            },
                        );
                        d.upgrade().and_then(|s| s.ask_about_account(package, body))
                            == Some(andruna_ipc::choice::ALLOW)
                    }),
                },
            )
        })
    }

    /// The Google account, its tokens and the tier (ADR 0181, ADR 0182).
    pub fn google(self: &Arc<Self>) -> &Arc<crate::gms::GoogleServices> {
        self.google.get_or_init(|| {
            let me = Arc::downgrade(self);
            let me2 = Arc::downgrade(self);
            let me3 = Arc::downgrade(self);
            let layout = self.layout.clone();
            let g = crate::gms::GoogleServices::new(
                &self.layout.root.join("system"),
                crate::gms::Authenticator::microg(),
                crate::gms::Hooks {
                    // What is installed, also while microG is hidden: a
                    // sign-in shows microG only after it found it.
                    identity: Box::new(move |package: &str| {
                        let s = me.upgrade()?;
                        let p = s.store.get_installed(package).ok()??;
                        Some(crate::gms::Identity {
                            uid: p.uid,
                            signers: s.store.signers(package),
                        })
                    }),
                    data_dir: Box::new(move |package: &str| {
                        crate::appcontainer::data_dir(&layout, package)
                    }),
                    hold_data: self.data_holder(),
                    stop: Box::new(move |package: &str| {
                        if let Some(s) = me2.upgrade() {
                            s.stop_and_wait(package);
                        }
                    }),
                },
            );
            let sign_in = self.microg_sign_in(&g);
            sign_in.clear_left_over(
                &crate::appcontainer::data_dir(&self.layout, crate::gms::MICROG_PACKAGE)
                    .join(andruna_ipc::host::WEBVIEW_PROFILE),
                &self
                    .layout
                    .root
                    .join("system")
                    .join("google-sign-in-profile"),
            );
            g.set_driver(Arc::new(sign_in));
            let me4 = Arc::downgrade(self);
            g.set_chooser(Box::new(move |package, names| {
                let s = me4.upgrade()?;
                if names.is_empty() {
                    s.settings_notice(package, "settings_account_exists");
                    return None;
                }
                s.ask_account(package, names.to_vec(), vec![String::new(); names.len()])
            }));
            g.set_microg_listener(Box::new(move |on| {
                if let Some(s) = me3.upgrade() {
                    s.microg_switched(on);
                }
            }));
            g
        })
    }

    /// Shows or hides microG's packages at once (ADR 0182), when the
    /// Google services say microG is to be enabled (`on`: tier 1, or a
    /// sign-in runs) or not. Shown: the running system server learns them
    /// as at its start (uid, permissions, signers), before a sign-in's
    /// screen starts. Hidden: their processes stop and the system server
    /// forgets them, as at an uninstall (their data stays). A system
    /// server started later learns what [`PackageStore::names`] lists.
    fn microg_switched(&self, on: bool) {
        let Some(v) = self.store.microg() else {
            return;
        };
        if !v.apply(on) {
            return;
        }
        info!("microg_switched", on = on);
        if on {
            self.announce_microg();
        } else {
            for p in [crate::microg::VENDING, crate::microg::GMS] {
                self.stop_and_wait(p);
                self.reset_package_in_framework(p, true);
            }
        }
    }

    /// Tells the running system server about microG's packages when they
    /// are shown: after a switch, and after sysd installed or updated them
    /// while the system server ran.
    pub fn announce_microg(&self) {
        for p in [crate::microg::GMS, crate::microg::VENDING] {
            if self.package_installed(p) {
                info!("microg_announced", package = p);
            }
        }
    }

    /// Tells the running system server that `package` was installed or
    /// updated: it drops what it read from the APKs that were there before
    /// (their splits, components and native ABI) and learns the package as
    /// at its start. A system server started later reads the new files
    /// anyway. Returns whether the package was announced.
    pub fn package_installed(&self, package: &str) -> bool {
        if let Some(l) = self.app_links() {
            l.reconcile();
        }
        if let Some(l) = self.site_links() {
            l.sync();
        }
        let Some(server) = self.system_server() else {
            return false;
        };
        // Before the first line: the server reads the new files at once.
        if self.sees(package) {
            self.grant_code_to_system(package);
        }
        let announced = server
            .package_changed(package)
            .and_then(|_| self.announce_new_package(&server, package))
            .unwrap_or_else(|e| {
                warn!("announce_failed", package = package, error = e);
                false
            });
        self.announce_changed_grants();
        announced
    }

    /// Tells `server` about `package` as at its start: its code directory
    /// readable, its uid, permissions and signers. `Ok(false)` when the
    /// supervisor does not see the package (not installed, or hidden).
    pub fn announce_new_package(&self, server: &SystemServer, package: &str) -> io::Result<bool> {
        let Some(p) = self.store.get(package)? else {
            return Ok(false);
        };
        let Some(uid) = p.uid else {
            return Ok(false);
        };
        self.grant_code_to_system(&p.name);
        server.announce(
            &p.name,
            uid,
            &p.permissions,
            &crate::permissions::rationale(&*self.store, &p.name),
            &crate::permissions::allowed_ops(&*self.store, &p.name),
        )?;
        server.announce_signers(&p.name, &self.store.signers(&p.name))?;
        server.announce_installer(&p.name, self.store.installer(&p.name).as_deref())?;
        self.announce_links(server, &p.name);
        Ok(true)
    }

    /// Lets the system server read `package`'s code directory.
    fn grant_code_to_system(&self, package: &str) {
        let code = self.layout.app_dir().join(package);
        if let Err(e) = crate::appcontainer::grant_system(&code) {
            warn!("grant_system_failed", dir = code.display(), error = e);
        }
    }

    /// Whether the supervisor sees `package` (installed, and not hidden).
    pub fn sees(&self, package: &str) -> bool {
        self.store.get(package).is_ok_and(|p| p.is_some())
    }

    /// The names of the packages the system server learns at its start.
    pub fn package_names(&self) -> Vec<String> {
        self.store.names()
    }

    /// Stops a package's processes and waits (10 s at most) for them to end.
    fn stop_and_wait(&self, package: &str) {
        if self.stop(package).is_err() {
            return;
        }
        let until = Instant::now() + Duration::from_secs(10);
        while self.is_running(package) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The sign-in on microG's own screen (ADR 0180).
    fn microg_sign_in(
        self: &Arc<Self>,
        google: &Arc<crate::gms::GoogleServices>,
    ) -> crate::gms::signin::MicrogSignIn {
        use crate::gms::{MICROG_PACKAGE, signin};
        let (a, b, c, d) = (
            Arc::downgrade(self),
            Arc::downgrade(self),
            Arc::downgrade(self),
            Arc::downgrade(self),
        );
        let hold = self.data_holder();
        let screen = signin::Screen {
            hold_data: Box::new(move || hold(MICROG_PACKAGE)),
            start: Box::new(move || {
                let s = a.upgrade().ok_or("sysd is stopping")?;
                // A window of the stopped process may still be closing.
                let old = s.windows().windows_of(MICROG_PACKAGE);
                s.start_activity(MICROG_PACKAGE, signin::LOGIN_ACTIVITY)
                    .map_err(|e| format!("microG's sign-in screen did not start: {}", e.message))?;
                let new = s.windows().windows_of(MICROG_PACKAGE);
                Ok(new.into_iter().find(|w| !old.contains(w)).map(|w| w.0))
            }),
            wait_closed: Box::new(move |window| {
                let windows = b.upgrade().map(|s| s.windows().clone());
                if let Some(w) = windows {
                    let window = andruna_compositor::compositor::WindowId(window);
                    while !w.wait_closed(window, Duration::from_secs(3600)) {}
                }
            }),
            minimized: Box::new(move |window| {
                d.upgrade().is_some_and(|s| {
                    s.windows()
                        .native_window(andruna_compositor::compositor::WindowId(window))
                        .is_some_and(crate::sys::is_minimized)
                })
            }),
            stop: Box::new(move || {
                if let Some(s) = c.upgrade() {
                    s.stop_and_wait(MICROG_PACKAGE);
                }
            }),
            limits: signin::Limits::default(),
            profile: crate::appcontainer::data_dir(&self.layout, MICROG_PACKAGE)
                .join(andruna_ipc::host::SIGN_IN_WEBVIEW_PROFILE),
        };
        signin::MicrogSignIn::new(screen, Arc::downgrade(google))
    }

    /// Windows Hello, for the apps and the saved passwords: Windows shows
    /// one dialog at a time.
    pub fn hello(&self) -> &Arc<crate::hello::HelloService> {
        self.hello.get_or_init(|| {
            // Windows Hello's dialog is owned by the app's task window (ADR
            // 0169).
            let windows = self.windows.clone();
            crate::hello::HelloService::new(
                Box::new(crate::hello::WindowsVerifier),
                self.keystore.clone(),
                Box::new(move |package| {
                    windows
                        .window_of(package)
                        .and_then(|w| windows.native_window(w))
                }),
            )
        })
    }

    /// The saved passwords (ADR 0208).
    pub fn passwords(self: &Arc<Self>) -> &Arc<crate::passwords::PasswordService> {
        self.passwords.get_or_init(|| {
            let me = Arc::downgrade(self);
            let me2 = Arc::downgrade(self);
            let me3 = Arc::downgrade(self);
            let me4 = Arc::downgrade(self);
            let windows = self.windows.clone();
            let clipboard = self.clipboard.clone();
            let clipboard2 = self.clipboard.clone();
            let last_in_front = std::sync::atomic::AtomicIsize::new(0);
            let last_state = Mutex::new("");
            crate::passwords::PasswordService::new(
                &self.layout.root.join("system"),
                self.dialogs.clone(),
                self.hello().clone(),
                crate::passwords::Hooks {
                    identity: Box::new(move |package| {
                        let s = me3.upgrade()?;
                        let p = s.store.get_installed(package).ok()??;
                        Some(crate::passwords::Identity {
                            uid: p.uid?,
                            signers: s.store.signers(package),
                        })
                    }),
                    rotated_from: Box::new(move |package, signers| {
                        me4.upgrade()
                            .is_some_and(|s| s.store.rotated_from(package, signers))
                    }),
                    label: Box::new(move |package| {
                        me.upgrade()
                            .and_then(|s| {
                                let p = s.store.get_installed(package).ok()??;
                                s.store.presentation(&p).label
                            })
                            .unwrap_or_else(|| package.to_string())
                    }),
                    place: Box::new(move |package, at, rtl| {
                        let place = || {
                            let hwnd = windows
                                .window_of(package)
                                .and_then(|w| windows.native_window(w))
                                .ok_or("no_window")?;
                            // A click in the list may activate it: the app
                            // behind it is the one that was in front last.
                            if crate::sys::foreground_root_owner() == Some(hwnd) {
                                last_in_front.store(hwnd, Ordering::Relaxed);
                            } else if last_in_front.load(Ordering::Relaxed) != hwnd
                                || !crate::sys::sign_in_list_in_front()
                            {
                                return Err("not_in_front");
                            }
                            let layout = windows
                                .task_state(package)
                                .and_then(|t| t.0)
                                .ok_or("no_layout")?;
                            // In physical pixels, as the manager places it.
                            crate::hardening::win::init_ui_thread();
                            let g = crate::hardening::win::app_geometry(hwnd).ok_or("no_window")?;
                            crate::passwords::on_screen(&g, &layout, at, rtl)
                                .ok_or("outside_the_window")
                        };
                        let r = place();
                        // Looked at ten times a second: said when it changes.
                        let state = r.err().unwrap_or("shown");
                        let mut last = last_state.lock().unwrap_or_else(|e| e.into_inner());
                        if *last != state {
                            *last = state;
                            info!("password_list_place", package = package, state = state);
                        }
                        r.ok()
                    }),
                    copy: Box::new(move |password| {
                        clipboard.copy_secret(&String::from_utf8_lossy(password.expose()))
                    }),
                    clear_copy: Box::new(move |seq| {
                        if let Err(e) = clipboard2.clear_if(seq) {
                            warn!("password_copy_not_cleared", error = e);
                        }
                    }),
                    notice: Box::new(move |package, key| {
                        if let Some(s) = me2.upgrade() {
                            s.settings_notice(package, key);
                        }
                    }),
                },
            )
        })
    }

    /// [`Supervisor::shared_place`] for the services that open its files.
    fn shared_storage(self: &Arc<Self>) -> crate::documents::shared::SharedStorage {
        let me = Arc::downgrade(self);
        Box::new(move |package, path| {
            me.upgrade()
                .ok_or(crate::documents::DocError::NotFound)?
                .shared_place(package, path)
        })
    }

    /// The shared storage of all apps, for those the user lets have it (ADR
    /// 0255), and the media store's index (ADR 0256).
    pub fn shared_media(self: &Arc<Self>) -> &Arc<crate::shared_media::SharedMedia> {
        self.shared_media.get_or_init(|| {
            Arc::new(crate::shared_media::SharedMedia::new(
                Arc::new(MediaHost(Arc::downgrade(self))),
                &self.layout.root.join("system"),
            ))
        })
    }

    /// The downloads of the `downloads` provider (ADR 0220): into the
    /// apps' shared storage or the provider's cache in sysd's data, with
    /// their notifications through the system server's presenter.
    pub fn downloads(self: &Arc<Self>) -> &Arc<crate::downloads::Downloads> {
        self.downloads.get_or_init(|| {
            let (me, lan) = (Arc::downgrade(self), Arc::downgrade(self));
            let way = Arc::downgrade(self);
            crate::downloads::Downloads::new(
                self.shared_storage(),
                self.layout.root.join("system").join("downloads"),
                Box::new(move |change| {
                    if let Some(server) = me.upgrade().and_then(|s| s.system_server()) {
                        server.notification(change);
                    }
                }),
                Box::new(move |package| {
                    lan.upgrade().is_some_and(|s| s.use_local_network(package))
                }),
                Box::new(move |package| way.upgrade().ok_or(111)?.download_way(package)),
                self.data_holder(),
            )
        })
    }

    /// The camera window for apps that ask the camera app for a picture (ADR
    /// 0240).
    fn pictures(self: &Arc<Self>) -> Arc<crate::pictures::Pictures> {
        let me = Arc::downgrade(self);
        self.pictures
            .get_or_init(|| {
                Arc::new(crate::pictures::Pictures::new(
                    self.layout.root.clone(),
                    self.dialogs.clone(),
                    Box::new(move |package| me.upgrade().is_some_and(|s| s.is_running(package))),
                ))
            })
            .clone()
    }

    /// Windows' print dialog and printers for what apps print (ADR 0242).
    pub fn print(self: &Arc<Self>) -> &Arc<crate::print::Print> {
        self.print.get_or_init(|| {
            let windows = self.windows.clone();
            let me = Arc::downgrade(self);
            Arc::new(crate::print::Print::new(
                self.layout.root.join("system").join("print"),
                Box::new(crate::print::WindowsPrinter),
                crate::print::Hooks {
                    window_of: Box::new(move |package| {
                        let hwnd = windows
                            .window_of(package)
                            .and_then(|w| windows.native_window(w));
                        // As the share sheet: the dialog opens in front.
                        windows.take_foreground();
                        hwnd
                    }),
                    failed: Box::new(move |package| {
                        if let Some(s) = me.upgrade() {
                            s.settings_notice(package, "print_failed");
                        }
                    }),
                },
            ))
        })
    }

    /// Windows' share sheet for what apps share (ADR 0229), over the app's
    /// window.
    pub fn share(self: &Arc<Self>) -> &Arc<crate::share::Share> {
        self.share.get_or_init(|| {
            let windows = self.windows.clone();
            let (me, teller) = (Arc::downgrade(self), Arc::downgrade(self));
            Arc::new(crate::share::Share::new(
                self.layout.root.join("system").join("share"),
                Box::new(crate::share::WindowsSheet),
                crate::share::Hooks {
                    window_of: Box::new(move |package| {
                        let hwnd = windows
                            .window_of(package)
                            .and_then(|w| windows.native_window(w));
                        // The sheet opens in front of the app, so sysd needs
                        // the right to the foreground (ADR 0172).
                        windows.take_foreground();
                        hwnd
                    }),
                    label_of: Box::new(move |package| {
                        me.upgrade()
                            .and_then(|s| {
                                let p = s.store.get_installed(package).ok()??;
                                s.store.presentation(&p).label
                            })
                            .unwrap_or_else(|| package.to_string())
                    }),
                    refused: Box::new(move |package, why| {
                        let key = match why {
                            crate::share::Refused::TooLarge => "share_too_large",
                            crate::share::Refused::NoRoom => "share_no_room",
                        };
                        if let Some(s) = teller.upgrade() {
                            s.settings_notice(package, key);
                        }
                    }),
                    free: crate::sys::disk_free,
                },
            ))
        })
    }

    /// The services of the broker channel to the system server.
    pub fn broker(self: &Arc<Self>) -> Arc<Broker> {
        let me = Arc::downgrade(self);
        self.uri_handoff
            .set_default_screens(self.settings_screens());
        let broker = Broker::new(self.clipboard().clone(), self.documents.clone());
        let broker = match self.app_installs.get() {
            Some(i) => broker.with_installs(i.clone()),
            None => broker,
        };
        let binder = self
            .framework
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|f| f.binder.clone());
        Arc::new(
            broker
                .with_bluetooth(self.bluetooth(), binder)
                .with_keystore(self.keystore.clone())
                .with_accounts(self.accounts().clone())
                .with_uri_handoff(self.uri_handoff.clone())
                .with_passkeys(self.passkeys())
                .with_hello(self.hello().clone())
                .with_passwords(self.passwords().clone())
                .with_downloads(self.downloads().clone())
                .with_share(self.share().clone())
                .with_pictures(self.pictures())
                .with_drags(self.drags().clone())
                .with_windows(self.windows.clone())
                .with_print(self.print().clone())
                .with_nfc_readers(self.nfc_readers())
                .with_wifi(self.wifi().clone())
                .with_speech(self.speech.clone())
                .with_nsd_ledger(
                    self.layout
                        .root
                        .join("system")
                        .join("nsd-registrations.txt"),
                )
                .with_shared_storage(self.shared_storage())
                .with_local_network({
                    let me = Arc::downgrade(self);
                    Box::new(move |package| {
                        me.upgrade().is_some_and(|s| s.holds_local_network(package))
                    })
                })
                .with_permissions(Box::new(move |package, asked| {
                    me.upgrade()
                        .map(|s| s.request_permissions(package, asked))
                        .unwrap_or_else(|| vec![false; asked.len()])
                }))
                .with_chooser({
                    let me = Arc::downgrade(self);
                    Box::new(move |package, title, key, targets| {
                        let Some(s) = me.upgrade() else {
                            return Err(crate::dialogs::RequestError::Stopped);
                        };
                        crate::chooser::choose(
                            &s.defaults,
                            &s.dialogs,
                            package,
                            title,
                            key,
                            targets,
                            crate::permissions::DIALOG_TIMEOUT,
                        )
                    })
                })
                .with_shared_media(self.shared_media().clone(), {
                    let me = Arc::downgrade(self);
                    Box::new(move |sink| {
                        if let Some(s) = me.upgrade() {
                            *s.media_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
                        }
                    })
                })
                .with_contacts(
                    {
                        let me = Arc::downgrade(self);
                        Box::new(move |caller, request| match me.upgrade() {
                            Some(s) => s.contacts_call(caller, request),
                            None => andruna_ipc::broker::Reply::error(
                                andruna_ipc::broker::ErrorCode::Io,
                                "sysd is stopping",
                            ),
                        })
                    },
                    {
                        let contacts = self.contacts.clone();
                        Box::new(move |sink| contacts.set_change_sink(sink))
                    },
                )
                .with_location_changes({
                    let location = self.location.clone();
                    Box::new(move |sink| location.set_change_sink(sink))
                })
                .with_location({
                    let me = Arc::downgrade(self);
                    Box::new(move |caller, mode, satellite, max_age_ms, timeout_ms| {
                        match me.upgrade() {
                            Some(s) => {
                                s.location_call(caller, mode, satellite, max_age_ms, timeout_ms)
                            }
                            None => andruna_ipc::broker::Reply::error(
                                andruna_ipc::broker::ErrorCode::Io,
                                "sysd is stopping",
                            ),
                        }
                    })
                }),
        )
    }

    /// The apps the user always opens something with (ADR 0187).
    pub fn defaults(&self) -> &crate::chooser::Defaults {
        &self.defaults
    }

    /// Windows' location and the manual locations (ADR 0136).
    pub fn location(&self) -> &Arc<crate::location::LocationService> {
        &self.location
    }

    /// The voices installed in Windows (ADR 0239).
    pub fn speech(&self) -> &Arc<crate::speech::SpeechService> {
        &self.speech
    }

    /// Windows' contacts (ADR 0231).
    pub fn contacts(&self) -> &Arc<crate::contacts::ContactsService> {
        &self.contacts
    }

    /// The contacts provider's call for `caller` (ADR 0231): only an app
    /// that holds `READ_CONTACTS` is answered (one below API 23 is asked
    /// about here, at its first use, as for the microphone, ADR 0134).
    fn contacts_call(
        &self,
        caller: &andruna_ipc::broker::Caller,
        request: &andruna_ipc::contacts::Request,
    ) -> andruna_ipc::broker::Reply {
        use andruna_ipc::broker::{ErrorCode, Reply};
        if !self.may_use(&caller.package, andruna_pkg::permissions::READ_CONTACTS) {
            return Reply::error(
                ErrorCode::Denied,
                format!("{} does not hold READ_CONTACTS", caller.package),
            );
        }
        let r = self.contacts.answer(request);
        if let andruna_ipc::contacts::Response::Contacts { contacts, .. } = &r {
            info!(
                "contacts_served",
                package = caller.package,
                count = contacts.len()
            );
        }
        Reply::Contacts(r.encode())
    }

    /// What a permission dialog says about Windows: for the contacts, that
    /// Windows' privacy settings turn them off (ADR 0231); for location,
    /// about the PC's position, unless a location was chosen by hand for
    /// the app; nothing for other groups.
    fn windows_note(&self, package: &str, group: &str) -> andruna_ipc::WindowsLocation {
        if group == andruna_pkg::permissions::CONTACTS_GROUP && !self.contacts.enabled() {
            return andruna_ipc::WindowsLocation::Off;
        }
        if group != andruna_pkg::permissions::LOCATION_GROUP
            || self.location.manual_for(package).is_some()
        {
            return andruna_ipc::WindowsLocation::Unknown;
        }
        self.location
            .windows_location(crate::location::PROBE_TIMEOUT)
    }

    /// What `package` may see of the location: precise with
    /// `ACCESS_FINE_LOCATION`, approximate with `ACCESS_COARSE_LOCATION`.
    /// An app below API 23 is asked once, at its first use (as for the
    /// microphone, ADR 0134).
    pub fn location_access(&self, package: &str) -> crate::location::Access {
        use crate::location::Access;
        use andruna_pkg::permissions::{COARSE_LOCATION, FINE_LOCATION};
        let Some(info) = self.store.runtime(package) else {
            let listed = self
                .store
                .get(package)
                .ok()
                .flatten()
                .map(|p| p.permissions)
                .unwrap_or_default();
            return if listed.iter().any(|p| p == FINE_LOCATION) {
                Access::Fine
            } else if listed.iter().any(|p| p == COARSE_LOCATION) {
                Access::Coarse
            } else {
                Access::None
            };
        };
        let requests = |n: &str| info.requested.iter().any(|p| p == n);
        if requests(FINE_LOCATION) {
            if self.may_use(package, FINE_LOCATION) {
                return Access::Fine;
            }
            if !info.asks_at_runtime {
                // A legacy app was asked and said no.
                return Access::None;
            }
        }
        if requests(COARSE_LOCATION) && self.may_use(package, COARSE_LOCATION) {
            return Access::Coarse;
        }
        Access::None
    }

    /// What the process `pid` of `package` may use from now on (ADR 0248).
    fn set_uses(&self, run: &Run, uses: crate::apps::in_use::Uses) {
        // Held to the end: the start is finished under it.
        let processes = self.processes();
        match processes.host_of_run(run) {
            Some(h) => h.set_uses(uses),
            // Its start is not finished here: kept until it is.
            None => self.early_uses.said(run, uses),
        }
    }

    /// Whether `package` may have the location now: it is in use, or the user
    /// allowed it all the time (ADR 0248).
    fn locates_now(&self, package: &str) -> bool {
        crate::permissions::locates_always(&*self.store, package)
            || crate::apps::in_use::wait_any(
                self.hosts_of(package).iter().map(|h| &*h.in_use).collect(),
                |u| u.location,
                crate::apps::in_use::SETTLE,
            )
    }

    /// What `package` may have of the location at this moment: nothing is
    /// waited for and nobody is asked.
    fn location_still(&self, package: &str) -> crate::location::Access {
        use crate::location::Access;
        use andruna_pkg::permissions::{COARSE_LOCATION, FINE_LOCATION};
        let in_use = crate::permissions::locates_always(&*self.store, package)
            || self
                .hosts_of(package)
                .iter()
                .any(|h| h.in_use.get().location);
        if !in_use {
            return Access::None;
        }
        let Some(info) = self.store.runtime(package) else {
            return self.location_access(package);
        };
        let has = |n: &str| info.requested.iter().any(|p| p == n) && info.state.is_granted(n);
        if has(FINE_LOCATION) {
            Access::Fine
        } else if has(COARSE_LOCATION) {
            Access::Coarse
        } else {
            Access::None
        }
    }

    /// The `location` service's call for `caller` (ADR 0136).
    fn location_call(
        &self,
        caller: &andruna_ipc::broker::Caller,
        mode: andruna_ipc::broker::LocationMode,
        satellite: bool,
        max_age_ms: u32,
        timeout_ms: u32,
    ) -> andruna_ipc::broker::Reply {
        use crate::location::Access;
        use andruna_compositor::chrome::LocationUse;
        use andruna_ipc::broker::{ErrorCode, LocationMode, Reply};
        if mode == LocationMode::Served {
            // Another app (microG) gets the location for it: the system
            // server saw the app op and says so again every few seconds
            // while it lasts. Not a use by the app itself, so nothing here
            // asks the user or Windows.
            self.windows.location_used(
                &caller.package,
                LocationUse::Position {
                    hold: Duration::ZERO,
                },
            );
            self.location
                .note_use(&caller.package, andruna_ipc::LocationUses::MICROG);
            info!("location_served_by_other", package = caller.package);
            return Reply::Location(Default::default());
        }
        // Not in use, and not allowed all the time: as Android, no position
        // and no error (ADR 0248).
        let mode = if mode != LocationMode::Status && !self.locates_now(&caller.package) {
            info!("location_not_in_use", package = caller.package);
            LocationMode::Status
        } else {
            mode
        };
        let access = if mode == LocationMode::Status {
            // An app that requests location but does not hold it yet will
            // likely ask: the dialog's look at Windows starts now.
            if let Some(info) = self.store.runtime(&caller.package)
                && info.asks_at_runtime
                && [
                    andruna_pkg::permissions::FINE_LOCATION,
                    andruna_pkg::permissions::COARSE_LOCATION,
                ]
                .iter()
                .any(|p| info.requested.iter().any(|r| r == p) && !info.state.is_granted(p))
            {
                self.location.warm_probe();
            }
            Access::None
        } else {
            match self.location_access(&caller.package) {
                Access::None => {
                    return Reply::error(
                        ErrorCode::Denied,
                        format!(
                            "{} holds neither ACCESS_FINE_LOCATION nor ACCESS_COARSE_LOCATION",
                            caller.package
                        ),
                    );
                }
                a => a,
            }
        };
        let a = self.location.answer(
            &caller.package,
            access,
            mode,
            satellite,
            Duration::from_millis(u64::from(max_age_ms)),
            Duration::from_millis(u64::from(timeout_ms)),
            &|| self.location_still(&caller.package),
        );
        // The task window's location indicator follows the app's use (ADR
        // 0145): a request for a position turns it on for the request's
        // interval (its maximum age; none for the last known position, where
        // the light itself learns how often the app polls), and a registered
        // listener's status checks keep it on.
        let used = match mode {
            LocationMode::Status => LocationUse::Status,
            LocationMode::Last | LocationMode::Served => LocationUse::Position {
                hold: Duration::ZERO,
            },
            LocationMode::Current => LocationUse::Position {
                hold: Duration::from_millis(u64::from(max_age_ms)),
            },
        };
        self.windows.location_used(&caller.package, used);
        if mode != LocationMode::Status {
            self.location
                .note_use(&caller.package, andruna_ipc::LocationUses::DIRECT);
            info!(
                "location_served",
                package = caller.package,
                access = format!("{access:?}"),
                mode = format!("{mode:?}"),
                enabled = a.enabled,
                fix = a.fix.is_some(),
                source = a.fix.as_ref().map_or(0, |f| f.source),
                manual = a.manual
            );
        }
        Reply::Location(a)
    }

    /// Answers an app's `requestPermissions` (ADR 0134): asks the user
    /// what needs asking, stores the answers and tells the system server
    /// the package's new permissions.
    pub fn request_permissions(&self, package: &str, asked: &[String]) -> Vec<bool> {
        // Not while a connection of the app asks the same; a refusal there
        // meanwhile is the answer here too.
        let refusals = crate::permissions::local_network_refusals(&*self.store, package);
        let turn = asked
            .iter()
            .any(|p| p == andruna_pkg::permissions::LOCAL_NETWORK)
            .then(|| self.local_turn(package));
        let _turn = turn
            .as_ref()
            .map(|t| t.lock().unwrap_or_else(|e| e.into_inner()));
        let note = |package: &str, group: &str| self.windows_note(package, group);
        let r = crate::permissions::request_after(
            &*self.store,
            &self.dialogs,
            package,
            asked,
            refusals,
            &note,
            crate::permissions::DIALOG_TIMEOUT,
        );
        info!(
            "permissions_requested",
            package = package,
            asked = asked.join(","),
            results = format!("{:?}", r.results)
        );
        if r.changed {
            self.announce_package(package);
        }
        r.results
    }

    /// What the user decides for `package` (ADR 0203).
    pub fn permission_settings(&self, package: &str) -> Vec<PermissionSetting> {
        self.store
            .runtime(package)
            .map(|i| crate::permissions::settings(&i))
            .unwrap_or_default()
            .into_iter()
            .map(|mut s| {
                // Allowed here, but Windows gives apps no contacts.
                if s.name == andruna_pkg::permissions::CONTACTS_GROUP
                    && s.state != andruna_ipc::PermissionState::Off
                    && !self.contacts.enabled()
                {
                    s.state = andruna_ipc::PermissionState::OnButOffInWindows;
                }
                s
            })
            .collect()
    }

    /// The user allows `name` (a permission group or a special app access)
    /// for `package`, or takes it back, on the manager's page of the app.
    /// Losing what a running process may have open (a runtime permission,
    /// all files access) ends the process, as on Android.
    pub fn set_permission(&self, package: &str, name: &str, allowed: bool) -> Result<(), Failure> {
        let c = crate::permissions::set(&*self.store, package, name, allowed)?;
        info!(
            "permission_set",
            package = package,
            name = name,
            allowed = allowed,
            changed = c.changed
        );
        if c.changed {
            self.announce_package(package);
        }
        if c.ends_process {
            let _ = self.stop_for(package, StopCause::PermissionRevoked);
        }
        Ok(())
    }

    /// Whether `package` may use what permission `name` guards, for a use
    /// sysd brokers (the microphone, ADR 0134).
    pub fn may_use(&self, package: &str, name: &str) -> bool {
        let note = |package: &str, group: &str| self.windows_note(package, group);
        let u = crate::permissions::may_use(
            &*self.store,
            &self.dialogs,
            package,
            name,
            &note,
            crate::permissions::DIALOG_TIMEOUT,
        );
        if u.changed {
            self.announce_package(package);
        }
        u.allowed
    }

    fn local_turn(&self, package: &str) -> Arc<Mutex<Vec<u32>>> {
        self.local_turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(package.to_string())
            .or_default()
            .clone()
    }

    /// Whether `package` may use the local network now (ADR 0247); no
    /// question.
    pub fn holds_local_network(&self, package: &str) -> bool {
        let none = Duration::ZERO;
        crate::permissions::local_network(&*self.store, &self.dialogs, package, false, none).allowed
    }

    /// The first use of the local network by the process `h`: tells it the
    /// answer.
    fn ask_local_network(&self, h: &Arc<HostProcess>) {
        self.local_network_for(&h.key.package, h.pid);
        self.tell_local_network(h, true);
    }

    /// A use of the local network that sysd makes for `package` (a
    /// download): whether it may, after the question when that is due.
    pub fn use_local_network(&self, package: &str) -> bool {
        self.local_network_for(package, self.host_pid(package).unwrap_or(0))
    }

    /// Asks the user when that is due, once per process when the question
    /// is closed without an answer.
    fn local_network_for(&self, package: &str, pid: u32) -> bool {
        let turn = self.local_turn(package);
        let mut closed_for = turn.lock().unwrap_or_else(|e| e.into_inner());
        let u = crate::permissions::local_network(
            &*self.store,
            &self.dialogs,
            package,
            !closed_for.contains(&pid),
            crate::permissions::DIALOG_TIMEOUT,
        );
        if u.unanswered {
            let processes = self.processes();
            closed_for.retain(|p| processes.host_of(package, *p).is_some());
            closed_for.push(pid);
        }
        info!(
            "local_network_used",
            package = package,
            pid = pid,
            allowed = u.allowed
        );
        if u.changed {
            self.announce_package(package);
        }
        u.allowed
    }

    /// Tells the process `h` what it may do on the local network now; a
    /// refusal only as an `answer`, since the user may still be asked.
    fn tell_local_network(&self, h: &Arc<HostProcess>, answer: bool) {
        if h.isolated {
            return;
        }
        use andruna_ipc::host::LocalAccess;
        let _order = self.local_told.lock().unwrap_or_else(|e| e.into_inner());
        let a = match (
            self.holds_local_network(&h.key.package),
            h.private_network(),
        ) {
            (true, true) => LocalAccess::Allowed,
            (true, false) => LocalAccess::ThroughSysd,
            (false, _) if answer => LocalAccess::Refused,
            (false, _) => return,
        };
        h.send_local_network(a);
    }

    /// Tells the running system server `package`'s current permissions, and
    /// the app's processes about the local network.
    fn announce_package(&self, package: &str) {
        for h in self.hosts_of(package) {
            self.tell_local_network(&h, false);
        }
        let Some(server) = self.system_server() else {
            return;
        };
        if let Ok(Some(p)) = self.store.get(package)
            && let Some(uid) = p.uid
            && let Err(e) = server.announce(
                &p.name,
                uid,
                &p.permissions,
                &crate::permissions::rationale(&*self.store, &p.name),
                &crate::permissions::allowed_ops(&*self.store, &p.name),
            )
        {
            warn!("announce_failed", package = package, error = e);
        }
    }

    /// The package whose host process has this process id.
    pub fn package_for_pid(&self, pid: u32) -> Option<String> {
        self.processes()
            .host_by_pid(pid)
            .map(|h| h.key.package.clone())
    }

    /// A process opened a sound input of the PC (ADR 0254). Apps record
    /// through sysd, so one that does it itself passes the permission by:
    /// it is ended at once, and the user is told.
    pub fn sound_input_opened(&self, pid: u32) {
        let host = self.processes().host_by_pid(pid);
        // sysd itself, and every other program of the user.
        let Some(h) = host else { return };
        // A second stream of a process that is being ended says nothing new.
        let told = h.was_stopped();
        h.kill(StopCause::MicrophoneBlocked);
        if told {
            return;
        }
        warn!("microphone_blocked", package = h.key.package, pid = pid);
        self.events.publish(EventKind::MicrophoneBlocked {
            package: h.key.package.clone(),
        });
    }

    /// Starts one activity of `package`, also when the package already runs
    /// (its window is then focused).
    pub fn start_activity(
        self: &Arc<Self>,
        package: &str,
        activity: &str,
    ) -> Result<(u32, bool), Failure> {
        self.start_from(package, Some(activity), &StartOrigin::new("api"))
    }

    /// Starts `package`, or brings its task forward as it is when it already
    /// runs. Returns the host's process id and whether it was already
    /// running.
    pub fn start(self: &Arc<Self>, package: &str) -> Result<(u32, bool), Failure> {
        self.start_from(package, None, &StartOrigin::new("api"))
    }

    /// Starts `package` (or its `activity`) with a window for a request
    /// from `origin`, which the log names; as [`Supervisor::start`] and
    /// [`Supervisor::start_activity`].
    pub fn start_from(
        self: &Arc<Self>,
        package: &str,
        activity: Option<&str>,
        origin: &StartOrigin<'_>,
    ) -> Result<(u32, bool), Failure> {
        log_start_request(package, activity, origin, false);
        if let Some(a) = activity
            && !is_valid_activity_name(a)
        {
            return Err(Failure::new(
                ErrorCode::InvalidPackageName,
                format!("`{a}` is not a valid activity name"),
            ));
        }
        let Started {
            pid,
            already_running,
            asked,
        } = self.start_with(package, activity, false, None)?;
        if already_running
            && !origin.server_has_activity()
            && let Some(server) = self.system_server()
            && let Err(e) = server.open_activity(package, activity, asked)
        {
            warn!("open_activity_failed", package = package, error = e);
        }
        Ok((pid, already_running))
    }

    /// The number of the last stop, for a start that is asked for now.
    pub fn asked(&self) -> Asked {
        self.processes().asked()
    }

    /// The user clicked the notification `id` with `tag` of `package`: the
    /// system server sends its content intent, which starts the package or
    /// brings it forward (ADR 0187). Without a system server the
    /// notification's intent is gone with it and the package is opened.
    /// Returns as [`Supervisor::start`]; the process id is 0 while the
    /// package does not run yet.
    pub fn click_notification(
        self: &Arc<Self>,
        package: &str,
        id: i32,
        tag: &str,
        client_pid: Option<u32>,
    ) -> Result<(u32, bool), Failure> {
        self.tell_notification(package, id, client_pid, "ClickNotification", |server| {
            server.notification_clicked(package, id, tag)
        })
    }

    /// The user pressed a button of a notification of `package`: the system
    /// server sends the action's intent (ADR 0207). Otherwise as
    /// [`Supervisor::click_notification`].
    pub fn press_notification_action(
        self: &Arc<Self>,
        package: &str,
        press: &framework::ActionPress<'_>,
        client_pid: Option<u32>,
    ) -> Result<(u32, bool), Failure> {
        if press.text.len() > andruna_ipc::MAX_REPLY {
            return Err(Failure::new(
                ErrorCode::Malformed,
                "the text is longer than a notification's reply may be".to_string(),
            ));
        }
        let locked = crate::sys::session_locked();
        self.tell_notification(
            package,
            press.id,
            client_pid,
            "PressNotificationAction",
            |server| server.notification_action(package, press, locked),
        )
    }

    /// Passes what the user did with the notification `id` of `package` to
    /// the system server with `tell`, or opens the package without one.
    fn tell_notification(
        self: &Arc<Self>,
        package: &str,
        id: i32,
        client_pid: Option<u32>,
        request: &str,
        tell: impl FnOnce(&framework::SystemServer) -> std::io::Result<()>,
    ) -> Result<(u32, bool), Failure> {
        if let Some(server) = self.server_for_click(package)? {
            match tell(&server) {
                Ok(()) => {
                    info!(
                        "notification_click",
                        package = package,
                        id = id,
                        request = request
                    );
                    return Ok((self.host_pid(package).unwrap_or(0), true));
                }
                Err(e) => warn!("notification_click_failed", package = package, error = e),
            }
        }
        self.start_from(package, None, &StartOrigin::client(request, client_pid))
    }

    /// The user chose the shortcut `id` of `package` in its jump list
    /// (ADR 0251): the system server starts its intents as the app's, or
    /// opens the app when it does not have that shortcut any more. Returns
    /// as [`Supervisor::click_notification`].
    pub fn open_shortcut(
        self: &Arc<Self>,
        package: &str,
        id: &str,
        client_pid: Option<u32>,
    ) -> Result<(u32, bool), Failure> {
        if id.is_empty() || id.len() > crate::shortcuts::MAX_ID {
            return Err(Failure::new(
                ErrorCode::Malformed,
                "not the id of a shortcut".to_string(),
            ));
        }
        if let Some(server) = self.server_for_click(package)? {
            match server.open_shortcut(package, id) {
                Ok(()) => {
                    // Without the id, which may name a person.
                    info!("shortcut_opened", package = package);
                    return Ok((self.host_pid(package).unwrap_or(0), true));
                }
                Err(e) => warn!("shortcut_open_failed", package = package, error = e),
            }
        }
        self.start_from(
            package,
            None,
            &StartOrigin::client("OpenShortcut", client_pid),
        )
    }

    /// The system server, started when it does not run, to tell of what the
    /// user clicked in the shell for `package`; `None` when it does not
    /// start or the package is not installed.
    fn server_for_click(
        self: &Arc<Self>,
        package: &str,
    ) -> Result<Option<Arc<framework::SystemServer>>, Failure> {
        if !is_valid_package_name(package) {
            return Err(Failure::new(
                ErrorCode::InvalidPackageName,
                format!("`{package}` is not a valid package name"),
            ));
        }
        if !matches!(self.store.get_installed(package), Ok(Some(_))) {
            return Ok(None);
        }
        // It knows what notifications and shortcuts send from before
        // (ADR 0207, ADR 0251).
        Ok(self.system_server().or_else(|| {
            self.start_system_server()
                .inspect_err(|e| {
                    warn!("click_without_server", package = package, error = e.message)
                })
                .ok()
        }))
    }

    /// Starts `package`'s main process without a task window, as
    /// [`Supervisor::start_process`] does for the system server.
    pub fn start_background(
        self: &Arc<Self>,
        package: &str,
        reason: &str,
    ) -> Result<(u32, bool), Failure> {
        log_start_request(
            package,
            None,
            &StartOrigin::new(&format!("system_server:{reason}")),
            true,
        );
        let asked = self.processes().asked();
        self.start_with(package, None, true, Some(asked))
            .map(Started::into_pair)
    }

    /// Starts the process `key` without a task window, for background work
    /// the system server has for it (a broadcast to a manifest receiver, a
    /// service, a job, a provider), which it `asked` for then. Nothing
    /// happens when it already runs. Only framework apps have such work.
    /// `reason` is the system server's, for the log; `isolated`: the work is
    /// an isolated service's.
    fn start_process(
        self: &Arc<Self>,
        key: &ProcessKey,
        reason: &str,
        asked: Asked,
        isolated: bool,
    ) -> Result<(u32, bool), Failure> {
        info!(
            "start_request",
            package = key.package,
            activity = "",
            source = format!("system_server:{reason}"),
            client_pid = "",
            background = true,
            process = key
        );
        self.start_in(
            &key.package,
            || key.clone(),
            None,
            true,
            Some(asked),
            isolated,
        )
        .map(Started::into_pair)
    }

    /// Starts `activity` in the process `key`, which the system server says
    /// it runs in, with a window of that process (ADR 0262); it `asked` for
    /// that then.
    fn show_in(
        self: &Arc<Self>,
        key: &ProcessKey,
        activity: &str,
        asked: Asked,
    ) -> Result<(u32, bool), Failure> {
        log_start_request(
            &key.package,
            Some(activity),
            &StartOrigin::new(PENDING_INTENT),
            false,
        );
        self.start_in(
            &key.package,
            || key.clone(),
            Some(activity),
            false,
            Some(asked),
            false,
        )
        .map(Started::into_pair)
    }

    /// The process `activity` of `package` runs in (`None`: the activity a
    /// launch by package opens), the main one when its manifest cannot be
    /// read, which the start tells of. An activity it does not have, or one
    /// of an alias the app switched since, is the system server's to find.
    fn activity_key(&self, package: &str, activity: Option<&str>) -> ProcessKey {
        match self.store.processes(package) {
            Ok(p) if self.own_windows() => {
                ProcessKey::new(package, p.of_activity(package, activity))
            }
            Ok(p) => ProcessKey::new(package, &p.main),
            Err(_) => ProcessKey::new(package, package),
        }
    }

    /// Whether every process that shows activities has a window of its own.
    /// With the windows in sysd's own process a package has one, its main
    /// process's.
    fn own_windows(&self) -> bool {
        self.windows.window_owner() == crate::wm::WindowOwner::App
    }

    /// The resolved name of `package`'s main process.
    fn main_name(&self, package: &str) -> Result<String, Failure> {
        self.store
            .main_process(package)
            .map_err(|e| Failure::new(ErrorCode::HostStartFailed, e.to_string()))
    }

    /// Takes the turn to start a process of `package`, `key`: one start goes
    /// on at a time. An app that is being installed, updated or uninstalled
    /// starts when that ended; other apps start meanwhile. `asked` as for
    /// [`Processes::begin`].
    fn begin_start(
        &self,
        package: &str,
        asked: Option<Asked>,
        key: impl Fn() -> ProcessKey,
    ) -> Result<Begun<'_>, Failure> {
        if !is_valid_package_name(package) {
            return Err(Failure::new(
                ErrorCode::InvalidPackageName,
                format!("`{package}` is not a valid package name"),
            ));
        }
        self.wait_startup(package)?;
        loop {
            // At once, not after the hours a large backup can take.
            self.refuse_during_backup(package)?;
            self.store.wait_settled(package);
            let turn = self.starting.lock().unwrap_or_else(|e| e.into_inner());
            self.refuse_during_backup(package)?;
            if self.store.is_changing(package) {
                continue;
            }
            let key = key();
            if !self.processes().begin(&key, asked) {
                return Err(stopped_meanwhile(&key));
            }
            let begun = Begun {
                sup: self,
                key,
                _turn: turn,
            };
            // Once more, now that the start is known: a change that comes
            // from here on finds the package running and stops it.
            if !self.store.is_changing(package) {
                return Ok(begun);
            }
        }
    }

    /// The record of `package`, when one more process of it can be started.
    fn startable(&self, package: &str) -> Result<InstalledPackage, Failure> {
        let pkg = match self.store.get(package) {
            Ok(Some(p)) => p,
            Ok(None) => {
                return Err(Failure::new(
                    ErrorCode::NotInstalled,
                    format!("{package} is not installed"),
                ));
            }
            Err(e) => {
                error!("package_record_failed", package = package, error = e);
                return Err(Failure::new(ErrorCode::HostStartFailed, e.to_string()));
            }
        };
        let most = self.process_limits().total;
        if self.processes().len() >= most {
            return Err(Failure::new(
                ErrorCode::Busy,
                format!("{most} app processes are already running"),
            ));
        }
        if !self.config.exe.is_file() {
            return Err(Failure::new(
                ErrorCode::HostStartFailed,
                format!("{} is missing", self.config.exe.display()),
            ));
        }
        // Such an app may run or may miss its native libraries: it is
        // started, and the log says why a crash report is expected.
        if self.store.lacks_required_splits(package) {
            warn!("package_incomplete", package = package, missing = "splits");
        }
        Ok(pkg)
    }

    /// Tells the system server that a process it asked for does not come,
    /// so that what waits for it goes on.
    fn tell_start_failed(&self, key: &ProcessKey, asked: Asked, e: &Failure) {
        let Some(fw) = self.framework() else { return };
        let server = fw.server.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(s) = server
            && let Err(err) = s.start_failed(key, asked, &e.message)
        {
            warn!(
                "start_failed_not_told",
                package = key.package,
                error = err,
                process = key
            );
        }
    }

    /// The process of `run`, which the system server wants ended, marked as
    /// ending; `None` when that run is over (it ended, or a newer one took
    /// its place), or when nobody needed it (`unused`) and a start took it
    /// for its window meanwhile ([`Self::take_for_window`]).
    fn host_to_end(&self, run: &Run, unused: bool) -> Option<Arc<HostProcess>> {
        // Held while it is marked: a start takes it before or not at all.
        let p = self.processes();
        let h = p.host_to_end(run, unused);
        match &h {
            Some(h) => h.stopping(StopCause::Requested),
            None => info!(
                "kill_process_ignored",
                package = run.key.package,
                pid = run.pid,
                process = run.key
            ),
        }
        h
    }

    /// Takes the process `h`, which has no window, for a start that gives it
    /// one; false when it has one or ends. From here on the system server
    /// cannot have it ended because nobody needs it: it does not know of the
    /// start yet.
    fn take_for_window(&self, h: &HostProcess) -> bool {
        let mut p = self.processes();
        let free =
            p.is_background(h.pid) && !p.is_closing(h.pid) && !h.was_stopped() && !h.is_ending();
        if free {
            p.set_background(h.pid, false);
        }
        free
    }

    /// The last activity of `package`'s process `pid` is gone and its window
    /// closes: from now on it is a process for background work, stopped when
    /// the system server says it is idle (`kill-process`), and given a new
    /// window when the user opens the app.
    fn window_given_up(&self, run: &Run) {
        let mut p = self.processes();
        if p.host_of_run(run).is_some() {
            p.set_background(run.pid, true);
        }
    }

    /// Whether `package` runs for background work only: none of its
    /// processes has a task window (or its last activity finished).
    pub fn runs_in_background(&self, package: &str) -> bool {
        let p = self.processes();
        let hosts = p.hosts_of(package);
        !hosts.is_empty() && hosts.iter().all(|h| p.is_background(h.pid))
    }

    /// The apps that run, by package: those with a window, those that work
    /// without one and those kept without a use.
    pub fn running_apps(&self) -> Vec<RunningApp> {
        let packages = self.processes().packages();
        packages
            .into_iter()
            .filter(|p| counts_as_activity(p))
            .map(|package| RunningApp {
                state: if self.is_cached(&package) {
                    RunState::Cached
                } else if self.runs_in_background(&package) {
                    RunState::Background
                } else {
                    RunState::Window
                },
                package,
            })
            .collect()
    }

    fn boot_image(&self) -> Option<Arc<BootImage>> {
        if !self.config.map_boot_image {
            return None;
        }
        let mut g = self.boot.lock().unwrap_or_else(|e| e.into_inner());
        if let Boot::Ready(b) = &*g {
            return b.clone();
        }
        let t = Instant::now();
        let b = match BootImage::open(
            &self.config.art_root,
            &self.layout.root.join("cache").join("boot-image"),
        ) {
            Ok(Some(b)) => {
                info!(
                    "boot_image_ready",
                    base = format!("{:#x}", b.layout.base),
                    size = b.layout.size,
                    extents = b.layout.extents.len(),
                    view_file = b.view_file.display(),
                    ms = format!("{:.1}", t.elapsed().as_secs_f64() * 1000.0)
                );
                Some(Arc::new(b))
            }
            Ok(None) => {
                info!(
                    "boot_image_absent",
                    art_root = self.config.art_root.display()
                );
                None
            }
            Err(e) => {
                // Apps still run: ART then reads the image files itself.
                error!("boot_image_failed", error = e);
                None
            }
        };
        *g = Boot::Ready(b.clone());
        b
    }

    /// Lets the containers read the runtime files (idempotent; the
    /// installer does the same).
    fn grant_runtime(&self) {
        if self.granted.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut dirs: Vec<PathBuf> = vec![self.config.art_root.clone()];
        if let Some(r) = self.framework().and_then(|fw| fw.system_root.clone()) {
            dirs.push(r);
        }
        if let Some(d) = self.config.exe.parent()
            && !self.config.art_root.starts_with(d)
        {
            dirs.push(d.to_path_buf());
        }
        for d in dirs {
            if let Err(e) = crate::appcontainer::grant_runtime(&d) {
                warn!("grant_runtime_failed", dir = d.display(), error = e);
            }
        }
    }

    /// Starts `package` with a window at `activity`, in the process that one
    /// runs in, or brings the app forward as it is; its main process without
    /// a window for `background` work. `asked` as for [`Processes::begin`].
    fn start_with(
        self: &Arc<Self>,
        package: &str,
        activity: Option<&str>,
        background: bool,
        asked: Option<Asked>,
    ) -> Result<Started, Failure> {
        self.start_in(
            package,
            || {
                if background {
                    // A name that cannot be read is told of when it starts.
                    let name = self.store.main_process(package);
                    return ProcessKey::new(package, name.as_deref().unwrap_or(package));
                }
                activity
                    .is_none()
                    .then(|| self.shown_process(package))
                    .flatten()
                    .unwrap_or_else(|| self.activity_key(package, activity))
            },
            activity,
            background,
            asked,
            false,
        )
    }

    /// The process of `package` whose window a launch without an activity
    /// brings forward: of several, the one the user is in, else the one that
    /// opened last. None whose window closes.
    fn shown_process(&self, package: &str) -> Option<ProcessKey> {
        let front = self.windows.window_of(package);
        let keys: Vec<ProcessKey> = front
            .into_iter()
            .chain(self.windows.windows_of(package))
            .filter_map(|w| self.windows.process_of(w))
            .collect();
        let p = self.processes();
        keys.into_iter().find(|k| {
            p.host(k).is_some_and(|h| {
                !p.is_closing(h.pid)
                    && !p.is_background(h.pid)
                    && !h.was_stopped()
                    && !h.is_ending()
            })
        })
    }

    /// Starts the process `key` of `package`: with a window for `activity`
    /// (`None`: the launcher activity), or without one for `background`
    /// work, `isolated` from its app or not. One that runs is given a window
    /// when it has none, else brought forward. `asked` as for
    /// [`Processes::begin`].
    fn start_in(
        self: &Arc<Self>,
        package: &str,
        key: impl Fn() -> ProcessKey,
        activity: Option<&str>,
        background: bool,
        asked: Option<Asked>,
        isolated: bool,
    ) -> Result<Started, Failure> {
        let begun = self.begin_start(package, asked, key)?;
        let asked = self.processes().begun_at(&begun.key);
        let (pid, already_running) =
            self.go_on_with(&begun, package, activity, background, isolated)?;
        Ok(Started {
            pid,
            already_running,
            asked,
        })
    }

    /// The start `begun`, as for [`Self::start_in`].
    fn go_on_with(
        self: &Arc<Self>,
        begun: &Begun<'_>,
        package: &str,
        activity: Option<&str>,
        background: bool,
        isolated: bool,
    ) -> Result<(u32, bool), Failure> {
        let key = begun.key.clone();
        if !background {
            self.processes().begun_with_window(&key);
        }
        // After a restore that was cut off and could not be ended at sysd's
        // start, the app must not run with half of its data.
        crate::backup::settle(&self.layout, package).map_err(|(c, m)| Failure::new(c, m))?;
        let host = || self.processes().host(&key);
        if host().is_some_and(|h| h.isolated != isolated) {
            return Err(Failure::new(
                ErrorCode::HostStartFailed,
                format!("{key} is the name of an isolated process and of another one"),
            ));
        }
        let taken = loop {
            let Some(h) = host() else { break None };
            // The user just closed its window: it gets a new one after that.
            self.wait_closed(h.pid, CLOSE_LIMIT);
            if !background && self.take_for_window(&h) {
                break Some(h);
            }
            if !(h.was_stopped() || self.processes().is_closing(h.pid) || h.is_ending()) {
                break None;
            }
            // It did not close its window in time, the system server ends it,
            // or it ends by itself (the system server saw that first and asks for
            // a new one): the new process comes after it.
            if self.wait_exit(package, h.pid, STOP_GRACE * 2).is_none() {
                return Err(Failure::new(
                    ErrorCode::HostStartFailed,
                    format!("the last process {key} did not end"),
                ));
            }
        };
        if background && let Some(h) = host() {
            // The process runs (with or without a window): the system
            // server reaches it there.
            return Ok((h.pid, true));
        }
        if let Some(h) = taken {
            if let Some(pid) = self.window_for_running(&h, activity) {
                // As a start to the caller: the activity was launched, not
                // a window brought forward.
                return Ok((pid, false));
            }
            // It cannot get a window (sysd's own compositor owns the
            // windows, or the window did not open): it is stopped and
            // started again with one. What ran in it (a receiver, a
            // service) is ended as when Android kills a cached process.
            info!("background_replaced", package = package, pid = h.pid);
            self.stop_host(&h, StopCause::Replaced);
            if self.wait_exit(package, h.pid, STOP_GRACE * 2).is_none() {
                return Err(Failure::new(
                    ErrorCode::HostStartFailed,
                    format!("the background process {key} did not end"),
                ));
            }
        }
        if let Some(pid) = host().map(|h| h.pid) {
            let focused = self.focus_window(package, pid);
            info!(
                "start_package",
                package = package,
                pid = pid,
                already_running = true,
                focused = focused
            );
            return Ok((pid, true));
        }
        let pkg = self.startable(package)?;
        begun.goes_on()?;
        let main = key.process == self.main_name(package)?;
        match (&pkg.launch, self.framework()) {
            (Launchable::Framework, Some(fw)) => {
                let isolated = (isolated && background)
                    .then(|| {
                        IsolatedRun::new(&self.isolated_uids, &self.layout, &pkg.name, &pkg.salt)
                            .map(Arc::new)
                    })
                    .transpose()
                    .map_err(|e| Failure::new(ErrorCode::HostStartFailed, e.to_string()))?;
                self.start_framework_app(&fw, &pkg, &key, main, activity, background, isolated)
            }
            _ if background => Err(Failure::new(
                ErrorCode::HostStartFailed,
                format!("{package} is not a framework app"),
            )),
            _ => self.start_host_locked(&pkg, &key, true, activity, None, None, false, None),
        }
    }

    /// Gives the running process `h`, which has no window, a task
    /// window of its own and has `activity` launched there (ADR 0187, stage
    /// 6): its services, its memory and its connections stay. The process's
    /// id; `None` when it gets none and has to be replaced. Called with
    /// `starting` held, after [`Self::take_for_window`].
    fn window_for_running(
        self: &Arc<Self>,
        h: &Arc<HostProcess>,
        activity: Option<&str>,
    ) -> Option<u32> {
        let at = Instant::now();
        let package = h.key.package.as_str();
        let server = self.system_server()?;
        let pkg = self.store.get(package).ok().flatten()?;
        if !self.own_windows() {
            return None;
        }
        // Cached or not, it works for the user from here on.
        self.set_cached(&h.run(), false);
        // The one its last activity left, when that is still on its way out.
        self.windows.close_package(package, Some(h.pid));
        self.wire_close();
        let spec = self.task_spec(&pkg, &h.key, activity, &self.store.presentation(&pkg));
        let given = self.windows.open_task(&spec).and_then(|task| {
            let window = task.window;
            sys::allow_foreground(h.pid);
            h.give_window(&task, pkg.uid.unwrap_or(0))
                .and_then(|()| {
                    self.windows
                        .wait_open(window, WINDOW_OPEN_LIMIT)
                        .ok_or_else(|| io::Error::other("the window did not open"))
                })
                .inspect_err(|_| self.windows.close(window))?;
            Ok(window)
        });
        let window = match given {
            Ok(w) => w,
            Err(e) => {
                warn!(
                    "window_not_given",
                    package = package,
                    pid = h.pid,
                    error = e
                );
                return None;
            }
        };
        self.window_attached(&WindowRun::first(h.run()), window);
        let told = server
            .task_windows(package, self.several_windows(package))
            .and_then(|()| server.window_opened(&WindowRun::first(h.run()), activity));
        if let Err(e) = told {
            warn!("window_service_unreachable", package = package, error = e);
            self.windows.close(window);
            return None;
        }
        self.watch_attach(&server, &h.key, h.start_seq());
        info!(
            "window_given",
            package = package,
            activity = activity.unwrap_or("-"),
            pid = h.pid,
            ms = at.elapsed().as_millis()
        );
        Some(h.pid)
    }

    /// The task window of `pkg`: its title and icon, and the starting
    /// window's look, resolved at install (ADR 0165).
    fn task_spec(
        &self,
        pkg: &InstalledPackage,
        key: &ProcessKey,
        activity: Option<&str>,
        presentation: &Presentation,
    ) -> TaskSpec {
        let package = pkg.name.as_str();
        let dir = self.layout.app_dir().join(package);
        let look = std::fs::read_to_string(dir.join(andruna_pkg::theme::FILE_NAME))
            .map(|t| andruna_pkg::theme::StartingWindow::parse(&t))
            .unwrap_or_default();
        let colors =
            |c: andruna_pkg::theme::SplashColors| andruna_compositor::compositor::SplashColors {
                background: c.background,
                icon_background: c.icon_background,
            };
        let splash_icon = dir.join(andruna_pkg::theme::ICON_FILE_NAME);
        TaskSpec {
            package: package.to_string(),
            process: Some(key.process.clone()),
            activity: activity.map(str::to_string),
            title: presentation
                .label
                .clone()
                .unwrap_or_else(|| package.to_string()),
            icon: presentation.icon.clone(),
            splash_icon: splash_icon.is_file().then_some(splash_icon),
            splash_light: colors(look.light),
            splash_dark: colors(look.night),
            caption_light: look.light.caption,
            caption_dark: look.night.caption,
            client_size: None,
            further: None,
        }
    }

    /// Builds the CA stores from `set` instead of Windows' own stores
    /// (tests, which cannot add to Windows' `Root` store without a dialog).
    /// Takes effect only before the first app starts.
    pub fn set_ca_stores(&self, set: crate::cacerts::StoreSet) {
        *self.ca_stores.lock().unwrap_or_else(|e| e.into_inner()) = Some(set);
    }

    /// The CA stores for apps, written on first use and kept current (ADR
    /// 0127, ADR 0148): the system store's and the user-added store's
    /// directories.
    fn cacerts(&self) -> Option<(PathBuf, PathBuf)> {
        self.cacerts
            .get_or_init(|| {
                let set = self
                    .ca_stores
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .unwrap_or_else(crate::cacerts::StoreSet::windows);
                crate::cacerts::CaStore::start(&self.layout.root.join("system"), set, |d| {
                    crate::appcontainer::grant_runtime(d).map_err(io::Error::other)
                })
                .inspect_err(|e| warn!("cacerts_failed", error = e))
                .ok()
            })
            .as_ref()
            .map(|c| (c.system_dir().to_path_buf(), c.user_dir().to_path_buf()))
    }

    /// Replaces Windows as the source of the PC's network (tests, which do
    /// not change the PC's connection). Takes effect only before the first
    /// app starts.
    pub fn set_network_source(&self, source: Arc<dyn crate::network::Source>) {
        *self
            .network_source
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    /// The PC's network; its changes go to the system server.
    pub(crate) fn network(self: &Arc<Self>) -> &Arc<crate::network::Monitor> {
        self.network.get_or_init(|| {
            let source = self
                .network_source
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .unwrap_or_else(|| Arc::new(crate::network::win::WindowsNetwork::default()));
            let me = Arc::downgrade(self);
            crate::network::Monitor::start(source, move |change| {
                let Some(me) = me.upgrade() else { return };
                if let crate::network::Change::Settled(all) = change {
                    me.tell_app_networks(all);
                } else if let Some(s) = me.system_server() {
                    let _ = s.network_changed(change);
                }
            })
        })
    }

    /// What the user chose for each app's network (ADR 0250).
    pub fn app_networks(&self) -> &crate::app_network::AppNetworks {
        self.app_networks.get_or_init(|| {
            crate::app_network::AppNetworks::new(self.layout.root.join("system").join("network"))
        })
    }

    /// The adapters the user can choose from now.
    pub fn network_adapters(self: &Arc<Self>) -> Vec<crate::network::Adapter> {
        self.network().with_all(crate::network::adapters_of)
    }

    /// Sets `package`'s proxy as the user chose. The app's processes end
    /// when that changes whether all connections go through it (ADR 0289):
    /// nothing that was open before, no web page and no program the app
    /// started goes on past the proxy.
    pub fn set_app_proxy(
        self: &Arc<Self>,
        package: &str,
        chosen: &crate::app_network::Chosen<'_>,
    ) -> io::Result<()> {
        let n = self.app_networks();
        let other_way = {
            let _one = self
                .choosing_proxy
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let before = n.through(package);
            n.set_proxy(package, chosen)?;
            n.through(package) != before
        };
        self.app_network_changed(package);
        if other_way {
            // The browser too, at once: it would go on the old way, and the
            // app's next process would share it.
            let jobs = self.jobs_of(package);
            let _ = self.stop_for(package, StopCause::Stopped);
            for job in jobs {
                if let Err(e) = job.end_whole(BROWSER_END) {
                    warn!("browser_not_ended", package = package, error = e);
                }
            }
        }
        Ok(())
    }

    /// The jobs in which something of `package` runs, a browser that outlived
    /// its process included.
    pub fn jobs_of(&self, package: &str) -> Vec<Arc<crate::hardening::job::PackageJob>> {
        let j = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        j.get(package)
            .into_iter()
            .flatten()
            .filter_map(std::sync::Weak::upgrade)
            .collect()
    }

    /// The user changed `package`'s proxy or adapter: tells its process and
    /// the system server.
    pub fn app_network_changed(self: &Arc<Self>, package: &str) {
        self.network()
            .with_all(|all| self.tell_app_network(package, all));
    }

    /// The PC's networks changed: tells the apps with a choice of their own.
    fn tell_app_networks(&self, all: &[crate::network::Network]) {
        for name in self.app_networks().packages() {
            self.tell_app_network(&name, all);
        }
    }

    fn tell_app_network(&self, package: &str, all: &[crate::network::Network]) {
        self.tell_host(package, all);
        if let Some(server) = self.system_server() {
            self.announce_app_network(&server, package, all);
        }
    }

    /// Tells the processes of `package`, if any runs.
    fn tell_host(&self, package: &str, all: &[crate::network::Network]) {
        let hosts = self.hosts_of(package);
        if hosts.is_empty() {
            return;
        }
        let t = self.app_networks().told(
            package,
            &crate::network::adapters_of(all),
            crate::proxy::local_endpoints(),
        );
        for h in hosts.iter().filter(|h| !h.isolated) {
            h.send_network(t.clone());
        }
    }

    /// Tells `server` which network and proxy `package` has.
    fn announce_app_network(
        &self,
        server: &SystemServer,
        package: &str,
        all: &[crate::network::Network],
    ) {
        let (network, proxy) = self.app_networks().announced(package, all);
        if let Err(e) = server.announce_network(package, network, proxy) {
            warn!("app_network_not_announced", package = package, error = e);
        }
    }

    /// How a connection of `package` through sysd goes on now, or the Linux
    /// errno of the refusal.
    fn app_way(self: &Arc<Self>, package: &str) -> Result<crate::app_proxy::Way, i32> {
        use crate::app_network::Proxy;
        use crate::app_proxy::{Upstream, Way};
        let upstream = match self.app_networks().proxy(package) {
            Proxy::Own(o) => Upstream::Proxy(o),
            Proxy::Windows => Upstream::Direct {
                windows_proxy: true,
            },
            Proxy::None => Upstream::Direct {
                windows_proxy: false,
            },
            Proxy::Unreadable => return Err(111), // ECONNREFUSED
        };
        Ok(Way {
            upstream,
            route: self.app_networks().route(package, &self.network_adapters()),
            local_network: self.holds_local_network(package),
            this_pc: false,
            open: self
                .app_ways
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(package.to_string())
                .or_default()
                .clone(),
        })
    }

    /// The way of a download sysd makes for `package`.
    fn download_way(self: &Arc<Self>, package: &str) -> Result<crate::downloads::Via, i32> {
        use crate::app_network::{Proxy, Route};
        use crate::downloads::Via;
        let n = self.app_networks();
        match (n.proxy(package), n.route(package, &self.network_adapters())) {
            (Proxy::Windows, Route::Auto) => Ok(Via::Windows),
            (Proxy::None, Route::Auto) => Ok(Via::Direct),
            _ => self.app_way(package).map(Via::Way),
        }
    }

    fn network_hooks(self: &Arc<Self>, package: &str) -> crate::apps::NetworkHooks {
        let me = || (Arc::downgrade(self), package.to_string());
        let (told, way, windows) = (me(), me(), me());
        crate::apps::NetworkHooks {
            told: Arc::new(move || match told.0.upgrade() {
                Some(s) => s.app_networks().told(
                    &told.1,
                    &s.network_adapters(),
                    crate::proxy::local_endpoints(),
                ),
                None => crate::app_network::Told {
                    local_proxies: Vec::new(),
                    route: crate::app_network::Route::Gone,
                    web_proxy: andruna_ipc::host::WebProxy::Windows,
                    through: true,
                },
            }),
            way: Arc::new(move || way.0.upgrade().ok_or(111)?.app_way(&way.1)),
            windows: Arc::new(move || {
                windows.0.upgrade().is_some_and(|s| {
                    s.app_networks().proxy(&windows.1) == crate::app_network::Proxy::Windows
                })
            }),
        }
    }

    /// Passes Windows' proxy changes on (ADR 0148): the loopback endpoints
    /// to every app host, the settings to the system server.
    fn wire_proxy(self: &Arc<Self>) {
        if self.proxy_wired.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::downgrade(self);
        crate::proxy::on_change(move |settings, endpoints| {
            let Some(sup) = me.upgrade() else { return };
            let hosts = sup.processes().all();
            sup.network().with_all(|all| {
                let adapters = crate::network::adapters_of(all);
                for h in hosts {
                    let t = sup
                        .app_networks()
                        .told(&h.key.package, &adapters, endpoints.to_vec());
                    h.send_network(t);
                }
            });
            if let Some(s) = sup.system_server() {
                let _ = s.proxy_changed(settings);
            }
        });
        crate::proxy::watch();
    }

    /// Passes changes of the user's languages (ADR 0139), and of what
    /// Windows sets by itself (ADR 0203), on.
    fn wire_locales(self: &Arc<Self>) {
        if self.locales_wired.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::downgrade(self);
        let on_clock = me.clone();
        let on_auto_time = me.clone();
        crate::auto_time::watch(move |a| {
            if let Some(s) = on_auto_time.upgrade().and_then(|sup| sup.system_server()) {
                let _ = s.auto_time_changed(a);
            }
        });
        crate::locales::watch(
            move |tags| {
                if let Some(sup) = me.upgrade() {
                    sup.locales_changed(tags);
                }
            },
            move |clock| {
                if let Some(sup) = on_clock.upgrade() {
                    sup.clock_changed(clock);
                }
            },
        );
    }

    /// Windows' clock has 24 hours, or 12, now: running apps follow.
    pub fn clock_changed(&self, clock: Option<bool>) {
        info!(
            "clock",
            hours = crate::locales::clock_line(clock).trim_end()
        );
        if let Some(s) = self.system_server() {
            let _ = s.clock_changed(clock);
        }
    }

    /// The user's languages are `tags` now: running apps follow.
    pub fn locales_changed(&self, tags: &[String]) {
        info!("locales", list = tags.join(","));
        if let Some(s) = self.system_server() {
            let _ = s.locales_changed(tags);
        }
    }

    /// microG's code as the app `package` sees it, read-only at its
    /// `/data/app` path (ADR 0192): client libraries of Google services
    /// load the Google Maps renderer from it into the app
    /// (`Context.createPackageContext`), as they do on a device, where
    /// every app can read installed code. `None` while microG is off.
    fn microg_code(&self, package: &str) -> Option<andruna_ipc::host::Mount> {
        use crate::microg::GMS;
        if package == GMS || !self.sees(GMS) {
            return None;
        }
        let code = self.layout.app_dir().join(GMS);
        // Every app's container has this capability; none can write here.
        if let Err(e) = crate::appcontainer::grant_runtime(&code) {
            warn!("grant_runtime_failed", dir = code.display(), error = e);
            return None;
        }
        Some(andruna_ipc::host::Mount {
            guest: format!("/data/app/{GMS}"),
            host: code.display().to_string(),
        })
    }

    /// Starts the process `key` (the `main` one or another) of an app with
    /// the framework entry: the system server first, then the launch
    /// announcement, then the process (ADR 0051).
    #[allow(clippy::too_many_arguments)]
    fn start_framework_app(
        self: &Arc<Self>,
        fw: &Arc<FrameworkRuntime>,
        pkg: &InstalledPackage,
        key: &ProcessKey,
        main: bool,
        activity: Option<&str>,
        background: bool,
        isolated: Option<Arc<IsolatedRun>>,
    ) -> Result<(u32, bool), Failure> {
        let fail = |m: String| Failure::new(ErrorCode::HostStartFailed, m);
        let uid = pkg
            .uid
            .ok_or_else(|| fail(format!("{} has no uid", pkg.name)))?;
        let server = self.ensure_system_server(fw)?;
        let code = self.layout.app_dir().join(&pkg.name);
        if let Err(e) = crate::appcontainer::grant_system(&code) {
            warn!("grant_system_failed", dir = code.display(), error = e);
        }
        let seq = fw.next_seq.fetch_add(1, Ordering::SeqCst);
        server
            .announce(
                &pkg.name,
                uid,
                &pkg.permissions,
                &crate::permissions::rationale(&*self.store, &pkg.name),
                &crate::permissions::allowed_ops(&*self.store, &pkg.name),
            )
            .and_then(|_| server.announce_signers(&pkg.name, &self.store.signers(&pkg.name)))
            .and_then(|_| server.task_windows(&pkg.name, self.several_windows(&pkg.name)))
            .and_then(|_| {
                let runs_as = isolated.as_ref().map_or(uid, |i| i.uid);
                let begun = self.processes().begun_at(key);
                server.launch(seq, key, runs_as, activity, background, begun)
            })
            .map_err(|e| fail(format!("cannot reach the system server: {e}")))?;
        let own_code = andruna_ipc::host::Mount {
            guest: format!("/data/app/{}", pkg.name),
            host: code.display().to_string(),
        };
        if let Some(run) = isolated {
            // Nothing of the user's or the app's but its code.
            let fs = FrameworkStart {
                binder: &fw.binder,
                uid: run.uid,
                system_root: fw.system_root.as_deref(),
                mounts: vec![own_code],
                properties: fw.properties.clone(),
                stdin: None,
                on_stdout: None,
                start_seq: seq,
                google_sign_in: None,
            };
            return self.start_framework_host(pkg, key, main, activity, fs, None, true, Some(run));
        }
        // Its shared storage in the user's folders (ADR 0236), for as long
        // as the process runs.
        let (folders, in_use) =
            match self.with_folder_app(pkg, |app| self.user_folders().prepare(app)) {
                Ok((m, hold)) => {
                    if let Some(shared) = self.shared_media.get() {
                        shared.index().poke();
                    }
                    (m, Some(hold))
                }
                Err(e) => {
                    warn!("user_folders_unavailable", package = pkg.name, error = e);
                    (Vec::new(), None)
                }
            };
        let fs = FrameworkStart {
            binder: &fw.binder,
            uid,
            system_root: fw.system_root.as_deref(),
            mounts: std::iter::once(own_code)
                .chain(self.microg_code(&pkg.name))
                .chain(
                    folders
                        .into_iter()
                        .map(|(guest, host)| andruna_ipc::host::Mount {
                            guest,
                            host: host.display().to_string(),
                        }),
                )
                .chain(self.cacerts().into_iter().flat_map(|(system, user)| {
                    [
                        andruna_ipc::host::Mount {
                            guest: crate::cacerts::GUEST_DIR.into(),
                            host: system.display().to_string(),
                        },
                        andruna_ipc::host::Mount {
                            guest: crate::cacerts::GUEST_USER_DIR.into(),
                            host: user.display().to_string(),
                        },
                    ]
                }))
                .collect(),
            properties: fw.properties.clone(),
            stdin: None,
            on_stdout: None,
            start_seq: seq,
            // The sign-in is an activity: the process that starts with a
            // window for it has its page.
            google_sign_in: (!background && pkg.name == crate::gms::MICROG_PACKAGE)
                .then(|| self.google().sign_in_steps())
                .flatten(),
        };
        let closed: Box<dyn FnOnce() + Send> = Box::new(move || drop(in_use));
        let r =
            self.start_framework_host(pkg, key, main, activity, fs, Some(closed), background, None);
        if r.is_ok() && !background {
            self.watch_attach(&server, key, seq);
        }
        r
    }

    /// [`Self::start_host_locked`] for a process of an app with the
    /// framework entry.
    #[allow(clippy::too_many_arguments)]
    fn start_framework_host(
        self: &Arc<Self>,
        pkg: &InstalledPackage,
        key: &ProcessKey,
        main: bool,
        activity: Option<&str>,
        fw: FrameworkStart<'_>,
        on_closed: Option<Box<dyn FnOnce() + Send>>,
        background: bool,
        isolated: Option<Arc<IsolatedRun>>,
    ) -> Result<(u32, bool), Failure> {
        self.framework_apps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone());
        let r = self.start_host_locked(
            pkg,
            key,
            main,
            activity,
            Some(fw),
            on_closed,
            background,
            isolated,
        );
        if r.is_err() {
            self.framework_apps
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(key);
        }
        r
    }

    fn processes(&self) -> MutexGuard<'_, Processes> {
        self.processes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The main process of `package`, if it runs.
    fn main_host(&self, package: &str) -> Option<Arc<HostProcess>> {
        self.processes().main_host(package)
    }

    /// Every process of `package` that runs, the main one first.
    fn hosts_of(&self, package: &str) -> Vec<Arc<HostProcess>> {
        self.processes().hosts_of(package)
    }

    /// Whether any process of `package` runs or is being started.
    pub fn is_running(&self, package: &str) -> bool {
        self.processes().is_running(package)
    }

    /// The key of the main process of `pkg`.
    fn main_key(&self, pkg: &InstalledPackage) -> Result<ProcessKey, Failure> {
        if matches!(pkg.launch, Launchable::System) {
            return Ok(ProcessKey::new(&pkg.name, framework::SYSTEM_PROCESS));
        }
        self.store
            .main_process(&pkg.name)
            .map(|name| ProcessKey::new(&pkg.name, &name))
            .map_err(|e| {
                error!("process_name_failed", package = pkg.name, error = e);
                Failure::new(ErrorCode::HostStartFailed, e.to_string())
            })
    }

    /// Starts one host process, `key`; a `background` one gets no task
    /// window. Called with `starting` held.
    #[allow(clippy::too_many_arguments)]
    fn start_host_locked(
        self: &Arc<Self>,
        pkg: &InstalledPackage,
        key: &ProcessKey,
        main: bool,
        activity: Option<&str>,
        fw: Option<FrameworkStart<'_>>,
        on_closed: Option<Box<dyn FnOnce() + Send>>,
        background: bool,
        isolated: Option<Arc<IsolatedRun>>,
    ) -> Result<(u32, bool), Failure> {
        let package = pkg.name.as_str();
        // What sysd does for an app at the app's asking; an isolated process
        // asks for nothing.
        let asks = !matches!(pkg.launch, Launchable::System) && isolated.is_none();
        self.grant_runtime();
        self.wire_proxy();
        let boot = self.boot_image();
        let presentation = self.store.presentation(pkg);
        let task = if presentation.window && !background {
            self.wire_close();
            let spec = self.task_spec(pkg, key, activity, &presentation);
            match self.windows.open_task(&spec) {
                Ok(t) => Some(t),
                Err(e) => {
                    // The app still runs, without a window.
                    warn!("task_window_failed", package = package, error = e);
                    None
                }
            }
        } else {
            None
        };
        let layout = self.layout.clone();
        // The system server says what an app may use now (ADR 0248); one
        // without it is not limited.
        let in_use = Arc::new(crate::apps::in_use::InUse::new(if fw.is_some() {
            Default::default()
        } else {
            crate::apps::in_use::Uses::ALL
        }));
        // Apps capture through sysd, after the RECORD_AUDIO check (ADR
        // 0134); the system server does not capture.
        let capture: Option<crate::apps::CaptureCheck> = if !asks {
            None
        } else {
            let me = Arc::downgrade(self);
            let name = pkg.name.clone();
            Some(Arc::new(move || {
                me.upgrade()
                    .is_some_and(|s| s.may_use(&name, crate::permissions::RECORD_AUDIO))
            }))
        };
        // While the app captures, the manager shows that it uses the
        // microphone (ADR 0176).
        let microphone_use: Option<crate::apps::UseSink> = capture.as_ref().map(|_| {
            let me = Arc::downgrade(self);
            let name = pkg.name.clone();
            let run = {
                let mut m = self.microphone.lock().unwrap_or_else(|e| e.into_inner());
                m.1 += 1;
                m.1
            };
            Arc::new(move |active: bool| {
                if let Some(s) = me.upgrade() {
                    s.microphone_used(&name, run, active);
                }
            }) as crate::apps::UseSink
        });
        // An app muted the microphone, for every app (ADR 0273).
        let microphone_muted = self
            .system_server()
            .map(|s| s.microphone_muted())
            .unwrap_or_default();
        // Cameras too, after the CAMERA check (ADR 0151).
        let camera: Option<crate::apps::CaptureCheck> = if !asks {
            None
        } else {
            let me = Arc::downgrade(self);
            let name = pkg.name.clone();
            Some(Arc::new(move || {
                me.upgrade()
                    .is_some_and(|s| s.may_use(&name, crate::permissions::CAMERA))
            }))
        };
        // An image in place of a camera, when the user allows it (ADR 0175).
        let camera_images = camera.is_some().then(|| {
            Arc::new(crate::camera_source::UserImages::new(
                pkg.name.clone(),
                layout.root.clone(),
                self.dialogs.clone(),
            )) as Arc<dyn andruna_media::camera_remote::ImageSource>
        });
        // Files of other apps, where the user allows them (ADR 0255).
        let storage: Option<crate::apps::StorageSink> = asks.then(|| {
            let shared = self.shared_media().clone();
            let name = pkg.name.clone();
            Arc::new(
                move |request, give: &dyn Fn(std::fs::File) -> io::Result<u64>| {
                    shared.file(&name, request, give)
                },
            ) as crate::apps::StorageSink
        });
        let local_network = {
            let (asks, holds) = (Arc::downgrade(self), Arc::downgrade(self));
            let name = pkg.name.clone();
            crate::apps::LocalNetworkHooks {
                ask: Arc::new(move |h| {
                    if let Some(s) = asks.upgrade() {
                        s.ask_local_network(h);
                    }
                }),
                held: Arc::new(move || {
                    holds
                        .upgrade()
                        .is_some_and(|s| s.holds_local_network(&name))
                }),
            }
        };
        // The user's choice as it is now; the system server hears it before
        // the process exists, so its features and its library agree.
        let vulkan = crate::vulkan::for_apps(&self.config.exe, &self.layout.root.join("system"));
        if fw.is_some()
            && let Some(s) = self.system_server()
        {
            s.vulkan_now(&vulkan);
        }
        let ctx = StartContext {
            vulkan: !vulkan.is_empty(),
            layout: &layout,
            key: key.clone(),
            main,
            local_network: isolated.is_none().then_some(local_network),
            network: isolated.is_none().then(|| self.network_hooks(&pkg.name)),
            isolated: isolated.as_deref(),
            config: &self.config,
            job: self.job.handle(),
            boot_image: boot.as_deref(),
            on_missing: self.missing_sink(),
            window: task.as_ref(),
            framework: fw,
            label: presentation.label.as_deref(),
            icon: presentation.icon.as_deref(),
            capture,
            microphone_use,
            in_use,
            microphone_muted,
            camera,
            camera_images,
            storage,
            cameras: self
                .cameras
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            package_job: self.package_jobs(),
            needs_browser: {
                let (me, name) = (Arc::downgrade(self), pkg.name.clone());
                Arc::new(move || {
                    me.upgrade().is_some_and(|s| {
                        let hosts = s.processes().hosts_of(&name);
                        hosts.iter().any(|h| !h.isolated)
                    })
                })
            },
        };
        // Counted before the process exists, so its exit (which may come
        // at any time) is never counted first. The system server is not
        // an app: it serves the apps and stops with sysd, so it does not
        // keep sysd running after the last app (ADR 0132).
        let counted = counts_as_activity(package);
        if counted {
            self.activity.host_started();
        }
        let this = Arc::clone(self);
        let run = isolated.clone();
        let on_exit = Box::new(move |h: &Arc<HostProcess>, r: ExitReport| {
            if let Some(f) = on_closed {
                f();
            }
            this.ended(h, r);
            // Its id and its folder go.
            drop(run);
        });
        self.early_uses.begin(&ctx.key);
        self.processes().starts(&ctx.key);
        let h = match apps::start_host(&ctx, pkg, activity, on_exit) {
            Ok(h) => h,
            Err(e) => {
                self.early_uses.end(&ctx.key, 0);
                self.processes().start_failed(&ctx.key);
                // A host that was created ends through `ended`, which
                // balances the count; one that never existed does not.
                if counted && matches!(e, StartError::Launch(_)) {
                    self.activity.host_exited();
                }
                if let Some(t) = &task {
                    self.windows.close(t.window);
                }
                error!("host_start_failed", package = package, error = e);
                return Err(Failure {
                    window_shown: task.is_some(),
                    ..Failure::new(ErrorCode::HostStartFailed, e.to_string())
                });
            }
        };
        if let Some(job) = h.package_job() {
            let mut j = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            j.retain(|_, l| {
                l.retain(|w| w.strong_count() > 0);
                !l.is_empty()
            });
            j.entry(pkg.name.clone())
                .or_default()
                .push(Arc::downgrade(job));
        }
        if !background {
            sys::allow_foreground(h.pid);
        }
        if let Some(t) = task {
            match self.windows.attach_app(t.window, h.pid, h.process()) {
                Ok(_) => self.window_attached(&WindowRun::first(h.run()), t.window),
                Err(e) => warn!("task_surface_failed", package = package, error = e),
            }
            // The process has its copies of the channel's handles.
            drop(t);
        }
        let t = h.times();
        info!(
            "host_started",
            package = package,
            process = key,
            activity = activity.unwrap_or(if background { "(background)" } else { "-" }),
            pid = h.pid,
            exe = self.config.exe.display(),
            boot_image = boot.is_some(),
            map_ms = format!("{:.3}", t.mapped_ms),
            running_ms = format!("{:.1}", t.running_ms)
        );
        let pid = h.pid;
        let mut processes = self.processes();
        // Under the lock: a later line finds the process.
        if let Some(u) = self.early_uses.end(&h.key, pid) {
            h.set_uses(u);
        }
        let added = processes.add(h.clone(), background);
        drop(processes);
        match added {
            Added::Runs => {}
            // A short program; `ended` ran.
            Added::Gone => self.windows.close_package(package, Some(pid)),
            Added::Stopped(cause) => {
                info!(
                    "start_stopped",
                    package = package,
                    pid = pid,
                    cause = cause.word(),
                    process = key
                );
                h.kill(cause);
                return Err(stopped_meanwhile(key));
            }
        }
        if package == framework::SYSTEM_PACKAGE {
            return Ok((pid, false));
        }
        if self.stopping.load(Ordering::SeqCst) {
            // `shutdown` may have looked for it before it was there.
            h.kill(StopCause::Shutdown);
        }
        // What changed since its assignment found no process to tell.
        if added == Added::Runs {
            self.network().with_all(|all| self.tell_host(package, all));
        }
        Ok((pid, false))
    }

    /// Called once per process when it has ended.
    fn ended(self: &Arc<Self>, h: &Arc<HostProcess>, r: ExitReport) {
        // First, so that the line is ahead of what follows this end (the
        // package's next start, its `package-reset`).
        if r.start_seq != 0
            && let Some(fw) = self.framework()
            && let Some(server) = fw.server.lock().unwrap_or_else(|e| e.into_inner()).clone()
            && let Err(e) = server.process_exit(&r)
        {
            warn!("process_exit_not_told", package = r.key.package, error = e);
        }
        let package = r.key.package.as_str();
        // A newer run of the same process (started after this one was
        // stopped), and the package's other processes, go on as they are.
        let left = self.processes().remove(h);
        self.closed.notify_all();
        // The dialogs this process asked for (a permission question, a
        // file picker, the image in place of a camera) end with it; the
        // package's other processes and a newer run keep their own.
        let ended = crate::dialogs::AskerEnded {
            pid: r.pid,
            all_before: (!left.siblings).then(|| left.successor.unwrap_or_else(Instant::now)),
        };
        let withdrawn = self.dialogs.withdraw(package, ended);
        if withdrawn > 0 {
            info!("dialogs_withdrawn", package = package, count = withdrawn);
        }
        if let Some(p) = self.passwords.get() {
            p.process_ended(package, ended);
        }
        let replaced = left.successor.is_some();
        let shutting_down = self.stopping.load(Ordering::SeqCst);
        // Asked before its window goes.
        let shown_since = self.windows.shown_since(package, r.pid);
        if shown_since.is_some() {
            self.processes().seen(package, r.ended);
        }
        // Told before anything that waits for the disk: the window's place
        // and the permissions are files.
        info!(
            "host_exited",
            package = package,
            pid = r.pid,
            code = r.exit_code,
            status = r.status.map_or("-".to_string(), |s| s.to_string()),
            stopped = r.stopped || shutting_down,
            cause = r.stop.map_or("-", StopCause::word),
            killed = r.killed,
            crashed = r.crash.is_some(),
            run_ms = r.run_time.as_millis(),
            told_ms = r.ended.elapsed().as_millis()
        );
        // The app's window goes with it.
        self.windows.close_package(package, Some(r.pid));
        // They are no longer watched (app-owned windows).
        self.windows.app_exited(r.pid);
        if left.none()
            && let Some(w) = self.wifi.get()
        {
            w.app_ended(package);
        }
        let end = End::of(&r);
        if r.killed {
            // Ended from outside sysd (TerminateProcess, the Task Manager):
            // not a crash, so no event and no dialog.
            info!(
                "app_killed",
                package = package,
                pid = r.pid,
                code = r.exit_code
            );
        }
        if let End::Crashed(c) = end
            && !shutting_down
        {
            warn!(
                "app_crashed",
                package = package,
                pid = r.pid,
                process = r.key,
                kind = format!("{:?}", c.kind),
                summary = c.summary.replace('\n', " | ")
            );
            self.events.publish(EventKind::AppCrashed {
                package: package.to_string(),
                pid: r.pid,
                exit_code: r.exit_code,
                reason: c.summary.clone(),
            });
            // A process beside the main one that showed no window ends
            // silently, as on Android: the user sees nothing of it, and the
            // app goes on. Its exit record has the crash.
            if h.main || shown_since.is_some() {
                self.dialogs.post(
                    package,
                    andruna_ipc::DialogBody::Crash(andruna_ipc::CrashDialog {
                        pid: r.pid,
                        exit_code: r.exit_code,
                        reason: c.summary.clone(),
                        closed: false,
                        not_opened: false,
                        details: self.details(&r),
                    }),
                    crate::dialogs::CRASH_TTL,
                );
            }
        }
        if end.is_its_own() && !shutting_down {
            // An ordinary exit on Android, where the app is just gone. The
            // user is told only when it went before there was anything to
            // use, and not that it crashed (ADR 0190).
            let shown = shown_since.flatten().map(|t| t.elapsed());
            let at_once =
                !replaced && shown_since.is_some() && shown.is_none_or(|d| d < exits::AT_ONCE);
            info!(
                "app_exited",
                package = package,
                pid = r.pid,
                how = end.describe(),
                shown_ms = shown.map_or("-".to_string(), |d| d.as_millis().to_string()),
                at_once = at_once
            );
            if at_once {
                self.tell_closed(
                    package,
                    r.ended,
                    andruna_ipc::CrashDialog {
                        pid: r.pid,
                        exit_code: r.exit_code,
                        reason: exits::closed_text(end, r.run_time, shown),
                        closed: true,
                        not_opened: false,
                        details: self.details(&r),
                    },
                );
            }
        }
        if package != framework::SYSTEM_PACKAGE
            && !replaced
            && let Some(fw) = self.framework()
            && let Some(server) = fw.server.lock().unwrap_or_else(|e| e.into_inner()).clone()
        {
            server.app_ended(&r.key, r.start_seq, &end.describe());
        }
        // Also when the app runs again already: what was allowed was for the
        // run that ended. It holds while another process of the app runs.
        if !left.siblings
            && let Some(shared) = self.shared_media.get()
        {
            shared.forget(package);
        }
        // Nobody says any more what the apps may use.
        if package == framework::SYSTEM_PACKAGE && !replaced {
            // An app's mute of the microphone goes with it (ADR 0273).
            if let Some(server) = self
                .framework()
                .and_then(|fw| fw.server.lock().unwrap_or_else(|e| e.into_inner()).clone())
            {
                server.microphone_muted().store(false, Ordering::SeqCst);
            }
            let processes = self.processes();
            for h in processes.all() {
                h.set_uses(Default::default());
            }
            self.early_uses.unsay();
        }
        // No picture for a report before the next process says that it has no
        // secure window (ADR 0261).
        self.windows.forget_secure_of(&Run {
            key: r.key.clone(),
            pid: r.pid,
        });
        // "Only this time" ends with the app's last process (ADR 0134): a
        // write, so what waits for the end of a launch is told before it.
        if left.none() && crate::permissions::end_once(&*self.store, package) {
            info!("permissions_once_ended", package = package);
            self.announce_package(package);
        }
        // Before the end is recorded: who waits for it then sees the count
        // without this process.
        if counts_as_activity(package) {
            // It is not among the hosts any more, so it cannot become
            // cached after this.
            if self
                .cached
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&h.pid)
            {
                self.activity.host_not_cached();
            }
            self.activity.host_exited();
        }
        self.processes().record(r);
        self.exited.notify_all();
    }

    /// Tells the user that `package` closed with the run that ended at
    /// `ended`, unless it shows itself again in a moment or still does: an
    /// app that restarts itself ends its processes, and the one that starts
    /// it anew.
    fn tell_closed(
        self: &Arc<Self>,
        package: &str,
        ended: Instant,
        dialog: andruna_ipc::CrashDialog,
    ) {
        let me = Arc::downgrade(self);
        let package = package.to_string();
        std::thread::spawn(move || {
            std::thread::sleep(exits::RESTART_TIME);
            let Some(s) = me.upgrade() else { return };
            if s.stopping.load(Ordering::SeqCst) {
                return;
            }
            if s.processes().is_back(&package, ended) || !s.windows.windows_of(&package).is_empty()
            {
                info!("app_restarted", package = package, pid = dialog.pid);
                return;
            }
            s.dialogs.post(
                &package,
                andruna_ipc::DialogBody::Crash(dialog),
                crate::dialogs::CRASH_TTL,
            );
        });
    }

    /// What a report about the end `r` has beside its reason: the app's
    /// install facts and the process's own report.
    fn details(&self, r: &ExitReport) -> String {
        let facts = self.store.install_facts(&r.key.package);
        [facts.as_str(), r.details.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// How process `pid` of `package` ended, waiting up to `timeout` for
    /// it to end.
    pub fn wait_exit(&self, package: &str, pid: u32, timeout: Duration) -> Option<ExitReport> {
        let deadline = Instant::now() + timeout;
        let mut g = self.processes();
        loop {
            if let Some(r) = g.exit_of(package, pid) {
                return Some(r.clone());
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            g = self
                .exited
                .wait_timeout(g, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Brings the package's window to the foreground: of several, the one
    /// the user is in, else the one that opened last.
    pub fn focus(&self, package: &str) -> Result<(), Failure> {
        if !is_valid_package_name(package) {
            return Err(Failure::new(
                ErrorCode::InvalidPackageName,
                format!("`{package}` is not a valid package name"),
            ));
        }
        if !self.is_running(package) {
            return Err(Failure::new(
                ErrorCode::NotRunning,
                format!("{package} is not running"),
            ));
        }
        let focused = self.windows.focus_package(package);
        if focused == Some(false) {
            info!("focus_refused", package = package);
        }
        // Else a window of its own making.
        if focused.is_some()
            || self
                .host_pid(package)
                .is_some_and(sys::focus_process_window)
        {
            Ok(())
        } else {
            Err(Failure::new(
                ErrorCode::NoWindow,
                format!("{package} has no window"),
            ))
        }
    }

    /// Stops the package: every process of it is asked to end, and killed
    /// after [`STOP_GRACE`]. One that is being started comes to nothing.
    /// Not a crash.
    pub fn stop(&self, package: &str) -> Result<(), Failure> {
        self.stop_for(package, StopCause::Stopped)
    }

    /// As [`Self::stop`]; `cause` is what the app's exit record will say.
    pub fn stop_for(&self, package: &str, cause: StopCause) -> Result<(), Failure> {
        // In one step: a process is among the running ones, or its start
        // learns of the stop.
        let (hosts, starting) = {
            let mut p = self.processes();
            p.stop(package, cause);
            let hosts = p.hosts_of(package);
            // At once, so that a start from here on waits for their end.
            hosts.iter().for_each(|h| h.stopping(cause));
            (hosts, p.has_stopped_start(package))
        };
        std::thread::scope(|t| {
            let Some((first, others)) = hosts.split_first() else {
                return;
            };
            // Beside each other: each may take its time to end.
            for h in others {
                let one = move || self.stop_host(h, cause);
                if std::thread::Builder::new().spawn_scoped(t, one).is_err() {
                    h.kill(cause);
                }
            }
            self.stop_host(first, cause);
        });
        if starting {
            let _ = self
                .exited
                .wait_timeout_while(self.processes(), STOP_GRACE * 2, |p| {
                    p.has_stopped_start(package)
                });
        }
        if hosts.is_empty() && !starting {
            return Err(Failure::new(
                ErrorCode::NotRunning,
                format!("{package} is not running"),
            ));
        }
        Ok(())
    }

    /// Stops one process; the package's others run on.
    fn stop_host(&self, h: &HostProcess, cause: StopCause) {
        info!(
            "stop_package",
            package = h.key.package,
            pid = h.pid,
            cause = cause.word()
        );
        h.stop(STOP_GRACE, cause);
    }

    /// The run `run` of a process of `package` begins or ends its use of the
    /// microphone; the package's use is what the manager shows.
    fn microphone_used(&self, package: &str, run: u64, active: bool) {
        // Held to the end, so that the events come in order.
        let mut m = self.microphone.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = m.0.change(package, run, active) {
            self.events.publish(EventKind::MicrophoneInUse {
                package: package.to_string(),
                active,
            });
        }
    }

    /// Lets the system server `h` end by itself after the last of `apps`,
    /// which were killed: it reads what sysd told it about them until its
    /// control channel closes, writes what its services keep and exits. Waits
    /// [`SHUTDOWN_WAIT`] at most for the apps and [`SERVER_WAIT`] for it.
    fn end_system_server(&self, h: &HostProcess, apps: &[Arc<HostProcess>]) {
        let until = Instant::now() + SHUTDOWN_WAIT;
        while apps
            .iter()
            .any(|a| self.processes().host_by_pid(a.pid).is_some())
            && Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        let server = self
            .framework()
            .and_then(|fw| fw.server.lock().unwrap_or_else(|e| e.into_inner()).clone());
        if let Some(s) = server {
            s.closed();
            if !h.wait_ended(SERVER_WAIT) {
                warn!("system_server_not_ended", pid = h.pid);
            }
        }
    }

    /// Memory counters of the package's main process, if it runs.
    pub fn host_memory(&self, package: &str) -> Option<io::Result<apps::Memory>> {
        Some(self.main_host(package)?.memory())
    }

    /// Process id of the package's main process, if it runs.
    pub fn host_pid(&self, package: &str) -> Option<u32> {
        self.main_host(package).map(|h| h.pid)
    }

    /// The name and id of each process of the package that runs, the main
    /// one first.
    pub fn process_ids(&self, package: &str) -> Vec<(String, u32)> {
        self.processes()
            .hosts_of(package)
            .iter()
            .map(|h| (h.key.process.clone(), h.pid))
            .collect()
    }

    /// Ends every host process: the apps first, then the system server once
    /// it has written what its services keep.
    pub fn shutdown(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let (system, apps): (Vec<_>, Vec<_>) = self
            .processes()
            .all()
            .into_iter()
            .partition(|h| h.key.package == framework::SYSTEM_PACKAGE);
        for h in &apps {
            h.kill(StopCause::Shutdown);
        }
        if let Some(h) = system.first() {
            self.end_system_server(h, &apps);
        }
        for h in &system {
            h.kill(StopCause::Shutdown);
        }
        self.events.stop();
        self.dialogs.stop();
        // Returns when the PC is on its own network again.
        if let Some(w) = self.wifi.get() {
            w.stop();
        }
        if let Some(p) = self.passwords.get() {
            p.shutdown();
        }
        self.job.terminate(1);
        self.windows.shutdown();
    }
}

/// What a start came to.
struct Started {
    pid: u32,
    already_running: bool,
    /// The last stop before the start had its turn: what waited for one to
    /// end comes after it.
    asked: Asked,
}

impl Started {
    fn into_pair(self) -> (u32, bool) {
        (self.pid, self.already_running)
    }
}

/// The turn of one start ([`Supervisor::begin_start`]). While it lasts, its
/// package counts as running, and a stop reaches it.
struct Begun<'a> {
    sup: &'a Supervisor,
    key: ProcessKey,
    _turn: MutexGuard<'a, ()>,
}

impl Begun<'_> {
    /// Fails when the package was stopped since the start began.
    fn goes_on(&self) -> Result<(), Failure> {
        match self.sup.processes().stopped_start(&self.key) {
            Some(_) => Err(stopped_meanwhile(&self.key)),
            None => Ok(()),
        }
    }
}

impl Drop for Begun<'_> {
    fn drop(&mut self) {
        self.sup.processes().begun_ended(&self.key);
        self.sup.exited.notify_all();
    }
}

fn stopped_meanwhile(key: &ProcessKey) -> Failure {
    Failure::new(
        ErrorCode::HostStartFailed,
        format!("{key} was stopped before it started"),
    )
}

/// What [`crate::shared_media`] needs of sysd.
struct MediaHost(std::sync::Weak<Supervisor>);

impl MediaHost {
    fn sysd(&self) -> io::Result<Arc<Supervisor>> {
        self.0
            .upgrade()
            .ok_or_else(|| io::Error::other("sysd is stopping"))
    }
}

impl crate::shared_media::Host for MediaHost {
    fn folders(&self) -> io::Result<crate::user_folders::Listing> {
        self.sysd()?.user_folders().all()
    }

    fn parents(&self) -> Vec<PathBuf> {
        self.0
            .upgrade()
            .map(|s| s.user_folders().parents())
            .unwrap_or_default()
    }

    fn running(&self, package: &str) -> Option<u32> {
        let hosts = self.0.upgrade()?.hosts_of(package);
        hosts.first().map(|h| h.pid)
    }

    fn owner(&self, folder: &crate::user_folders::SharedFolder) -> Option<(String, u32)> {
        let s = self.0.upgrade()?;
        let (package, signers) = folder.made_for.as_ref()?;
        let uid = s.store.get_installed(package).ok()??.uid?;
        // Another developer's app of the same name is not the owner.
        let theirs = s.store.signers(package) == *signers || s.store.rotated_from(package, signers);
        theirs.then(|| (package.clone(), uid))
    }

    fn access(&self, package: &str) -> u32 {
        self.0
            .upgrade()
            .and_then(|s| s.store.runtime(package))
            .map_or(0, |i| crate::permissions::shared_access(&i))
    }

    fn sees_locations(&self, package: &str) -> bool {
        self.0
            .upgrade()
            .and_then(|s| s.store.runtime(package))
            .is_some_and(|i| crate::permissions::sees_locations(&i))
    }

    fn first_use(&self, package: &str) {
        let Some(s) = self.0.upgrade() else { return };
        let ask = s
            .store
            .runtime(package)
            .is_some_and(|i| crate::permissions::storage_not_asked(&i));
        let asking = |s: &Supervisor| {
            let mut a = s.asking_storage.lock().unwrap_or_else(|e| e.into_inner());
            a.insert(package.to_string())
        };
        if !ask || !asking(&s) {
            return;
        }
        let package = package.to_string();
        let r = std::thread::Builder::new()
            .name("ask-storage".into())
            .spawn(move || {
                let name = andruna_pkg::permissions::READ_EXTERNAL_STORAGE;
                if s.may_use(&package, name) {
                    crate::shared_media::Host::changed(&MediaHost(Arc::downgrade(&s)));
                }
                s.asking_storage
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&package);
            });
        if let Err(e) = r {
            warn!("storage_not_asked", error = e);
        }
    }

    fn own(
        &self,
        package: &str,
        path: &str,
    ) -> Result<crate::documents::shared::Place, crate::documents::DocError> {
        self.sysd()?.shared_place(package, path)
    }

    fn ask(
        &self,
        package: &str,
        action: andruna_ipc::media::MediaAction,
        names: &[String],
    ) -> bool {
        /// The names a dialog shows.
        const SHOWN: usize = 5;
        let Some(s) = self.0.upgrade() else {
            return false;
        };
        let body = andruna_ipc::DialogBody::MediaRequest(andruna_ipc::MediaRequestDialog {
            action: action.to_u8(),
            count: names.len() as u32,
            names: names.iter().take(SHOWN).cloned().collect(),
        });
        let timeout = crate::permissions::DIALOG_TIMEOUT;
        match s.dialogs.request(package, body, timeout) {
            Ok(o) => o.choice == andruna_ipc::choice::ALLOW,
            Err(e) => {
                warn!(
                    "media_dialog_failed",
                    package = package,
                    error = format!("{e:?}")
                );
                false
            }
        }
    }

    fn changed(&self) {
        let sink = self.0.upgrade().and_then(|s| {
            s.media_sink
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        });
        if let Some(tell) = sink {
            tell();
        }
    }
}
