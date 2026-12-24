//! What `execve` may run and how (ADR 0225): the path, the policy that
//! decides whether the app may execute a file there, and the format of
//! the file (an ELF executable of this machine, or a `#!` script).

use std::ffi::OsString;
use std::io::Read;
use std::os::windows::ffi::OsStringExt;

use crate::errno::{Errno, SysResult};
use crate::fs::links;
use crate::fs::path::{LinuxPath, normalize};
use crate::util;

/// Interpreter scripts may name another script this many times
/// (Linux's `BINPRM_MAX_RECURSION`).
const MAX_SCRIPT_DEPTH: usize = 4;
/// The longest `#!` line Linux reads (`BINPRM_BUF_SIZE`).
const SHEBANG_MAX: usize = 256;

/// Where a program lives, as far as the policy is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The system's read-only trees (`/system`, `/apex`, `/vendor`, ...)
    /// and the app's installed code (`/data/app`): mounted read-only
    /// from Andruna's installation or the package.
    System,
    /// Shared storage (`/sdcard`, `/storage`, `/mnt`), mounted `noexec`
    /// on Android.
    Storage,
    /// Everything else: the app's own data and the rest of its tree.
    AppData,
}

/// The directories whose own mounts hold the system and the installed
/// package.
const SYSTEM_ROOTS: [&[u8]; 7] = [
    b"/system",
    b"/system_ext",
    b"/apex",
    b"/vendor",
    b"/product",
    b"/odm",
    b"/data/app",
];

fn under(path: &[u8], root: &[u8]) -> bool {
    path == root || (path.starts_with(root) && path.get(root.len()) == Some(&b'/'))
}

/// The place of `path`, given the mount point of the mount that holds it.
/// A system directory counts only through a mount of its own: under the
/// root mount (the app's writable tree) it is app data.
pub fn place(path: &[u8], mount_point: &[u8]) -> Place {
    if crate::fs::on_shared_storage(path) {
        return Place::Storage;
    }
    if mount_point != b"/" && SYSTEM_ROOTS.iter().any(|r| under(mount_point, r)) {
        return Place::System;
    }
    Place::AppData
}

/// Whether an app with `target_sdk` may execute a file in `place`
/// (0: not known, treated as the current version). Android lets apps
/// execute system programs and files of their installed package; files
/// they wrote themselves only up to target SDK 28 (from 29 on, SELinux
/// forbids executing app data, the "W^X" rule); never files on shared
/// storage, which is mounted `noexec`.
pub fn allowed(place: Place, target_sdk: i32) -> bool {
    match place {
        Place::System => true,
        Place::Storage => false,
        Place::AppData => (1..=28).contains(&target_sdk),
    }
}

/// The format of a file's first bytes.
#[derive(Debug, PartialEq, Eq)]
pub enum Format {
    /// An ELF executable for this machine.
    Elf,
    /// `#!interpreter [argument]`.
    Script {
        interpreter: Vec<u8>,
        argument: Option<Vec<u8>>,
    },
}

/// `e_machine` of this machine.
#[cfg(target_arch = "x86_64")]
const EM_NATIVE: u16 = 62;
#[cfg(target_arch = "aarch64")]
const EM_NATIVE: u16 = 183;

/// Reads the format from the first bytes `head` of a file; `ENOEXEC`
/// for anything else (another machine's ELF, 32-bit ELF, data), as Linux
/// reports.
pub fn format(head: &[u8]) -> SysResult<Format> {
    if head.starts_with(b"\x7fELF") {
        if head.len() < 20 || head[4] != 2 || head[5] != 1 {
            return Err(Errno::ENOEXEC);
        }
        let ty = u16::from_le_bytes([head[16], head[17]]);
        let machine = u16::from_le_bytes([head[18], head[19]]);
        // ET_EXEC or ET_DYN (position-independent executables).
        if !matches!(ty, 2 | 3) || machine != EM_NATIVE {
            return Err(Errno::ENOEXEC);
        }
        return Ok(Format::Elf);
    }
    if let Some(rest) = head.strip_prefix(b"#!") {
        let line = &rest[..rest
            .iter()
            .position(|&b| b == b'\n')
            .unwrap_or(rest.len())
            .min(SHEBANG_MAX - 2)];
        let line = trim(line);
        if line.is_empty() {
            return Err(Errno::ENOEXEC);
        }
        let split = line
            .iter()
            .position(|&b| b == b' ' || b == b'\t')
            .unwrap_or(line.len());
        let interpreter = line[..split].to_vec();
        // Linux passes the rest of the line as one argument.
        let argument = Some(trim(&line[split..]))
            .filter(|a| !a.is_empty())
            .map(<[u8]>::to_vec);
        return Ok(Format::Script {
            interpreter,
            argument,
        });
    }
    Err(Errno::ENOEXEC)
}

fn trim(b: &[u8]) -> &[u8] {
    let s = b
        .iter()
        .position(|&c| c != b' ' && c != b'\t')
        .unwrap_or(b.len());
    let e = b
        .iter()
        .rposition(|&c| c != b' ' && c != b'\t' && c != b'\r')
        .map_or(s, |i| i + 1);
    &b[s..e.max(s)]
}

/// A program ready to start.
#[derive(Debug)]
pub struct Program {
    /// The ELF file's Linux path (after interpreter scripts).
    pub guest_path: Vec<u8>,
    /// Its Windows path (not NUL-terminated).
    pub windows: Vec<u16>,
    /// The arguments (with the interpreter's in front for a script).
    pub argv: Vec<Vec<u8>>,
}

/// Resolves `path` (relative to `cwd`) for `execve` with `argv`: checks
/// the policy, reads the file's format and follows interpreter scripts.
pub fn resolve(cwd: &[u8], path: &[u8], argv: Vec<Vec<u8>>, target_sdk: i32) -> SysResult<Program> {
    let mut path = path.to_vec();
    let mut argv = argv;
    for _ in 0..=MAX_SCRIPT_DEPTH {
        let (linux, windows) = locate(cwd, &path, target_sdk)?;
        let head = read_head(&windows)?;
        match format(&head)? {
            Format::Elf => {
                return Ok(Program {
                    guest_path: linux.to_bytes(),
                    windows,
                    argv,
                });
            }
            Format::Script {
                interpreter,
                argument,
            } => {
                // argv[0] is replaced by the interpreter, its argument and
                // the script's path, as Linux does.
                let mut next = vec![interpreter.clone()];
                next.extend(argument);
                next.push(linux.to_bytes());
                next.extend(argv.into_iter().skip(1));
                argv = next;
                path = interpreter;
            }
        }
    }
    Err(Errno::ELOOP)
}

/// The Linux and Windows paths of an executable file at `path`, after the
/// checks of `execve`: a file of `/proc` and a directory are `EACCES`, and
/// the place must allow execution.
fn locate(cwd: &[u8], path: &[u8], target_sdk: i32) -> SysResult<(LinuxPath, Vec<u16>)> {
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    // The file a link leads to is what runs, and where it is decides.
    let mut linux = normalize(cwd, path)?;
    linux = links::follow(&linux, true)?.unwrap_or(linux);
    // A link of /proc to a file (`/proc/self/exe`, by which a program starts
    // itself again) stands for the file.
    if crate::fs::proc::is_proc(&linux)
        && let crate::fs::proc::Node::Link(target) = crate::fs::proc::lookup(&linux)?
        && target.starts_with(b"/")
    {
        linux = normalize(b"/", &target)?;
        linux = links::follow(&linux, true)?.unwrap_or(linux);
    }
    if crate::fs::proc::is_proc(&linux) {
        return Err(Errno::EACCES);
    }
    let bytes = linux.to_bytes();
    let st = crate::fs::fstatat(crate::linux::fcntl::AT_FDCWD, &bytes, 0)?;
    let kind = st.mode & crate::linux::stat::S_IFMT;
    if kind != crate::linux::stat::S_IFREG {
        return Err(Errno::EACCES);
    }
    let (windows, mount_point) = {
        let m = util::read(&crate::fs::mount::MOUNTS);
        let w = m.resolve(&linux)?;
        (w, m.mount_point_of(&linux).unwrap_or_else(|| b"/".to_vec()))
    };
    let place = place(&bytes, &mount_point);
    if !allowed(place, target_sdk) {
        return Err(Errno::EACCES);
    }
    // The app's own files need an execute bit, as on Linux; system
    // programs come from a tree that records no modes.
    if place == Place::AppData && st.mode & 0o111 == 0 {
        return Err(Errno::EACCES);
    }
    let mut windows = windows;
    windows.pop();
    Ok((linux, windows))
}

/// The first bytes of the file at `windows` (not NUL-terminated).
fn read_head(windows: &[u16]) -> SysResult<Vec<u8>> {
    let p = std::path::PathBuf::from(OsString::from_wide(windows));
    let mut f = std::fs::File::open(&p).map_err(|e| {
        e.raw_os_error()
            .map(|c| Errno::from_win32(c as u32))
            .unwrap_or(Errno::EIO)
    })?;
    let mut head = vec![0u8; SHEBANG_MAX];
    let mut n = 0;
    while n < head.len() {
        match f.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return Err(Errno::EIO),
        }
    }
    head.truncate(n);
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_programs_run_app_data_only_before_29_storage_never() {
        assert_eq!(place(b"/system/bin/getprop", b"/system/bin"), Place::System);
        assert_eq!(
            place(
                b"/apex/com.android.art/bin/dalvikvm",
                b"/apex/com.android.art"
            ),
            Place::System
        );
        assert_eq!(
            place(b"/data/app/cp0/lib/x86_64/libx.so", b"/data/app/cp0"),
            Place::System
        );
        // A system directory under the writable root mount is app data.
        assert_eq!(place(b"/system/bin/sh", b"/"), Place::AppData);
        assert_eq!(place(b"/data/user/0/p/files/tool", b"/"), Place::AppData);
        assert_eq!(
            place(b"/data/user/0/p/files/tool", b"/data/user/0/p"),
            Place::AppData
        );
        assert_eq!(place(b"/sdcard/Download/x", b"/sdcard"), Place::Storage);
        assert_eq!(place(b"/storage/emulated/0/x", b"/"), Place::Storage);
        // Prefixes are whole components.
        assert_eq!(place(b"/systemx/bin/a", b"/systemx"), Place::AppData);
        assert_eq!(place(b"/sdcardx/a", b"/"), Place::AppData);

        assert!(allowed(Place::System, 37));
        assert!(allowed(Place::System, 0));
        assert!(allowed(Place::AppData, 28));
        assert!(allowed(Place::AppData, 23));
        assert!(!allowed(Place::AppData, 29));
        assert!(!allowed(Place::AppData, 37));
        assert!(!allowed(Place::AppData, 0));
        assert!(!allowed(Place::Storage, 23));
    }

    fn elf(class: u8, ty: u16, machine: u16) -> Vec<u8> {
        let mut h = vec![0u8; 64];
        h[..4].copy_from_slice(b"\x7fELF");
        h[4] = class;
        h[5] = 1;
        h[16..18].copy_from_slice(&ty.to_le_bytes());
        h[18..20].copy_from_slice(&machine.to_le_bytes());
        h
    }

    /// A program started by a link is the one the link leads to: its place
    /// decides whether it may run, and it is `/proc/self/exe`.
    #[test]
    fn a_link_to_a_program_runs_the_program() {
        use crate::fs::{close, openat, symlinkat, write};
        use crate::linux::fcntl::{AT_FDCWD, O_CREAT, O_WRONLY};
        let d = crate::fs::tests::test_dir("exec-links");
        for dir in [d.clone(), crate::fs::tests::test_dir("sdcard")] {
            let tool = format!("{dir}/tool");
            let fd = openat(AT_FDCWD, tool.as_bytes(), O_CREAT | O_WRONLY, 0o755).unwrap();
            write(fd, util::UserBuf::from_ref(&elf(2, 3, EM_NATIVE))).unwrap();
            close(fd).unwrap();
        }
        let argv = vec![b"ls".to_vec()];
        let run = |p: &[u8], sdk| {
            resolve(d.as_bytes(), p, argv.clone(), sdk).map(|p| (p.guest_path, p.argv))
        };
        symlinkat(b"tool", AT_FDCWD, format!("{d}/ls").as_bytes()).unwrap();
        symlinkat(b"/sdcard/tool", AT_FDCWD, format!("{d}/no").as_bytes()).unwrap();
        let tool = (format!("{d}/tool").into_bytes(), argv.clone());
        assert_eq!(run(b"ls", 28), Ok(tool));
        assert_eq!(run(b"ls", 29), Err(Errno::EACCES));
        assert_eq!(run(b"no", 28), Err(Errno::EACCES));
    }

    #[test]
    fn formats() {
        assert_eq!(format(&elf(2, 3, EM_NATIVE)), Ok(Format::Elf));
        assert_eq!(format(&elf(2, 2, EM_NATIVE)), Ok(Format::Elf));
        // 32-bit, another machine, a relocatable object.
        assert_eq!(format(&elf(1, 3, EM_NATIVE)), Err(Errno::ENOEXEC));
        let other = if EM_NATIVE == 62 { 183 } else { 62 };
        assert_eq!(format(&elf(2, 3, other)), Err(Errno::ENOEXEC));
        assert_eq!(format(&elf(2, 1, EM_NATIVE)), Err(Errno::ENOEXEC));
        assert_eq!(format(b"\x7fELF"), Err(Errno::ENOEXEC));
        assert_eq!(format(b"hello"), Err(Errno::ENOEXEC));
        assert_eq!(format(b""), Err(Errno::ENOEXEC));
        assert_eq!(
            format(b"#!/system/bin/sh\necho hi\n"),
            Ok(Format::Script {
                interpreter: b"/system/bin/sh".to_vec(),
                argument: None
            })
        );
        assert_eq!(
            format(b"#! /system/bin/env  python3 -u \r\nx"),
            Ok(Format::Script {
                interpreter: b"/system/bin/env".to_vec(),
                argument: Some(b"python3 -u".to_vec())
            })
        );
        assert_eq!(format(b"#!\n"), Err(Errno::ENOEXEC));
        assert_eq!(format(b"#!   \n"), Err(Errno::ENOEXEC));
    }
}
