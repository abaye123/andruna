//! Setting file times: `utimensat` (and through it bionic's `futimens`,
//! `utimes`, `futimes`, `utime`).
//!
//! Times are written with `SetFileInformationByHandle(FileBasicInfo)`:
//! the access and modification times as given, the change time (`ctime`)
//! set to now whenever a time changes, as Linux does. `UTIME_NOW` is the
//! current wall-clock time, `UTIME_OMIT` leaves a time unchanged (a
//! `FILE_BASIC_INFO` field of 0).
//!
//! # Deviations from Linux
//!
//! - Windows keeps file times in 100 ns units, so the nanoseconds are
//!   truncated to a multiple of 100 (as Linux truncates to a file system's
//!   granularity); `stat` then reports the stored value.
//! - Times before 1601-01-01 (the start of Windows' file time) cannot be
//!   stored: `EINVAL`.
//! - Every file belongs to the process's user ([`super::modes`]), so the
//!   owner's rule applies: any time may be set where Windows lets the
//!   process write the file's attributes.

use super::*;
use crate::fd::FileOps;
use crate::linux::time::Timespec;
use windows::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES;

/// `tv_nsec` value: set the time to now.
pub const UTIME_NOW: i64 = (1 << 30) - 1;
/// `tv_nsec` value: leave the time unchanged.
pub const UTIME_OMIT: i64 = (1 << 30) - 2;

/// One requested time in Windows units: `None` leaves it unchanged.
fn file_time(t: &Timespec, now: i64) -> SysResult<Option<i64>> {
    let unix_100ns = match t.tv_nsec {
        UTIME_OMIT => return Ok(None),
        UTIME_NOW => now,
        n if (0..1_000_000_000).contains(&n) => {
            let ns = i128::from(t.tv_sec) * 1_000_000_000 + i128::from(n);
            i64::try_from(ns.div_euclid(100)).map_err(|_| Errno::EINVAL)?
        }
        _ => return Err(Errno::EINVAL),
    };
    let ft = unix_100ns
        .checked_add(crate::sys::time::UNIX_EPOCH_AS_FILETIME)
        .ok_or(Errno::EINVAL)?;
    // 0 means "unchanged" and negative values are special to Windows.
    if ft <= 0 {
        return Err(Errno::EINVAL);
    }
    Ok(Some(ft))
}

/// Applies `times` (access, modification; `None`: both now) to `h`.
fn apply(h: windows::Win32::Foundation::HANDLE, times: Option<[Timespec; 2]>) -> SysResult<()> {
    let now = crate::sys::time::realtime(true);
    let [atime, mtime] = match times {
        None => {
            let t = Timespec {
                tv_sec: 0,
                tv_nsec: UTIME_NOW,
            };
            [t, t]
        }
        Some(t) => t,
    };
    let a = file_time(&atime, now)?;
    let m = file_time(&mtime, now)?;
    if a.is_none() && m.is_none() {
        return Ok(());
    }
    let change = now + crate::sys::time::UNIX_EPOCH_AS_FILETIME;
    os::set_times(h, a.unwrap_or(0), m.unwrap_or(0), change)
}

/// Sets the times of the object behind `fd` (`futimens`).
fn futimens(fd: i32, times: Option<[Timespec; 2]>) -> SysResult<()> {
    let f = FDS.get(fd)?;
    if f.access() == O_PATH {
        return Err(Errno::EBADF);
    }
    let h = if let Some(r) = f.downcast::<RegularFile>() {
        r.raw_handle()
    } else if let Some(d) = f.downcast::<Directory>() {
        // Windows does not reopen directory handles: open it again by its
        // Linux path.
        let p = d.dir_path().ok_or(Errno::EBADF)?.to_vec();
        return utimensat(AT_FDCWD, Some(&p), times, 0);
    } else {
        // Pipes, sockets and lx's own objects have no stored times.
        return Err(Errno::EPERM);
    };
    // The descriptor's handle may lack FILE_WRITE_ATTRIBUTES (a file
    // opened for reading); Linux lets the owner set times regardless.
    let w = os::reopen(h, FILE_WRITE_ATTRIBUTES.0).map_err(|e| match e {
        Errno::EACCES => Errno::EPERM,
        e => e,
    })?;
    apply(w.raw(), times)
}

/// `utimensat`. `path` is `None` for a NULL pathname, which Linux takes
/// as `futimens(dirfd)`.
pub fn utimensat(
    dirfd: i32,
    path: Option<&[u8]>,
    times: Option<[Timespec; 2]>,
    flags: u32,
) -> SysResult<()> {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(Errno::EINVAL);
    }
    // Invalid times fail before the file is looked up.
    if let Some(t) = &times {
        let now = crate::sys::time::realtime(false);
        file_time(&t[0], now)?;
        file_time(&t[1], now)?;
    }
    let path = match path {
        None if dirfd == AT_FDCWD => return Err(Errno::EFAULT),
        None if flags != 0 => return Err(Errno::EINVAL),
        None => return futimens(dirfd, times),
        Some(p) if p.is_empty() && flags & AT_EMPTY_PATH != 0 && dirfd != AT_FDCWD => {
            return futimens(dirfd, times);
        }
        Some(p) => p,
    };
    let nofollow = flags & AT_SYMLINK_NOFOLLOW != 0;
    super::links::following(dirfd, path, !nofollow, |d, p| {
        set_times(d, p, times, nofollow)
    })
}

fn set_times(
    dirfd: i32,
    path: &[u8],
    times: Option<[Timespec; 2]>,
    nofollow: bool,
) -> SysResult<()> {
    if proc_lookup(dirfd, path, nofollow)?.is_some() {
        return Err(Errno::EPERM);
    }
    let r = resolve_at(dirfd, path)?;
    let (h, info) = open_handle(
        &r,
        FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0,
        OPEN_EXISTING,
        FILE_FLAGS_AND_ATTRIBUTES(0),
        nofollow,
    )
    .map_err(|e| match e {
        Errno::EACCES => Errno::EPERM,
        e => e,
    })?;
    if r.linux.trailing_slash && !info.directory {
        return Err(super::links::no_directory(&info));
    }
    apply(h.raw(), times)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: i64, n: i64) -> Timespec {
        Timespec {
            tv_sec: s,
            tv_nsec: n,
        }
    }

    fn tmp_root() -> i32 {
        let d = super::super::tests::test_dir("times");
        openat(AT_FDCWD, d.as_bytes(), O_RDONLY | O_DIRECTORY, 0).unwrap()
    }

    /// Descriptors of a file that was unlinked while open still work for
    /// calls that open a second handle (futimens, fchmod, executable
    /// mappings): Linux keeps the file until the last descriptor closes.
    #[test]
    fn descriptor_of_an_unlinked_file_reopens() {
        let dfd = tmp_root();
        let f = openat(dfd, b"gone", O_CREAT | O_RDONLY, 0o644).unwrap();
        super::super::unlinkat(dfd, b"gone", 0).unwrap();
        utimensat(f, None, None, 0).unwrap();
        crate::fs::fchmod(f, 0o600).unwrap();
        assert_eq!(fstat(f).unwrap().mode & 0o777, 0o600);
    }

    #[test]
    fn set_omit_now_and_precision() {
        let dfd = tmp_root();
        let f = openat(dfd, b"f", O_CREAT | O_RDONLY, 0o644).unwrap();
        // Explicit times, truncated to 100 ns.
        utimensat(
            dfd,
            Some(b"f"),
            Some([
                ts(1_000_000_000, 123_456_789),
                ts(1_500_000_000, 987_654_321),
            ]),
            0,
        )
        .unwrap();
        let st = fstat(f).unwrap();
        assert_eq!(
            (st.atime.tv_sec, st.atime.tv_nsec),
            (1_000_000_000, 123_456_700)
        );
        assert_eq!(
            (st.mtime.tv_sec, st.mtime.tv_nsec),
            (1_500_000_000, 987_654_300)
        );
        // UTIME_OMIT keeps one, UTIME_NOW sets the other; the descriptor is
        // read-only, as futimens allows for the owner.
        let before = crate::time::clock_gettime(crate::linux::time::CLOCK_REALTIME)
            .unwrap()
            .tv_sec;
        utimensat(f, None, Some([ts(0, UTIME_OMIT), ts(0, UTIME_NOW)]), 0).unwrap();
        let st = fstat(f).unwrap();
        assert_eq!(st.atime.tv_sec, 1_000_000_000);
        assert!(st.mtime.tv_sec >= before && st.mtime.tv_sec <= before + 5);
        assert!(st.ctime.tv_sec >= before);
        // NULL times: both now. Before 1970 works, before 1601 does not.
        utimensat(dfd, Some(b"f"), Some([ts(-86_400, 0), ts(-86_400, 0)]), 0).unwrap();
        assert_eq!(fstat(f).unwrap().mtime.tv_sec, -86_400);
        utimensat(dfd, Some(b"f"), None, 0).unwrap();
        assert!(fstat(f).unwrap().atime.tv_sec >= before);
        assert_eq!(
            utimensat(dfd, Some(b"f"), Some([ts(-12_000_000_000, 0), ts(0, 0)]), 0),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            utimensat(dfd, Some(b"f"), Some([ts(0, 1_000_000_000), ts(0, 0)]), 0),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            utimensat(dfd, Some(b"missing"), None, 0),
            Err(Errno::ENOENT)
        );
        assert_eq!(utimensat(AT_FDCWD, None, None, 0), Err(Errno::EFAULT));
        assert_eq!(
            utimensat(f, None, None, AT_SYMLINK_NOFOLLOW),
            Err(Errno::EINVAL)
        );
        // A directory, through AT_EMPTY_PATH.
        utimensat(dfd, Some(b""), Some([ts(5, 0), ts(6, 0)]), AT_EMPTY_PATH).unwrap();
        assert_eq!(fstat(dfd).unwrap().mtime.tv_sec, 6);
        // A pipe has no times to set.
        let [r, w] = crate::pipe::pipe2(0).unwrap();
        assert_eq!(utimensat(r, None, None, 0), Err(Errno::EPERM));
        close(r).unwrap();
        close(w).unwrap();
        close(f).unwrap();
        close(dfd).unwrap();
    }
}
