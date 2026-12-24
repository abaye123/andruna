//! Calls about a file's data as a whole: its space (`fallocate`), hints
//! (`posix_fadvise`, `readahead`) and writing it to the disk (`sync`,
//! `syncfs`, `sync_file_range`).

use crate::errno::{Errno, SysResult};
use crate::fd::FDS;
use crate::linux::stat::{S_IFDIR, S_IFIFO, S_IFMT, S_IFREG};

/// `POSIX_FADV_NOREUSE`, the last of `POSIX_FADV_*`.
const FADV_MAX: i32 = 5;
/// All of `SYNC_FILE_RANGE_*`.
const SYNC_FILE_RANGE_ALL: u32 = 0x7;

/// `fallocate`: gives the bytes `offset..offset + len` their space; the
/// file grows when they go past its end. Only this plain form
/// (`posix_fallocate`): holes, moved ranges and space past the end are
/// `EOPNOTSUPP`, as on a file system without them.
pub fn fallocate(fd: i32, mode: i32, offset: i64, len: i64) -> SysResult<()> {
    let f = FDS.get(fd)?;
    if offset < 0 || len <= 0 {
        return Err(Errno::EINVAL);
    }
    if mode != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    f.writable()?;
    let end = offset.checked_add(len).ok_or(Errno::EFBIG)?;
    f.ops().allocate(end as u64)
}

/// `posix_fadvise`: checked, then left to Windows' cache, which reads ahead
/// by itself.
pub fn fadvise(fd: i32, len: i64, advice: i32) -> SysResult<()> {
    if FDS.get(fd)?.stat()?.mode & S_IFMT == S_IFIFO {
        return Err(Errno::ESPIPE);
    }
    if len < 0 || !(0..=FADV_MAX).contains(&advice) {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

/// `readahead`: as [`fadvise`].
pub fn readahead(fd: i32) -> SysResult<()> {
    let f = FDS.get(fd)?;
    f.readable()?;
    if f.stat()?.mode & S_IFMT != S_IFREG {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

/// `sync`: the files this process has open for writing. (A whole volume is
/// flushed for administrators only.)
pub fn sync() {
    for f in FDS.open_fds().into_iter().filter_map(|n| FDS.get(n).ok()) {
        if f.writable().is_ok() {
            let _ = f.sync();
        }
    }
}

/// `syncfs`: [`sync`], for the file system `fd` is on.
pub fn syncfs(fd: i32) -> SysResult<()> {
    FDS.get(fd)?;
    sync();
    Ok(())
}

/// `sync_file_range`: the whole file when anything is to be written.
pub fn sync_file_range(fd: i32, offset: i64, len: i64, flags: u32) -> SysResult<()> {
    let f = FDS.get(fd)?;
    if flags & !SYNC_FILE_RANGE_ALL != 0
        || offset < 0
        || offset.checked_add(len).is_none_or(|e| e < offset)
    {
        return Err(Errno::EINVAL);
    }
    if !matches!(f.stat()?.mode & S_IFMT, S_IFREG | S_IFDIR) {
        return Err(Errno::ESPIPE);
    }
    if flags == 0 { Ok(()) } else { f.sync() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::{self, tests::test_dir};
    use crate::linux::fcntl::*;
    use crate::util::UserBuf;

    #[test]
    fn fallocate_grows_a_file_and_keeps_its_data() {
        let p = format!("{}/f", test_dir("fallocate"));
        // For writing only, too (a section also needs to read).
        for flags in [O_RDWR | O_CREAT | O_TRUNC, O_WRONLY] {
            let fd = fs::openat(AT_FDCWD, p.as_bytes(), flags, 0o644).unwrap();
            let size = |fd| fs::fstat(fd).unwrap().size;
            assert_eq!(fs::pwrite(fd, UserBuf::from_ref(b"data"), 0), Ok(4));
            let start = size(fd);
            fallocate(fd, 0, start, 1 << 20).unwrap();
            assert_eq!(size(fd), start + (1 << 20));
            // Its space is there, and what has it stays as long as it is.
            assert!(fs::fstat(fd).unwrap().blocks * 512 >= start + (1 << 20));
            fallocate(fd, 0, 0, 100).unwrap();
            assert_eq!(size(fd), start + (1 << 20));

            assert_eq!(fallocate(fd, 0, -1, 1), Err(Errno::EINVAL));
            assert_eq!(fallocate(fd, 0, 0, 0), Err(Errno::EINVAL));
            assert_eq!(fallocate(fd, 0, i64::MAX, 1), Err(Errno::EFBIG));
            assert_eq!(fallocate(fd, 1, 0, 1), Err(Errno::EOPNOTSUPP));
            fs::close(fd).unwrap();
        }
        let fd = fs::openat(AT_FDCWD, p.as_bytes(), O_RDONLY, 0).unwrap();
        let mut b = [1u8; 8];
        assert_eq!(fs::read(fd, UserBuf::from_mut(&mut b)), Ok(8));
        assert_eq!(&b, b"data\0\0\0\0");
        assert_eq!(fallocate(fd, 0, 0, 1), Err(Errno::EBADF));
        // It can be made shorter again.
        fs::truncate(p.as_bytes(), 2).unwrap();
        assert_eq!(fs::fstat(fd).unwrap().size, 2);
        fs::close(fd).unwrap();
    }

    /// A file that another thread makes longer at the same time never gets
    /// shorter.
    #[test]
    fn fallocate_does_not_cut_off_another_writer() {
        let p = format!("{}/f", test_dir("fallocate-race"));
        let open = || fs::openat(AT_FDCWD, p.as_bytes(), O_RDWR | O_CREAT, 0o644).unwrap();
        let (a, b) = (open(), open());
        const STEPS: i64 = 3000;
        let writer = std::thread::spawn(move || {
            for i in 0..STEPS {
                assert_eq!(fs::pwrite(b, UserBuf::from_ref(b"x"), i * 10), Ok(1));
            }
        });
        while !writer.is_finished() {
            fallocate(a, 0, fs::fstat(a).unwrap().size, 1).unwrap();
        }
        writer.join().unwrap();
        let mut data = vec![0u8; STEPS as usize * 10];
        let n = fs::pread(a, UserBuf::from_mut(&mut data), 0).unwrap();
        let written = data[..n].iter().filter(|c| **c == b'x').count();
        assert_eq!(written as i64, STEPS);
        fs::close(a).unwrap();
        fs::close(b).unwrap();
    }

    #[test]
    fn fallocate_on_other_files() {
        let fd = crate::shm::memfd_create(b"space", 0).unwrap();
        fallocate(fd, 0, 10, 5000).unwrap();
        assert_eq!(fs::fstat(fd).unwrap().size, 5010);
        fallocate(fd, 0, 0, 1).unwrap();
        assert_eq!(fs::fstat(fd).unwrap().size, 5010);
        fs::close(fd).unwrap();
        let [r, w] = crate::pipe::pipe2(0).unwrap();
        assert_eq!(fallocate(w, 0, 0, 1), Err(Errno::ESPIPE));
        assert_eq!(fadvise(r, 0, 0), Err(Errno::ESPIPE));
        assert_eq!(readahead(r), Err(Errno::EINVAL));
        assert_eq!(sync_file_range(w, 0, 0, 0), Err(Errno::ESPIPE));
        fs::close(r).unwrap();
        fs::close(w).unwrap();
        let null = fs::openat(AT_FDCWD, b"/dev/null", O_RDWR, 0).unwrap();
        assert_eq!(fallocate(null, 0, 0, 1), Err(Errno::ENODEV));
        fs::close(null).unwrap();
    }

    #[test]
    fn hints_and_syncs() {
        let p = format!("{}/f", test_dir("hints"));
        let fd = fs::openat(AT_FDCWD, p.as_bytes(), O_RDWR | O_CREAT, 0o644).unwrap();
        assert_eq!(fs::write(fd, UserBuf::from_ref(b"data")), Ok(4));
        assert_eq!(fadvise(fd, 0, FADV_MAX), Ok(()));
        assert_eq!(fadvise(fd, 0, FADV_MAX + 1), Err(Errno::EINVAL));
        assert_eq!(fadvise(fd, -1, 0), Err(Errno::EINVAL));
        assert_eq!(readahead(fd), Ok(()));
        assert_eq!(sync_file_range(fd, 0, 0, SYNC_FILE_RANGE_ALL), Ok(()));
        assert_eq!(sync_file_range(fd, 0, 0, 8), Err(Errno::EINVAL));
        assert_eq!(sync_file_range(fd, 0, -1, 0), Err(Errno::EINVAL));
        assert_eq!(syncfs(fd), Ok(()));
        fs::close(fd).unwrap();
        let closed = crate::fd::NOFILE_MAX as i32 - 1;
        assert_eq!(syncfs(closed), Err(Errno::EBADF));
        assert_eq!(fadvise(closed, 0, 0), Err(Errno::EBADF));
    }
}
