//! Starting a child's program in a new process (ADR 0225).
//!
//! The process is `andruna-app --child <handle>`: this process's own
//! executable, created by this process, so it has the same AppContainer
//! token and is in the same job. It is created suspended, gets the
//! child's descriptors as handles duplicated into it, then runs and reads
//! its start record ([`super::start`]) from the inherited pipe named on
//! its command line.

use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::exec::Program;
use super::start::{ChildStart, FdHow, FdSpec};
use super::table::{Child, State};
use super::vfork::Build;
use super::{End, pump};
use crate::errno::{Errno, SysResult};
use crate::fd::OpenFile;
use crate::linux::fcntl::SEEK_CUR;
use crate::linux::signal::{SIG_IGN, sigbit};
use crate::sys::child::{self as os, Job, Process};

/// How one description reaches the program; `None`: it does not.
fn describe(
    file: &Arc<OpenFile>,
    process: &Process,
    pid: i32,
    gone: &Arc<AtomicBool>,
) -> SysResult<Option<FdHow>> {
    let flags = file.get_fl();
    if let Some(f) = file.downcast::<crate::fs::file::RegularFile>() {
        let handle = process.duplicate_in(f.raw_handle())?;
        let pos = file.seek(0, SEEK_CUR).unwrap_or(0);
        return Ok(Some(FdHow::File {
            handle,
            flags,
            path: file.ops().path().unwrap_or_default(),
            pos,
        }));
    }
    if let Some(s) = file.downcast::<crate::fs::stream::HostStream>() {
        let handle = process.duplicate_in(s.raw_handle())?;
        return Ok(Some(FdHow::Stream { handle, flags }));
    }
    if let Some(p) = file.downcast::<crate::pipe::PipeEnd>() {
        let (r, w) = os::pipe()?;
        let handle = if p.is_write_end() {
            // The program writes, a pump here copies into the lx pipe.
            let h = process.duplicate_in(w.raw())?;
            drop(w);
            pump::from_child(pid, r, file.clone());
            h
        } else {
            // The program reads what a pump here copies from the lx pipe.
            let h = process.duplicate_in(r.raw())?;
            drop(r);
            pump::to_child(pid, file.clone(), w, gone.clone());
            h
        };
        return Ok(Some(FdHow::Stream { handle, flags }));
    }
    let reopen = file.downcast::<crate::fs::file::Directory>().is_some()
        || file.downcast::<crate::fs::dev::DevFile>().is_some();
    if reopen && let Some(path) = file.ops().path() {
        return Ok(Some(FdHow::Open { path, flags }));
    }
    Ok(None)
}

/// The descriptors the program gets: the child's without `FD_CLOEXEC`.
/// Descriptors of one description stay one description.
fn descriptors(
    b: &Build,
    process: &Process,
    pid: i32,
    gone: &Arc<AtomicBool>,
) -> SysResult<Vec<FdSpec>> {
    let mut seen: HashMap<usize, Option<FdHow>> = HashMap::new();
    let mut out = Vec::new();
    for (&fd, (file, cloexec)) in &b.fds {
        if *cloexec {
            continue;
        }
        let key = Arc::as_ptr(file) as usize;
        let how = match seen.get(&key) {
            Some(h) => h.clone(),
            None => {
                let h = describe(file, process, pid, gone)?;
                seen.insert(key, h.clone());
                h
            }
        };
        if let Some(how) = how {
            out.push(FdSpec { fd, how });
        }
    }
    Ok(out)
}

fn wide(p: &std::path::Path) -> Vec<u16> {
    p.as_os_str().encode_wide().collect()
}

/// Starts `program` for the child `b` with environment `envp`, in `job` if
/// one is given; returns the new process, whose id is the child's pid from
/// now on.
pub(super) fn start(
    b: &Build,
    program: Program,
    envp: Vec<Vec<u8>>,
    job: Option<&Job>,
) -> SysResult<Arc<Process>> {
    let app = std::env::current_exe().map_err(|_| Errno::ENOENT)?;
    let mut app_w = wide(&app);
    app_w.push(0);
    let (start_r, start_w) = os::pipe()?;
    os::set_inheritable(&start_r)?;
    let cmd = format!(
        "\"{}\" --child {:x}",
        app.display(),
        start_r.raw().0 as usize
    );
    let (process, thread) = os::create_suspended(&app_w, &cmd, start_r.raw())?;
    drop(start_r);
    let pid = process.pid as i32;
    let gone = Arc::new(AtomicBool::new(false));
    let fail = |process: &Process, e: Errno| {
        gone.store(true, Ordering::SeqCst);
        process.terminate(1);
        crate::waitq::notify();
        e
    };
    if let Some(job) = job {
        job.add(&process).map_err(|e| fail(&process, e))?;
    }
    let fds = descriptors(b, &process, pid, &gone).map_err(|e| fail(&process, e))?;
    let ignored = b
        .actions
        .iter()
        .fold(crate::signal::ignored_set(), |m, (&sig, a)| {
            if a.handler == SIG_IGN {
                m | sigbit(sig)
            } else {
                m & !sigbit(sig)
            }
        });
    let record = ChildStart {
        exe: program.windows.clone(),
        guest_exe: program.guest_path.clone(),
        argv: program.argv.clone(),
        envp,
        cwd: b.cwd.clone(),
        uid: crate::process::uid(),
        gid: crate::process::gid(),
        umask: b.umask,
        pgid: b.pgid,
        sid: b.sid,
        mask: b.mask,
        ignored,
        target_sdk: super::target_sdk(),
        handles_enabled: crate::handles::enabled(),
        sockets: crate::socket::scope().unwrap_or_default().into(),
        through: crate::inet::through::required(),
        mounts: crate::util::read(&crate::fs::mount::MOUNTS).all(),
        properties: crate::properties::defined()
            .into_iter()
            .map(|(k, v)| (k.into_bytes(), v.into_bytes()))
            .collect(),
        search: super::loader_search().iter().map(|p| wide(p)).collect(),
        fds,
    }
    .encode();
    let process = Arc::new(process);
    super::add(Child {
        pid,
        pgid: b.pgid,
        sid: b.sid,
        exe: program.guest_path,
        argv: program.argv,
        state: State::Running,
        times: (0, 0),
        process: Some(process.clone()),
    });
    let watched = process.clone();
    let watch_gone = gone.clone();
    let watcher = std::thread::Builder::new()
        .name(format!("lx-child-{pid}"))
        .spawn(move || {
            let code = watched.wait();
            watch_gone.store(true, Ordering::SeqCst);
            crate::waitq::notify();
            super::ended(pid, End::from_exit_code(code), watched.times());
        });
    if watcher.is_err() {
        super::forget(pid);
        return Err(fail(process.as_ref(), Errno::EAGAIN));
    }
    if let Err(e) = thread.resume() {
        // Forgotten first: the watcher then sends no SIGCHLD for it.
        super::forget(pid);
        return Err(fail(process.as_ref(), e));
    }
    // The record goes after the start: the pipe holds a few KiB only, and
    // the process reads it as it starts. If the process is already gone,
    // its end is reported as any other.
    let mut framed = (record.len() as u32).to_le_bytes().to_vec();
    framed.extend_from_slice(&record);
    let _ = os::write_all(start_w.raw(), &framed);
    drop(start_w);
    Ok(process)
}
