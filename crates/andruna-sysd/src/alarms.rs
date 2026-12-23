//! Apps' alarms while Andruna is stopped (ADR 0234).
//!
//! The system server keeps the alarms and delivers them while it runs. It
//! says when the next ones that start Andruna are due
//! (`@andruna alarms <ms|-> <ms|->`, [`Next`]), and sysd keeps that in
//! `system\next-alarms.txt` ([`Alarms`]):
//!
//! - While sysd runs without a system server (the manager is open, or
//!   sysd was just started), it starts the system server when an alarm is
//!   due and stays until that has said what comes next.
//! - For the time sysd does not run, Windows gets one scheduled task
//!   ([`TaskTimer`]) that starts sysd at the next alarm. It is kept current
//!   while sysd runs too: the PC may be switched off, or sysd may end
//!   abruptly.
//!
//! An alarm that must be on time (exact, an alarm clock, allowed while
//! idle) starts Andruna at its time; the inexact ones start it at most once
//! in [`LATER_SPACING_MS`]. That task never wakes a sleeping PC; Windows runs
//! a task it missed as soon as it can. When the user asked for it in the
//! settings ([`wakes_the_pc`]), a second task wakes the PC for the alarm that
//! must be on time. A development or test root has no task.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{info, warn};

/// Inexact alarms wait at least this long after Andruna ran.
pub const LATER_SPACING_MS: u64 = 60 * 60 * 1000;

/// The task is changed at most this often; apps set alarms in bursts.
const TASK_INTERVAL: Duration = Duration::from_secs(5);

/// How long a system server that was started for an alarm may take to say
/// what comes next.
const REPORT_WAIT: Duration = Duration::from_secs(120);

/// After a system server that did not start or did not answer, the next
/// try for a due alarm.
const RETRY: Duration = Duration::from_secs(600);

/// The task of an alarm that is due as sysd ends: by then sysd is gone (a
/// second one ends at once), and Windows runs it.
const AFTER_END_MS: u64 = 60 * 1000;

/// The clock may be changed: it is looked at this often.
const LOOK: Duration = Duration::from_secs(60);

/// When the first alarms that start Andruna are due, in milliseconds of the
/// wall clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Next {
    /// One that must be on time.
    pub on_time: Option<u64>,
    /// One that may come later.
    pub later: Option<u64>,
}

impl Next {
    /// `<on time> <later>`, each milliseconds or `-`.
    pub fn parse(s: &str) -> Option<Self> {
        let mut w = s.split_whitespace();
        let mut time = || match w.next()? {
            "-" => Some(None),
            n => n.parse().ok().map(Some),
        };
        let next = Self {
            on_time: time()?,
            later: time()?,
        };
        w.next().is_none().then_some(next)
    }

    fn text(&self) -> String {
        let t = |v: Option<u64>| v.map_or("-".to_string(), |n| n.to_string());
        format!("{} {}\n", t(self.on_time), t(self.later))
    }

    fn due(&self, now: u64) -> bool {
        [self.on_time, self.later]
            .into_iter()
            .flatten()
            .any(|t| t <= now)
    }

    /// When Windows has to start sysd if sysd ends at `now`.
    pub fn start(&self, now: u64) -> Option<u64> {
        let later = self.later.map(|t| t.max(now + LATER_SPACING_MS));
        [self.on_time, later].into_iter().flatten().min()
    }

    /// When Windows has to start sysd again after this one, which ends at
    /// `now`: not for a time that has passed or passes meanwhile, and only
    /// after a while when the system server just failed to start for it
    /// (`failed`), or this would start it over and over.
    fn after_end(&self, now: u64, failed: bool) -> Option<u64> {
        let on_time = self.on_time.map(|t| match failed && t <= now {
            true => now + LATER_SPACING_MS,
            false => t.max(now + AFTER_END_MS),
        });
        let rest = Next {
            on_time: None,
            later: self.later,
        };
        [on_time, rest.start(now)].into_iter().flatten().min()
    }

    /// Whether a task for `task` still does what [`Next::start`] asks: an
    /// inexact alarm's time moves on while sysd runs, and the task need not
    /// follow every time.
    fn served_by(&self, task: Option<u64>, now: u64) -> bool {
        let want = self.start(now);
        match (task, want) {
            (None, None) => true,
            (Some(t), Some(w)) => t == w || (t > now && t < w && self.on_time != Some(w)),
            _ => false,
        }
    }
}

/// What starts sysd at a time while it does not run: Windows' task
/// scheduler, or nothing for a development root.
pub trait Timer: Send + Sync {
    /// Starts sysd at `at` (milliseconds of the wall clock) in place of the
    /// time given before; `None`: not at all. Called on one thread.
    fn set(&self, at: Option<u64>) -> io::Result<()>;

    /// The same with a sleeping PC, which wakes up: a second time, beside
    /// the one of [`Timer::set`].
    fn set_wake(&self, at: Option<u64>) -> io::Result<()>;
}

/// No timer: a development or test root.
pub struct NoTimer;

impl Timer for NoTimer {
    fn set(&self, _: Option<u64>) -> io::Result<()> {
        Ok(())
    }

    fn set_wake(&self, _: Option<u64>) -> io::Result<()> {
        Ok(())
    }
}

/// What a due alarm needs of sysd.
pub trait Host: Send + Sync {
    fn system_server_runs(&self) -> bool;
    /// Starts the system server and waits until it runs.
    fn start_system_server(&self) -> Result<(), String>;
    /// Keeps sysd from its idle stop (true), until called with false.
    fn hold(&self, on: bool);
}

#[derive(Default)]
struct State {
    next: Next,
    /// How often the system server has said what is next.
    reports: u64,
    stopping: bool,
}

/// See the module documentation.
pub struct Alarms {
    path: PathBuf,
    state: Mutex<State>,
    changed: Condvar,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// The user's choice, which the manager writes: UTF-8 `key=value` lines,
/// `wake=yes` or off.
const SETTINGS_FILE: &str = "alarm-settings.txt";

/// Whether alarms wake the PC, per the settings file at `path`; None
/// without one: the user never chose.
fn wakes_the_pc(path: &Path) -> Option<bool> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(_) => return Some(false),
    };
    let mut on = false;
    for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
        if k.trim() == "wake" {
            on = v.trim() == "yes";
        }
    }
    Some(on)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Alarms {
    /// The alarms of the data root `root`, with what the last system server
    /// said.
    pub fn load(root: &Path) -> Self {
        let path = root.join("system").join("next-alarms.txt");
        let next = crate::file_writer::writer()
            .load(&path)
            .ok()
            .and_then(|s| Next::parse(&s))
            .unwrap_or_default();
        Self {
            path,
            state: Mutex::new(State {
                next,
                ..State::default()
            }),
            changed: Condvar::new(),
            thread: Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The system server said what is next.
    pub fn report(&self, next: Next) {
        let mut s = self.lock();
        s.reports += 1;
        if s.next != next {
            s.next = next;
            crate::file_writer::writer().keep(&self.path, next.text());
        }
        self.changed.notify_all();
    }

    /// Starts watching: due alarms start the system server through `host`,
    /// and `timer` gets the next time.
    pub fn watch(self: &Arc<Self>, host: Box<dyn Host>, timer: Box<dyn Timer>) -> io::Result<()> {
        let me = self.clone();
        let t = std::thread::Builder::new()
            .name("alarms".into())
            .spawn(move || me.run(&*host, &*timer))?;
        *self.thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
        Ok(())
    }

    /// sysd ends: the timer gets the next alarm as of now. Called once the
    /// system server has ended.
    pub fn finish(&self) {
        self.lock().stopping = true;
        self.changed.notify_all();
        let t = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(t) = t {
            let _ = t.join();
        }
    }

    fn run(&self, host: &dyn Host, timer: &dyn Timer) {
        // What the timer has; unknown until it is set, unless there never
        // was an alarm.
        let mut task: Option<Option<u64>> = (self.lock().next == Next::default()).then_some(None);
        // The next change waits until then.
        let mut task_pause: Option<Instant> = None;
        // What the timer has to wake the PC for; unknown as above, unless
        // the user never chose that.
        let settings = self.path.with_file_name(SETTINGS_FILE);
        let mut wake: Option<Option<u64>> = wakes_the_pc(&settings).is_none().then_some(None);
        let mut failed: Option<Instant> = None;
        loop {
            let (next, reports, stopping) = {
                let s = self.lock();
                (s.next, s.reports, s.stopping)
            };
            let now = now_ms();
            let try_again = failed.is_none_or(|t| t.elapsed() >= RETRY);
            if !stopping && next.due(now) && try_again && !host.system_server_runs() {
                let ok = self.start_for_alarm(host, reports);
                // Not started because sysd ends says nothing about the next.
                failed = (!ok && !self.lock().stopping).then(Instant::now);
                continue;
            }
            // The last word of a run is always as of its end.
            let served = !stopping && task.is_some_and(|t| next.served_by(t, now));
            let recent = task_pause.is_some_and(|t| Instant::now() < t);
            let at = match stopping {
                true => next.after_end(now, failed.is_some()),
                false => next.start(now),
            };
            // An alarm that passed while sysd runs has been delivered.
            let wake_at = next
                .on_time
                .filter(|_| wakes_the_pc(&settings) == Some(true))
                .and_then(|t| match stopping {
                    true => Some(t.max(at.unwrap_or(t)).max(now + AFTER_END_MS)),
                    false => (t > now).then_some(t),
                });
            let wake_served = wake == Some(wake_at);
            if !wake_served && (stopping || !recent) {
                match timer.set_wake(wake_at) {
                    Ok(()) => {
                        info!("alarm_wake_task", at_ms = format!("{wake_at:?}"));
                        wake = Some(wake_at);
                        task_pause = Some(Instant::now() + TASK_INTERVAL);
                    }
                    Err(e) => {
                        warn!("alarm_wake_task_failed", error = e);
                        task_pause = Some(Instant::now() + RETRY);
                    }
                }
            }
            if stopping && task == Some(at) {
                return;
            }
            if !served && (stopping || !recent) {
                let pause = match timer.set(at) {
                    Ok(()) => {
                        info!("alarm_task", at_ms = format!("{at:?}"), now_ms = now);
                        task = Some(at);
                        TASK_INTERVAL
                    }
                    Err(e) => {
                        warn!("alarm_task_failed", error = e);
                        RETRY
                    }
                };
                task_pause = Some(Instant::now() + pause);
            }
            if stopping {
                return;
            }
            let mut wait = LOOK;
            if !(served && wake_served) && recent {
                wait = TASK_INTERVAL;
            }
            for t in [next.on_time, next.later].into_iter().flatten() {
                if t > now {
                    wait = wait.min(Duration::from_millis(t - now));
                }
            }
            let s = self.lock();
            if s.reports == reports && !s.stopping {
                drop(self.changed.wait_timeout(s, wait));
            }
        }
    }

    /// Starts the system server for a due alarm and waits until it has
    /// delivered what is due; whether it did.
    fn start_for_alarm(&self, host: &dyn Host, reports: u64) -> bool {
        host.hold(true);
        let started = host.start_system_server();
        let ok = match &started {
            Ok(()) => {
                info!("system_server_for_alarm");
                let s = self.lock();
                let (s, _) = self
                    .changed
                    .wait_timeout_while(s, REPORT_WAIT, |s| s.reports == reports && !s.stopping)
                    .unwrap_or_else(|e| e.into_inner());
                s.reports != reports
            }
            Err(e) => {
                warn!("alarm_start_failed", error = e);
                false
            }
        };
        host.hold(false);
        ok
    }
}

/// `YYYY-MM-DDThh:mm:ssZ` of `ms` since 1970, rounded up to a second.
fn utc(ms: u64) -> String {
    let secs = ms.div_ceil(1000);
    let (days, s) = (secs / 86_400, secs % 86_400);
    // Days to a date of the Gregorian calendar, in years that start in
    // March, so the leap day is a year's last.
    let z = days + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

fn xml_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Windows' task that starts sysd for the next alarm: one per user, with
/// the user's own rights, while the user is signed in.
pub struct TaskTimer {
    exe: PathBuf,
    /// The user's SID.
    user: String,
}

impl TaskTimer {
    pub fn new(exe: PathBuf, user: String) -> Self {
        Self { exe, user }
    }

    fn name(user: &str) -> String {
        format!("Andruna alarms {user}")
    }

    /// The task that wakes the PC.
    fn wake_name(user: &str) -> String {
        format!("Andruna wake {user}")
    }

    fn register(&self, name: &str, at: Option<u64>, wake: bool) -> io::Result<()> {
        match at {
            // Not in the past: Windows would not run it.
            Some(at) => tasks::register(name, &self.xml(at.max(now_ms() + 3000), wake)),
            None => tasks::delete(name).map(|_| ()),
        }
    }

    /// The task's definition. No time limit (72 hours by default, after
    /// which Windows would end sysd and every app), a normal priority (a
    /// task's default is below that, also for the apps sysd starts), and
    /// not only on mains power.
    fn xml(&self, at: u64, wake: bool) -> String {
        let exe = self.exe.display().to_string();
        let dir = self
            .exe
            .parent()
            .map(|d| d.display().to_string())
            .unwrap_or_default();
        format!(
            r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<RegistrationInfo><Author>Andruna</Author><Description>Starts Andruna for the next alarm or reminder of an Android app.</Description></RegistrationInfo>
<Triggers><TimeTrigger><StartBoundary>{at}</StartBoundary><Enabled>true</Enabled></TimeTrigger></Triggers>
<Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><StartWhenAvailable>true</StartWhenAvailable><WakeToRun>{wake}</WakeToRun><ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>5</Priority></Settings>
<Actions Context="Author"><Exec><Command>{exe}</Command><WorkingDirectory>{dir}</WorkingDirectory></Exec></Actions>
</Task>"#,
            at = utc(at),
            user = xml_text(&self.user),
            exe = xml_text(&exe),
            dir = xml_text(&dir),
        )
    }
}

impl Timer for TaskTimer {
    fn set(&self, at: Option<u64>) -> io::Result<()> {
        self.register(&Self::name(&self.user), at, false)
    }

    fn set_wake(&self, at: Option<u64>) -> io::Result<()> {
        self.register(&Self::wake_name(&self.user), at, true)
    }
}

/// Deletes the current user's alarm tasks that start a sysd in `dir` (the
/// uninstaller's step); whether there was one.
pub fn remove_task(dir: &Path, user: &str) -> io::Result<bool> {
    let alarms = remove_named(dir, &TaskTimer::name(user));
    let wake = remove_named(dir, &TaskTimer::wake_name(user));
    Ok(alarms? | wake?)
}

fn remove_named(dir: &Path, name: &str) -> io::Result<bool> {
    let command = format!(
        "<Command>{}\\",
        xml_text(dir.to_string_lossy().trim_end_matches('\\'))
    );
    match tasks::definition(name)? {
        Some(xml) if xml.to_lowercase().contains(&command.to_lowercase()) => tasks::delete(name),
        _ => Ok(false),
    }
}

/// Windows' task scheduler.
mod tasks {
    use std::io;

    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, RPC_E_CHANGED_MODE};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::System::TaskScheduler::{
        ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN,
        TaskScheduler,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::{BSTR, HRESULT};

    /// COM on this thread for the length of a call.
    struct Com(bool);

    impl Com {
        fn new() -> io::Result<Self> {
            // SAFETY: balanced by CoUninitialize in `drop` when it succeeded.
            let r = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if r == RPC_E_CHANGED_MODE {
                // Initialized as another kind already, which does as well.
                return Ok(Self(false));
            }
            r.ok()?;
            Ok(Self(true))
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: `new` initialized COM on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Runs `f` with the root folder, where a user may keep tasks of theirs.
    fn with_folder<T>(f: impl FnOnce(&ITaskFolder) -> windows::core::Result<T>) -> io::Result<T> {
        let _com = Com::new()?;
        let none = VARIANT::default();
        // SAFETY: COM is initialized on this thread for as long as the
        // objects live (they are dropped before `_com`); the empty variants
        // mean this PC and the current user.
        let r = unsafe {
            CoCreateInstance::<_, ITaskService>(&TaskScheduler, None, CLSCTX_INPROC_SERVER)
                .and_then(|s| {
                    s.Connect(&none, &none, &none, &none)?;
                    s.GetFolder(&BSTR::from("\\"))
                })
                .and_then(|folder| f(&folder))
        };
        Ok(r?)
    }

    fn not_found(e: &windows::core::Error) -> bool {
        e.code() == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0)
    }

    pub fn register(name: &str, xml: &str) -> io::Result<()> {
        let none = VARIANT::default();
        with_folder(|f| {
            // SAFETY: valid strings and variants for the length of the call.
            unsafe {
                f.RegisterTask(
                    &BSTR::from(name),
                    &BSTR::from(xml),
                    TASK_CREATE_OR_UPDATE.0,
                    &none,
                    &none,
                    TASK_LOGON_INTERACTIVE_TOKEN,
                    &none,
                )
            }
            .map(|_| ())
        })
    }

    /// Whether there was such a task.
    pub fn delete(name: &str) -> io::Result<bool> {
        with_folder(|f| {
            // SAFETY: a valid string for the length of the call.
            match unsafe { f.DeleteTask(&BSTR::from(name), 0) } {
                Ok(()) => Ok(true),
                Err(e) if not_found(&e) => Ok(false),
                Err(e) => Err(e),
            }
        })
    }

    /// The task's definition; None without such a task.
    pub fn definition(name: &str) -> io::Result<Option<String>> {
        with_folder(|f| {
            // SAFETY: a valid string for the length of the call; the task is
            // used while it lives.
            match unsafe { f.GetTask(&BSTR::from(name)).and_then(|t| t.Xml()) } {
                Ok(x) => Ok(Some(x.to_string())),
                Err(e) if not_found(&e) => Ok(None),
                Err(e) => Err(e),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    const HOUR: u64 = 3_600_000;

    #[test]
    fn the_line_is_two_times() {
        let n = |a, b| {
            Some(Next {
                on_time: a,
                later: b,
            })
        };
        assert_eq!(Next::parse("- -"), n(None, None));
        assert_eq!(Next::parse("12 -"), n(Some(12), None));
        assert_eq!(Next::parse("- 7\n"), n(None, Some(7)));
        for bad in ["", "-", "1 2 3", "x -", "-1 -"] {
            assert_eq!(Next::parse(bad), None, "{bad:?}");
        }
        let both = n(Some(1), Some(2)).unwrap();
        assert_eq!(Next::parse(&both.text()), Some(both));
    }

    #[test]
    fn exact_alarms_start_on_time_and_others_once_an_hour() {
        let now = 1_000 * HOUR;
        let next = |on_time, later| Next { on_time, later };
        assert_eq!(next(None, None).start(now), None);
        assert_eq!(next(Some(now + 5), None).start(now), Some(now + 5));
        // Due long ago, or in a minute: an hour after Andruna ran.
        assert_eq!(next(None, Some(3)).start(now), Some(now + HOUR));
        assert_eq!(next(None, Some(now + 60_000)).start(now), Some(now + HOUR));
        assert_eq!(
            next(None, Some(now + 9 * HOUR)).start(now),
            Some(now + 9 * HOUR)
        );
        assert_eq!(
            next(Some(now + 2 * HOUR), Some(now + 5)).start(now),
            Some(now + HOUR)
        );
        assert!(next(Some(now), None).due(now) && !next(Some(now + 1), None).due(now));

        // As sysd ends: a time that has passed gets a new one, late enough
        // for sysd to be gone, and much later after a failure.
        let end = |n: Next, failed| n.after_end(now, failed);
        assert_eq!(end(next(None, None), true), None);
        assert_eq!(end(next(Some(now + HOUR), None), true), Some(now + HOUR));
        assert_eq!(end(next(Some(now), None), false), Some(now + 60_000));
        assert_eq!(end(next(Some(now + 5), None), false), Some(now + 60_000));
        assert_eq!(end(next(Some(3), None), true), Some(now + HOUR));
        assert_eq!(end(next(Some(3), Some(3)), false), Some(now + 60_000));

        // The task follows an exact alarm; for an inexact one it stays until
        // it has run.
        assert!(next(None, None).served_by(None, now));
        assert!(!next(None, None).served_by(Some(now + 1), now));
        assert!(!next(Some(now + 5), None).served_by(None, now));
        assert!(!next(Some(now + 5), None).served_by(Some(now + 4), now));
        assert!(next(None, Some(now)).served_by(Some(now + 1), now));
        assert!(!next(None, Some(now)).served_by(Some(now), now));
        assert!(!next(None, Some(now)).served_by(Some(now + 2 * HOUR), now));
    }

    #[test]
    fn times_are_utc_dates() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_782_399_000), "2000-02-28T23:59:59Z");
        assert_eq!(utc(951_782_399_001), "2000-02-29T00:00:00Z");
        assert_eq!(utc(1_709_251_200_000), "2024-03-01T00:00:00Z");
        assert_eq!(utc(1_798_761_599_000), "2026-12-31T23:59:59Z");
    }

    #[test]
    fn the_task_names_sysd_and_the_user() {
        let t = TaskTimer::new(r"C:\A & B\andruna-sysd.exe".into(), "S-1-5-21-7".into());
        let x = t.xml(0, false);
        assert!(x.contains("<WakeToRun>false<"), "{x}");
        assert_eq!(
            x.replace("<WakeToRun>false<", "<WakeToRun>true<"),
            t.xml(0, true)
        );
        assert!(
            x.contains(r"<Command>C:\A &amp; B\andruna-sysd.exe</Command>"),
            "{x}"
        );
        assert!(x.contains("<StartBoundary>1970-01-01T00:00:00Z<"), "{x}");
        assert!(x.contains("<UserId>S-1-5-21-7</UserId>"), "{x}");
        assert!(x.contains("<ExecutionTimeLimit>PT0S<"), "{x}");
    }

    /// Windows takes the definition: a task a year from now, under a name of
    /// this test, which is found, replaced and deleted.
    #[test]
    fn windows_takes_the_task() {
        let user = andruna_ipc::Endpoint::for_current_user("alarm-test")
            .unwrap()
            .user()
            .to_string_sid();
        let dir = Path::new(r"C:\Andruna test");
        let t = TaskTimer::new(dir.join("andruna-sysd.exe"), user);
        let name = format!("Andruna test {}", std::process::id());
        let at = now_ms() + 365 * 24 * HOUR;
        assert_eq!(tasks::definition(&name).unwrap(), None);
        tasks::register(&name, &t.xml(at, false)).unwrap();
        let second = tasks::register(&name, &t.xml(at + 60_000, true));
        let found = tasks::definition(&name);
        // Before any assertion: the task must not stay.
        let deleted = tasks::delete(&name);
        second.unwrap();
        let xml = found.unwrap().expect("the task");
        assert!(xml.contains(r"C:\Andruna test\andruna-sysd.exe"), "{xml}");
        // Windows writes the same moment in the PC's time zone.
        let second = at + 60_000;
        let written = (-56i64..=56).any(|quarter| {
            let shift = quarter * 15;
            let local = utc(second.saturating_add_signed(shift * 60_000));
            let zone = format!(
                "{}{:02}:{:02}",
                if shift < 0 { '-' } else { '+' },
                shift.abs() / 60,
                shift.abs() % 60
            );
            xml.contains(&local.replace('Z', &zone))
        }) || xml.contains(&utc(second));
        assert!(written, "{xml}");
        assert!(xml.contains("<WakeToRun>true</WakeToRun>"), "{xml}");
        assert!(deleted.unwrap());
        assert!(!tasks::delete(&name).unwrap());
    }

    #[derive(Default)]
    struct Fake {
        runs: AtomicBool,
        starts: AtomicU32,
        /// The system server does not start.
        broken: AtomicBool,
        held: AtomicBool,
        times: Mutex<Vec<Option<u64>>>,
        wakes: Mutex<Vec<Option<u64>>>,
        alarms: std::sync::OnceLock<std::sync::Weak<Alarms>>,
    }

    impl Host for Arc<Fake> {
        fn system_server_runs(&self) -> bool {
            self.runs.load(Ordering::SeqCst)
        }
        fn start_system_server(&self) -> Result<(), String> {
            assert!(self.held.load(Ordering::SeqCst), "sysd is held");
            self.starts.fetch_add(1, Ordering::SeqCst);
            if self.broken.load(Ordering::SeqCst) {
                return Err("broken".into());
            }
            self.runs.store(true, Ordering::SeqCst);
            // It delivers the alarm and has none left.
            if let Some(a) = self.alarms.get().and_then(|a| a.upgrade()) {
                a.report(Next::default());
            }
            Ok(())
        }
        fn hold(&self, on: bool) {
            self.held.store(on, Ordering::SeqCst);
        }
    }

    impl Timer for Arc<Fake> {
        fn set(&self, at: Option<u64>) -> io::Result<()> {
            self.times.lock().unwrap().push(at);
            Ok(())
        }
        fn set_wake(&self, at: Option<u64>) -> io::Result<()> {
            self.wakes.lock().unwrap().push(at);
            Ok(())
        }
    }

    fn root(name: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("alarms-{name}-{}", std::process::id()));
        std::fs::create_dir_all(d.join("system")).unwrap();
        d
    }

    fn run(root: &Path, next: Option<Next>) -> (Arc<Fake>, Arc<Alarms>) {
        let alarms = Arc::new(Alarms::load(root));
        let fake = Arc::new(Fake::default());
        fake.alarms.set(Arc::downgrade(&alarms)).unwrap();
        if let Some(n) = next {
            alarms.report(n);
        }
        alarms
            .watch(Box::new(fake.clone()), Box::new(fake.clone()))
            .unwrap();
        (fake, alarms)
    }

    #[test]
    fn a_due_alarm_starts_the_system_server_once() {
        let dir = root("due");
        let (f, a) = run(
            &dir,
            Some(Next {
                on_time: Some(now_ms() + 300),
                later: None,
            }),
        );
        let t = Instant::now();
        while f.starts.load(Ordering::SeqCst) == 0 && t.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        a.finish();
        assert_eq!(f.starts.load(Ordering::SeqCst), 1);
        assert!(!f.held.load(Ordering::SeqCst));
        // Nothing is left to start sysd for.
        assert_eq!(f.times.lock().unwrap().last(), Some(&None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A system server that does not start is not started over and over, and
    /// the alarm still gets a task when sysd ends.
    #[test]
    fn a_failed_start_waits_and_keeps_the_alarm() {
        let dir = root("failed");
        let alarms = Arc::new(Alarms::load(&dir));
        let fake = Arc::new(Fake::default());
        fake.broken.store(true, Ordering::SeqCst);
        alarms.report(Next {
            on_time: Some(now_ms() - 5),
            later: None,
        });
        alarms
            .watch(Box::new(fake.clone()), Box::new(fake.clone()))
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let before = now_ms();
        alarms.finish();
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
        let last = fake.times.lock().unwrap().last().copied().flatten();
        assert!(last.is_some_and(|t| t >= before + HOUR), "{last:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only the alarm that must be on time wakes the PC, only while the
    /// user wants that, and beside the task for an earlier inexact one.
    #[test]
    fn an_exact_alarm_wakes_the_pc_when_the_user_wants_that() {
        let dir = root("wake");
        let file = dir.join("system").join(SETTINGS_FILE);
        let at = now_ms() + 5 * HOUR;
        let next = Next {
            on_time: Some(at),
            later: Some(now_ms() + 2 * HOUR),
        };
        let wakes = |next| {
            let (f, a) = run(&dir, Some(next));
            a.finish();
            assert_ne!(f.times.lock().unwrap().last(), Some(&Some(at)));
            std::mem::take(&mut *f.wakes.lock().unwrap())
        };
        // Never chosen: Windows is not asked for anything.
        assert_eq!(wakes(next), []);
        for (text, want) in [
            ("wake=no\n", None),
            ("other=1\r\n wake = yes \r\n", Some(at)),
            ("wake=yes\nwake=maybe\n", None),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(wakes(next), [want], "{text:?}");
        }
        std::fs::write(&file, "wake=yes\n").unwrap();
        // An inexact one alone does not.
        let later = Next {
            on_time: None,
            ..next
        };
        assert_eq!(wakes(later), [None]);
        // One that is due as sysd ends comes a minute later.
        let before = now_ms();
        let (f, a) = run(&dir, None);
        f.runs.store(true, Ordering::SeqCst);
        a.report(Next {
            on_time: Some(before + 1000),
            later: None,
        });
        std::thread::sleep(Duration::from_millis(100));
        a.finish();
        let last = f.wakes.lock().unwrap().last().copied().flatten();
        assert!(last.is_some_and(|t| t >= before + 60_000), "{last:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_next_alarm_outlives_sysd() {
        let dir = root("kept");
        // Without an alarm ever, Windows is not asked for anything.
        let (f, a) = run(&dir, None);
        a.finish();
        assert!(f.times.lock().unwrap().is_empty());

        let at = now_ms() + 5 * HOUR;
        let next = Next {
            on_time: Some(at),
            later: Some(at + HOUR),
        };
        let (f, a) = run(&dir, Some(next));
        a.finish();
        assert_eq!(f.times.lock().unwrap().last(), Some(&Some(at)));
        assert!(
            crate::file_writer::writer()
                .flush(Duration::from_secs(10))
                .iter()
                .all(|p| !p.starts_with(&dir))
        );
        // The next sysd knows it before a system server runs, and does not
        // start one for it.
        let (f, a) = run(&dir, None);
        assert_eq!(a.lock().next, next);
        a.finish();
        assert_eq!(f.starts.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
