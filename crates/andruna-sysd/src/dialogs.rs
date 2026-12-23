//! System dialogs that the manager shows for sysd (ADR 0069, ADR 0070):
//! runtime permission requests, crash dialogs and file pickers (ADR 0074).
//!
//! sysd's services queue a dialog with [`Dialogs::request`] (and wait for
//! the user's choice) or [`Dialogs::post`] (no one waits: the crash
//! dialog). The manager long-polls with `WaitDialog`, which hands it the
//! oldest dialog no one holds ([`Dialogs::wait`]); from then on only that
//! process may report the dialog shown ([`Dialogs::shown`]) or finished
//! ([`Dialogs::finish`]). When the holder's process ends without a
//! choice, the dialog goes back to the queue for the next manager. When
//! the requester gives up, the holder is told in its next answer
//! (`cancelled`) and closes the dialog. When the app process a dialog
//! was asked for ends, sysd withdraws it ([`Dialogs::withdraw`]): a
//! pending question or file picker never outlives the process that asked.
//! Which one that is, the thread that asks says ([`asking_for`]).
//!
//! When a dialog is queued and no manager is polling, the handler set
//! with [`Dialogs::set_no_host_handler`] runs; sysd starts the manager in
//! the background with it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, choice};

/// How long a requested dialog waits for a manager to take it.
pub const HOST_WAIT: Duration = Duration::from_secs(15);

/// How long a crash dialog waits for a manager to take it; after that the
/// crash is only in the event stream and the diagnostics.
pub const CRASH_TTL: Duration = Duration::from_secs(60);

/// A manager that answered `WaitDialog` this recently counts as present
/// between two polls.
const PRESENT_GRACE: Duration = Duration::from_secs(2);

/// How often waiting requesters check that the holder's process lives.
const CHECK_SLICE: Duration = Duration::from_millis(250);

/// How often a queued dialog that no one takes asks again for a manager.
const NO_HOST_RETRY: Duration = Duration::from_secs(1);

thread_local! {
    /// The package and the process this thread works for.
    static ASKER: RefCell<Option<(String, u32)>> = const { RefCell::new(None) };
}

/// Until it is dropped, this thread works for one app process.
#[must_use]
pub struct Asking {
    before: Option<(String, u32)>,
    /// It stays on its thread.
    _here: PhantomData<*const ()>,
}

/// What this thread asks the user for `package` from now on, its process
/// `pid` asks (0: not known): the dialogs end with that process. A thread
/// started meanwhile does not know it; its dialogs end with the app's last
/// process.
pub fn asking_for(package: &str, pid: u32) -> Asking {
    let new = (pid != 0).then(|| (package.to_string(), pid));
    Asking {
        before: ASKER.replace(new),
        _here: PhantomData,
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        ASKER.set(self.before.take());
    }
}

/// The process of `package` this thread works for, if it is known.
pub fn asker(package: &str) -> Option<u32> {
    ASKER.with_borrow(|a| {
        a.as_ref()
            .filter(|(p, _)| p == package)
            .map(|(_, pid)| *pid)
    })
}

/// An app process ended: what of its package's questions ends with it.
#[derive(Clone, Copy, Debug)]
pub struct AskerEnded {
    pub pid: u32,
    /// Set when no process of the package was left then, but perhaps a
    /// newer run that started at this time: every question from before it
    /// ends, also one whose process is not known.
    pub all_before: Option<Instant>,
}

impl AskerEnded {
    /// Whether what the process `asker` asked at `at` ends.
    pub fn ends(&self, asker: Option<u32>, at: Instant) -> bool {
        asker == Some(self.pid) || self.all_before.is_some_and(|t| at < t)
    }
}

/// A dialog handed to a manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claimed {
    pub id: u64,
    pub package: String,
    pub body: DialogBody,
}

/// The user's answer to a requested dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// See `andruna_ipc::choice`.
    pub choice: u16,
    /// From the request to the manager's report that the dialog was on
    /// screen; 0 when it did not report it.
    pub shown_us: u64,
    /// The Windows paths the user chose in a file picker (empty for other
    /// dialogs and when the picker was dismissed).
    pub paths: Vec<String>,
}

/// Why [`Dialogs::request`] has no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// No manager took the dialog in time.
    NoHost,
    /// A manager showed it, but there was no choice before the deadline;
    /// the dialog was cancelled.
    TimedOut,
    /// sysd is stopping.
    Stopped,
    /// The app process it was asked for ended ([`Dialogs::withdraw`]), or
    /// the requester does not want it any more ([`Dialogs::request_while`]).
    Withdrawn,
}

/// Why [`Dialogs::shown`] or [`Dialogs::finish`] was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportError {
    /// No such dialog, or the caller does not hold it.
    Unknown,
    /// Not an answer this dialog can have (for a file picker: not a
    /// picker, or a number of paths it does not accept).
    InvalidChoice,
}

struct Entry {
    id: u64,
    package: String,
    /// The app process that asked, if it is known.
    asker: Option<u32>,
    body: DialogBody,
    created: Instant,
    /// An entry no one holds is dropped after this.
    expires: Instant,
    holder: Option<u32>,
    shown_us: u64,
    choice: Option<u16>,
    paths: Vec<String>,
    /// A requester waits for the choice (else the entry ends with it).
    awaited: bool,
    /// The app process it was asked for ended: no longer shown, and the
    /// requester gets [`RequestError::Withdrawn`].
    withdrawn: bool,
}

#[derive(Default)]
struct State {
    next_id: u64,
    entries: Vec<Entry>,
    /// Cancelled dialogs, by the process that holds them.
    cancelled: HashMap<u32, Vec<u64>>,
    /// The processes in `wait` right now.
    waiting: Vec<u32>,
    last_poll: Option<Instant>,
    stopped: bool,
}

type Alive = Box<dyn Fn(u32) -> bool + Send + Sync>;
/// Called with the time of the last manager poll, if any.
type NoHost = Box<dyn Fn(Option<Instant>) + Send + Sync>;

/// The dialog queue of one sysd.
pub struct Dialogs {
    state: Mutex<State>,
    changed: Condvar,
    alive: Alive,
    no_host: Mutex<Option<NoHost>>,
}

impl Default for Dialogs {
    fn default() -> Self {
        Self::new(Box::new(crate::sys::process_alive))
    }
}

impl Dialogs {
    /// `alive` tells whether a process still runs (a holder that ended
    /// gives its dialogs back).
    pub fn new(alive: Alive) -> Self {
        Self {
            state: Mutex::new(State {
                next_id: 1,
                ..State::default()
            }),
            changed: Condvar::new(),
            alive,
            no_host: Mutex::new(None),
        }
    }

    /// Runs `f` (outside any lock) whenever a dialog is queued while no
    /// manager is polling.
    pub fn set_no_host_handler(&self, f: NoHost) {
        *self.no_host.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A live manager polls, or one polled a moment ago. A manager that
    /// ended while its poll was in flight does not count.
    fn present(&self, s: &State) -> bool {
        s.waiting.iter().any(|p| (self.alive)(*p))
            || s.last_poll.is_some_and(|t| t.elapsed() < PRESENT_GRACE)
    }

    /// The live manager processes that poll for dialogs now.
    pub fn hosts(&self) -> Vec<u32> {
        let s = self.lock();
        let mut h: Vec<u32> = s
            .waiting
            .iter()
            .copied()
            .filter(|p| (self.alive)(*p))
            .collect();
        h.sort_unstable();
        h.dedup();
        h
    }

    fn no_host(&self, last_poll: Option<Instant>) {
        if let Some(f) = &*self.no_host.lock().unwrap_or_else(|e| e.into_inner()) {
            f(last_poll);
        }
    }

    fn enqueue(&self, package: &str, body: DialogBody, expires: Instant, awaited: bool) -> u64 {
        let (id, present, last_poll) = {
            let mut s = self.lock();
            let id = s.next_id;
            s.next_id += 1;
            s.entries.push(Entry {
                id,
                package: package.to_string(),
                asker: asker(package),
                body,
                created: Instant::now(),
                expires,
                holder: None,
                shown_us: 0,
                choice: None,
                paths: Vec::new(),
                awaited,
                withdrawn: false,
            });
            (id, self.present(&s), s.last_poll)
        };
        self.changed.notify_all();
        if !present {
            self.no_host(last_poll);
        }
        id
    }

    /// Queues a dialog no one waits for (the crash dialog); dropped when
    /// no manager takes it within `ttl`.
    pub fn post(&self, package: &str, body: DialogBody, ttl: Duration) -> u64 {
        self.enqueue(package, body, Instant::now() + ttl, false)
    }

    /// Queues a dialog and waits for the user's choice, at most `timeout`
    /// (and at most [`HOST_WAIT`] for a manager to take it).
    pub fn request(
        &self,
        package: &str,
        body: DialogBody,
        timeout: Duration,
    ) -> Result<Outcome, RequestError> {
        self.request_while(package, body, timeout, CHECK_SLICE, || true)
    }

    /// [`Dialogs::request`] for as long as `wanted` says so, asked every
    /// `slice` outside any lock: when it does not, the dialog is withdrawn
    /// ([`RequestError::Withdrawn`]).
    pub fn request_while(
        &self,
        package: &str,
        body: DialogBody,
        timeout: Duration,
        slice: Duration,
        wanted: impl Fn() -> bool,
    ) -> Result<Outcome, RequestError> {
        let start = Instant::now();
        let deadline = start + timeout;
        let host_deadline = start + timeout.min(HOST_WAIT);
        let id = self.enqueue(package, body, host_deadline, true);
        let mut asked = Instant::now();
        let mut s = self.lock();
        loop {
            drop(s);
            let keep = wanted();
            s = self.lock();
            self.reclaim(&mut s);
            let Some(i) = s.entries.iter().position(|e| e.id == id) else {
                return Err(RequestError::Stopped);
            };
            let e = &s.entries[i];
            if e.withdrawn || (!keep && e.choice.is_none()) {
                let e = s.entries.remove(i);
                if let Some(pid) = e.holder {
                    s.cancelled.entry(pid).or_default().push(id);
                }
                drop(s);
                self.changed.notify_all();
                return Err(RequestError::Withdrawn);
            }
            if let Some(choice) = e.choice {
                let shown_us = e.shown_us;
                let e = s.entries.remove(i);
                return Ok(Outcome {
                    choice,
                    shown_us,
                    paths: e.paths,
                });
            }
            let now = Instant::now();
            if s.stopped {
                s.entries.remove(i);
                return Err(RequestError::Stopped);
            }
            match e.holder {
                None if now >= host_deadline => {
                    s.entries.remove(i);
                    return Err(RequestError::NoHost);
                }
                Some(pid) if now >= deadline => {
                    s.entries.remove(i);
                    s.cancelled.entry(pid).or_default().push(id);
                    drop(s);
                    self.changed.notify_all();
                    return Err(RequestError::TimedOut);
                }
                _ => {}
            }
            // Not taken and no manager around (the one that polled ended):
            // ask for one again.
            if e.holder.is_none() && asked.elapsed() >= NO_HOST_RETRY && !self.present(&s) {
                let last_poll = s.last_poll;
                drop(s);
                self.no_host(last_poll);
                asked = Instant::now();
                s = self.lock();
                continue;
            }
            let until = if e.holder.is_some() {
                deadline
            } else {
                host_deadline
            };
            let left = until.saturating_duration_since(now).min(slice);
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Gives back the dialogs of holders that ended and drops unheld
    /// dialogs that expired.
    fn reclaim(&self, s: &mut State) {
        let now = Instant::now();
        let mut dead: Vec<u32> = Vec::new();
        for e in &mut s.entries {
            if let Some(pid) = e.holder
                && e.choice.is_none()
                && (dead.contains(&pid) || !(self.alive)(pid))
            {
                if !dead.contains(&pid) {
                    dead.push(pid);
                }
                e.holder = None;
                e.shown_us = 0;
            }
        }
        for pid in dead {
            s.cancelled.remove(&pid);
        }
        s.entries
            .retain(|e| e.holder.is_some() || e.choice.is_some() || e.awaited || e.expires > now);
    }

    /// For the manager process `pid`: the dialogs it holds that were
    /// cancelled, and the next dialog to show (now held by `pid`). Waits
    /// up to `timeout` for either.
    pub fn wait(&self, pid: u32, timeout: Duration) -> (Vec<u64>, Option<Claimed>) {
        let deadline = Instant::now() + timeout;
        let mut s = self.lock();
        s.waiting.push(pid);
        let r = loop {
            // A manager that ended with its poll in flight takes nothing.
            if !(self.alive)(pid) {
                break (Vec::new(), None);
            }
            self.reclaim(&mut s);
            let cancelled = s.cancelled.remove(&pid).unwrap_or_default();
            let now = Instant::now();
            let next = s.entries.iter_mut().find(|e| {
                e.holder.is_none() && e.choice.is_none() && !e.withdrawn && e.expires > now
            });
            let claimed = next.map(|e| {
                e.holder = Some(pid);
                Claimed {
                    id: e.id,
                    package: e.package.clone(),
                    body: e.body.clone(),
                }
            });
            if claimed.is_some() || !cancelled.is_empty() || s.stopped || now >= deadline {
                break (cancelled, claimed);
            }
            let slice = deadline.saturating_duration_since(now).min(CHECK_SLICE * 4);
            s = self
                .changed
                .wait_timeout(s, slice)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        };
        if let Some(i) = s.waiting.iter().position(|p| *p == pid) {
            s.waiting.swap_remove(i);
        }
        // Only a manager that is still there counts as having just polled.
        if (self.alive)(pid) {
            s.last_poll = Some(Instant::now());
        }
        r
    }

    /// The holder `pid` reports dialog `id` on screen. Returns the time
    /// from the request until now.
    pub fn shown(&self, pid: u32, id: u64) -> Result<(String, u64), ReportError> {
        let mut s = self.lock();
        let e = s
            .entries
            .iter_mut()
            .find(|e| e.id == id && e.holder == Some(pid) && e.choice.is_none())
            .ok_or(ReportError::Unknown)?;
        if e.shown_us == 0 {
            e.shown_us = (e.created.elapsed().as_micros() as u64).max(1);
        }
        Ok((e.package.clone(), e.shown_us))
    }

    /// The holder `pid` reports the user's choice in dialog `id`. Returns
    /// the dialog's package and body.
    pub fn finish(&self, pid: u32, id: u64, choice: u16) -> Result<Claimed, ReportError> {
        // A picker's PICKED comes with paths (`finish_picked`).
        self.finish_with(pid, id, choice, Vec::new(), |b, c, _| {
            b.accepts(c) && !(matches!(b, DialogBody::FilePicker(_)) && c != choice::DISMISSED)
        })
    }

    /// The holder `pid` reports the paths the user chose in file picker
    /// `id`.
    pub fn finish_picked(
        &self,
        pid: u32,
        id: u64,
        paths: Vec<String>,
    ) -> Result<Claimed, ReportError> {
        self.finish_with(pid, id, choice::PICKED, paths, |b, _, n| match b {
            DialogBody::FilePicker(f) => f.accepts_count(n),
            DialogBody::TakePicture(_) | DialogBody::FrameImage(_) => n == 1,
            _ => false,
        })
    }

    fn finish_with(
        &self,
        pid: u32,
        id: u64,
        choice: u16,
        paths: Vec<String>,
        valid: impl Fn(&DialogBody, u16, usize) -> bool,
    ) -> Result<Claimed, ReportError> {
        let mut s = self.lock();
        let i = s
            .entries
            .iter()
            .position(|e| e.id == id && e.holder == Some(pid) && e.choice.is_none())
            .ok_or(ReportError::Unknown)?;
        if !valid(&s.entries[i].body, choice, paths.len()) {
            return Err(ReportError::InvalidChoice);
        }
        let e = &mut s.entries[i];
        e.paths = paths;
        let done = Claimed {
            id,
            package: e.package.clone(),
            body: e.body.clone(),
        };
        if e.awaited {
            e.choice = Some(choice);
        } else {
            s.entries.remove(i);
        }
        drop(s);
        self.changed.notify_all();
        Ok(done)
    }

    /// Withdraws the dialogs requested for `package` that someone still
    /// waits for and that end with the process `ended`. Each requester gets [`RequestError::Withdrawn`], and a
    /// manager showing one is told to close it (`cancelled`). Dialogs no
    /// one waits for (a crash dialog) stay, and so does the question to save
    /// a password: it is about the user's sign-in, not the process. Returns
    /// how many.
    pub fn withdraw(&self, package: &str, ended: AskerEnded) -> usize {
        let mut n = 0;
        {
            let mut s = self.lock();
            for e in &mut s.entries {
                if e.package == package
                    && e.awaited
                    && !matches!(e.body, DialogBody::SavePassword(_))
                    && !e.withdrawn
                    && e.choice.is_none()
                    && ended.ends(e.asker, e.created)
                {
                    e.withdrawn = true;
                    n += 1;
                }
            }
        }
        if n > 0 {
            self.changed.notify_all();
        }
        n
    }

    /// Ends every wait: requesters get [`RequestError::Stopped`], managers
    /// an empty answer.
    pub fn stop(&self) {
        self.lock().stopped = true;
        self.changed.notify_all();
    }

    /// Dialogs queued or shown.
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use andruna_ipc::{CrashDialog, FilePickerDialog, PermissionDialog, PickerMode};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::thread;

    fn camera() -> DialogBody {
        DialogBody::Permission(PermissionDialog {
            group: "android.permission-group.CAMERA".into(),
            permissions: vec!["android.permission.CAMERA".into()],
            one_time: true,
            windows_location: andruna_ipc::WindowsLocation::Unknown,
        })
    }

    fn crash() -> DialogBody {
        DialogBody::Crash(CrashDialog {
            closed: false,
            not_opened: false,
            details: String::new(),
            pid: 9,
            exit_code: 1,
            reason: String::new(),
        })
    }

    fn picker() -> DialogBody {
        DialogBody::FilePicker(FilePickerDialog {
            mode: PickerMode::Open,
            mime_types: vec!["image/*".into()],
            patterns: vec!["*.png".into()],
            multiple: false,
            suggested_name: String::new(),
            initial_dir: String::new(),
        })
    }

    /// A shown picker whose app process ended is withdrawn: the requester
    /// returns at once, the manager is told to close it, and no later
    /// manager gets it again (a new process of the app starts clean).
    /// Another package's question and the package's crash dialog stay.
    #[test]
    fn a_dialog_does_not_outlive_its_app_process() {
        let d = Arc::new(all_alive());
        let d2 = d.clone();
        let req = thread::spawn(move || d2.request("a.b", picker(), Duration::from_secs(60)));
        let shown = d.wait(7, Duration::from_secs(5)).1.unwrap();
        let d3 = d.clone();
        let other = thread::spawn(move || d3.request("c.d", camera(), Duration::from_secs(60)));
        let crash_id = d.post("a.b", crash(), CRASH_TTL);
        // The other request is queued before the process ends.
        while d.len() < 3 {
            thread::sleep(Duration::from_millis(5));
        }
        let t = Instant::now();
        assert_eq!(d.withdraw("a.b", last(Instant::now())), 1);
        assert_eq!(req.join().unwrap(), Err(RequestError::Withdrawn));
        assert!(t.elapsed() < Duration::from_secs(1));
        let (cancelled, first) = d.wait(7, Duration::from_secs(5));
        assert_eq!(cancelled, vec![shown.id]);
        let first = first.unwrap();
        let second = d.wait(8, Duration::from_secs(5)).1.unwrap();
        assert!([first.id, second.id].contains(&crash_id));
        assert!(![first.id, second.id].contains(&shown.id));
        assert_eq!(d.wait(9, Duration::from_millis(50)).1, None);
        assert_eq!(
            d.finish(7, shown.id, choice::DISMISSED),
            Err(ReportError::Unknown)
        );
        let (holder, q) = if first.package == "c.d" {
            (7, first)
        } else {
            (8, second)
        };
        d.finish(holder, q.id, choice::DENY).unwrap();
        assert_eq!(other.join().unwrap().unwrap().choice, choice::DENY);
    }

    /// A dialog its requester does not want any more goes, the holder is
    /// told, and the next one is shown; an answer given before that counts.
    #[test]
    fn a_dialog_is_shown_while_it_is_wanted() {
        let d = Arc::new(all_alive());
        let wanted = Arc::new(AtomicBool::new(true));
        let ask = || {
            let (d, w) = (d.clone(), wanted.clone());
            thread::spawn(move || {
                d.request_while(
                    "a.b",
                    camera(),
                    Duration::from_secs(60),
                    Duration::from_millis(10),
                    || w.load(Ordering::SeqCst),
                )
            })
        };
        let req = ask();
        let shown = d.wait(7, Duration::from_secs(5)).1.unwrap();
        wanted.store(false, Ordering::SeqCst);
        assert_eq!(req.join().unwrap(), Err(RequestError::Withdrawn));
        assert_eq!(d.wait(7, Duration::from_secs(5)), (vec![shown.id], None));
        assert_eq!(
            d.finish(7, shown.id, choice::ALLOW),
            Err(ReportError::Unknown)
        );
        wanted.store(true, Ordering::SeqCst);
        let req = ask();
        let next = d.wait(7, Duration::from_secs(5)).1.unwrap();
        d.finish(7, next.id, choice::ALLOW).unwrap();
        wanted.store(false, Ordering::SeqCst);
        assert_eq!(req.join().unwrap().unwrap().choice, choice::ALLOW);
        assert!(d.is_empty());
    }

    /// The question to save a password outlives the process: apps end
    /// theirs after a sign-in.
    #[test]
    fn the_question_to_save_a_password_outlives_the_process() {
        let d = Arc::new(all_alive());
        let d2 = d.clone();
        let body = DialogBody::SavePassword(andruna_ipc::SavePasswordDialog {
            user: "made-up".into(),
            update: false,
        });
        let req = thread::spawn(move || d2.request("a.b", body, Duration::from_secs(60)));
        let shown = d.wait(7, Duration::from_secs(5)).1.unwrap();
        assert_eq!(d.withdraw("a.b", last(Instant::now())), 0);
        d.finish(7, shown.id, choice::PASSWORD_SAVE).unwrap();
        assert_eq!(req.join().unwrap().unwrap().choice, choice::PASSWORD_SAVE);
    }

    /// A dialog a newer process of the package asked for stays.
    #[test]
    fn a_newer_process_keeps_its_dialog() {
        let d = Arc::new(all_alive());
        let cutoff = Instant::now();
        thread::sleep(Duration::from_millis(5));
        let d2 = d.clone();
        let req = thread::spawn(move || d2.request("a.b", picker(), Duration::from_secs(60)));
        let shown = d.wait(7, Duration::from_secs(5)).1.unwrap();
        assert_eq!(d.withdraw("a.b", last(cutoff)), 0);
        d.finish_picked(7, shown.id, vec!["C:\\x.png".into()])
            .unwrap();
        assert_eq!(req.join().unwrap().unwrap().choice, choice::PICKED);
    }

    /// The only process of the package ended before `t`.
    fn last(t: Instant) -> AskerEnded {
        AskerEnded {
            pid: 1,
            all_before: Some(t),
        }
    }

    /// Of two processes of one package, the end of one closes what it asked;
    /// what an unknown one asked ends with the last.
    #[test]
    fn a_dialog_ends_with_the_process_that_asked() {
        let d = Arc::new(all_alive());
        let ask = |package: &'static str, pid: u32| {
            let d2 = d.clone();
            let before = d.len();
            let t = thread::spawn(move || {
                let _asking = asking_for(package, pid);
                d2.request("a.b", picker(), Duration::from_secs(60))
            });
            while d.len() == before {
                thread::sleep(Duration::from_millis(2));
            }
            t
        };
        let (first, second, unknown) = (ask("a.b", 11), ask("a.b", 12), ask("a.b", 0));
        // A thread that works for another app says nothing of this one.
        let other = ask("c.d", 11);
        // A sibling runs on.
        let one = |pid| AskerEnded {
            pid,
            all_before: None,
        };
        assert_eq!(d.withdraw("a.b", one(11)), 1);
        assert_eq!(first.join().unwrap(), Err(RequestError::Withdrawn));
        assert_eq!(d.withdraw("a.b", one(11)), 0);
        assert_eq!(d.withdraw("c.d", one(12)), 0);
        assert!(!second.is_finished() && !unknown.is_finished() && !other.is_finished());
        // The last one ends.
        let end = AskerEnded {
            pid: 12,
            all_before: Some(Instant::now()),
        };
        assert_eq!(d.withdraw("a.b", end), 3);
        for t in [second, unknown, other] {
            assert_eq!(t.join().unwrap(), Err(RequestError::Withdrawn));
        }
    }

    #[test]
    fn a_thread_works_for_one_process_at_a_time() {
        assert_eq!(asker("a.b"), None);
        let a = asking_for("a.b", 1);
        assert_eq!((asker("a.b"), asker("c.d")), (Some(1), None));
        {
            let _b = asking_for("c.d", 2);
            assert_eq!((asker("a.b"), asker("c.d")), (None, Some(2)));
            assert_eq!(thread::spawn(|| asker("c.d")).join().unwrap(), None);
        }
        assert_eq!(asker("a.b"), Some(1));
        drop(a);
        assert_eq!(asker("a.b"), None);
    }

    fn all_alive() -> Dialogs {
        Dialogs::new(Box::new(|_| true))
    }

    /// The managers that poll now, which a location choice from an
    /// indicator passes the foreground to: live ones only.
    #[test]
    fn hosts_are_the_live_pollers() {
        let d = Arc::new(Dialogs::new(Box::new(|pid| pid != 9)));
        assert!(d.hosts().is_empty());
        let polls: Vec<_> = [7, 9]
            .into_iter()
            .map(|pid| {
                let d = d.clone();
                thread::spawn(move || d.wait(pid, Duration::from_millis(500)))
            })
            .collect();
        let end = Instant::now() + Duration::from_secs(5);
        while d.hosts().is_empty() && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(d.hosts(), vec![7]);
        for p in polls {
            p.join().unwrap();
        }
        assert!(d.hosts().is_empty());
    }

    /// A requester gets the choice of the manager that took the dialog,
    /// with the time until it was shown.
    #[test]
    fn request_is_answered_by_the_holder() {
        let d = Arc::new(all_alive());
        let d2 = d.clone();
        let req =
            thread::spawn(move || d2.request("com.example.cam", camera(), Duration::from_secs(10)));
        let (cancelled, c) = d.wait(500, Duration::from_secs(5));
        let c = c.unwrap();
        assert!(cancelled.is_empty());
        assert_eq!(c.package, "com.example.cam");
        assert_eq!(c.body, camera());
        // Another process may not answer or report it.
        assert_eq!(
            d.finish(501, c.id, choice::ALLOW),
            Err(ReportError::Unknown)
        );
        assert_eq!(d.shown(501, c.id), Err(ReportError::Unknown));
        let (_, shown) = d.shown(500, c.id).unwrap();
        assert!(shown > 0);
        assert_eq!(d.finish(500, c.id, 9), Err(ReportError::InvalidChoice));
        d.finish(500, c.id, choice::ALLOW_ONCE).unwrap();
        let out = req.join().unwrap().unwrap();
        assert_eq!(out.choice, choice::ALLOW_ONCE);
        assert_eq!(out.shown_us, shown);
        assert!(d.is_empty());
        // A finished dialog cannot be answered again.
        assert_eq!(d.finish(500, c.id, choice::DENY), Err(ReportError::Unknown));
    }

    /// Without a manager the request fails once the host wait (or its own
    /// timeout) is over, and the no-host handler ran.
    #[test]
    fn no_manager_means_no_host() {
        let d = all_alive();
        let started = Arc::new(AtomicU32::new(0));
        let s2 = started.clone();
        d.set_no_host_handler(Box::new(move |_| {
            s2.fetch_add(1, Ordering::SeqCst);
        }));
        let t = Instant::now();
        let r = d.request("a.b", camera(), Duration::from_millis(300));
        assert_eq!(r, Err(RequestError::NoHost));
        assert!(t.elapsed() >= Duration::from_millis(300));
        assert_eq!(started.load(Ordering::SeqCst), 1);
        assert!(d.is_empty());
    }

    /// A manager that just polled counts as present: no second start.
    #[test]
    fn a_polling_manager_is_not_started_again() {
        let d = Arc::new(all_alive());
        let started = Arc::new(AtomicU32::new(0));
        let s2 = started.clone();
        d.set_no_host_handler(Box::new(move |_| {
            s2.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(d.wait(1, Duration::ZERO), (vec![], None));
        d.post("a.b", crash(), CRASH_TTL);
        assert_eq!(started.load(Ordering::SeqCst), 0);
    }

    /// A manager that ended with its poll in flight neither takes the
    /// dialog nor counts as present: the request asks for a manager again.
    #[test]
    fn a_dead_poller_takes_nothing_and_a_manager_is_asked_for_again() {
        let alive = Arc::new(AtomicBool::new(true));
        let a2 = alive.clone();
        let d = Arc::new(Dialogs::new(Box::new(move |pid| {
            pid != 20 || a2.load(Ordering::SeqCst)
        })));
        let asks = Arc::new(AtomicU32::new(0));
        let s2 = asks.clone();
        d.set_no_host_handler(Box::new(move |_| {
            s2.fetch_add(1, Ordering::SeqCst);
        }));
        let d2 = d.clone();
        let poller = thread::spawn(move || d2.wait(20, Duration::from_secs(10)));
        thread::sleep(Duration::from_millis(50));
        alive.store(false, Ordering::SeqCst);
        let d3 = d.clone();
        let req = thread::spawn(move || d3.request("a.b", camera(), Duration::from_millis(3500)));
        assert_eq!(poller.join().unwrap(), (vec![], None));
        assert_eq!(req.join().unwrap(), Err(RequestError::NoHost));
        // Asked again once the ended poll no longer counts as present.
        assert!(
            asks.load(Ordering::SeqCst) >= 1,
            "{}",
            asks.load(Ordering::SeqCst)
        );
    }

    /// The requester's deadline cancels a shown dialog; the holder learns
    /// it in its next answer.
    #[test]
    fn timeout_cancels_the_shown_dialog() {
        let d = Arc::new(all_alive());
        let d2 = d.clone();
        let req = thread::spawn(move || d2.request("a.b", camera(), Duration::from_millis(400)));
        let (_, c) = d.wait(7, Duration::from_secs(5));
        let id = c.unwrap().id;
        assert_eq!(req.join().unwrap(), Err(RequestError::TimedOut));
        let t = Instant::now();
        let (cancelled, next) = d.wait(7, Duration::from_secs(5));
        assert!(t.elapsed() < Duration::from_secs(1));
        assert_eq!((cancelled, next), (vec![id], None));
        assert_eq!(d.finish(7, id, choice::DENY), Err(ReportError::Unknown));
    }

    /// When the holder's process ends, another manager gets the dialog.
    #[test]
    fn a_dead_holder_gives_the_dialog_back() {
        let alive = Arc::new(AtomicBool::new(true));
        let a2 = alive.clone();
        let d = Arc::new(Dialogs::new(Box::new(move |pid| {
            pid != 10 || a2.load(Ordering::SeqCst)
        })));
        let d2 = d.clone();
        let req = thread::spawn(move || d2.request("a.b", camera(), Duration::from_secs(10)));
        let first = d.wait(10, Duration::from_secs(5)).1.unwrap();
        assert_eq!(d.wait(11, Duration::from_millis(50)).1, None);
        alive.store(false, Ordering::SeqCst);
        let again = d.wait(11, Duration::from_secs(5)).1.unwrap();
        assert_eq!(again.id, first.id);
        d.finish(11, again.id, choice::DENY).unwrap();
        assert_eq!(req.join().unwrap().unwrap().choice, choice::DENY);
    }

    /// Posted dialogs are shown in order, end with their choice and expire
    /// when no one takes them.
    #[test]
    fn posted_dialogs_end_with_the_choice_or_expire() {
        let d = all_alive();
        let a = d.post("a.b", crash(), CRASH_TTL);
        let b = d.post("c.d", crash(), Duration::from_millis(30));
        let got = d.wait(3, Duration::ZERO).1.unwrap();
        assert_eq!(got.id, a);
        d.finish(3, a, choice::CRASH_OPEN_AGAIN).unwrap();
        thread::sleep(Duration::from_millis(60));
        assert_eq!(d.wait(3, Duration::ZERO).1, None);
        assert!(d.is_empty(), "{b} expired");
    }

    /// A picker is answered with paths, in the number it accepts, or
    /// dismissed; a plain PICKED without paths is refused.
    #[test]
    fn a_picker_returns_the_chosen_paths() {
        let d = Arc::new(all_alive());
        let body = DialogBody::FilePicker(FilePickerDialog {
            mode: PickerMode::Open,
            mime_types: vec![],
            patterns: vec![],
            multiple: false,
            suggested_name: String::new(),
            initial_dir: String::new(),
        });
        let d2 = d.clone();
        let b2 = body.clone();
        let req = thread::spawn(move || d2.request("a.b", b2, Duration::from_secs(10)));
        let c = d.wait(5, Duration::from_secs(5)).1.unwrap();
        assert_eq!(c.body, body);
        assert_eq!(
            d.finish(5, c.id, choice::PICKED),
            Err(ReportError::InvalidChoice)
        );
        assert_eq!(
            d.finish_picked(5, c.id, vec!["a".into(), "b".into()]),
            Err(ReportError::InvalidChoice)
        );
        assert_eq!(
            d.finish_picked(6, c.id, vec!["a".into()]),
            Err(ReportError::Unknown)
        );
        d.finish_picked(5, c.id, vec![r"C:\x\a.txt".into()])
            .unwrap();
        let out = req.join().unwrap().unwrap();
        assert_eq!(out.choice, choice::PICKED);
        assert_eq!(out.paths, vec![r"C:\x\a.txt".to_string()]);
        // Paths are refused for other dialogs.
        let d2 = d.clone();
        let req = thread::spawn(move || d2.request("a.b", camera(), Duration::from_secs(10)));
        let c = d.wait(5, Duration::from_secs(5)).1.unwrap();
        assert_eq!(
            d.finish_picked(5, c.id, vec!["a".into()]),
            Err(ReportError::InvalidChoice)
        );
        d.finish(5, c.id, choice::DENY).unwrap();
        assert!(req.join().unwrap().unwrap().paths.is_empty());
    }

    #[test]
    fn stop_releases_everyone() {
        let d = Arc::new(all_alive());
        let d2 = d.clone();
        let req = thread::spawn(move || d2.request("a.b", camera(), Duration::from_secs(60)));
        let d3 = d.clone();
        let mgr = thread::spawn(move || {
            let first = d3.wait(4, Duration::from_secs(60));
            (first, d3.wait(4, Duration::from_secs(60)))
        });
        thread::sleep(Duration::from_millis(100));
        d.stop();
        assert_eq!(req.join().unwrap(), Err(RequestError::Stopped));
        let (first, second) = mgr.join().unwrap();
        assert!(first.1.is_some());
        assert_eq!(second, (vec![], None));
    }
}
