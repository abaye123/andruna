//! Which app process is which (ADR 0262).
//!
//! An app process is known by its [`ProcessKey`]: the package and the
//! resolved name of the process in its manifest. One run of it is known by
//! its process id and its start sequence, so that what is said late of a
//! process that ended never reaches the one that took its place.
//!
//! [`Processes`] holds the running ones and how the last ones ended. Whoever
//! asks says which process is meant: the main one ([`Processes::main_host`]),
//! every process of a package ([`Processes::hosts_of`]) or one by its id
//! ([`Processes::host_by_pid`]).
//!
//! A start takes a while, and a stop of the package reaches it too: the
//! starter says [`Processes::begin`] before it looks at anything, and
//! [`Processes::stop`] counts from then on. What was begun before the stop
//! either does not get as far as a process or is told by
//! [`Processes::add`] that it must go again.
//!
//! What the system server asks for can be on its way for a while. So the
//! stops of all packages are numbered, it is told each one's number before a
//! process ends ([`Processes::tell_stops`]), and it says with a request
//! which number was the last it knew of when the work came up: a request
//! from before the last stop of its package is refused, however late it
//! comes.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use crate::apps::{ExitReport, HostProcess};
use crate::exits::StopCause;

/// How many ends of each process are remembered.
const ENDS_KEPT: usize = 4;

/// The identity of an app process, over all its runs.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProcessKey {
    pub package: String,
    /// The resolved name of the process: `ApplicationInfo.processName` for
    /// the main one, `package:name` for a private one.
    /// That of an isolated service names the service and its instance too.
    pub process: String,
}

impl ProcessKey {
    /// The process `process` of `package`.
    pub fn new(package: &str, process: &str) -> Self {
        Self {
            package: package.to_string(),
            process: process.to_string(),
        }
    }
}

impl fmt::Display for ProcessKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.process == self.package {
            f.write_str(&self.package)
        } else {
            write!(f, "{}/{}", self.package, self.process)
        }
    }
}

/// One run of an app process, as the lines of the control channel name it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Run {
    pub key: ProcessKey,
    /// 0 for a task window whose process is not there yet.
    pub pid: u32,
}

impl Run {
    pub fn new(package: &str, process: &str, pid: u32) -> Self {
        Self {
            key: ProcessKey::new(package, process),
            pid,
        }
    }

    pub fn package(&self) -> &str {
        &self.key.package
    }

    /// `<package> <process> <pid>`, its words in a line.
    pub fn words(&self) -> String {
        format!("{} {} {}", self.key.package, self.key.process, self.pid)
    }
}

/// What [`Processes`] needs to know of a process.
pub trait Hosted {
    fn key(&self) -> &ProcessKey;
    /// Whether it is the package's main process.
    fn is_main(&self) -> bool;
    fn pid(&self) -> u32;
    fn start_seq(&self) -> u64;
    fn started(&self) -> Instant;
}

impl Hosted for HostProcess {
    fn key(&self) -> &ProcessKey {
        &self.key
    }
    fn is_main(&self) -> bool {
        self.main
    }
    fn pid(&self) -> u32 {
        self.pid
    }
    fn start_seq(&self) -> u64 {
        HostProcess::start_seq(self)
    }
    fn started(&self) -> Instant {
        HostProcess::started(self)
    }
}

struct Entry<H> {
    host: Arc<H>,
    /// It has no task window: the system server had it started for a
    /// broadcast, a service or a job, or its last activity is gone.
    background: bool,
    /// The user closed its window and its activities are not destroyed yet.
    closing: bool,
}

/// What is left when a process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Left {
    /// When the newer run of the same process was started, if there is one.
    pub successor: Option<Instant>,
    /// Whether another process of the package runs.
    pub siblings: bool,
}

impl Left {
    /// Whether no process of the package is left.
    pub fn none(self) -> bool {
        self.successor.is_none() && !self.siblings
    }
}

/// When a start was asked for: the number of the last stop, of any package,
/// before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked(pub u64);

/// Hears the number and the cause of a stop of a package.
pub type StopListener = Box<dyn Fn(&str, u64, StopCause) + Send + Sync>;

/// What became of a process that was started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Added {
    Runs,
    /// It ended before it was added, and is not among the running ones.
    Gone,
    /// Its package was stopped during the start: it runs, and has to be
    /// ended for this cause.
    Stopped(StopCause),
}

/// The last stop of a package.
#[derive(Clone, Copy, Debug)]
struct Stop {
    number: u64,
    cause: StopCause,
}

/// The app processes that run and the ends of the last ones.
pub struct Processes<H = HostProcess> {
    running: HashMap<ProcessKey, Entry<H>>,
    /// The newest last.
    ended: HashMap<ProcessKey, Vec<ExitReport>>,
    /// Being started: its lines can come before [`Processes::add`].
    starting: HashSet<ProcessKey>,
    /// The starts that are under way, from before anything was looked at,
    /// with the last stop at that time.
    begun: HashMap<ProcessKey, u64>,
    /// Those of them that show a window.
    begun_with_window: HashSet<ProcessKey>,
    /// When a run of a package that had a window ended last.
    seen: HashMap<String, Instant>,
    /// How many stops there were, of all packages.
    stop_count: u64,
    stops: HashMap<String, Stop>,
    on_stop: Option<StopListener>,
}

impl<H> Default for Processes<H> {
    fn default() -> Self {
        Self {
            running: HashMap::new(),
            ended: HashMap::new(),
            starting: HashSet::new(),
            begun: HashMap::new(),
            begun_with_window: HashSet::new(),
            seen: HashMap::new(),
            stop_count: 0,
            stops: HashMap::new(),
            on_stop: None,
        }
    }
}

impl<H: Hosted> Processes<H> {
    /// A start is asked for now.
    pub fn asked(&self) -> Asked {
        Asked(self.stop_count)
    }

    /// `listener` hears of every stop from here on, in their order and
    /// before a process ends for it; the answer is the last one before.
    pub fn tell_stops(&mut self, listener: StopListener) -> u64 {
        self.on_stop = Some(listener);
        self.stop_count
    }

    /// A start of `key` begins; [`Self::begun_ended`] follows. `asked` is
    /// when the system server asked for it: false, and nothing begins, when
    /// the package was stopped since. `None` for a start by the user, which
    /// comes after the stops before it.
    pub fn begin(&mut self, key: &ProcessKey, asked: Option<Asked>) -> bool {
        if let (Some(Asked(at)), Some(s)) = (asked, self.stops.get(&key.package))
            && s.number > at
        {
            return false;
        }
        self.begun.insert(key.clone(), self.stop_count);
        true
    }

    /// When the start of `key` that goes on began.
    pub fn begun_at(&self, key: &ProcessKey) -> Asked {
        Asked(self.begun.get(key).copied().unwrap_or(self.stop_count))
    }

    /// The start of `key` came to its end, well or not.
    pub fn begun_ended(&mut self, key: &ProcessKey) {
        self.begun.remove(key);
        self.begun_with_window.remove(key);
    }

    /// The start of `key` that began shows a window.
    pub fn begun_with_window(&mut self, key: &ProcessKey) {
        self.begun_with_window.insert(key.clone());
    }

    /// A run of `package` that had a window ended `at`.
    pub fn seen(&mut self, package: &str, at: Instant) {
        self.seen
            .entry(package.to_string())
            .and_modify(|t| *t = at.max(*t))
            .or_insert(at);
    }

    /// Whether `package` showed itself again since the end `at` of a run of
    /// it: it is being started with a window, or a later run with one ended,
    /// about which the user is told if need be. A window it has now is the
    /// window manager's to know.
    pub fn is_back(&self, package: &str, at: Instant) -> bool {
        self.begun_with_window.iter().any(|k| k.package == package)
            || self.seen.get(package).is_some_and(|t| *t > at)
    }

    /// Why the start of `key` that goes on must not come to a process: its
    /// package was stopped since it began.
    pub fn stopped_start(&self, key: &ProcessKey) -> Option<StopCause> {
        let at = *self.begun.get(key)?;
        let stops = self.stops.get(&key.package)?;
        (stops.number > at).then_some(stops.cause)
    }

    /// `package` is stopped: the starts that go on come to nothing.
    pub fn stop(&mut self, package: &str, cause: StopCause) {
        self.stop_count += 1;
        let number = self.stop_count;
        self.stops
            .insert(package.to_string(), Stop { number, cause });
        if let Some(told) = &self.on_stop {
            told(package, number, cause);
        }
    }

    /// Whether a start that began before the last stop of `package` goes on
    /// still.
    pub fn has_stopped_start(&self, package: &str) -> bool {
        self.begun
            .keys()
            .any(|k| k.package == package && self.stopped_start(k).is_some())
    }

    /// A run of `key` begins to start: [`Self::add`] or
    /// [`Self::start_failed`] follows.
    pub fn starts(&mut self, key: &ProcessKey) {
        self.starting.insert(key.clone());
    }

    pub fn start_failed(&mut self, key: &ProcessKey) {
        self.starting.remove(key);
    }

    /// `host` is started.
    pub fn add(&mut self, host: Arc<H>, background: bool) -> Added {
        self.starting.remove(host.key());
        let gone = self
            .ended
            .get(host.key())
            .into_iter()
            .flatten()
            .any(|r| is_end_of(r, &*host));
        if gone {
            return Added::Gone;
        }
        let entry = Entry {
            background,
            closing: false,
            host: host.clone(),
        };
        self.running.insert(host.key().clone(), entry);
        match self.stopped_start(host.key()) {
            Some(cause) => Added::Stopped(cause),
            None => Added::Runs,
        }
    }

    /// `host` ended. Nothing changes for a newer run of the same process.
    pub fn remove(&mut self, host: &Arc<H>) -> Left {
        let key = host.key();
        if self
            .running
            .get(key)
            .is_some_and(|e| Arc::ptr_eq(&e.host, host))
        {
            self.running.remove(key);
        }
        Left {
            successor: self.running.get(key).map(|e| e.host.started()),
            siblings: self.entries_of(&key.package).any(|e| e.host.key() != key),
        }
    }

    pub fn len(&self) -> usize {
        self.running.len()
    }

    pub fn is_empty(&self) -> bool {
        self.running.is_empty()
    }

    /// Every running process, the system server's too.
    pub fn all(&self) -> Vec<Arc<H>> {
        self.running.values().map(|e| e.host.clone()).collect()
    }

    /// The packages with a running process, sorted.
    pub fn packages(&self) -> Vec<String> {
        let names: HashSet<&String> = self.running.keys().map(|k| &k.package).collect();
        let mut names: Vec<String> = names.into_iter().cloned().collect();
        names.sort();
        names
    }

    fn entries_of<'a>(&'a self, package: &'a str) -> impl Iterator<Item = &'a Entry<H>> + 'a {
        self.running
            .values()
            .filter(move |e| e.host.key().package == package)
    }

    /// The main process of `package`.
    pub fn main_host(&self, package: &str) -> Option<Arc<H>> {
        self.entries_of(package)
            .find(|e| e.host.is_main())
            .map(|e| e.host.clone())
    }

    /// Every process of `package`, the main one first, then by name.
    pub fn hosts_of(&self, package: &str) -> Vec<Arc<H>> {
        let mut v: Vec<Arc<H>> = self.entries_of(package).map(|e| e.host.clone()).collect();
        v.sort_by(|a, b| {
            let order = |h: &Arc<H>| (!h.is_main(), h.key().clone());
            order(a).cmp(&order(b))
        });
        v
    }

    /// Whether any process of `package` runs or is being started.
    pub fn is_running(&self, package: &str) -> bool {
        self.entries_of(package).next().is_some() || self.begun.keys().any(|k| k.package == package)
    }

    /// The running process `key`.
    pub fn host(&self, key: &ProcessKey) -> Option<Arc<H>> {
        self.running.get(key).map(|e| e.host.clone())
    }

    fn entry_by_pid(&self, pid: u32) -> Option<&Entry<H>> {
        self.running.values().find(|e| e.host.pid() == pid)
    }

    fn entry_by_pid_mut(&mut self, pid: u32) -> Option<&mut Entry<H>> {
        self.running.values_mut().find(|e| e.host.pid() == pid)
    }

    /// The running process `pid`.
    pub fn host_by_pid(&self, pid: u32) -> Option<Arc<H>> {
        self.entry_by_pid(pid).map(|e| e.host.clone())
    }

    /// The running process `pid` when it is one of `package`: what is said
    /// of a process of another package, or of one that ended, finds none.
    pub fn host_of(&self, package: &str, pid: u32) -> Option<Arc<H>> {
        self.host_by_pid(pid).filter(|h| h.key().package == package)
    }

    /// The process of `run`, while that run goes on.
    pub fn host_of_run(&self, run: &Run) -> Option<Arc<H>> {
        self.host(&run.key).filter(|h| h.pid() == run.pid)
    }

    /// The process of `run` when it may be ended: not because nobody needs
    /// it (`unused`) once a start took it for its window
    /// ([`Self::set_background`]), which whoever says so does not know yet.
    pub fn host_to_end(&self, run: &Run, unused: bool) -> Option<Arc<H>> {
        self.host_of_run(run)
            .filter(|h| !unused || self.is_background(h.pid()))
    }

    /// Whether `run` is known to be over: it ended, or another run of the
    /// process took its place. What is said of it then is for nobody. Not so
    /// for one that is not known, nor while a run of the process starts:
    /// Windows may have given it the id of an ended one.
    pub fn is_over(&self, run: &Run) -> bool {
        match self.host(&run.key) {
            Some(h) => h.pid() != run.pid,
            None if self.starting.contains(&run.key) => false,
            None => {
                let ends = self.ended.get(&run.key);
                ends.is_some_and(|e| e.iter().any(|r| r.pid == run.pid))
            }
        }
    }

    /// Whether the process `pid` runs without a task window.
    pub fn is_background(&self, pid: u32) -> bool {
        self.entry_by_pid(pid).is_some_and(|e| e.background)
    }

    pub fn set_background(&mut self, pid: u32, background: bool) {
        if let Some(e) = self.entry_by_pid_mut(pid) {
            e.background = background;
        }
    }

    /// Whether the user closed the window of the process `pid`, which still
    /// closes.
    pub fn is_closing(&self, pid: u32) -> bool {
        self.entry_by_pid(pid).is_some_and(|e| e.closing)
    }

    pub fn set_closing(&mut self, pid: u32, closing: bool) {
        if let Some(e) = self.entry_by_pid_mut(pid) {
            e.closing = closing;
        }
    }

    /// Keeps how a process ended, after [`Self::remove`].
    pub fn record(&mut self, r: ExitReport) {
        let ends = self.ended.entry(r.key.clone()).or_default();
        ends.push(r);
        if ends.len() > ENDS_KEPT {
            ends.remove(0);
        }
    }

    /// How the process `pid` of `package` ended; `None` while it runs, also
    /// when an earlier one had its id.
    pub fn exit_of(&self, package: &str, pid: u32) -> Option<&ExitReport> {
        if self.host_of(package, pid).is_some() {
            return None;
        }
        self.ended
            .iter()
            .filter(|(k, _)| k.package == package)
            .flat_map(|(_, ends)| ends)
            .filter(|r| r.pid == pid)
            .max_by_key(|r| r.ended)
    }
}

/// Whether `r` is the end of the run `host`, not of an earlier process with
/// the same id.
fn is_end_of<H: Hosted>(r: &ExitReport, host: &H) -> bool {
    r.pid == host.pid() && r.start_seq == host.start_seq() && r.ended >= host.started()
}

/// Which packages use the microphone: a package does while one of its
/// processes does.
#[derive(Debug, Default)]
pub struct InUseBy {
    /// The runs that use it, by package.
    by: HashMap<String, HashSet<u64>>,
}

impl InUseBy {
    /// The run `run` of a process of `package` begins or ends its use. What
    /// is new for the package, if anything.
    pub fn change(&mut self, package: &str, run: u64, active: bool) -> Option<bool> {
        let runs = self.by.entry(package.to_string()).or_default();
        let before = !runs.is_empty();
        if active {
            runs.insert(run);
        } else {
            runs.remove(&run);
        }
        let now = !runs.is_empty();
        if !now {
            self.by.remove(package);
        }
        (now != before).then_some(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct Fake {
        key: ProcessKey,
        main: bool,
        pid: u32,
        seq: u64,
        started: Instant,
    }

    impl Hosted for Fake {
        fn key(&self) -> &ProcessKey {
            &self.key
        }
        fn is_main(&self) -> bool {
            self.main
        }
        fn pid(&self) -> u32 {
            self.pid
        }
        fn start_seq(&self) -> u64 {
            self.seq
        }
        fn started(&self) -> Instant {
            self.started
        }
    }

    fn host(package: &str, process: &str, pid: u32, seq: u64) -> Arc<Fake> {
        Arc::new(Fake {
            key: ProcessKey::new(package, process),
            main: !process.contains(':'),
            pid,
            seq,
            started: Instant::now(),
        })
    }

    fn end(h: &Fake) -> ExitReport {
        ExitReport {
            key: h.key.clone(),
            pid: h.pid,
            start_seq: h.seq,
            exit_code: h.pid,
            status: None,
            signal: None,
            crash: None,
            details: String::new(),
            stop: None,
            stopped: false,
            killed: false,
            run_time: Duration::ZERO,
            ended: Instant::now(),
            times: Default::default(),
        }
    }

    fn pids(v: Vec<Arc<Fake>>) -> Vec<u32> {
        v.iter().map(|h| h.pid).collect()
    }

    #[test]
    fn none_one_and_several_processes_of_two_packages() {
        let mut p = Processes::<Fake>::default();
        assert!(p.is_empty() && p.packages().is_empty());
        assert!(p.main_host("a.b").is_none() && p.hosts_of("a.b").is_empty());
        assert!(!p.is_running("a.b") && p.host_by_pid(1).is_none());

        assert_eq!(p.add(host("a.b", "a.b:z", 3, 3), true), Added::Runs);
        assert!(p.is_running("a.b") && p.main_host("a.b").is_none());
        assert_eq!(p.add(host("a.b", "a.b", 1, 1), false), Added::Runs);
        assert_eq!(p.add(host("a.b", "a.b:c", 2, 2), true), Added::Runs);
        assert_eq!(p.add(host("c.d", "c.d", 4, 4), false), Added::Runs);
        assert_eq!(p.len(), 4);
        assert_eq!(p.packages(), ["a.b", "c.d"]);
        assert_eq!(p.main_host("a.b").unwrap().pid, 1);
        assert_eq!(pids(p.hosts_of("a.b")), [1, 2, 3]);
        assert_eq!(pids(p.hosts_of("c.d")), [4]);
        // Two packages can name a process alike.
        assert_eq!(p.add(host("e.f", "a.b", 5, 5), false), Added::Runs);
        assert_eq!(pids(p.hosts_of("a.b")), [1, 2, 3]);
        assert_eq!(p.main_host("e.f").unwrap().pid, 5);
    }

    #[test]
    fn a_process_is_not_reached_through_another_package() {
        let mut p = Processes::<Fake>::default();
        p.add(host("a.b", "a.b", 1, 1), false);
        p.add(host("c.d", "c.d", 2, 2), false);
        assert_eq!(p.host_of("a.b", 1).unwrap().pid, 1);
        assert!(p.host_of("a.b", 2).is_none());
        assert!(p.host_of("c.d", 1).is_none());
        assert!(p.exit_of("a.b", 1).is_none());
    }

    #[test]
    fn the_processes_of_a_package_are_apart() {
        let mut p = Processes::<Fake>::default();
        let (main, other) = (host("a.b", "a.b", 1, 1), host("a.b", "a.b:c", 2, 2));
        p.add(main.clone(), false);
        p.add(other.clone(), true);
        assert!(!p.is_background(1) && p.is_background(2));
        p.set_closing(1, true);
        assert!(p.is_closing(1) && !p.is_closing(2));
        p.set_background(1, true);
        p.set_background(2, false);
        assert!(p.is_background(1) && !p.is_background(2));

        // One ends: the other runs on as it was.
        let left = p.remove(&other);
        p.record(end(&other));
        assert_eq!((left.successor, left.siblings), (None, true));
        assert_eq!(pids(p.hosts_of("a.b")), [1]);
        assert!(p.is_closing(1) && p.is_background(1));
        assert_eq!(p.exit_of("a.b", 2).unwrap().exit_code, 2);
        assert!(p.exit_of("a.b", 1).is_none());
        // And the last one.
        let left = p.remove(&main);
        assert_eq!((left.successor, left.siblings), (None, false));
        assert!(!p.is_running("a.b"));
        assert!(!p.is_closing(1) && !p.is_background(1));
    }

    #[test]
    fn a_process_a_start_took_is_not_ended_as_unused() {
        let mut p = Processes::<Fake>::default();
        p.add(host("a.b", "a.b", 1, 1), true);
        let run = |pid| Run::new("a.b", "a.b", pid);
        assert!(p.host_to_end(&run(1), true).is_some());
        p.set_background(1, false);
        assert!(p.host_to_end(&run(1), true).is_none());
        // Low memory, or a package that changed: it ends all the same.
        assert!(p.host_to_end(&run(1), false).is_some());
        assert!(p.host_to_end(&run(2), false).is_none());
    }

    #[test]
    fn a_package_is_back_for_the_user_by_a_run_with_a_window() {
        let mut p = Processes::<Fake>::default();
        let (main, side) = (
            ProcessKey::new("a.b", "a.b"),
            ProcessKey::new("a.b", "a.b:c"),
        );
        let t = Instant::now();
        let later = |ms| t + Duration::from_millis(ms);
        p.seen("a.b", t);
        assert!(!p.is_back("a.b", t), "its own end");
        // A start without a window (a service) shows the user nothing.
        assert!(p.begin(&side, None));
        assert!(!p.is_back("a.b", t));
        p.begun_ended(&side);
        // One with a window, from its begin on.
        assert!(p.begin(&main, None));
        p.begun_with_window(&main);
        assert!(p.is_back("a.b", t) && !p.is_back("c.d", t));
        p.begun_ended(&main);
        // It ended as well: only the last end is told.
        let (first, last) = (later(1000), later(1500));
        p.seen("a.b", first);
        p.seen("a.b", last);
        p.seen("a.b", first);
        assert!(p.is_back("a.b", first) && !p.is_back("a.b", last));
    }

    #[test]
    fn a_late_end_does_not_touch_the_successor() {
        let mut p = Processes::<Fake>::default();
        let old = host("a.b", "a.b", 1, 1);
        p.add(old.clone(), false);
        let new = host("a.b", "a.b", 9, 2);
        p.add(new.clone(), true);
        p.set_closing(9, true);
        let left = p.remove(&old);
        p.record(end(&old));
        assert_eq!((left.successor, left.siblings), (Some(new.started), false));
        assert_eq!(p.main_host("a.b").unwrap().pid, 9);
        assert!(p.is_background(9) && p.is_closing(9));
        // What is said of the old one by its id finds nothing.
        p.set_background(1, false);
        p.set_closing(1, false);
        assert!(p.host_of("a.b", 1).is_none());
        assert!(p.is_background(9) && p.is_closing(9));
        // A second report of the old end neither.
        assert_eq!(p.remove(&old).successor, Some(new.started));
        assert_eq!(p.main_host("a.b").unwrap().pid, 9);

        // The end of the new one is kept beside the old one's, in any order.
        p.remove(&new);
        p.record(end(&new));
        p.record(end(&old));
        assert_eq!(p.exit_of("a.b", 9).unwrap().start_seq, 2);
        assert_eq!(p.exit_of("a.b", 1).unwrap().start_seq, 1);
        assert!(p.exit_of("c.d", 1).is_none());
    }

    #[test]
    fn a_line_reaches_the_run_it_names() {
        let mut p = Processes::<Fake>::default();
        let (main, side) = (
            |pid| Run::new("a.b", "a.b", pid),
            |pid| Run::new("a.b", "a.b:c", pid),
        );
        // Nothing is known of a run whose start is not finished here.
        assert!(!p.is_over(&main(1)) && p.host_of_run(&main(1)).is_none());
        let old = host("a.b", "a.b", 1, 1);
        p.add(old.clone(), false);
        p.add(host("a.b", "a.b:c", 2, 2), true);
        assert_eq!(p.host_of_run(&main(1)).unwrap().pid, 1);
        assert_eq!(p.host_of_run(&side(2)).unwrap().pid, 2);
        assert!(!p.is_over(&main(1)) && !p.is_over(&side(2)));
        // One process is not reached by the name of the other, nor by the
        // name of another package's.
        assert!(p.host_of_run(&side(1)).is_none() && p.is_over(&side(1)));
        assert!(p.host_of_run(&Run::new("c.d", "a.b", 1)).is_none());
        // It ended, and then another run took its place.
        p.remove(&old);
        p.record(end(&old));
        assert!(p.is_over(&main(1)) && !p.is_over(&main(3)) && !p.is_over(&side(2)));
        // The next run may have its id, which is not known before the start
        // is finished.
        p.starts(&main(1).key);
        assert!(!p.is_over(&main(1)));
        p.start_failed(&main(1).key);
        assert!(p.is_over(&main(1)));
        p.starts(&main(1).key);
        p.add(host("a.b", "a.b", 3, 3), false);
        assert!(p.is_over(&main(1)) && p.host_of_run(&main(1)).is_none());
        assert_eq!(p.host_of_run(&main(3)).unwrap().pid, 3);
        assert_eq!(main(3).words(), "a.b a.b 3");
    }

    #[test]
    fn a_process_that_ended_during_its_start_does_not_run() {
        let mut p = Processes::<Fake>::default();
        let short = host("a.b", "a.b", 1, 1);
        p.remove(&short);
        p.record(end(&short));
        assert_eq!(p.add(short.clone(), false), Added::Gone);
        assert!(p.is_empty());
        // Windows gives the id again: to a new run, which has not ended.
        let again = host("a.b", "a.b", 1, 2);
        assert_eq!(p.add(again, false), Added::Runs);
        assert!(p.exit_of("a.b", 1).is_none());
        // Also without start sequences (a program without the framework).
        let mut p = Processes::<Fake>::default();
        let tool = host("a.b", "a.b", 1, 0);
        p.record(end(&tool));
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(p.add(host("a.b", "a.b", 1, 0), false), Added::Runs);
    }

    #[test]
    fn a_stop_reaches_a_process_that_is_being_started() {
        let mut p = Processes::<Fake>::default();
        let (main, side) = (host("a.b", "a.b", 1, 1), host("a.b", "a.b:c", 2, 2));
        let other = host("c.d", "c.d", 3, 3);
        p.add(main.clone(), false);
        assert!(p.begin(&side.key, Some(p.asked())));
        assert!(p.begin(&other.key, None));
        p.starts(&side.key);
        assert!(p.stopped_start(&side.key).is_none() && !p.has_stopped_start("a.b"));
        p.stop("a.b", StopCause::DataCleared);
        assert_eq!(p.stopped_start(&side.key), Some(StopCause::DataCleared));
        assert!(p.has_stopped_start("a.b"));
        // The other package's start is not touched.
        assert!(p.stopped_start(&other.key).is_none() && !p.has_stopped_start("c.d"));
        assert_eq!(p.add(other, false), Added::Runs);
        // The process that came nevertheless is there to be ended.
        assert_eq!(
            p.add(side.clone(), true),
            Added::Stopped(StopCause::DataCleared)
        );
        assert_eq!(p.host_by_pid(2).unwrap().pid, 2);
        p.begun_ended(&side.key);
        assert!(!p.has_stopped_start("a.b") && p.is_running("a.b"));
        p.remove(&side);
        p.remove(&main);
        assert!(!p.is_running("a.b"));
    }

    #[test]
    fn a_package_without_a_process_runs_while_one_starts() {
        let mut p = Processes::<Fake>::default();
        let key = ProcessKey::new("a.b", "a.b:c");
        assert!(p.begin(&key, None));
        assert!(p.is_running("a.b") && p.hosts_of("a.b").is_empty());
        assert!(!p.is_running("c.d") && p.packages().is_empty());
        p.begun_ended(&key);
        assert!(!p.is_running("a.b"));
    }

    #[test]
    fn what_was_asked_for_before_a_stop_does_not_start() {
        let mut p = Processes::<Fake>::default();
        let (key, other) = (
            ProcessKey::new("a.b", "a.b:c"),
            ProcessKey::new("c.d", "c.d"),
        );
        let before = p.asked();
        p.stop("a.b", StopCause::Stopped);
        let between = p.asked();
        p.stop("a.b", StopCause::PermissionRevoked);
        assert!(!p.begin(&key, Some(before)) && !p.begin(&key, Some(between)));
        assert!(!p.is_running("a.b"));
        // The other package was not stopped.
        assert!(p.begin(&other, Some(before)));
        // Whoever knew of both stops asks after them.
        let after = p.asked();
        assert!(p.begin(&key, Some(after)));
        p.begun_ended(&key);
        // Another package's stop makes nothing of it old.
        p.stop("c.d", StopCause::Stopped);
        assert!(p.stopped_start(&other).is_some());
        assert!(p.begin(&key, Some(after)) && p.stopped_start(&key).is_none());
        p.begun_ended(&key);
        // The user opens the app while it is stopped: that is after it.
        p.stop("a.b", StopCause::Stopped);
        assert!(p.begin(&key, None) && p.stopped_start(&key).is_none());
    }

    #[test]
    fn stops_are_told_in_order_with_their_numbers() {
        let mut p = Processes::<Fake>::default();
        p.stop("a.b", StopCause::Stopped);
        let told = Arc::new(std::sync::Mutex::new(vec![]));
        let t = told.clone();
        // A new system server knows the count, not what came before.
        let known = p.tell_stops(Box::new(move |package, number, cause| {
            t.lock().unwrap().push((package.to_string(), number, cause));
        }));
        assert_eq!(known, 1);
        assert!(p.begin(&ProcessKey::new("a.b", "a.b"), Some(Asked(known))));
        p.stop("c.d", StopCause::DataCleared);
        p.stop("a.b", StopCause::Stopped);
        assert_eq!(
            *told.lock().unwrap(),
            [
                ("c.d".to_string(), 2, StopCause::DataCleared),
                ("a.b".to_string(), 3, StopCause::Stopped),
            ]
        );
    }

    #[test]
    fn the_ends_kept_are_bounded() {
        let mut p = Processes::<Fake>::default();
        for i in 1..=10 {
            p.record(end(&host("a.b", "a.b", i, u64::from(i))));
        }
        p.record(end(&host("a.b", "a.b:c", 50, 50)));
        assert_eq!(p.ended.values().map(Vec::len).sum::<usize>(), ENDS_KEPT + 1);
        assert!(p.exit_of("a.b", 6).is_none());
        for pid in [7, 8, 9, 10, 50] {
            assert_eq!(p.exit_of("a.b", pid).unwrap().pid, pid);
        }
    }

    #[test]
    fn a_package_uses_the_microphone_while_one_of_its_processes_does() {
        let mut u = InUseBy::default();
        assert_eq!(u.change("a.b", 1, false), None);
        assert_eq!(u.change("a.b", 1, true), Some(true));
        assert_eq!(u.change("a.b", 1, true), None);
        assert_eq!(u.change("a.b", 2, true), None);
        assert_eq!(u.change("c.d", 3, true), Some(true));
        assert_eq!(u.change("a.b", 1, false), None);
        // The end of a process says it once more.
        assert_eq!(u.change("a.b", 1, false), None);
        assert_eq!(u.change("a.b", 2, false), Some(false));
        assert_eq!(u.change("c.d", 3, false), Some(false));
        assert!(u.by.is_empty());
    }

    #[test]
    fn keys_are_written_short() {
        let mut k = ProcessKey::new("a.b", "a.b");
        assert_eq!(k.to_string(), "a.b");
        k = ProcessKey::new("a.b", "a.b:c");
        assert_eq!(k.to_string(), "a.b/a.b:c");
    }
}
