//! The child process's side (ADR 0225): `andruna-app --child <handle>`
//! reads its start record and sets lx up as its parent's `execve` asked,
//! before the program runs.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::Arc;

use super::start::{ChildStart, FdHow};
use crate::errno::Errno;
use crate::fd::{FDS, OpenFile};
use crate::linux::fcntl::{AT_FDCWD, O_CLOEXEC, O_CREAT, O_EXCL, O_TRUNC, SEEK_SET};
use crate::linux::signal::{KernelSigaction, SIG_IGN, SIGKILL, SIGSTOP, sigbit};
use crate::sys::child as os;

/// The program to run, as the start record names it.
#[derive(Debug)]
pub struct Adopted {
    /// Its Windows path.
    pub exe: PathBuf,
    pub argv: Vec<Vec<u8>>,
    pub envp: Vec<Vec<u8>>,
    /// The loader's library directories.
    pub search: Vec<PathBuf>,
}

/// The largest start record read (a corrupt length is refused).
const RECORD_MAX: usize = 64 << 20;

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn path(w: &[u16]) -> PathBuf {
    PathBuf::from(OsString::from_wide(w))
}

/// Reads the start record from the inherited pipe `handle` (hexadecimal,
/// from the command line) and sets lx up for the program: ids, umask,
/// process group, mounts, properties, target SDK, descriptors, working
/// directory, ignored signals and the initial signal mask.
pub fn adopt(handle: &str) -> Result<Adopted, String> {
    let v = u64::from_str_radix(handle, 16).map_err(|_| format!("bad handle {handle}"))?;
    // SAFETY: the parent made this handle inheritable for this process
    // alone and named it on the command line; nothing else owns it.
    let h = unsafe { os::adopt_handle(v) };
    let mut len = [0u8; 4];
    read_exact(&h, &mut len)?;
    let n = u32::from_le_bytes(len) as usize;
    if n > RECORD_MAX {
        return Err(format!("start record of {n} bytes"));
    }
    let mut rec = vec![0u8; n];
    read_exact(&h, &mut rec)?;
    drop(h);
    let s = ChildStart::decode(&rec).map_err(|_| "malformed start record".to_string())?;
    apply(&s)?;
    crate::process::set_child_program();
    Ok(Adopted {
        exe: path(&s.exe),
        search: s.search.iter().map(|d| path(d)).collect(),
        argv: s.argv,
        envp: s.envp,
    })
}

fn read_exact(h: &crate::sys::OwnedHandle, buf: &mut [u8]) -> Result<(), String> {
    let mut off = 0;
    while off < buf.len() {
        match os::read(h.raw(), &mut buf[off..]) {
            Ok(0) => return Err("start record cut short".into()),
            Ok(k) => off += k,
            Err(e) => return Err(format!("start record: errno {}", e.0)),
        }
    }
    Ok(())
}

fn apply(s: &ChildStart) -> Result<(), String> {
    crate::process::set_ids(s.uid, s.gid);
    crate::fs::umask(s.umask);
    crate::process::set_group(s.pgid, s.sid);
    {
        let mut m = crate::util::write(&crate::fs::mount::MOUNTS);
        for (linux, dirs) in &s.mounts {
            let dirs: Vec<PathBuf> = dirs.iter().map(|d| path(d)).collect();
            let refs: Vec<&std::path::Path> = dirs.iter().map(PathBuf::as_path).collect();
            m.add_search(&lossy(linux), &refs)
                .map_err(|e| format!("mount {}: errno {}", lossy(linux), e.0))?;
        }
    }
    let props: Vec<(String, String)> = s
        .properties
        .iter()
        .map(|(k, v)| (lossy(k), lossy(v)))
        .collect();
    let refs: Vec<(&str, &str)> = props
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    crate::properties::define(&refs);
    super::set_target_sdk(s.target_sdk);
    if s.handles_enabled {
        crate::handles::enable();
    }
    if s.through {
        crate::inet::through::require();
    }
    if !s.sockets.is_empty() {
        crate::socket::join(&lossy(&s.sockets));
    }
    descriptors(s)?;
    crate::fs::set_cwd(&lossy(&s.cwd)).map_err(|e| format!("cwd: errno {}", e.0))?;
    for sig in 1..=crate::linux::signal::SIGRTMAX {
        if s.ignored & sigbit(sig) != 0 && sig != SIGKILL && sig != SIGSTOP {
            let ign = KernelSigaction {
                handler: SIG_IGN,
                ..KernelSigaction::default()
            };
            let _ = crate::signal::sigaction(sig, Some(ign), 8);
        }
    }
    crate::process::set_initial_mask(s.mask);
    Ok(())
}

/// Installs the descriptors at their numbers. Descriptors with the same
/// handle (or the same reopened path) were one description in the parent
/// and are one here.
fn descriptors(s: &ChildStart) -> Result<(), String> {
    let mut made: Vec<(FdHow, Arc<OpenFile>)> = Vec::new();
    for spec in &s.fds {
        let existing = made
            .iter()
            .find(|(h, _)| *h == spec.how)
            .map(|(_, f)| f.clone());
        let file = match existing {
            Some(f) => f,
            None => {
                let f = open(&spec.how).map_err(|e| format!("fd {}: errno {}", spec.fd, e.0))?;
                made.push((spec.how.clone(), f.clone()));
                f
            }
        };
        FDS.install(spec.fd, file, false)
            .map_err(|e| format!("fd {}: errno {}", spec.fd, e.0))?;
        if spec.fd == 2
            && let FdHow::File { handle, .. } | FdHow::Stream { handle, .. } = spec.how
        {
            // Host diagnostics (the loader's) go where the program's
            // standard error goes.
            os::set_std_error(windows::Win32::Foundation::HANDLE(
                handle as usize as *mut core::ffi::c_void,
            ));
        }
    }
    Ok(())
}

fn open(how: &FdHow) -> Result<Arc<OpenFile>, Errno> {
    match how {
        FdHow::File {
            handle,
            flags,
            path,
            pos,
        } => {
            // SAFETY: the parent duplicated the handle into this process
            // for this descriptor alone.
            let h = unsafe { os::adopt_handle(*handle) };
            let ops = crate::fs::file::RegularFile::with_path(h, path.clone());
            let f = Arc::new(OpenFile::new(Box::new(ops), *flags));
            f.seek(*pos as i64, SEEK_SET)?;
            Ok(f)
        }
        FdHow::Stream { handle, flags } => {
            // SAFETY: as above.
            let h = unsafe { os::adopt_handle(*handle) };
            let ops = crate::fs::stream::HostStream::owning(h);
            Ok(Arc::new(OpenFile::new(Box::new(ops), *flags)))
        }
        FdHow::Open { path, flags } => {
            // Opened again: without creating or truncating anything.
            let flags = flags & !(O_CREAT | O_EXCL | O_TRUNC | O_CLOEXEC);
            let fd = crate::fs::openat(AT_FDCWD, path, flags, 0)?;
            let (f, _) = FDS.take(fd)?;
            Ok(f)
        }
    }
}
