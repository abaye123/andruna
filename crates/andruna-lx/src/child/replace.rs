//! `execve` outside a `vfork` child (ADR 0225, amendment of 2026-12-24):
//! `env`, `nice`, `nohup` and the like change something about themselves
//! and become another program.
//!
//! A Windows process cannot become another program, but its parent sees
//! little of it: the pid it knows, when it ends and how. So the program
//! runs in a process of its own, as a child's does, and this process stays
//! in its place without running any more of its own code: it keeps no
//! descriptor open, ends with the program's status, and takes the program
//! with it when it is ended itself.

use super::{exec, spawn, vfork};
use crate::errno::{Errno, SysResult};
use crate::sys::child as os;

/// `execve` of a program's own process; returns only when it fails.
///
/// # Safety
///
/// `argv` and `envp` are null or arrays of strings.
pub(super) unsafe fn execve(path: &[u8], argv: usize, envp: usize) -> SysResult<i64> {
    // An app's process has its windows and services, which no other
    // program takes over. Other threads would have to end first.
    if !crate::process::is_child_program() || crate::signal::other_threads() {
        return Err(Errno::ENOSYS);
    }
    // SAFETY: contract.
    let argv = unsafe { vfork::strings(argv) }?;
    // SAFETY: contract.
    let envp = unsafe { vfork::strings(envp) }?;
    let program = exec::resolve(&crate::fs::getcwd(), path, argv, super::target_sdk())?;
    let job = os::Job::new()?;
    let process = spawn::start(&vfork::Build::of_process(), program, envp, Some(&job))?;
    // The program has its own descriptors: whoever reads what it writes
    // sees the end when it closes them, not when this process ends.
    os::forget_std_error();
    let _ = crate::fd::FDS.close_range(0, u32::MAX, 0);
    let code = process.wait();
    // What the program started and left running goes on without it.
    job.release();
    super::flush_pipes();
    crate::sys::thread::terminate_process(code)
}
