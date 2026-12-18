//! How a child ended, in the forms Linux reports it: the `wait4` status
//! word, and the `si_code`/`si_status` of `waitid` and `SIGCHLD`.

use crate::linux::signal::{SIGCHLD, SIGKILL, SigInfo};
use crate::signal::{ExitStatus, decode_exit_code};

/// `wait4` / `waitid` options.
pub const WNOHANG: i32 = 1;
/// `WUNTRACED` (`wait4`) and `WSTOPPED` (`waitid`).
pub const WUNTRACED: i32 = 2;
pub const WEXITED: i32 = 4;
pub const WCONTINUED: i32 = 8;
pub const WNOWAIT: i32 = 0x0100_0000;
/// `__WNOTHREAD`, `__WALL` and `__WCLONE`: accepted, they change nothing
/// for children that are processes.
pub const WLINUX: i32 = 0x2000_0000 | 0x4000_0000 | 0x8000_0000_u32 as i32;

/// `waitid` id types.
pub const P_ALL: i32 = 0;
pub const P_PID: i32 = 1;
pub const P_PGID: i32 = 2;
pub const P_PIDFD: i32 = 3;

/// `si_code` of `SIGCHLD` and `waitid`.
pub const CLD_EXITED: i32 = 1;
pub const CLD_KILLED: i32 = 2;
pub const CLD_DUMPED: i32 = 3;

/// How a child process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// `exit_group(code)`.
    Exited(u8),
    /// Ended by a signal (`core`: its default action dumps core).
    Signaled { sig: i32, core: bool },
}

impl End {
    /// The end a Windows exit code stands for. A child's lx encodes a
    /// signal death in its exit code ([`crate::signal::signal_exit_code`]);
    /// any other Windows status (a fault in host code, a forced end from
    /// outside) has no Linux form and is reported as `SIGKILL`, which is
    /// what such an end looks like to a Linux parent.
    pub fn from_exit_code(code: u32) -> Self {
        match decode_exit_code(code) {
            ExitStatus::Exited(c) => End::Exited(c),
            ExitStatus::Signaled { sig, core } => End::Signaled { sig, core },
            ExitStatus::Other(_) => End::Signaled {
                sig: SIGKILL,
                core: false,
            },
        }
    }

    /// The status word of `wait4` (`WIFEXITED`, `WEXITSTATUS`,
    /// `WIFSIGNALED`, `WTERMSIG`, `WCOREDUMP`).
    pub fn wait_status(self) -> i32 {
        match self {
            End::Exited(c) => i32::from(c) << 8,
            End::Signaled { sig, core } => (sig & 0x7f) | if core { 0x80 } else { 0 },
        }
    }

    /// `si_code` and `si_status` of `waitid` and `SIGCHLD`.
    pub fn cld(self) -> (i32, i32) {
        match self {
            End::Exited(c) => (CLD_EXITED, i32::from(c)),
            End::Signaled { sig, core } => (if core { CLD_DUMPED } else { CLD_KILLED }, sig),
        }
    }
}

/// The `siginfo_t` of a child's end: `si_pid`, `si_uid`, `si_status`, and
/// the CPU times in clock ticks.
pub fn chld_info(pid: i32, uid: u32, end: End, utime: u64, stime: u64) -> SigInfo {
    let (code, status) = end.cld();
    let mut i = SigInfo {
        si_signo: SIGCHLD,
        si_code: code,
        ..SigInfo::default()
    };
    i.fields[0] = u64::from(pid as u32) | (u64::from(uid) << 32);
    i.fields[1] = u64::from(status as u32);
    i.fields[2] = utime;
    i.fields[3] = stime;
    i
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::signal::{SIGSEGV, SIGTERM};
    use crate::signal::signal_exit_code;

    #[test]
    fn exit_statuses_are_linux_wait_words() {
        assert_eq!(End::Exited(0).wait_status(), 0);
        assert_eq!(End::Exited(1).wait_status(), 0x100);
        assert_eq!(End::Exited(255).wait_status(), 0xff00);
        let killed = End::Signaled {
            sig: SIGKILL,
            core: false,
        };
        assert_eq!(killed.wait_status(), 9);
        let segv = End::Signaled {
            sig: SIGSEGV,
            core: true,
        };
        assert_eq!(segv.wait_status(), 0x8b);
        // WIFEXITED(s) == ((s & 0x7f) == 0); WEXITSTATUS(s) == (s >> 8) & 0xff.
        let s = End::Exited(42).wait_status();
        assert_eq!(s & 0x7f, 0);
        assert_eq!((s >> 8) & 0xff, 42);
    }

    #[test]
    fn exit_codes_decode_to_ends() {
        assert_eq!(End::from_exit_code(0), End::Exited(0));
        assert_eq!(End::from_exit_code(127), End::Exited(127));
        assert_eq!(
            End::from_exit_code(signal_exit_code(SIGTERM)),
            End::Signaled {
                sig: SIGTERM,
                core: false
            }
        );
        assert_eq!(
            End::from_exit_code(signal_exit_code(SIGSEGV)),
            End::Signaled {
                sig: SIGSEGV,
                core: true
            }
        );
        // An access violation in host code has no Linux form.
        assert_eq!(
            End::from_exit_code(0xC000_0005),
            End::Signaled {
                sig: SIGKILL,
                core: false
            }
        );
    }

    #[test]
    fn sigchld_info_layout() {
        let i = chld_info(1234, 10_057, End::Exited(3), 7, 8);
        assert_eq!(i.si_signo, SIGCHLD);
        assert_eq!(i.si_code, CLD_EXITED);
        // SAFETY: `SigInfo` is a plain `repr(C)` value of 128 bytes.
        let b: [u8; 128] = unsafe { core::mem::transmute(i) };
        let int_at = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let long_at = |o: usize| i64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        // si_pid, si_uid, si_status, si_utime, si_stime (asm-generic/siginfo.h).
        assert_eq!(int_at(16), 1234);
        assert_eq!(int_at(20), 10_057);
        assert_eq!(int_at(24), 3);
        assert_eq!(long_at(32), 7);
        assert_eq!(long_at(40), 8);
        let k = chld_info(
            5,
            0,
            End::Signaled {
                sig: SIGSEGV,
                core: true,
            },
            0,
            0,
        );
        assert_eq!(k.si_code, CLD_DUMPED);
        assert_eq!(k.fields[1] as u32 as i32, SIGSEGV);
    }
}
