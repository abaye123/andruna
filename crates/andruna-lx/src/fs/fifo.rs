//! Special files: `mknodat`, and pipes with a name (`mkfifo`).
//!
//! A pipe with a name is an empty file with `S_IFIFO` in its stored mode
//! ([`super::modes`]). The data is in memory: all descriptors this process
//! opens by the name are ends of one pipe ([`crate::pipe`]), which begins
//! empty when the first is opened and is gone when the last is closed.
//!
//! # Deviations from Linux
//!
//! - Another process that opens the same name gets a pipe of its own:
//!   nothing goes from one process to the other.
//! - `getdents64` lists the file as a regular one (`d_type`); `stat` has
//!   the right type.

use super::*;
use crate::linux::stat::{S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO, S_IFMT, S_IFREG, S_IFSOCK};
use crate::sys::ea;

/// `mknodat`: a regular file, a pipe with a name or the name of a socket.
/// A device needs `CAP_MKNOD`, which no app has.
pub fn mknodat(dirfd: i32, path: &[u8], mode: u32) -> SysResult<()> {
    let kind = match mode & S_IFMT {
        0 | S_IFREG => S_IFREG,
        S_IFIFO => S_IFIFO,
        S_IFSOCK => S_IFSOCK,
        S_IFCHR | S_IFBLK | S_IFDIR => return Err(Errno::EPERM),
        _ => return Err(Errno::EINVAL),
    };
    links::following(dirfd, path, false, |d, p| make_node(d, p, kind, mode))
}

fn make_node(dirfd: i32, path: &[u8], kind: u32, mode: u32) -> SysResult<()> {
    let r = resolve_at(dirfd, path)?;
    if os::attributes(&r.windows).is_some() {
        return Err(Errno::EEXIST);
    }
    if r.linux.trailing_slash {
        return Err(Errno::ENOENT);
    }
    let (h, _) = open_handle(
        &r,
        FILE_READ_ATTRIBUTES.0 | FILE_WRITE_EA.0 | names::DELETE,
        CREATE_NEW,
        FILE_ATTRIBUTE_NORMAL,
        true,
    )?;
    let stored = ea::write_mode(h.raw(), modes::creation_mode(kind, mode));
    if kind != S_IFREG && stored.is_err() {
        // A volume that cannot keep the type, as Linux answers for vfat.
        let _ = os::delete(h.raw());
        return Err(Errno::EPERM);
    }
    Ok(())
}

/// Whether a file opened with `info` is a pipe with a name.
pub(super) fn is_fifo(info: &os::Info) -> bool {
    info.mode.is_some_and(|m| m & S_IFMT == S_IFIFO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::tests::test_dir;
    use crate::linux::fcntl::{O_NONBLOCK, O_TRUNC};
    use crate::linux::poll::*;
    use std::time::Duration;

    const FIFO: u32 = S_IFIFO | 0o666;

    fn open(p: &str, flags: u32) -> SysResult<i32> {
        openat(AT_FDCWD, p.as_bytes(), flags, 0o600)
    }

    fn make(p: &str, mode: u32) -> SysResult<()> {
        mknodat(AT_FDCWD, p.as_bytes(), mode)
    }

    fn put(fd: i32, data: &[u8]) -> SysResult<usize> {
        write(fd, UserBuf::from_ref(data))
    }

    fn get(fd: i32) -> SysResult<Vec<u8>> {
        let mut b = [0u8; 32];
        let n = read(fd, UserBuf::from_mut(&mut b))?;
        Ok(b[..n].to_vec())
    }

    fn poll(fd: i32) -> u32 {
        FDS.get(fd).unwrap().ops().poll()
    }

    #[test]
    fn nodes() {
        let d = test_dir("fifo-nodes");
        let p = format!("{d}/p");
        let mask = modes::current_umask();
        assert_eq!(make(&p, FIFO), Ok(()));
        let st = fstatat(AT_FDCWD, p.as_bytes(), 0).unwrap();
        assert_eq!(st.mode, S_IFIFO | (0o666 & !mask));
        assert_eq!(st.size, 0);
        assert_eq!(make(&p, FIFO), Err(Errno::EEXIST));
        assert_eq!(make(&format!("{d}/no/p"), FIFO), Err(Errno::ENOENT));
        assert_eq!(make(&format!("{d}/q/"), FIFO), Err(Errno::ENOENT));
        for m in [S_IFREG | 0o600, 0o600] {
            let f = format!("{d}/file{m}");
            assert_eq!(make(&f, m), Ok(()));
            let st = fstatat(AT_FDCWD, f.as_bytes(), 0).unwrap();
            assert_eq!(st.mode & S_IFMT, S_IFREG);
        }
        let s = format!("{d}/s");
        assert_eq!(make(&s, S_IFSOCK | 0o600), Ok(()));
        let st = fstatat(AT_FDCWD, s.as_bytes(), 0).unwrap();
        assert_eq!(st.mode & S_IFMT, S_IFSOCK);
        for (m, e) in [
            (S_IFCHR, Errno::EPERM),
            (S_IFBLK, Errno::EPERM),
            (S_IFDIR, Errno::EPERM),
            (S_IFMT, Errno::EINVAL),
        ] {
            assert_eq!(make(&format!("{d}/dev"), m | 0o600), Err(e));
        }
        assert!(fstatat(AT_FDCWD, format!("{d}/dev").as_bytes(), 0).is_err());

        // The type stays when the permissions change, by name and through a
        // descriptor.
        assert_eq!(fchmodat(AT_FDCWD, p.as_bytes(), 0o640, 0), Ok(()));
        let fd = open(&p, O_RDWR).unwrap();
        assert_eq!(fstat(fd).unwrap().mode, S_IFIFO | 0o640);
        assert_eq!(fchmod(fd, 0o600), Ok(()));
        let st = fstatat(AT_FDCWD, p.as_bytes(), 0).unwrap();
        assert_eq!(st.mode, S_IFIFO | 0o600);
        assert_eq!(st.ino, fstat(fd).unwrap().ino);
        close(fd).unwrap();
        assert_eq!(open(&p, O_RDWR | O_DIRECTORY), Err(Errno::ENOTDIR));
    }

    /// How a database tells its other instances in the process of a change:
    /// each opens the name for both directions, one writes, all are woken.
    #[test]
    fn both_directions_do_not_wait() {
        let d = test_dir("fifo-both");
        let p = format!("{d}/note");
        make(&p, FIFO).unwrap();
        let a = open(&p, O_RDWR | O_CLOEXEC).unwrap();
        let b = open(&p, O_RDWR | O_NONBLOCK | O_CREAT | O_TRUNC).unwrap();
        assert_eq!(get(b), Err(Errno::EAGAIN));
        assert_eq!(poll(b), POLLOUT | POLLWRNORM);
        let before = FDS.get(b).unwrap().ops().poll_generation();
        assert_eq!(put(a, b"x"), Ok(1));
        assert_ne!(FDS.get(b).unwrap().ops().poll_generation(), before);
        assert_eq!(poll(b), POLLIN | POLLRDNORM | POLLOUT | POLLWRNORM);
        assert_eq!(get(b).unwrap(), b"x");
        // The name is gone, the pipe is not.
        assert_eq!(unlinkat(AT_FDCWD, p.as_bytes(), 0), Ok(()));
        assert_eq!(put(b, b"yz"), Ok(2));
        assert_eq!(get(a).unwrap(), b"yz");
        assert_eq!(open(&p, O_RDWR), Err(Errno::ENOENT));
        // A pipe made under the same name is another one.
        make(&p, FIFO).unwrap();
        let c = open(&p, O_RDWR | O_NONBLOCK).unwrap();
        assert_eq!(put(a, b"old"), Ok(3));
        assert_eq!(get(c), Err(Errno::EAGAIN));
        for fd in [a, b, c] {
            close(fd).unwrap();
        }
    }

    #[test]
    fn one_direction_waits_for_the_other() {
        let d = test_dir("fifo-wait");
        let p = format!("{d}/p");
        make(&p, FIFO).unwrap();
        let q = p.clone();
        let reader = std::thread::spawn(move || {
            let r = open(&q, O_RDONLY).unwrap();
            let got = (get(r).unwrap(), get(r).unwrap());
            close(r).unwrap();
            got
        });
        std::thread::sleep(Duration::from_millis(30));
        assert!(!reader.is_finished());
        let w = open(&p, O_WRONLY).unwrap();
        assert_eq!(put(w, b"hello"), Ok(5));
        // The reader takes it before the end.
        while !reader_took(w) {
            std::thread::yield_now();
        }
        close(w).unwrap();
        assert_eq!(reader.join().unwrap(), (b"hello".to_vec(), Vec::new()));

        // And a writer waits for a reader.
        let q = p.clone();
        let writer = std::thread::spawn(move || {
            let w = open(&q, O_WRONLY).unwrap();
            let n = put(w, b"there");
            close(w).unwrap();
            n
        });
        std::thread::sleep(Duration::from_millis(30));
        assert!(!writer.is_finished());
        let r = open(&p, O_RDONLY).unwrap();
        assert_eq!(get(r).unwrap(), b"there");
        assert_eq!(writer.join().unwrap(), Ok(5));
        close(r).unwrap();
    }

    /// The one waited for may write and leave before the other has looked.
    #[test]
    fn a_short_visit_ends_the_wait() {
        let d = test_dir("fifo-visit");
        let p = format!("{d}/p");
        make(&p, FIFO).unwrap();
        for _ in 0..200 {
            let q = p.clone();
            let writer = std::thread::spawn(move || {
                let w = open(&q, O_WRONLY).unwrap();
                assert_eq!(put(w, b"x"), Ok(1));
                close(w).unwrap();
            });
            let r = open(&p, O_RDONLY).unwrap();
            assert_eq!(get(r).unwrap(), b"x");
            writer.join().unwrap();
            assert_eq!(get(r).unwrap(), b"");
            close(r).unwrap();
        }
    }

    /// Whether nothing is left in the pipe of `fd`.
    fn reader_took(fd: i32) -> bool {
        let mut n = -1i32;
        let f = FDS.get(fd).unwrap();
        f.ops()
            .ioctl(&f, crate::linux::ioctl::FIONREAD, &raw mut n as usize)
            .unwrap();
        n == 0
    }

    #[test]
    fn without_waiting() {
        let d = test_dir("fifo-nonblock");
        let p = format!("{d}/p");
        make(&p, FIFO).unwrap();
        assert_eq!(open(&p, O_WRONLY | O_NONBLOCK), Err(Errno::ENXIO));
        let r = open(&p, O_RDONLY | O_NONBLOCK).unwrap();
        // The end of the data, but no hang-up: nobody has written yet.
        assert_eq!(get(r).unwrap(), b"");
        assert_eq!(poll(r), 0);
        let w = open(&p, O_WRONLY | O_NONBLOCK).unwrap();
        assert_eq!(get(r), Err(Errno::EAGAIN));
        assert_eq!(put(w, b"left"), Ok(4));
        close(w).unwrap();
        assert_eq!(poll(r), POLLIN | POLLRDNORM | POLLHUP);
        close(r).unwrap();
        // A reader that comes while a writer is there sees it go.
        let r0 = open(&p, O_RDONLY | O_NONBLOCK).unwrap();
        let w = open(&p, O_WRONLY).unwrap();
        let r = open(&p, O_RDONLY).unwrap();
        assert_eq!(put(w, b"left"), Ok(4));
        close(w).unwrap();
        assert_eq!(poll(r), POLLIN | POLLRDNORM | POLLHUP);
        // Closed at both ends, the pipe loses what is in it.
        close(r0).unwrap();
        close(r).unwrap();
        let both = open(&p, O_RDWR | O_NONBLOCK).unwrap();
        assert_eq!(get(both), Err(Errno::EAGAIN));
        close(both).unwrap();
    }

    /// Binder passes an end of a pipe with a name on like that of another
    /// (ADR 0260); one for both directions it does not.
    #[test]
    fn an_end_is_passed_to_another_process() {
        let d = test_dir("fifo-passed");
        let p = format!("{d}/p");
        make(&p, FIFO).unwrap();
        let r = std::thread::spawn({
            let p = p.clone();
            move || {
                let r = open(&p, O_RDONLY).unwrap();
                let mut all = Vec::new();
                loop {
                    let got = get(r).unwrap();
                    if got.is_empty() {
                        break;
                    }
                    all.extend(got);
                }
                close(r).unwrap();
                all
            }
        });
        let w = open(&p, O_WRONLY).unwrap();
        let passed = crate::pipe::tests::pass(w);
        close(w).unwrap();
        assert_eq!(put(passed, b"from there"), Ok(10));
        close(passed).unwrap();
        assert_eq!(r.join().unwrap(), b"from there");

        let both = open(&p, O_RDWR).unwrap();
        let f = FDS.get(both).unwrap();
        let end = f.downcast::<crate::pipe::PipeEnd>().unwrap();
        assert_eq!(end.export().map(|_| ()), Err(Errno::EOPNOTSUPP));
        close(both).unwrap();
    }
}
