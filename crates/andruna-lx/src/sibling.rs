//! The other processes of the same app (ADR 0262).
//!
//! On Android the processes of an app have one uid, so each may signal the
//! others and read what `/proc` says of them. sysd starts them all, so none
//! is another's child. They find each other through a table in memory that
//! only the app's processes can open ([`crate::sys::sibling`]): each enters
//! its pid and its command line there ([`join`]) and takes the signals sent
//! to it from there.
//!
//! A signal goes to the process itself, which queues it as one sent from
//! inside ([`crate::signal::queue_process`]): handlers, masks and default
//! actions are its own. `SIGKILL` ends the process at once when Windows lets
//! this process do so, also when it hangs, and through the table otherwise.
//!
//! # Deviations from Linux
//!
//! - `kill(0, ...)` and `kill(-group, ...)` do not reach siblings: on
//!   Android they are in the zygote's group, here each has its own.
//! - At most [`MAIL`] signals wait for a process that does not take them;
//!   one more is `EAGAIN`.

use std::sync::OnceLock;

use crate::errno::{Errno, SysResult};
use crate::linux::signal::{SIGCONT, SIGKILL, SIGRTMIN, SigInfo};
use crate::process::ArgArea;
use crate::sys::sibling::{Bell, Shared, resume, terminate};

/// More than sysd lets run at once (`ProcessLimits::total`).
const SLOTS: usize = 64;
/// Signals that wait for a process.
const MAIL: usize = 8;
/// Android's longest process name is shorter.
const CMDLINE: usize = 256;

#[repr(C)]
#[derive(Clone, Copy)]
struct Slot {
    /// 0: free.
    pid: u32,
    uid: u32,
    gid: u32,
    comm_len: u32,
    comm: [u8; 16],
    cmdline_len: u32,
    mail_len: u32,
    cmdline: [u8; CMDLINE],
    /// Where the command line is in the process's memory
    /// ([`ArgArea`]); zeros when it is not known.
    args: [u64; 3],
    mail: [SigInfo; MAIL],
}

const _: () = {
    assert!(size_of::<Slot>() == 64 + CMDLINE + MAIL * size_of::<SigInfo>());
    assert!(core::mem::offset_of!(Slot, cmdline) == 40);
    assert!(core::mem::offset_of!(Slot, args) == 40 + CMDLINE);
    assert!(core::mem::offset_of!(Slot, mail) == 64 + CMDLINE);
};

/// All zeros is an empty table, and any bits are a valid one: lengths are
/// checked where they are used.
#[repr(C)]
struct Table {
    slots: [Slot; SLOTS],
}

/// What is known of a sibling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub pid: u32,
    pub uid: u32,
    pub gid: u32,
    pub comm: Vec<u8>,
    pub cmdline: Vec<u8>,
}

struct Siblings {
    scope: String,
    table: Shared<Table>,
}

static SIBLINGS: OnceLock<Siblings> = OnceLock::new();

fn part(bytes: &[u8], len: u32) -> Vec<u8> {
    bytes[..(len as usize).min(bytes.len())].to_vec()
}

impl Siblings {
    fn bell(&self, pid: u32) -> String {
        format!("andruna-process-{}-{pid}", self.scope)
    }

    fn alive(&self, pid: u32) -> bool {
        Bell::open(&self.bell(pid)).is_some()
    }

    /// Writes what `/proc/<pid>` tells of this process, in its own slot or
    /// a free one (of a process that ended). `ENOSPC` when there is none.
    /// At its `first` entry a slot with its pid is of an ended process whose
    /// pid Windows gave again: the signals in it were not for this one.
    fn enter(&self, first: bool) -> SysResult<()> {
        let me = crate::process::getpid() as u32;
        let (uid, gid) = (crate::process::uid(), crate::process::gid());
        let comm = crate::fs::proc::thread_name(me);
        let mut cmdline = crate::process::cmdline();
        cmdline.truncate(CMDLINE);
        self.table.with(|t| {
            let at = t
                .slots
                .iter()
                .position(|s| s.pid == me)
                .or_else(|| {
                    t.slots
                        .iter()
                        .position(|s| s.pid == 0 || !self.alive(s.pid))
                })
                .ok_or(Errno::ENOSPC)?;
            let s = &mut t.slots[at];
            if first || s.pid != me {
                s.mail_len = 0;
            }
            s.pid = me;
            s.uid = uid;
            s.gid = gid;
            s.comm_len = comm.len().min(s.comm.len()) as u32;
            s.comm[..s.comm_len as usize].copy_from_slice(&comm[..s.comm_len as usize]);
            s.cmdline_len = cmdline.len() as u32;
            s.cmdline[..cmdline.len()].copy_from_slice(&cmdline);
            s.args = crate::process::arg_area()
                .map_or([0; 3], |a| [a.start, a.arg_end, a.env_end]);
            Ok(())
        })?
    }

    /// The signals that wait for this process.
    fn take(&self) -> Vec<SigInfo> {
        let me = crate::process::getpid() as u32;
        self.table
            .with(|t| {
                let Some(s) = t.slots.iter_mut().find(|s| s.pid == me) else {
                    return Vec::new();
                };
                let n = (s.mail_len as usize).min(MAIL);
                s.mail_len = 0;
                s.mail[..n].to_vec()
            })
            .unwrap_or_default()
    }

    fn views(&self) -> Vec<View> {
        let me = crate::process::getpid() as u32;
        let slots: Vec<(View, [u64; 3])> = self
            .table
            .with(|t| {
                t.slots
                    .iter()
                    .filter(|s| s.pid != 0 && s.pid != me)
                    .map(|s| {
                        let v = View {
                            pid: s.pid,
                            uid: s.uid,
                            gid: s.gid,
                            comm: part(&s.comm, s.comm_len),
                            cmdline: part(&s.cmdline, s.cmdline_len),
                        };
                        (v, s.args)
                    })
                    .collect()
            })
            .unwrap_or_default();
        slots
            .into_iter()
            .filter(|(v, _)| self.alive(v.pid))
            .map(|(mut v, [start, arg_end, env_end])| {
                // As it is now: `Process.setArgV0` writes over it after the
                // last call that comes by here.
                let area = ArgArea {
                    start,
                    arg_end,
                    env_end,
                };
                if let Some(now) = crate::process::cmdline_of(v.pid, area) {
                    v.cmdline = now;
                }
                v
            })
            .collect()
    }

    /// Leaves `info` for the process `pid` and wakes it.
    fn post(&self, pid: u32, info: SigInfo) -> SysResult<()> {
        let bell = Bell::open(&self.bell(pid)).ok_or(Errno::ESRCH)?;
        self.table.with(|t| {
            let s = t
                .slots
                .iter_mut()
                .find(|s| s.pid == pid)
                .ok_or(Errno::ESRCH)?;
            let n = (s.mail_len as usize).min(MAIL);
            // Standard signals do not queue: one instance at most.
            if info.si_signo < SIGRTMIN && s.mail[..n].iter().any(|i| i.si_signo == info.si_signo) {
                return Ok(());
            }
            if n == MAIL {
                return Err(Errno::EAGAIN);
            }
            s.mail[n] = info;
            s.mail_len = n as u32 + 1;
            Ok(())
        })??;
        bell.ring();
        Ok(())
    }

    fn kill(&self, pid: u32, info: SigInfo) -> SysResult<()> {
        match info.si_signo {
            SIGKILL => {
                let code = crate::signal::signal_exit_code(SIGKILL);
                terminate(pid, code).or_else(|_| self.post(pid, info))
            }
            SIGCONT => {
                // Every thread of a stopped process is suspended, also the
                // one that takes its signals. One that runs is not changed.
                resume(pid)?;
                self.post(pid, info)
            }
            _ => self.post(pid, info),
        }
    }
}

/// Makes this process known to the others of the app `scope` (its package)
/// and starts to take the signals they send. Once; later calls do nothing.
pub fn join(scope: &str) -> SysResult<()> {
    if SIBLINGS.get().is_some() {
        return Ok(());
    }
    // A name of a Windows object: no path separators.
    let scope = scope.replace('\\', "_");
    // SAFETY: `Table` is integers and arrays of them, valid for any bits,
    // and the name says its layout's version.
    let table = unsafe { Shared::open(&format!("andruna-processes-2-{scope}")) }?;
    let s = Siblings { scope, table };
    // Before the entry, which says that the process lives.
    let bell = Bell::create(&s.bell(crate::process::getpid() as u32))?;
    s.enter(true)?;
    if SIBLINGS.set(s).is_err() {
        return Ok(());
    }
    std::thread::Builder::new()
        .name("andruna-siblings".into())
        .spawn(move || {
            while bell.wait() {
                for i in SIBLINGS.get().map(Siblings::take).unwrap_or_default() {
                    if (1..=crate::linux::signal::SIGRTMAX).contains(&i.si_signo) {
                        crate::signal::queue_process(i);
                    }
                }
            }
        })
        .map(drop)
        .map_err(|_| Errno::EAGAIN)
}

/// The main thread's name changed, or where the command line is.
pub(crate) fn renamed() {
    if let Some(s) = SIBLINGS.get() {
        let _ = s.enter(false);
    }
}

/// The app's other processes.
pub fn views() -> Vec<View> {
    SIBLINGS.get().map(Siblings::views).unwrap_or_default()
}

/// The sibling `pid`, if there is one.
pub fn view(pid: u32) -> Option<View> {
    views().into_iter().find(|v| v.pid == pid)
}

/// Sends `sig` to the sibling `pid`, or to all of them (`None`); returns how
/// many there are. Signal 0 only counts.
pub(crate) fn kill(pid: Option<u32>, info: SigInfo) -> SysResult<usize> {
    let Some(s) = SIBLINGS.get() else {
        return Ok(0);
    };
    let all: Vec<u32> = s
        .views()
        .into_iter()
        .map(|v| v.pid)
        .filter(|p| pid.is_none_or(|w| w == *p))
        .collect();
    if info.si_signo == 0 {
        return Ok(all.len());
    }
    let mut reached = 0;
    let mut failed = None;
    for p in all {
        match s.kill(p, info) {
            Ok(()) => reached += 1,
            // It ended meanwhile.
            Err(Errno::ESRCH) => {}
            Err(e) => failed = Some(e),
        }
    }
    match failed {
        Some(e) if reached == 0 => Err(e),
        _ => Ok(reached),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(scope: &str) -> Siblings {
        // SAFETY: as in `join`.
        let table = unsafe { Shared::open(&format!("andruna-processes-test-{scope}")) }.unwrap();
        Siblings {
            scope: scope.to_string(),
            table,
        }
    }

    #[test]
    fn a_process_does_not_get_the_signals_of_an_ended_one_with_its_pid() {
        let me = crate::process::getpid() as u32;
        let s = table(&format!("again-{me}"));
        let _bell = Bell::create(&s.bell(me)).unwrap();
        s.enter(true).unwrap();
        let info = SigInfo {
            si_signo: crate::linux::signal::SIGTERM,
            ..Default::default()
        };
        s.post(me, info).unwrap();
        // A change of name keeps what waits; the next process does not.
        s.enter(false).unwrap();
        assert_eq!(s.take().len(), 1);
        s.post(me, info).unwrap();
        s.enter(true).unwrap();
        assert!(s.take().is_empty());
    }
}
