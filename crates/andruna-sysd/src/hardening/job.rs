//! The job of a package: every app process runs in a job of its own,
//! nested in the supervisor's kill-on-close job, with the UI limits of
//! [`UI_LIMITS`] (none for now: WebView2 does not run under any).
//!
//! The job is part of the app-owned window path (`window_owner = "app"`,
//! ADR 0172): [`crate::apps::start_host`] starts an app through [`launch`]
//! when its [`crate::apps::StartContext::package_job`] is set, which the
//! supervisor does while [`crate::supervisor::Supervisor::package_jobs`]
//! is on (with `window_owner = "app"`: the settings file,
//! `ANDRUNA_WINDOW_OWNER`; the default). With the fallback
//! `window_owner = "sysd"` every app process stays directly in the
//! supervisor's job, as before.
//!
//! The processes an app starts (WebView2's browser, renderer and GPU
//! processes) inherit the job: it does not allow breakaway. The job ends
//! with the supervisor's job, which kills the whole hierarchy when sysd's
//! handle closes.
//!
//! The evidence is spike S9 task T1 (what one package's process can do to
//! another's window, per limit, measured 2026-12-04) and the WebView2
//! measurement beside [`UI_LIMITS`] (2026-12-05).

use std::io;
use std::os::windows::io::{AsHandle, BorrowedHandle, OwnedHandle};
use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::System::JobObjects::{
    JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
    JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
};

use super::win;
use crate::appcontainer::{self, ContainedProcess, Launch, SandboxError};

/// The supervisor's job, in which every package's job is nested.
pub use crate::sys::Job as OuterJob;

/// The UI limits (`JOBOBJECT_BASIC_UI_RESTRICTIONS`) of every package's
/// job. This is the only place that decides them. None, for now: the
/// package's job keeps what it gives without them (the job dies with the
/// supervisor's kill-on-close job, the window watcher follows the
/// processes in it, and its processes are accounted per package).
///
/// Why none: WebView2's browser, renderer and GPU processes inherit the
/// app's job, and the renderer does not start in a package job with any
/// UI limit at all. Measured with andruna-webview's
/// `which_ui_limits_a_page_loads_under`, CI run 47563877502 (x64 and
/// arm64, 2026-12-05), a page load per row:
///
/// | Package job | Page |
/// | --- | --- |
/// | none (the outer kill-on-close job only) | loads |
/// | nested, no UI limits | loads |
/// | nested, no UI limits, `JOB_OBJECT_LIMIT_BREAKAWAY_OK` | loads |
/// | nested, `GLOBALATOMS` alone | fails |
/// | nested, `SYSTEMPARAMETERS` alone | fails |
/// | nested, `DESKTOP` alone | fails |
/// | nested, `DISPLAYSETTINGS` alone | fails |
/// | nested, `EXITWINDOWS` alone | fails |
/// | nested, all five, `JOB_OBJECT_LIMIT_BREAKAWAY_OK` | fails |
///
/// Every failure is the runtime's `processFailed` with `rendererExited`,
/// `launchFailed` and exit code `0x12`. So it is the UI restrictions
/// themselves, whichever flag, not one flag's effect and not the nesting.
/// What each flag would have closed (T1): `GLOBALATOMS` a global atom
/// table of the job's own; `SYSTEMPARAMETERS`, `DESKTOP` and
/// `DISPLAYSETTINGS` calls the AppContainer refuses already (depth only);
/// `EXITWINDOWS` logging off or shutting down. The way back to them is in
/// `docs/plan/quality-debt.md` ("UI limits on the package job").
///
/// Never, whatever changes: `JOB_OBJECT_UILIMIT_HANDLES`. Under it the
/// T1 probe's WebView2 renderer did not start either (`launchFailed`,
/// `0x12`). It is the limit that would hide other packages' windows;
/// Windows already refuses `PostMessage`, `SendMessage`, `SetWindowPos`
/// and `AttachThreadInput` between two packages' windows without it.
/// The clipboard limits: see [`CLIPBOARD_LIMITS`].
pub const UI_LIMITS: u32 = 0;

/// The UI limits T1 found safe without WebView2, by name: the rows of
/// andruna-webview's `which_ui_limits_a_page_loads_under`, which loads a
/// page under each one alone.
pub const CANDIDATE_LIMITS: &[(&str, u32)] = &[
    ("GLOBALATOMS", JOB_OBJECT_UILIMIT_GLOBALATOMS.0),
    ("SYSTEMPARAMETERS", JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS.0),
    ("DESKTOP", JOB_OBJECT_UILIMIT_DESKTOP.0),
    ("DISPLAYSETTINGS", JOB_OBJECT_UILIMIT_DISPLAYSETTINGS.0),
    ("EXITWINDOWS", JOB_OBJECT_UILIMIT_EXITWINDOWS.0),
];

/// The limits that close the Windows clipboard to the job's processes, so
/// that sysd's clipboard broker is the only way to it. T1: with them the
/// app's direct `OpenClipboard` read and write are refused; without them
/// both succeed, even in the background.
///
/// They are not applied while [`CLIPBOARD_LIMITS_ON`] is false: WebView2's
/// processes are in the job too, and like every UI limit measured (see
/// [`UI_LIMITS`]) they would also keep its renderer from starting.
pub const CLIPBOARD_LIMITS: u32 =
    JOB_OBJECT_UILIMIT_READCLIPBOARD.0 | JOB_OBJECT_UILIMIT_WRITECLIPBOARD.0;

/// Whether [`CLIPBOARD_LIMITS`] are part of a package's job. Off while
/// WebView2's processes share the app's job (see [`UI_LIMITS`]).
pub const CLIPBOARD_LIMITS_ON: bool = false;

/// The UI limits a package's job gets: [`UI_LIMITS`], and
/// [`CLIPBOARD_LIMITS`] while [`CLIPBOARD_LIMITS_ON`].
pub fn limits() -> u32 {
    let mut l = UI_LIMITS;
    if CLIPBOARD_LIMITS_ON {
        l |= CLIPBOARD_LIMITS;
    }
    l
}

/// A package's job.
#[derive(Debug)]
pub struct PackageJob(OwnedHandle);

impl PackageJob {
    /// A job with the limits of [`limits`].
    pub fn new() -> io::Result<Self> {
        Self::with_limits(limits())
    }

    /// A job with other UI limits (tests of a limit before it is turned
    /// on).
    pub fn with_limits(ui_limits: u32) -> io::Result<Self> {
        win::create_job(ui_limits, false).map(Self)
    }

    /// A job with other UI limits that lets a process created with
    /// `CREATE_BREAKAWAY_FROM_JOB` start outside it
    /// (`JOB_OBJECT_LIMIT_BREAKAWAY_OK`). Diagnostics only: it lets
    /// WebView2's processes leave the package's job and its limits.
    pub fn with_breakaway(ui_limits: u32) -> io::Result<Self> {
        win::create_job(ui_limits, true).map(Self)
    }

    /// Puts a process into the job. A process that is in another job
    /// already makes this job a child of that one.
    pub fn assign(&self, process: BorrowedHandle<'_>) -> io::Result<()> {
        win::assign_to_job(self.0.as_handle(), process)
    }

    /// The job's UI limits, as Windows reports them.
    pub fn ui_limits(&self) -> io::Result<u32> {
        win::job_ui_limits(self.0.as_handle())
    }

    /// The ids of the processes in the job; an error when there are more
    /// than [`MOST_LISTED`].
    pub fn pids(&self) -> io::Result<Vec<u32>> {
        win::job_pids(self.0.as_handle(), MOST_LISTED)
    }

    /// Whether `process` runs in the job.
    pub fn contains(&self, process: BorrowedHandle<'_>) -> io::Result<bool> {
        win::process_in_job(self.0.as_handle(), process)
    }

    pub fn handle(&self) -> BorrowedHandle<'_> {
        self.0.as_handle()
    }

    /// How many processes run in the job.
    pub fn active(&self) -> io::Result<u32> {
        win::job_active(self.0.as_handle())
    }

    /// Ends every process in the job and waits until none is left, however
    /// long that takes: what they held is given to others next.
    pub fn end_all(&self) -> io::Result<()> {
        let (start, mut told) = (Instant::now(), false);
        loop {
            win::terminate_job(self.0.as_handle())?;
            if self.active()? == 0 {
                return Ok(());
            }
            if !told && start.elapsed() > Duration::from_secs(10) {
                told = true;
                crate::warn!("package_job_stays", pids = format!("{:?}", self.pids()));
            }
            std::thread::sleep(ROUND);
        }
    }

    /// Ends the processes in the job except those whose file `keep` says
    /// yes to, and those they start meanwhile, and waits until none of them
    /// is left. When that takes longer than `limit`, one of them cannot be
    /// looked at, or there are more than can be listed, the whole job ends;
    /// an error when even that takes longer than `limit`.
    pub fn end_others(&self, keep: impl Fn(&Path) -> bool, limit: Duration) -> io::Result<()> {
        let start = Instant::now();
        while start.elapsed() < limit {
            match self.others_left(&keep) {
                Ok(0) => return Ok(()),
                Ok(_) => std::thread::sleep(ROUND),
                Err(_) => break,
            }
        }
        crate::warn!(
            "package_job_ended_whole",
            pids = format!("{:?}", self.pids())
        );
        self.end_whole(limit)
    }

    /// Ends what is left of the job's processes, WebView2's: they get
    /// `time` to end by themselves, and all the time in which one that runs
    /// `needs` them. Others that they start end at once.
    pub fn end_browser(
        &self,
        keep: impl Fn(&Path) -> bool,
        needs: impl Fn() -> bool,
        time: Duration,
    ) -> io::Result<()> {
        let mut since = Instant::now();
        while self.active()? > 0 {
            if needs() {
                since = Instant::now();
            } else if since.elapsed() > time {
                crate::warn!("browser_ended", pids = format!("{:?}", self.pids()));
                return self.end_whole(time);
            }
            if self.others_left(&keep).is_err() {
                return self.end_whole(time);
            }
            std::thread::sleep(BROWSER_ROUND);
        }
        Ok(())
    }

    /// One round of [`Self::end_others`]: how many of them there were.
    fn others_left(&self, keep: &impl Fn(&Path) -> bool) -> io::Result<usize> {
        let mut others = 0;
        for pid in self.pids()? {
            // One that cannot be opened ended meanwhile, or is seen again in
            // the next round.
            let Ok(p) = crate::sys::open_process(pid) else {
                others += 1;
                continue;
            };
            // Its id may be another process's by now.
            if !keep(&p.image) && self.contains(p.process()).unwrap_or(false) {
                others += 1;
                // Without a wait: there can be many.
                p.terminate(0);
            }
        }
        Ok(others)
    }

    /// Ends every process in the job at once, WebView2's too; an error when
    /// one is left after `limit`.
    pub fn end_whole(&self, limit: Duration) -> io::Result<()> {
        let start = Instant::now();
        loop {
            win::terminate_job(self.0.as_handle())?;
            if self.active()? == 0 {
                return Ok(());
            }
            if start.elapsed() > limit {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(ROUND);
        }
    }
}

/// The most processes of a job that are looked at one by one.
const MOST_LISTED: usize = 1024;
const ROUND: Duration = Duration::from_millis(5);
const BROWSER_ROUND: Duration = Duration::from_millis(250);

/// Whether `process` runs in `job` (or in a job nested in it).
pub fn process_in_job(job: BorrowedHandle<'_>, process: BorrowedHandle<'_>) -> io::Result<bool> {
    win::process_in_job(job, process)
}

/// Starts a process in a package's container as [`appcontainer::launch`]
/// does, in a new job of the package nested in `l.job` (the supervisor's
/// job). The process runs no code outside the package's job: it is created
/// suspended and resumed only after it was assigned, unless `l.suspended`
/// asks for a suspended process. A process that cannot be put into its job
/// is ended.
pub fn launch(l: &Launch<'_>) -> Result<(ContainedProcess, PackageJob), SandboxError> {
    launch_with(l, limits())
}

/// [`launch`] with other UI limits (tests of a limit before it is turned
/// on).
pub fn launch_with(
    l: &Launch<'_>,
    ui_limits: u32,
) -> Result<(ContainedProcess, PackageJob), SandboxError> {
    launch_in(
        l,
        PackageJob::with_limits(ui_limits).map_err(SandboxError::System)?,
    )
}

/// [`launch`] into a job made by the caller (diagnostics: a job of
/// [`PackageJob::with_breakaway`]).
pub fn launch_in(
    l: &Launch<'_>,
    job: PackageJob,
) -> Result<(ContainedProcess, PackageJob), SandboxError> {
    let p = appcontainer::launch(&Launch {
        suspended: true,
        ..*l
    })?;
    if let Err(e) = job.assign(p.process()) {
        p.kill();
        crate::error!(
            "package_job_failed",
            package = l.sandbox.package,
            pid = p.pid,
            error = e
        );
        return Err(SandboxError::System(e));
    }
    if !l.suspended
        && let Err(e) = p.resume()
    {
        p.kill();
        return Err(SandboxError::System(e));
    }
    Ok((p, job))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::JobObjects::JOB_OBJECT_UILIMIT_HANDLES;

    #[test]
    fn no_ui_limit_while_webview2_shares_the_job() {
        // The measurement of 2026-12-05: WebView2's renderer does not
        // start under any UI limit.
        assert_eq!(UI_LIMITS, 0);
        assert_eq!(limits(), 0);
    }

    #[test]
    fn the_handles_limit_is_never_set() {
        // Never: WebView2's renderer does not start under it (T1), with
        // or without the clipboard limits.
        assert_eq!(limits() & JOB_OBJECT_UILIMIT_HANDLES.0, 0);
        assert_eq!(CLIPBOARD_LIMITS & JOB_OBJECT_UILIMIT_HANDLES.0, 0);
        for (name, flag) in CANDIDATE_LIMITS {
            assert_eq!(flag & JOB_OBJECT_UILIMIT_HANDLES.0, 0, "{name}");
        }
        assert_eq!(CLIPBOARD_LIMITS, 0x02 | 0x04);
    }

    #[test]
    fn the_clipboard_limits_follow_their_switch() {
        let with = limits() & CLIPBOARD_LIMITS == CLIPBOARD_LIMITS;
        assert_eq!(with, CLIPBOARD_LIMITS_ON);
    }

    /// `cmd` with a `ping` below it, both in `job`.
    fn cmd_and_ping(job: &PackageJob) -> std::process::Child {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // It waits for a line, so that nothing starts before it is in the
        // job.
        let mut c = std::process::Command::new("cmd.exe")
            .args(["/c", "set /p x= & ping -n 120 127.0.0.1"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        job.assign(c.as_handle()).unwrap();
        use std::io::Write;
        c.stdin.take().unwrap().write_all(b"go\r\n").unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while pings(job).is_empty() {
            assert!(Instant::now() < end, "no ping");
            std::thread::sleep(Duration::from_millis(20));
        }
        c
    }

    fn pings(job: &PackageJob) -> Vec<std::path::PathBuf> {
        let mut v: Vec<_> = job
            .pids()
            .unwrap()
            .into_iter()
            .filter_map(|p| crate::sys::open_process(p).ok())
            .map(|p| p.image)
            .collect();
        v.retain(|i| i.to_string_lossy().to_lowercase().ends_with("ping.exe"));
        v
    }

    #[test]
    fn a_job_ends_with_all_its_processes() {
        let job = PackageJob::new().unwrap();
        job.end_all().unwrap();
        let mut cmd = cmd_and_ping(&job);
        job.end_all().unwrap();
        assert!(job.pids().unwrap().is_empty());
        cmd.wait().unwrap();
    }

    const LIMIT: Duration = Duration::from_secs(10);

    fn is_cmd(image: &Path) -> bool {
        image
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("cmd.exe"))
    }

    /// The other programs end, and what is kept goes on.
    #[test]
    fn others_end_and_the_kept_stay() {
        let job = PackageJob::new().unwrap();
        let mut cmd = cmd_and_ping(&job);
        // One it does not know the name of.
        job.end_others(
            |i| !i.ends_with("PING.EXE") && !i.ends_with("ping.exe"),
            LIMIT,
        )
        .unwrap();
        assert!(pings(&job).is_empty());
        cmd.wait().unwrap();

        let mut cmd = cmd_and_ping(&job);
        job.end_others(|_| true, LIMIT).unwrap();
        assert_eq!(pings(&job).len(), 1);
        // More than fit are no short list.
        let listed = win::job_pids(job.handle(), 1);
        assert!(listed.is_err(), "{listed:?}");
        job.end_others(|_| false, LIMIT).unwrap();
        assert_eq!(job.active().unwrap(), 0);
        cmd.wait().unwrap();
    }

    /// A job that cannot be listed ends whole.
    #[test]
    fn a_job_that_does_not_come_to_an_end_ends_whole() {
        let job = PackageJob::new().unwrap();
        let mut cmd = cmd_and_ping(&job);
        job.end_others(is_cmd, Duration::ZERO).unwrap();
        assert_eq!(job.active().unwrap(), 0);
        cmd.wait().unwrap();
    }

    #[test]
    fn a_browser_stays_while_it_is_needed_and_then_gets_its_time() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let job = PackageJob::new().unwrap();
        // Nothing left: no wait.
        job.end_browser(|_| true, || true, LIMIT).unwrap();
        let mut cmd = cmd_and_ping(&job);
        let needed = AtomicBool::new(true);
        let time = Duration::from_millis(500);
        std::thread::scope(|s| {
            let end = s.spawn(|| job.end_browser(|_| true, || needed.load(Ordering::SeqCst), time));
            std::thread::sleep(time * 3);
            assert!(!end.is_finished());
            assert_eq!(pings(&job).len(), 1, "ended while it was needed");
            let at = Instant::now();
            needed.store(false, Ordering::SeqCst);
            end.join().unwrap().unwrap();
            assert!(at.elapsed() >= time / 2, "{:?}", at.elapsed());
        });
        assert_eq!(job.active().unwrap(), 0);
        cmd.wait().unwrap();
    }

    #[test]
    fn a_new_job_has_exactly_the_limits() {
        let job = PackageJob::new().unwrap();
        assert_eq!(job.ui_limits().unwrap(), limits());
        assert!(job.pids().unwrap().is_empty());
        // A job can still carry limits (the measurement's rows).
        let other = PackageJob::with_limits(CLIPBOARD_LIMITS).unwrap();
        assert_eq!(other.ui_limits().unwrap(), CLIPBOARD_LIMITS);
    }
}
