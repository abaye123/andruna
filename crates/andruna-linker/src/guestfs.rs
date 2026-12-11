//! Objects opened by guest path, through andruna-lx's file system.

use andruna_lx::errno::Errno;
use andruna_lx::linux::fcntl::{AT_FDCWD, O_CLOEXEC, O_RDONLY};

use crate::error::{Error, Result};
use crate::image::SegmentSource;

#[cfg(target_arch = "x86_64")]
const SYS_PREAD64: i64 = 17;
#[cfg(target_arch = "x86_64")]
const SYS_WRITE: i64 = 1;
#[cfg(target_arch = "aarch64")]
const SYS_PREAD64: i64 = 67;
#[cfg(target_arch = "aarch64")]
const SYS_WRITE: i64 = 64;

/// Whether `path` names a file in the guest file system.
pub fn exists(path: &str) -> bool {
    andruna_lx::fs::fstatat(AT_FDCWD, path.as_bytes(), 0).is_ok()
}

/// The guest path of the Windows file `path`: the path through the mount
/// whose Windows directory holds it, when that guest path leads back to
/// `path` (no longer mount hides it). `None` otherwise.
///
/// Objects found on Windows search paths are opened by this path, so that
/// lx maps their segments from the file (shared views, named in
/// `/proc/self/maps`) instead of copying them.
pub fn guest_path_of(path: &std::path::Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    let abs = std::path::absolute(path).ok()?;
    let s = abs.to_string_lossy().replace('/', "\\");
    let verbatim = if s.starts_with(r"\\?\") {
        s
    } else if let Some(unc) = s.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{unc}")
    } else {
        format!(r"\\?\{s}")
    };
    let w: Vec<u16> = std::ffi::OsStr::new(&verbatim).encode_wide().collect();
    let mounts = andruna_lx::fs::mount::MOUNTS.read().ok()?;
    let linux = mounts.unresolve(&w)?;
    let lp = andruna_lx::fs::path::normalize(b"/", &linux).ok()?;
    let back = mounts.resolve(&lp).ok()?;
    let back = back.strip_suffix(&[0]).unwrap_or(&back);
    let fold = |c: u16| {
        if (u16::from(b'A')..=u16::from(b'Z')).contains(&c) {
            c + 32
        } else {
            c
        }
    };
    let same = back.len() == w.len() && back.iter().zip(&w).all(|(a, b)| fold(*a) == fold(*b));
    if !same {
        return None;
    }
    String::from_utf8(linux).ok()
}

/// Writes all of `buf` to a guest descriptor, at its position.
pub fn write_all(fd: i32, buf: &[u8]) -> core::result::Result<(), Errno> {
    let mut done = 0usize;
    while done < buf.len() {
        // SAFETY: the rest of `buf` is readable for the length passed.
        let n = unsafe {
            crate::syscall::lx_raw(
                SYS_WRITE,
                [
                    i64::from(fd),
                    buf.as_ptr().add(done) as i64,
                    (buf.len() - done) as i64,
                    0,
                    0,
                    0,
                ],
            )
        };
        match n {
            0 => return Err(Errno::EIO),
            n if n < 0 => return Err(Errno(-n as i32)),
            n => done += n as usize,
        }
    }
    Ok(())
}

/// Fills `buf` from offset `off` of a guest descriptor (`EIO` when the file
/// ends before).
pub fn read_exact_at(fd: i32, buf: &mut [u8], off: u64) -> core::result::Result<(), Errno> {
    let mut done = 0usize;
    while done < buf.len() {
        // SAFETY: the rest of `buf` is writable for the length passed.
        let n = unsafe {
            crate::syscall::lx_raw(
                SYS_PREAD64,
                [
                    i64::from(fd),
                    buf.as_mut_ptr().add(done) as i64,
                    (buf.len() - done) as i64,
                    (off + done as u64) as i64,
                    0,
                    0,
                ],
            )
        };
        match n {
            0 => return Err(Errno::EIO),
            n if n < 0 => return Err(Errno(-n as i32)),
            n => done += n as usize,
        }
    }
    Ok(())
}

/// The file a caller of `android_dlopen_ext` has open
/// (`ANDROID_DLEXT_USE_LIBRARY_FD`).
pub struct CallerFile {
    /// Its own descriptor: the caller keeps the one it passed.
    pub file: GuestFile,
    /// The path the descriptor was opened by.
    pub path: Option<String>,
    /// Memory of the process (`memfd_create`, ashmem), which no namespace
    /// refuses (bionic's tmpfs rule).
    pub memory: bool,
}

pub fn caller_file(fd: i32) -> core::result::Result<CallerFile, Errno> {
    let open = andruna_lx::fd::FDS.get(fd)?;
    let memory = open.downcast::<andruna_lx::shm::Shm>().is_some();
    let path = open
        .ops()
        .path()
        .and_then(|p| String::from_utf8(p.to_vec()).ok());
    let dup = andruna_lx::fd::FDS.insert(open, true, 0)?;
    Ok(CallerFile {
        file: GuestFile { fd: dup },
        path,
        memory,
    })
}

/// A file opened through lx; segments can be file-mapped by lx when it
/// supports it, otherwise they are read with `pread`.
pub struct GuestFile {
    fd: i32,
}

impl GuestFile {
    pub fn open(path: &str) -> Result<Self> {
        let fd = andruna_lx::fs::openat(AT_FDCWD, path.as_bytes(), O_RDONLY | O_CLOEXEC, 0)
            .map_err(|e| Error::new(format!("cannot open \"{path}\": errno {}", e.0)))?;
        Ok(Self { fd })
    }

    /// The Windows file `path` as an lx descriptor (no guest path leads to
    /// it, for example a library on a Windows search path outside every
    /// mount), so that lx can map its segments as views of the file.
    pub fn from_host(path: &std::path::Path) -> Result<Self> {
        use std::os::windows::io::IntoRawHandle;
        let f = std::fs::File::open(path)
            .map_err(|e| Error::new(format!("cannot open \"{}\": {e}", path.display())))?;
        let h = windows::Win32::Foundation::HANDLE(f.into_raw_handle());
        // SAFETY: `h` is the handle of the file just opened, released by
        // `into_raw_handle`; the lx file owns and closes it from here.
        let ops = unsafe { andruna_lx::fs::file::RegularFile::from_raw_handle(h) };
        let file = std::sync::Arc::new(andruna_lx::fd::OpenFile::new(Box::new(ops), O_RDONLY));
        let fd = andruna_lx::fd::FDS.insert(file, true, 0).map_err(|e| {
            Error::new(format!(
                "no descriptor for \"{}\": errno {}",
                path.display(),
                e.0
            ))
        })?;
        Ok(Self { fd })
    }

    /// The file's size in bytes.
    pub fn size(&self) -> Result<u64> {
        andruna_lx::fs::fstat(self.fd)
            .map(|s| s.size.max(0) as u64)
            .map_err(|e| Error::new(format!("cannot read the file size: errno {}", e.0)))
    }
}

impl Drop for GuestFile {
    fn drop(&mut self) {
        let _ = andruna_lx::fs::close(self.fd);
    }
}

impl SegmentSource for GuestFile {
    unsafe fn copy_to(&mut self, off: u64, len: u64, dst: *mut u8) -> Result<()> {
        let mut done = 0u64;
        while done < len {
            // SAFETY: `dst + done` is writable for `len - done` bytes
            // (caller's contract).
            let n = unsafe {
                crate::syscall::lx_raw(
                    SYS_PREAD64,
                    [
                        i64::from(self.fd),
                        dst.add(done as usize) as i64,
                        (len - done) as i64,
                        (off + done) as i64,
                        0,
                        0,
                    ],
                )
            };
            if n <= 0 {
                return Err(Error::new(format!(
                    "read failed: {}",
                    if n == 0 {
                        "end of file".to_string()
                    } else {
                        format!("errno {}", -n)
                    }
                )));
            }
            done += n as u64;
        }
        Ok(())
    }

    fn lx_fd(&self) -> Option<i32> {
        Some(self.fd)
    }

    fn ident(&self) -> Option<(u64, u64)> {
        let s = andruna_lx::fs::fstat(self.fd).ok()?;
        (s.ino != 0).then_some((s.dev, s.ino))
    }
}
