//! The app process lifecycle: start a package's host process, talk to it,
//! notice how it ended.
//!
//! A start ([`start_host`]), following ADR 0035 and ADR 0036:
//!
//! 1. Two anonymous pipes for the host channel (`andruna_ipc::host`) and
//!    two for the app's standard output and error.
//! 2. `andruna-app --host` is created **suspended** in the package's
//!    AppContainer and in sysd's kill-on-close job
//!    ([`crate::appcontainer::launch`]); it inherits exactly its four pipe
//!    ends and, when the app has a task window, the three handles of the
//!    window channel; `ANDRUNA_HOST_CHANNEL` tells it the values.
//! 3. sysd maps the read-only boot image view at the image base into it
//!    ([`bootimage::BootImage::map_into`]), then resumes it.
//! 4. On the host's `Hello`, sysd sends `Attach` (package, data directory,
//!    entry, the view's layout, the window channel's values in the host)
//!    and waits for `Running` or `Refused`.
//! 5. While it runs, sysd logs its output (keeping the last lines of
//!    standard error) and stores its missing-function reports.
//! 6. When it ends, sysd builds an [`ExitReport`]: the host's `Exit`
//!    status if it sent one, the process exit code, and a crash report
//!    from standard error ([`crash`]) when it did not end cleanly.
//!
//! The supervisor ([`crate::supervisor`]) keeps the processes of the
//! packages, one for each process name (ADR 0262), and publishes crashes as
//! events.

mod artfix;
pub mod bootimage;
pub mod crash;
pub mod in_use;
pub mod isolated;
pub mod store;
mod win;

pub use win::Memory;

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use andruna_ipc::host::{self, Attach, Crash, Entry, FromHost, ToHost};

use crate::Layout;
use crate::appcontainer::{self, ContainedProcess, Launch, SandboxError};
use crate::dialogs::asking_for;
use crate::exits::StopCause;
use crate::hardening::browser::Browser;
use crate::processes::ProcessKey;
use crate::{error, info, warn};

use bootimage::BootImage;
use store::{InstalledPackage, Launchable};

/// The environment variable with the host channel's handle values.
pub const CHANNEL_ENV: &str = "ANDRUNA_HOST_CHANNEL";

/// How long a host may take from creation to `Running`.
pub const ATTACH_TIMEOUT: Duration = Duration::from_secs(20);

/// Output lines logged per process; the rest is counted only.
const MAX_LOGGED_LINES: usize = 2000;

/// The lines logged per process: [`MAX_LOGGED_LINES`], or for a
/// diagnostic run (a guest system call trace with `ANDRUNA_STRACE`) the
/// number in sysd's own `ANDRUNA_APP_LOG_LINES`.
fn max_logged_lines() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| logged_lines_limit(std::env::var("ANDRUNA_APP_LOG_LINES").ok().as_deref()))
}

fn logged_lines_limit(v: Option<&str>) -> usize {
    v.and_then(|v| v.trim().parse().ok())
        .unwrap_or(MAX_LOGGED_LINES)
}

#[cfg(test)]
#[test]
fn the_logged_lines_limit_is_raised_only_on_request() {
    assert_eq!(logged_lines_limit(None), MAX_LOGGED_LINES);
    assert_eq!(logged_lines_limit(Some("")), MAX_LOGGED_LINES);
    assert_eq!(logged_lines_limit(Some("lots")), MAX_LOGGED_LINES);
    assert_eq!(logged_lines_limit(Some("200000")), 200_000);
}

/// Receives a host's missing-function reports (package, entries).
pub type MissingSink = Arc<dyn Fn(&str, &[(String, u64)]) + Send + Sync>;

/// Called once when a host process has ended.
pub type ExitSink = Box<dyn FnOnce(&Arc<HostProcess>, ExitReport) + Send>;

/// How app hosts are started.
#[derive(Clone, Debug)]
pub struct HostConfig {
    /// `andruna-app.exe`.
    pub exe: PathBuf,
    /// The ART root (`lib64`, `bin`, `javalib`).
    pub art_root: PathBuf,
    /// Map the boot image view into each host (ADR 0035). Off, ART reads
    /// the image files itself.
    pub map_boot_image: bool,
    /// Extra runtime options for every app.
    pub runtime_options: Vec<String>,
    /// Extra environment entries (`NAME=value`) for every app, for
    /// diagnostics such as `ANDRUNA_PROFILE=1`.
    pub environment: Vec<String>,
}

impl HostConfig {
    /// The production layout: `andruna-app.exe` and `art\` next to sysd's
    /// own executable.
    pub fn beside(dir: &Path) -> Self {
        Self {
            exe: dir.join("andruna-app.exe"),
            art_root: dir.join("art"),
            map_boot_image: true,
            runtime_options: Vec::new(),
            environment: Vec::new(),
        }
    }
}

/// Times of one start, from just before process creation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StartTimes {
    /// Creation of the suspended process.
    pub created_ms: f64,
    /// Mapping the boot image view (0 when not mapped).
    pub mapped_ms: f64,
    /// Resumed.
    pub resumed_ms: f64,
    /// `Hello` received.
    pub hello_ms: f64,
    /// `Running` received (the runtime starts now).
    pub running_ms: f64,
}

/// How a host ended.
#[derive(Clone, Debug, PartialEq)]
pub struct ExitReport {
    /// Which process it was a run of.
    pub key: ProcessKey,
    pub pid: u32,
    /// The start sequence of a framework app (its `launch` line), else 0.
    pub start_seq: u64,
    /// The process exit code.
    pub exit_code: u32,
    /// The status the app ended with (`Exit` from the host), if it sent one.
    pub status: Option<i32>,
    /// The signal the app ended itself with, when that is no crash
    /// (`Process.killProcess(Process.myPid())`).
    pub signal: Option<i32>,
    /// Set when the app crashed: not when it ended itself, nor when sysd
    /// or something outside ended it. What that means for the exit record,
    /// the log and the user is [`crate::exits::End`]'s.
    pub crash: Option<Crash>,
    /// The whole of what the process reported about its crash, when it is
    /// one.
    pub details: String,
    /// Why sysd ended it, if it did ([`StopCause::StartFailed`] also when
    /// the host ended itself because it refused the app).
    pub stop: Option<StopCause>,
    /// sysd stopped or killed it.
    pub stopped: bool,
    /// Something outside sysd ended it (`TerminateProcess`, the Task
    /// Manager): no exit status, no fatal report (`crash::Ending::Killed`).
    /// Not a crash.
    pub killed: bool,
    /// From start to end.
    pub run_time: Duration,
    /// When Windows told of the end: what is told of it later than that
    /// waited in sysd.
    pub ended: Instant,
    pub times: StartTimes,
}

/// A failed start.
#[derive(Debug)]
pub enum StartError {
    /// The process could not be created (or its view not mapped).
    Launch(String),
    /// The host refused the assignment, or ended before it ran.
    Refused(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Launch(m) | Self::Refused(m) => f.write_str(m),
        }
    }
}

#[derive(Debug, Default)]
struct Progress {
    hello: Option<Duration>,
    running: Option<Duration>,
    refused: Option<String>,
    exit_status: Option<(i32, Option<Crash>)>,
    /// The channel closed (the host ended or closed it).
    closed: bool,
}

/// A running host process.
#[derive(Debug)]
pub struct HostProcess {
    /// Which process of which package it is.
    pub key: ProcessKey,
    /// Whether it is its package's main process.
    pub main: bool,
    pub pid: u32,
    process: ContainedProcess,
    /// The package's job, when it was started in one
    /// ([`StartContext::package_job`]).
    package_job: Option<Arc<crate::hardening::job::PackageJob>>,
    private_network: bool,
    /// It runs an isolated service ([`isolated`]).
    pub isolated: bool,
    /// Whether its token gives it the internet.
    internet: bool,
    /// [`StartContext::in_use`].
    pub in_use: Arc<in_use::InUse>,
    /// A question about the local network is on its way.
    asking_local: AtomicBool,
    /// The connections sysd is making for it ([`connect_apart`]).
    connecting: Arc<AtomicUsize>,
    to_host: Mutex<Option<File>>,
    start: Instant,
    /// [`ExitReport::start_seq`].
    start_seq: u64,
    times: Mutex<StartTimes>,
    /// Why sysd is ending it; the first cause stays.
    stopped: std::sync::OnceLock<StopCause>,
    progress: Mutex<Progress>,
    changed: Condvar,
    stderr: Mutex<crash::Output>,
    outbox: Mutex<Outbox>,
}

/// What a process has to hear, the newest only. A process that does not
/// read its channel keeps one thread waiting, never the one that tells it
/// (which holds locks all apps need).
#[derive(Debug, Default)]
struct Outbox {
    /// It has its assignment; nothing goes ahead of that.
    attached: bool,
    sending: bool,
    local: Option<host::LocalAccess>,
    network: Option<crate::app_network::Told>,
    /// [`HostProcess::in_use`] changed.
    uses: bool,
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

impl HostProcess {
    /// When the process was started.
    pub fn started(&self) -> Instant {
        self.start
    }

    /// This run, as the control channel names it.
    pub fn run(&self) -> crate::processes::Run {
        crate::processes::Run {
            key: self.key.clone(),
            pid: self.pid,
        }
    }

    /// Its launch, as in [`ExitReport::start_seq`].
    pub fn start_seq(&self) -> u64 {
        self.start_seq
    }

    pub fn process(&self) -> BorrowedHandle<'_> {
        self.process.process()
    }

    /// The job of its package, when it runs in one (the window watcher
    /// follows the processes in it).
    pub fn package_job(&self) -> Option<&Arc<crate::hardening::job::PackageJob>> {
        self.package_job.as_ref()
    }

    /// The process's memory counters now.
    pub fn memory(&self) -> io::Result<Memory> {
        win::memory(self.process.process())
    }

    pub fn times(&self) -> StartTimes {
        *self.times.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, m: &ToHost) -> io::Result<()> {
        let mut g = self.to_host.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_mut() {
            Some(w) => host::send(w, &m.encode()),
            None => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    /// Whether its token gives it the local network (ADR 0247).
    pub fn private_network(&self) -> bool {
        self.private_network
    }

    /// Tells the process what it may do on the local network. Never waits.
    pub fn send_local_network(self: &Arc<Self>, a: host::LocalAccess) {
        self.post(|o| o.local = Some(a));
    }

    /// Tells the process its proxy endpoints and its adapter (ADR 0250).
    /// Never waits.
    pub fn send_network(self: &Arc<Self>, t: crate::app_network::Told) {
        self.post(|o| o.network = Some(t));
    }

    /// What the process may use from now on (ADR 0248). It is told for its
    /// web pages, which capture without sysd. Never waits.
    pub fn set_uses(self: &Arc<Self>, uses: in_use::Uses) {
        self.in_use.set(uses);
        self.post(|o| o.uses = true);
    }

    fn post(self: &Arc<Self>, put: impl FnOnce(&mut Outbox)) {
        let mut o = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        put(&mut o);
        if !o.attached || o.sending || (o.local.is_none() && o.network.is_none() && !o.uses) {
            return;
        }
        o.sending = true;
        let me = Arc::clone(self);
        let started = thread::Builder::new()
            .name(format!("host-tell-{}", self.pid))
            .spawn(move || me.deliver());
        if let Err(e) = started {
            // Kept for the next time.
            o.sending = false;
            warn!("host_not_told", package = self.key.package, error = e);
        }
    }

    fn deliver(&self) {
        loop {
            let (local, network, uses) = {
                let mut o = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
                let next = (
                    o.local.take(),
                    o.network.take(),
                    std::mem::take(&mut o.uses),
                );
                if next.0.is_none() && next.1.is_none() && !next.2 {
                    o.sending = false;
                    return;
                }
                next
            };
            // An error is the process's end.
            if uses {
                let now = self.in_use.get();
                let _ = self.send(&ToHost::InUse {
                    camera: now.camera,
                    microphone: now.microphone,
                });
            }
            if let Some(a) = local {
                let _ = self.send(&ToHost::LocalNetwork(a));
            }
            if let Some(t) = network {
                let _ = self.send(&ToHost::LocalProxies(t.local_proxies));
                let _ = self.send(&ToHost::Route(t.route));
            }
        }
    }

    /// Gives the running process the app-owned window `task` (ADR 0187,
    /// stage 6): the app's ends of its channel are duplicated into the
    /// process, and sysd serves the channel as for a window the process
    /// started with. After an error the process keeps no use of them, and
    /// the caller ends it.
    pub fn give_window(&self, task: &crate::wm::OpenedTask, uid: u32) -> io::Result<()> {
        let [read, write] = task
            .app_pipes()
            .ok_or_else(|| io::Error::other("sysd owns the window"))?;
        let process = self.process().as_raw_handle();
        let read = crate::documents::duplicate_into(read.as_raw_handle(), process)?;
        let write = crate::documents::duplicate_into(write.as_raw_handle(), process)?;
        self.send(&ToHost::Window {
            number: task.number,
            read,
            write,
        })?;
        task.hardened(self.pid, self.package_job.clone());
        task.set_app_uid(uid);
        task.app_started(self.pid);
        Ok(())
    }

    /// The process is about to be ended for `cause`; a cause given before
    /// stays. [`Self::stop`] or [`Self::kill`] follows.
    pub fn stopping(&self, cause: StopCause) {
        let _ = self.stopped.set(cause);
    }

    /// Asks the host to end; kills it if it has not ended after `grace`.
    pub fn stop(&self, grace: Duration, cause: StopCause) {
        self.stopping(cause);
        if self.send(&ToHost::Stop).is_ok() && matches!(self.process.wait(grace), Ok(Some(_))) {
            return;
        }
        self.kill(cause);
    }

    /// Ends the process now.
    pub fn kill(&self, cause: StopCause) {
        self.stopping(cause);
        self.process.kill();
    }

    pub fn was_stopped(&self) -> bool {
        self.stopped.get().is_some()
    }

    /// Whether the process is gone or on its way out: its end of the
    /// control channel closed, which it keeps open for as long as it runs.
    /// Windows takes its handles before it counts as ended, on a busy PC a
    /// second or more.
    pub fn is_ending(&self) -> bool {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
            || self.wait_ended(Duration::ZERO)
    }

    /// Whether the process ended, waiting up to `timeout` for it.
    pub fn wait_ended(&self, timeout: Duration) -> bool {
        matches!(self.process.wait(timeout), Ok(Some(_)))
    }

    /// Waits for `Running`; the refusal or early end otherwise.
    fn wait_running(&self, timeout: Duration) -> Result<(), StartError> {
        let deadline = Instant::now() + timeout;
        let mut p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if p.running.is_some() {
                return Ok(());
            }
            if let Some(m) = &p.refused {
                return Err(StartError::Refused(m.clone()));
            }
            if p.closed {
                let last = self
                    .stderr
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .last_line();
                return Err(StartError::Refused(format!(
                    "the host ended before it ran the app{}",
                    if last.is_empty() {
                        String::new()
                    } else {
                        format!(": {last}")
                    }
                )));
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(StartError::Refused(format!(
                    "the host did not start the app within {} s",
                    timeout.as_secs()
                )));
            }
            p = self
                .changed
                .wait_timeout(p, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// What the supervisor provides to a start.
pub struct StartContext<'a> {
    pub layout: &'a Layout,
    /// Whether the process has Vulkan ([`crate::vulkan::for_apps`]).
    pub vulkan: bool,
    /// Which process of the package is started, and whether it is the main
    /// one.
    pub key: ProcessKey,
    pub main: bool,
    pub config: &'a HostConfig,
    pub job: BorrowedHandle<'a>,
    pub boot_image: Option<&'a BootImage>,
    /// Called with the missing-function reports of the host.
    pub on_missing: MissingSink,
    /// Without it, the process is refused what its token does not give.
    pub local_network: Option<LocalNetworkHooks>,
    /// Without it, the process has Windows' proxy and adapter.
    pub network: Option<NetworkHooks>,
    /// The app's task window ([`crate::wm`]), whose channel the host
    /// inherits.
    pub window: Option<&'a crate::wm::OpenedTask>,
    /// Set for a framework process (an app with the framework entry, or
    /// the system server; ADR 0051).
    pub framework: Option<FrameworkStart<'a>>,
    /// The app's label and icon, for its entry in the Windows volume mixer
    /// (andruna-media's audio session, ADR 0114).
    pub label: Option<&'a str>,
    pub icon: Option<&'a Path>,
    /// Decides each capture the app opens (the package's `RECORD_AUDIO`
    /// check, ADR 0134); `None`: the process gets no capture channel.
    pub capture: Option<CaptureCheck>,
    /// Told when the app starts using the microphone (`true`: its first
    /// capture started) and stops (`false`); sysd shows it (ADR 0176).
    pub microphone_use: Option<UseSink>,
    /// While it is set, the app's captures deliver silence (ADR 0273).
    pub microphone_muted: Arc<AtomicBool>,
    /// Decides each camera the app opens (the package's `CAMERA` check,
    /// ADR 0151); `None`: the process gets no camera channel.
    pub camera: Option<CaptureCheck>,
    /// What the app may use now, as the system server says (ADR 0248).
    pub in_use: Arc<in_use::InUse>,
    /// An image the user chooses in place of a camera (ADR 0175); `None`:
    /// never.
    pub camera_images: Option<Arc<dyn andruna_media::camera_remote::ImageSource>>,
    /// Answers for files of other apps in shared storage (ADR 0255);
    /// `None`: there are none for this process.
    pub storage: Option<StorageSink>,
    /// The PC's cameras.
    pub cameras: Arc<dyn andruna_media::camera_remote::Opener>,
    /// Start the process in a job of its package with UI limits, nested in
    /// `job` ([`crate::hardening::job::launch`]; app-owned windows, ADR
    /// 0172). Else it is directly in `job`.
    pub package_job: bool,
    /// Whether a process of the app runs that may use WebView2's processes
    /// which another one started; asked after that one ended.
    pub needs_browser: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Set for the process of an isolated service, which has nothing of its
    /// app's but the code.
    pub isolated: Option<&'a isolated::IsolatedRun>,
}

/// Answers what a process asks about files of other apps; the second
/// argument puts a file into the process.
pub type StorageSink = Arc<
    dyn Fn(
            andruna_ipc::media::FileRequest,
            &dyn Fn(File) -> io::Result<u64>,
        ) -> andruna_ipc::media::FileReply
        + Send
        + Sync,
>;

/// Whether the app may capture now (it may ask the user first).
pub type CaptureCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// Called when a device starts (`true`) or stops (`false`) being used.
pub type UseSink = Arc<dyn Fn(bool) + Send + Sync>;

/// sysd's side of an app's captures (andruna-media's `remote::Hooks`):
/// Windows' microphone setting, logged when it refuses, the microphone's
/// use, logged and passed on, and its mute.
struct CaptureHooks {
    package: String,
    on_use: Option<UseSink>,
    uses: Arc<in_use::InUse>,
    muted: Arc<AtomicBool>,
}

impl andruna_media::remote::Hooks for CaptureHooks {
    fn consent(&self) -> andruna_media::privacy::Consent {
        let c = andruna_media::privacy::microphone();
        if !c.allowed() {
            warn!(
                "microphone_off_in_windows",
                package = self.package,
                setting = c.name()
            );
        }
        c
    }

    fn in_use(&self, active: bool) {
        let p = &self.package;
        info!("microphone_in_use", package = p, active = active);
        if let Some(f) = &self.on_use {
            f(active);
        }
    }

    fn silenced(&self) -> Arc<AtomicBool> {
        self.uses.microphone_blocked()
    }

    fn muted(&self) -> Arc<AtomicBool> {
        self.muted.clone()
    }
}

/// Logs what an app process does with the cameras, so a log shows whether
/// an app only opens them (to read their parameters) or uses them.
struct CameraHooks {
    package: String,
    uses: Arc<in_use::InUse>,
}

impl andruna_media::camera_remote::Hooks for CameraHooks {
    fn blocked(&self) -> Arc<AtomicBool> {
        self.uses.camera_blocked()
    }

    fn ready(&self) -> bool {
        self.uses.wait(|u| u.camera, in_use::SETTLE)
    }

    fn used(&self, camera: &str, what: andruna_media::camera_remote::Use) {
        use andruna_media::camera_remote::Use;
        let p = &self.package;
        match what {
            Use::Opened { mode, waits } => info!(
                "camera_opened",
                package = p,
                camera = camera,
                width = mode.width,
                height = mode.height,
                waits_for_start = waits
            ),
            Use::Started { image } => {
                let source = if image { "image" } else { "camera" };
                info!(
                    "camera_started",
                    package = p,
                    camera = camera,
                    source = source
                )
            }
            Use::NotStarted(e) => info!(
                "camera_not_started",
                package = p,
                camera = camera,
                errno = -e
            ),
            Use::Closed { frames } => info!(
                "camera_closed",
                package = p,
                camera = camera,
                frames = frames
            ),
        }
    }
}

/// The environment entry naming the position of the capture control
/// channel's handle among the values of [`CHANNEL_ENV`]; the data
/// channel's follows it (andruna-media's `remote`, ADR 0134).
pub const CAPTURE_CHANNEL_ENV: &str = "ANDRUNA_CAPTURE_CHANNEL";

/// The environment entry naming the position of the camera control
/// channel's handle among the values of [`CHANNEL_ENV`]; the data
/// channel's follows it (andruna-media's `camera_remote`, ADR 0151).
pub const CAMERA_CHANNEL_ENV: &str = "ANDRUNA_CAMERA_CHANNEL";

/// The environment entries that name the app's audio session.
pub const AUDIO_SESSION_NAME_ENV: &str = "ANDRUNA_AUDIO_SESSION_NAME";
pub const AUDIO_SESSION_ICON_ENV: &str = "ANDRUNA_AUDIO_SESSION_ICON";

/// Called with each line a host writes to standard output (after it is
/// logged).
pub type LineSink = Arc<dyn Fn(&str) + Send + Sync>;

/// Called with every step of a sign-in's WebView.
pub type SignInSink = Arc<dyn Fn(host::SignInStep) + Send + Sync>;

/// Called with a process that wants something decided.
pub type HostSink = Arc<dyn Fn(&Arc<HostProcess>) + Send + Sync>;

/// The local network for a process (ADR 0247).
#[derive(Clone)]
pub struct LocalNetworkHooks {
    /// The process uses it for the first time: asks the user when that is
    /// due, and tells the process ([`HostProcess::send_local_network`]).
    pub ask: HostSink,
    /// Whether the package may use it now.
    pub held: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// The proxy and the adapter of a process (ADR 0250).
#[derive(Clone)]
pub struct NetworkHooks {
    pub told: Arc<dyn Fn() -> crate::app_network::Told + Send + Sync>,
    /// How a connection to [`crate::app_proxy::OWN`] goes on now, or the
    /// Linux errno of the refusal.
    pub way: Arc<dyn Fn() -> Result<crate::app_proxy::Way, i32> + Send + Sync>,
    /// Whether the package uses Windows' proxy.
    pub windows: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl NetworkHooks {
    fn index(&self) -> Result<Option<u32>, i32> {
        match (self.told)().route {
            host::Route::Auto => Ok(None),
            host::Route::Adapter(i) => Ok(Some(i)),
            host::Route::Gone => Err(101), // ENETUNREACH
        }
    }

    /// Makes the connection `target` that process `h` asked for.
    fn connect(
        hooks: Option<&Self>,
        h: &HostProcess,
        family: i32,
        target: &str,
        near: bool,
    ) -> Result<Vec<u8>, i32> {
        // sysd's network is not a way around the app's own token.
        if !h.internet {
            return Err(1); // EPERM
        }
        let Some(n) = hooks else {
            return crate::proxy::connect_for(h.pid, family, target, near, true, None);
        };
        if crate::app_proxy::is_way(target) {
            return crate::app_proxy::open(h.pid, family, (n.way)()?);
        }
        crate::proxy::connect_for(h.pid, family, target, near, (n.windows)(), n.index()?)
    }

    /// Connects process `h` through the app's own proxy (ADR 0289).
    fn through(
        hooks: Option<&Self>,
        h: &HostProcess,
        family: i32,
        host: &str,
        port: u16,
    ) -> Result<Vec<u8>, i32> {
        if !h.internet {
            return Err(1); // EPERM
        }
        let n = hooks.ok_or(101)?; // ENETUNREACH
        crate::app_proxy::open_through(h.pid, family, (n.way)()?, host, port)
    }
}

/// The framework part of a start: Binder, the system root, the mounts.
pub struct FrameworkStart<'a> {
    /// The broker; the process gets a private channel to it with `uid`.
    pub binder: &'a Arc<andruna_binder::host::Server>,
    pub uid: u32,
    /// The system root (libbinder's `lib64`), if any.
    pub system_root: Option<&'a Path>,
    pub mounts: Vec<host::Mount>,
    pub properties: Vec<String>,
    /// The process's standard input (the system server's control pipe).
    pub stdin: Option<BorrowedHandle<'a>>,
    pub on_stdout: Option<LineSink>,
    /// Pairs the app's `attachApplication` with the system server's
    /// pending launch.
    pub start_seq: u64,
    /// Set when the process shows the Google sign-in (ADR 0180): hears
    /// how far its WebView came.
    pub google_sign_in: Option<SignInSink>,
}

/// The container and the data directory of the package itself, ready for a
/// process.
fn own_sandbox(
    ctx: &StartContext<'_>,
    pkg: &InstalledPackage,
) -> Result<(appcontainer::Sandbox, PathBuf), StartError> {
    let layout = ctx.layout;
    let data = appcontainer::data_dir(layout, &pkg.name);
    // The package's profile and directories: created at install; made here
    // when missing (a hand-installed package), which is idempotent.
    let sandbox = if data.is_dir() {
        appcontainer::sandbox(&pkg.name, &pkg.salt).map_err(launch_error)?
    } else {
        appcontainer::install(layout, &pkg.name, &pkg.salt).map_err(launch_error)?
    };
    // The directories the guest needs, made by sysd with the package's
    // access (and an older layout upgraded), not by the contained process.
    let guest_dirs = if ctx.framework.is_some() {
        framework_guest_dirs(&pkg.name, matches!(pkg.launch, Launchable::System))
    } else {
        vec![]
    };
    appcontainer::prepare_for_start(layout, &sandbox, &guest_dirs).map_err(launch_error)?;
    Ok((sandbox, data))
}

fn launch_error(e: SandboxError) -> StartError {
    StartError::Launch(e.to_string())
}

/// The assignment for `pkg`.
#[allow(clippy::too_many_arguments)]
fn attach_for(
    pkg: &InstalledPackage,
    layout: &Layout,
    data: &Path,
    cfg: &HostConfig,
    boot: Option<&BootImage>,
    activity: Option<&str>,
    window: Option<String>,
    fw: Option<&FrameworkStart<'_>>,
    binder: Option<u64>,
) -> Attach {
    let entry = match &pkg.launch {
        Launchable::Main { code, class, args } => Entry::Main {
            classpath: code.iter().map(|c| c.display().to_string()).collect(),
            class: class.clone(),
            args: args.clone(),
        },
        Launchable::Framework => Entry::Framework {
            activity: activity.map(str::to_string),
            start_seq: fw.map_or(0, |f| f.start_seq),
        },
        Launchable::Exec { program, args } => Entry::Exec {
            program: program.display().to_string(),
            args: args.clone(),
        },
        Launchable::System => Entry::System,
    };
    Attach {
        package: pkg.name.clone(),
        data_dir: data.display().to_string(),
        art_root: cfg.art_root.display().to_string(),
        entry,
        mode: pkg.mode.clone(),
        runtime_options: cfg.runtime_options.clone(),
        boot_image: boot.map(BootImage::describe),
        window,
        binder,
        uid: fw.map_or(pkg.uid.unwrap_or(0), |f| f.uid),
        system_root: fw
            .and_then(|f| f.system_root)
            .map_or(String::new(), |p| p.display().to_string()),
        mounts: fw.map_or(vec![], |f| f.mounts.clone()),
        // Every framework process gets the user's languages (ADR 0139):
        // the system server makes them its default locale list, the
        // runtime its default locale.
        properties: fw.map_or(vec![], |f| {
            let mut p = f.properties.clone();
            p.extend(crate::locales::properties(&crate::locales::current()));
            // The device identity (the PC's manufacturer and model,
            // Andruna's brand and fingerprint), which `Build` reports and
            // microG's check-in sends.
            p.extend(crate::identity::DeviceIdentity::current().properties());
            // Andruna's own device serial (`Build.getSerial()`), random
            // per installation, never a hardware serial.
            match crate::serial::get_or_create(&layout.root) {
                Ok(s) => p.extend(crate::serial::properties(&s)),
                Err(e) => crate::warn!("device_serial_failed", error = e),
            }
            p
        }),
        local_proxies: crate::proxy::local_endpoints(),
        google_sign_in: fw.is_some_and(|f| f.google_sign_in.is_some()),
        local_network: false,
        route: host::Route::Auto,
        web_proxy: host::WebProxy::Windows,
        through: false,
    }
}

/// The guest directories a framework process needs in its data
/// directory, as andruna-app's `framework::prepare` lists them
/// (`/data/system`, `/data/misc`, and for an app `/data/user/0/<package>`
/// and `/data/user_de/0/<package>`).
pub fn framework_guest_dirs(package: &str, system: bool) -> Vec<String> {
    let mut d = vec!["data/system".to_string(), "data/misc".to_string()];
    if !system {
        d.push(format!("data/user/0/{package}"));
        d.push(format!("data/user_de/0/{package}"));
    }
    d
}

/// Starts the host of `pkg` and waits until the app runs. `on_exit` is
/// called once, from a sysd thread, when the process has ended.
pub fn start_host(
    ctx: &StartContext<'_>,
    pkg: &InstalledPackage,
    activity: Option<&str>,
    on_exit: ExitSink,
) -> Result<Arc<HostProcess>, StartError> {
    let t0 = Instant::now();
    let layout = ctx.layout;
    let (sandbox, data) = match ctx.isolated {
        Some(run) => (run.sandbox.clone(), run.dir.clone()),
        None => own_sandbox(ctx, pkg)?,
    };
    let temp = data.join("tmp");
    std::fs::create_dir_all(&temp)
        .map_err(|e| StartError::Launch(format!("cannot create {}: {e}", temp.display())))?;
    let caps = match ctx.isolated {
        Some(_) => vec![appcontainer::Capability::Runtime],
        None => appcontainer::capabilities_for(&pkg.permissions),
    };
    let mut env = appcontainer::container_environment(&temp);
    env.extend(ctx.config.environment.iter().cloned());
    if ctx.vulkan {
        env.push(crate::vulkan::ENV.into());
    }
    env.push(format!(
        "{AUDIO_SESSION_NAME_ENV}={}",
        ctx.label.unwrap_or(&pkg.name)
    ));
    if let Some(i) = ctx.icon {
        env.push(format!("{AUDIO_SESSION_ICON_ENV}={}", i.display()));
    }

    let pipe = || io::pipe().map_err(|e| StartError::Launch(format!("cannot create a pipe: {e}")));
    let (host_in_r, host_in_w) = pipe()?;
    let (host_out_r, host_out_w) = pipe()?;
    let (out_r, out_w) = pipe()?;
    let (err_r, err_w) = pipe()?;
    let args = vec!["--host".to_string()];
    let fw = ctx.framework.as_ref();
    let mut caps = caps;
    if matches!(pkg.launch, Launchable::System) {
        caps.push(appcontainer::Capability::System);
        // The services' own network use is not an app's.
        if !caps.contains(&appcontainer::Capability::PrivateNetworkClientServer) {
            caps.push(appcontainer::Capability::PrivateNetworkClientServer);
        }
    }
    // A framework process gets a private channel to the broker as its last
    // inherited handle; `Attach::binder` names its value (ADR 0036).
    let binder_channel =
        match fw {
            Some(_) => Some(andruna_binder::sys::create_channel().map_err(|e| {
                StartError::Launch(format!("cannot create the binder channel: {e}"))
            })?),
            None => None,
        };
    // The capture channels (ADR 0134): sysd captures for the app.
    let channel = || {
        andruna_binder::sys::create_channel()
            .map_err(|e| StartError::Launch(format!("cannot create a capture channel: {e}")))
    };
    let capture_channel = match &ctx.capture {
        Some(_) => Some((channel()?, channel()?)),
        None => None,
    };
    let camera_channel = match &ctx.camera {
        Some(_) => Some((channel()?, channel()?)),
        None => None,
    };
    let mut inherit = vec![host_in_r.as_handle(), host_out_w.as_handle()];
    if let Some(w) = ctx.window {
        let (handles, entry) = w.launch_handles(inherit.len());
        inherit.extend(handles);
        env.extend(entry);
    }
    if let Some(((_, control), (_, data))) = &capture_channel {
        env.push(format!("{CAPTURE_CHANNEL_ENV}={}", inherit.len()));
        inherit.push(control.as_handle());
        inherit.push(data.as_handle());
    }
    if let Some(((_, control), (_, data))) = &camera_channel {
        env.push(format!("{CAMERA_CHANNEL_ENV}={}", inherit.len()));
        inherit.push(control.as_handle());
        inherit.push(data.as_handle());
    }
    if let Some((_, client)) = &binder_channel {
        inherit.push(client.as_handle());
    }
    let launch = Launch {
        sandbox: &sandbox,
        capabilities: &caps,
        exe: &ctx.config.exe,
        args: &args,
        stdio: [
            fw.and_then(|f| f.stdin),
            Some(out_w.as_handle()),
            Some(err_w.as_handle()),
        ],
        inherit: &inherit,
        job: Some(ctx.job),
        environment: Some(&env),
        handle_env: Some(CHANNEL_ENV),
        current_dir: Some(&data),
        suspended: true,
        less_privileged: None,
    };
    // An isolated process always has one: nothing of it may outlive it.
    let (p, package_job) = if ctx.package_job || ctx.isolated.is_some() {
        let (p, job) = crate::hardening::job::launch(&launch).map_err(launch_error)?;
        (p, Some(Arc::new(job)))
    } else {
        (appcontainer::launch(&launch).map_err(launch_error)?, None)
    };
    // Only the child holds these ends now, so reads see its end.
    drop(inherit);
    drop((host_in_r, host_out_w, out_w, err_w));
    // The window channel's values in the child follow the two pipe ends;
    // the broker channel's is the last.
    let window = ctx
        .window
        .and_then(|w| w.child_arg(p.inherited().get(2..5)?));
    // An app-owned window's spec goes out now: the app waits for it before
    // it reports that it runs.
    if let Some(w) = ctx.window {
        // Watched (and its job known) before it can report its window.
        w.hardened(p.pid, package_job.clone());
        // Its IME text goes only to an editor of this uid (ADR 0172).
        w.set_app_uid(fw.map_or(pkg.uid.unwrap_or(0), |f| f.uid));
        w.app_started(p.pid);
    }
    let binder = binder_channel
        .as_ref()
        .and_then(|_| p.inherited().last().map(|v| *v as u64));
    if let (Some(check), Some(((control, control_client), (data, data_client)))) =
        (ctx.capture.clone(), capture_channel)
    {
        drop((control_client, data_client));
        let (package, pid) = (pkg.name.clone(), p.pid);
        let hooks = CaptureHooks {
            package: pkg.name.clone(),
            on_use: ctx.microphone_use.clone(),
            uses: ctx.in_use.clone(),
            muted: ctx.microphone_muted.clone(),
        };
        let served = thread::Builder::new()
            .name(format!("capture-{}", p.pid))
            .spawn(move || {
                let _asking = asking_for(&package, pid);
                andruna_media::remote::serve_with(
                    File::from(control),
                    File::from(data),
                    move || {
                        let ok = check();
                        info!("capture_requested", package = package, allowed = ok);
                        ok
                    },
                    &hooks,
                )
            });
        if let Err(e) = served {
            p.kill();
            return Err(StartError::Launch(format!(
                "cannot serve the capture channel: {e}"
            )));
        }
    }
    if let (Some(check), Some(((control, control_client), (data, data_client)))) =
        (ctx.camera.clone(), camera_channel)
    {
        drop((control_client, data_client));
        let (package, pid) = (pkg.name.clone(), p.pid);
        let images = ctx.camera_images.clone();
        let cameras = ctx.cameras.clone();
        let hooks = CameraHooks {
            package: pkg.name.clone(),
            uses: ctx.in_use.clone(),
        };
        let served = thread::Builder::new()
            .name(format!("camera-{}", p.pid))
            .spawn(move || {
                let _asking = asking_for(&package, pid);
                andruna_media::camera_remote::serve_with(
                    File::from(control),
                    File::from(data),
                    move || {
                        let ok = check();
                        info!("camera_requested", package = package, allowed = ok);
                        ok
                    },
                    &*cameras,
                    images
                        .as_deref()
                        .unwrap_or(&andruna_media::camera_remote::NoImages),
                    &hooks,
                )
            });
        if let Err(e) = served {
            p.kill();
            return Err(StartError::Launch(format!(
                "cannot serve the camera channel: {e}"
            )));
        }
    }
    if let (Some(f), Some((server_end, client))) = (fw, binder_channel) {
        drop(client);
        // Known to the broker before it runs, with the uid sysd assigns.
        if let Err(e) = f.binder.attach(server_end, p.pid, f.uid) {
            p.kill();
            return Err(StartError::Launch(format!(
                "cannot attach the app process to binder: {e}"
            )));
        }
    }
    let created = t0.elapsed();
    let mut mapped = Duration::ZERO;
    if let Some(b) = ctx.boot_image {
        let tm = Instant::now();
        if let Err(e) = b.map_into(p.process()) {
            p.kill();
            return Err(StartError::Launch(format!(
                "cannot map the boot image into the app process: {e}"
            )));
        }
        mapped = tm.elapsed();
    }
    if let Err(e) = p.resume() {
        p.kill();
        return Err(StartError::Launch(format!(
            "cannot resume the app process: {e}"
        )));
    }
    let resumed = t0.elapsed();
    let h = Arc::new(HostProcess {
        key: ctx.key.clone(),
        main: ctx.main,
        pid: p.pid,
        process: p,
        package_job,
        private_network: caps.contains(&appcontainer::Capability::PrivateNetworkClientServer),
        isolated: ctx.isolated.is_some(),
        internet: caps.contains(&appcontainer::Capability::InternetClient),
        in_use: ctx.in_use.clone(),
        asking_local: AtomicBool::new(false),
        connecting: Arc::default(),
        to_host: Mutex::new(Some(File::from(std::os::windows::io::OwnedHandle::from(
            host_in_w,
        )))),
        start: t0,
        start_seq: fw.map_or(0, |f| f.start_seq),
        times: Mutex::new(StartTimes {
            created_ms: ms(created),
            mapped_ms: ms(mapped),
            resumed_ms: ms(resumed),
            ..StartTimes::default()
        }),
        stopped: std::sync::OnceLock::new(),
        progress: Mutex::new(Progress::default()),
        changed: Condvar::new(),
        stderr: Mutex::new(crash::Output::default()),
        outbox: Mutex::default(),
    });
    info!(
        "host_created",
        package = pkg.name,
        pid = h.pid,
        create_ms = format!("{:.2}", ms(created)),
        map_ms = format!("{:.3}", ms(mapped)),
        boot_image = ctx.boot_image.is_some()
    );

    let mut attach = attach_for(
        pkg,
        layout,
        &data,
        ctx.config,
        ctx.boot_image,
        activity,
        window,
        fw,
        binder,
    );
    attach.local_network = h.private_network;
    let channel = spawn_channel(
        h.clone(),
        File::from(std::os::windows::io::OwnedHandle::from(host_out_r)),
        attach,
        ctx.on_missing.clone(),
        ctx.local_network.clone(),
        ctx.network.clone(),
        fw.and_then(|f| f.google_sign_in.clone()),
        ctx.storage.clone(),
    );
    let on_stdout = fw.and_then(|f| f.on_stdout.clone());
    let out = spawn_output(h.clone(), "stdout", out_r, on_stdout);
    let err = spawn_output(h.clone(), "stderr", err_r, None);
    let waiter = h.clone();
    let needs_browser = ctx.needs_browser.clone();
    thread::Builder::new()
        .name(format!("host-wait-{}", h.pid))
        .spawn(move || {
            let code = loop {
                match waiter.process.wait(Duration::from_secs(3600)) {
                    Ok(Some(c)) => break c,
                    Ok(None) => continue,
                    Err(e) => {
                        warn!("host_wait_failed", pid = waiter.pid, error = e);
                        break u32::MAX;
                    }
                }
            };
            let ended = Instant::now();
            // The programs it started end with it, as Android kills the
            // process group: they may hold the pipes, and an isolated one's
            // user id and container are given up next. WebView2's processes
            // of an app have time to save what they have (below).
            let browser = Browser::installed();
            let job = waiter.package_job.clone();
            if let Some(job) = &job {
                let done = if waiter.isolated {
                    job.end_all()
                } else {
                    job.end_others(|i| browser.is(i), PROGRAMS_LIMIT)
                };
                if let Err(e) = done {
                    warn!("programs_not_ended", pid = waiter.pid, error = e);
                }
            }
            // The readers end with the process's pipe ends; their last
            // lines are in the tail then. A process outside the job may
            // have one too.
            join_readers([channel, out, err].into_iter().flatten(), waiter.pid);
            info!(
                "host_cleaned",
                pid = waiter.pid,
                ms = ended.elapsed().as_millis(),
                browser_processes = job.as_ref().map_or(0, |j| j.active().unwrap_or(0))
            );
            {
                let mut p = waiter.progress.lock().unwrap_or_else(|e| e.into_inner());
                p.closed = true;
                waiter.changed.notify_all();
            }
            let report = exit_report(&waiter, code, ended);
            let pid = waiter.pid;
            on_exit(&waiter, report);
            drop(waiter);
            // Nobody waits for this. Processes of an app that share a data
            // directory share the browser that the first one started: it is
            // left alone while any process of the app runs.
            if let Some(job) = job
                && let Err(e) = job.end_browser(|i| browser.is(i), || needs_browser(), BROWSER_TIME)
            {
                warn!("browser_not_ended", pid = pid, error = e);
            }
        })
        .map_err(|e| {
            h.kill(StopCause::StartFailed);
            StartError::Launch(format!("cannot start the wait thread: {e}"))
        })?;
    h.wait_running(ATTACH_TIMEOUT)
        .inspect_err(|_| h.kill(StopCause::StartFailed))?;
    Ok(h)
}

/// How long the programs of a process that ended may take to end one by one.
const PROGRAMS_LIMIT: Duration = Duration::from_secs(5);

/// How long WebView2's processes get to end by themselves when no process of
/// their app is left.
const BROWSER_TIME: Duration = Duration::from_secs(5);

/// How long the readers of a process that ended may take to read the rest.
const READERS_LIMIT: Duration = Duration::from_secs(1);

/// Waits for the readers of a process that ended. One that still waits for
/// more after [`READERS_LIMIT`] has its read cancelled; one that does not
/// end then either is left behind.
fn join_readers(readers: impl Iterator<Item = thread::JoinHandle<()>>, pid: u32) {
    let start = Instant::now();
    for t in readers {
        while !t.is_finished() {
            let late = start.elapsed();
            if late > READERS_LIMIT * 2 {
                warn!("host_reader_left", pid = pid);
                break;
            }
            if late > READERS_LIMIT {
                crate::hardening::win::cancel_io(t.as_handle());
            }
            thread::sleep(Duration::from_millis(2));
        }
        if t.is_finished() {
            let _ = t.join();
        }
    }
}

fn exit_report(h: &HostProcess, code: u32, ended: Instant) -> ExitReport {
    let (status, host_crash, refused) = {
        let p = h.progress.lock().unwrap_or_else(|e| e.into_inner());
        let (s, c) = p
            .exit_status
            .clone()
            .map_or((None, None), |(s, c)| (Some(s), c));
        (s, c, p.refused.is_some())
    };
    let stopped = h.was_stopped();
    let output = h.stderr.lock().unwrap_or_else(|e| e.into_inner());
    // The status the app chose wins over the process code (they agree
    // unless something ended the host after the app).
    let (mut crash, mut signal, mut killed) = (None, None, false);
    if stopped {
    } else if refused {
        // The host refused its assignment and exited with its own code.
        crash = output.refusal(code, status);
    } else {
        match output.ending(code, status, host_crash) {
            crash::Ending::Exited(_) => {}
            crash::Ending::Signaled(s) => signal = Some(s),
            crash::Ending::Killed => killed = true,
            crash::Ending::Crashed(c) => crash = Some(c),
        }
    }
    let details = crash.as_ref().map_or(String::new(), |_| output.report());
    drop(output);
    ExitReport {
        key: h.key.clone(),
        pid: h.pid,
        start_seq: h.start_seq,
        exit_code: code,
        status,
        signal,
        crash,
        details,
        stop: h
            .stopped
            .get()
            .copied()
            .or(refused.then_some(StopCause::StartFailed)),
        stopped,
        killed,
        run_time: ended - h.start,
        ended,
        times: h.times(),
    }
}

/// How many questions about files a process may have waiting.
const STORAGE_QUEUE: usize = 64;

type StorageQueue = std::sync::mpsc::SyncSender<(u32, andruna_ipc::media::FileRequest)>;

/// Answers a process' questions about files of other apps, beside the
/// channel's own thread: a disk can take long.
fn storage_thread(h: Arc<HostProcess>, storage: StorageSink) -> Option<StorageQueue> {
    use std::os::windows::io::AsRawHandle;
    let (tx, rx) = std::sync::mpsc::sync_channel(STORAGE_QUEUE);
    thread::Builder::new()
        .name(format!("host-storage-{}", h.pid))
        .spawn(move || {
            let _asking = asking_for(&h.key.package, h.pid);
            for (id, request) in rx {
                let give = |f: File| {
                    crate::documents::duplicate_into(f.as_raw_handle(), h.process().as_raw_handle())
                };
                let reply = storage(request, &give);
                let _ = h.send(&ToHost::Stored { id, reply });
            }
        })
        .ok()?;
    Some(tx)
}

#[allow(clippy::too_many_arguments)]
fn spawn_channel(
    h: Arc<HostProcess>,
    mut from_host: File,
    attach: Attach,
    on_missing: MissingSink,
    local_network: Option<LocalNetworkHooks>,
    network: Option<NetworkHooks>,
    on_sign_in: Option<SignInSink>,
    storage: Option<StorageSink>,
) -> Option<thread::JoinHandle<()>> {
    let mut attach = Some(attach);
    let storage = storage.and_then(|s| storage_thread(h.clone(), s));
    thread::Builder::new()
        .name(format!("host-channel-{}", h.pid))
        .spawn(move || {
            loop {
                let m = match host::recv_from_host(&mut from_host) {
                    Ok(Some(m)) => m,
                    Ok(None) => break,
                    Err(e) => {
                        warn!(
                            "host_channel_error",
                            package = h.key.package,
                            pid = h.pid,
                            error = e
                        );
                        break;
                    }
                };
                let at = h.start.elapsed();
                let mut p = h.progress.lock().unwrap_or_else(|e| e.into_inner());
                match m {
                    FromHost::Hello { pid, version } => {
                        if pid != h.pid {
                            warn!("host_pid_mismatch", expected = h.pid, got = pid);
                        }
                        p.hello = Some(at);
                        h.times.lock().unwrap_or_else(|e| e.into_inner()).hello_ms = ms(at);
                        info!(
                            "host_hello",
                            package = h.key.package,
                            pid = h.pid,
                            version = version
                        );
                        drop(p);
                        if let Some(mut a) = attach.take() {
                            // The endpoints as they are now (ADR 0148).
                            a.local_proxies = crate::proxy::local_endpoints();
                            let told = network.as_ref().map(|n| (n.told)());
                            if let Some(t) = told.clone() {
                                a.local_proxies = t.local_proxies;
                                a.route = t.route;
                                a.web_proxy = t.web_proxy;
                                a.through = t.through;
                            }
                            if let Err(e) = h.send(&ToHost::Attach(Box::new(a))) {
                                warn!("host_attach_failed", package = h.key.package, error = e);
                            }
                            // A change that came between is not lost.
                            let now = network.as_ref().map(|n| (n.told)());
                            h.post(|o| {
                                o.attached = true;
                                o.uses = true;
                                o.network = now.filter(|n| Some(n) != told.as_ref());
                            });
                        }
                        h.changed.notify_all();
                        continue;
                    }
                    FromHost::Running => {
                        p.running = Some(at);
                        h.times.lock().unwrap_or_else(|e| e.into_inner()).running_ms = ms(at);
                        info!(
                            "host_running",
                            package = h.key.package,
                            pid = h.pid,
                            ms = format!("{:.1}", ms(at))
                        );
                    }
                    FromHost::Refused { message } => {
                        error!(
                            "host_refused",
                            package = h.key.package,
                            pid = h.pid,
                            message = message
                        );
                        p.refused = Some(message);
                    }
                    FromHost::MissingFunctions { entries } => {
                        drop(p);
                        on_missing(&h.key.package, &entries);
                        continue;
                    }
                    FromHost::SignIn(step) => {
                        drop(p);
                        if let Some(f) = &on_sign_in {
                            f(step);
                        }
                        continue;
                    }
                    FromHost::Exit { code, crash } => {
                        p.exit_status = Some((code, crash));
                    }
                    FromHost::Storage { id, request } => {
                        drop(p);
                        // A process that asks faster than it is answered
                        // waits here.
                        let left = match &storage {
                            Some(q) => q.send((id, request)).is_err(),
                            None => true,
                        };
                        if left {
                            // ENOENT: no such tree.
                            let reply = andruna_ipc::media::FileReply::Error(2);
                            let _ = h.send(&ToHost::Stored { id, reply });
                        }
                        continue;
                    }
                    FromHost::LocalNetwork => {
                        drop(p);
                        let Some(l) = local_network.clone() else {
                            h.send_local_network(host::LocalAccess::Refused);
                            continue;
                        };
                        // One question at a time, whatever the app sends.
                        if h.asking_local.swap(true, Ordering::SeqCst) {
                            continue;
                        }
                        let me = h.clone();
                        let asked = thread::Builder::new()
                            .name("local-network-ask".into())
                            .spawn(move || {
                                let _asking = asking_for(&me.key.package, me.pid);
                                (l.ask)(&me);
                                me.asking_local.store(false, Ordering::SeqCst);
                            });
                        if asked.is_err() {
                            h.asking_local.store(false, Ordering::SeqCst);
                            h.send_local_network(host::LocalAccess::Refused);
                        }
                        continue;
                    }
                    FromHost::Through {
                        id,
                        family,
                        host,
                        port,
                    } => {
                        drop(p);
                        let network = network.clone();
                        let (me, answered) = (h.clone(), h.clone());
                        connect_apart(
                            &h.connecting,
                            |work| {
                                thread::Builder::new()
                                    .name("app-proxy-through".into())
                                    .spawn(work)
                                    .map(drop)
                            },
                            move || {
                                NetworkHooks::through(network.as_ref(), &me, family, &host, port)
                                    .inspect_err(|e| {
                                        info!(
                                            "app_proxy_failed",
                                            package = me.key.package,
                                            errno = e
                                        )
                                    })
                            },
                            move |result| {
                                let _ = answered.send(&ToHost::Connected { id, result });
                            },
                        );
                        continue;
                    }
                    FromHost::Connect { id, family, target } => {
                        drop(p);
                        let held = local_network.as_ref().map(|l| l.held.clone());
                        let network = network.clone();
                        let (me, answered) = (h.clone(), h.clone());
                        connect_apart(
                            &h.connecting,
                            |work| {
                                thread::Builder::new()
                                    .name("local-proxy-connect".into())
                                    .spawn(work)
                                    .map(drop)
                            },
                            move || {
                                let held = held.is_some_and(|f| f());
                                let result = NetworkHooks::connect(
                                    network.as_ref(),
                                    &me,
                                    family,
                                    &target,
                                    held,
                                );
                                info!(
                                    "local_proxy_connect",
                                    package = me.key.package,
                                    target = target,
                                    ok = result.is_ok()
                                );
                                result
                            },
                            move |result| {
                                let _ = answered.send(&ToHost::Connected { id, result });
                            },
                        );
                        continue;
                    }
                }
                h.changed.notify_all();
            }
            let mut p = h.progress.lock().unwrap_or_else(|e| e.into_inner());
            p.closed = true;
            h.changed.notify_all();
        })
        .ok()
}

/// The most connections sysd makes for one process at a time. An app that
/// looks for devices tries the 254 addresses of a network at once.
const MAX_CONNECTING: usize = 256;

/// Makes a connection (`work`) on a thread that `spawn` starts and gives
/// `answer` its result: always one, at once when there are too many or no
/// thread is to be had, since the app's thread waits for it.
fn connect_apart<R: Send + 'static>(
    connecting: &Arc<AtomicUsize>,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<()>,
    work: impl FnOnce() -> Result<R, i32> + Send + 'static,
    answer: impl Fn(Result<R, i32>) + Clone + Send + 'static,
) {
    const EAGAIN: i32 = 11;
    const EMFILE: i32 = 24;
    /// Counted until dropped, also by a thread that did not start.
    struct Count(Arc<AtomicUsize>);
    impl Drop for Count {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let count = Count(connecting.clone());
    if connecting.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTING {
        drop(count);
        return answer(Err(EMFILE));
    }
    let told = answer.clone();
    let started = spawn(Box::new(move || {
        let r = work();
        drop(count);
        told(r);
    }));
    if let Err(e) = started {
        warn!("connect_not_started", error = e);
        answer(Err(EAGAIN));
    }
}

/// Longest output line of an app.
const MAX_OUTPUT_LINE: u64 = 64 * 1024;
/// Longest line of the system server, whose replies can carry a picture
/// (crate::notifications).
const MAX_CONTROL_LINE: u64 = 1024 * 1024;

fn spawn_output(
    h: Arc<HostProcess>,
    stream: &'static str,
    r: io::PipeReader,
    on_line: Option<LineSink>,
) -> Option<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name(format!("host-{stream}-{}", h.pid))
        .spawn(move || {
            let is_stderr = stream == "stderr";
            let mut reader = BufReader::new(r);
            let mut line = Vec::new();
            let mut logged = 0usize;
            // The line goes on where a part was cut off.
            let mut cut = false;
            let mut dropped = 0usize;
            loop {
                line.clear();
                // A longer line is cut.
                let max = if on_line.is_some() {
                    MAX_CONTROL_LINE
                } else {
                    MAX_OUTPUT_LINE
                };
                match (&mut reader).take(max).read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_end_matches(['\r', '\n']);
                // A crash report is logged however much the app logged
                // before it.
                let report = is_stderr
                    && h.stderr
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(text);
                // What of a reply the log may have; nothing of the rest of a
                // cut one, which says no more what it is.
                let rest = std::mem::replace(&mut cut, !line.ends_with(b"\n"));
                let shown = match (on_line.is_some(), rest) {
                    (true, true) => None,
                    (true, false) => crate::framework::logged_line(text),
                    (false, _) => Some(text.into()),
                };
                let Some(shown) = shown else {
                    if let Some(f) = &on_line {
                        f(text);
                    }
                    continue;
                };
                if report || logged < max_logged_lines() {
                    logged += 1;
                    info!(
                        "app_output",
                        package = h.key.package,
                        pid = h.pid,
                        stream = stream,
                        line = shown
                    );
                } else {
                    dropped += 1;
                }
                if let Some(f) = &on_line {
                    f(text);
                }
            }
            if dropped > 0 {
                info!(
                    "app_output_dropped",
                    package = h.key.package,
                    stream = stream,
                    lines = dropped
                );
            }
        })
        .ok()
}

#[cfg(test)]
mod connect_tests {
    use super::*;
    use std::sync::mpsc;

    /// A pipe that something else keeps open does not hold up the end.
    #[test]
    fn readers_of_an_open_pipe_are_not_waited_for() {
        let (mut r, w) = io::pipe().unwrap();
        let (tx, ended) = mpsc::channel();
        let reads = thread::spawn(move || {
            let n = r.read(&mut [0; 8]).unwrap_or(0);
            tx.send(n).unwrap();
        });
        let (go, wait) = mpsc::channel::<()>();
        let stuck = thread::spawn(move || wait.recv().unwrap_or_default());
        let done = thread::spawn(|| {});
        let at = Instant::now();
        join_readers([done, reads, stuck].into_iter(), 0);
        assert!(at.elapsed() < READERS_LIMIT * 3, "{:?}", at.elapsed());
        assert_eq!(ended.try_recv(), Ok(0), "the read was not cancelled");
        drop((go, w));
    }

    fn on_a_thread(work: Box<dyn FnOnce() + Send>) -> io::Result<()> {
        thread::Builder::new().spawn(work).map(drop)
    }

    /// The app's thread waits for the answer, so there is always one.
    #[test]
    fn every_connection_is_answered_and_their_number_is_bounded() {
        let connecting = Arc::new(AtomicUsize::new(0));
        let (tx, answers) = mpsc::channel();
        let answer = move |r: Result<u32, i32>| tx.send(r).unwrap();
        let (go, wait) = mpsc::channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        for i in 0..MAX_CONNECTING as u32 {
            let wait = wait.clone();
            let work = move || {
                let _ = wait.lock().unwrap().recv();
                Ok(i)
            };
            connect_apart(&connecting, on_a_thread, work, answer.clone());
        }
        assert!(answers.try_recv().is_err());
        // One more: at once, without a thread.
        let none = |_: Box<dyn FnOnce() + Send>| -> io::Result<()> { panic!("a thread") };
        connect_apart(&connecting, none, || Ok(0), answer.clone());
        assert_eq!(answers.try_recv(), Ok(Err(24)));
        drop(go);
        let mut got: Vec<u32> = (0..MAX_CONNECTING)
            .map(|_| answers.recv().unwrap().unwrap())
            .collect();
        got.sort_unstable();
        assert!(got.into_iter().eq(0..MAX_CONNECTING as u32));
        assert_eq!(connecting.load(Ordering::SeqCst), 0);
        // No thread to be had: an answer too, and nothing stays counted.
        let fails = |_: Box<dyn FnOnce() + Send>| Err(io::ErrorKind::OutOfMemory.into());
        connect_apart(&connecting, fails, || Ok(0), answer.clone());
        assert_eq!(answers.try_recv(), Ok(Err(11)));
        assert_eq!(connecting.load(Ordering::SeqCst), 0);
        connect_apart(&connecting, on_a_thread, || Ok(5), answer);
        assert_eq!(answers.recv(), Ok(Ok(5)));
    }
}
