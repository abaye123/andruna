//! Data moved from one descriptor to another without the caller's memory:
//! `sendfile`, `copy_file_range` and `splice`.
//!
//! lx has no pages to hand over: it reads into a buffer of its own and
//! writes that. The offsets, the amounts and the errors are Linux's. What
//! the receiving side does not take goes back to where it came from (the
//! file's offset, the pipe), so a socket that is full loses nothing.
//!
//! # Deviations from Linux
//!
//! - `copy_file_range` also copies between volumes (Linux gives `EXDEV`).
//! - `splice` takes the pipes of this process ([`crate::pipe`]); another
//!   FIFO (a standard stream) is refused with `EINVAL`, as a file system
//!   without the operation does.

use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, OpenFile};
use crate::linux::fcntl::{MAX_RW_COUNT, O_APPEND, O_NONBLOCK, SEEK_CUR};
use crate::linux::stat::{S_IFDIR, S_IFMT, S_IFREG};
use crate::pipe::{PIPE_CAPACITY, PipeEnd};
use crate::util::UserBuf;

/// `SPLICE_F_NONBLOCK` and all of `SPLICE_F_*` (the others are hints).
const SPLICE_F_NONBLOCK: u32 = 0x2;
const SPLICE_F_ALL: u32 = 0xf;

/// How much is read before it is written.
const CHUNK: usize = 256 * 1024;

/// One side of a transfer: a file and the place the caller named in it,
/// moved along. Without a place the file's own offset is used.
struct Side<'a> {
    file: &'a OpenFile,
    at: Option<&'a mut i64>,
}

impl Side<'_> {
    fn read(&mut self, buf: &mut [u8]) -> SysResult<usize> {
        let buf = UserBuf::from_mut(buf);
        let Some(at) = &mut self.at else {
            return self.file.read(buf);
        };
        let n = self.file.pread(buf, **at)?;
        **at += n as i64;
        Ok(n)
    }

    /// Goes back over the last `n` bytes read.
    fn unread(&mut self, n: usize) -> SysResult<()> {
        match &mut self.at {
            Some(at) => **at -= n as i64,
            None => drop(self.file.seek(-(n as i64), SEEK_CUR)?),
        }
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> SysResult<usize> {
        let buf = UserBuf::from_ref(data);
        let Some(at) = &mut self.at else {
            return self.file.write(buf);
        };
        let n = self.file.pwrite(buf, **at)?;
        **at += n as i64;
        Ok(n)
    }

    /// The place the next byte is read from or written to.
    fn place(&self) -> SysResult<i64> {
        match &self.at {
            Some(at) if **at < 0 => Err(Errno::EINVAL),
            Some(at) => Ok(**at),
            None => Ok(self.file.seek(0, SEEK_CUR)? as i64),
        }
    }
}

/// Copies up to `len` bytes: until the end of `from`, or until `to` takes
/// no more. An error after some bytes ends the call with their number.
fn copy(mut from: Side, mut to: Side, len: usize) -> SysResult<usize> {
    let mut buf = vec![0u8; len.min(CHUNK)];
    let mut done = 0;
    while done < len {
        let want = buf.len().min(len - done);
        let n = match from.read(&mut buf[..want]) {
            Err(e) if done == 0 => return Err(e),
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let written = to.write(&buf[..n]);
        let taken = written.unwrap_or(0);
        done += taken;
        if taken < n {
            from.unread(n - taken)?;
            match written {
                Err(e) if done == 0 => return Err(e),
                _ => break,
            }
        }
    }
    Ok(done)
}

fn nonblock(file: &OpenFile) -> bool {
    file.status_flags() & O_NONBLOCK != 0
}

fn appends(file: &OpenFile) -> bool {
    file.status_flags() & O_APPEND != 0
}

/// `sendfile`: from a file, at `at` (then the file's own offset stays) or
/// at its offset, to a file, a pipe or a socket.
pub fn sendfile(out: i32, input: i32, at: Option<&mut i64>, count: usize) -> SysResult<usize> {
    let input = FDS.get(input)?;
    input.readable()?;
    // Only from what can be read again at a place: what the other side
    // does not take must not be lost.
    if input.seek(0, SEEK_CUR).is_err() {
        return Err(if at.is_some() {
            Errno::ESPIPE
        } else {
            Errno::EINVAL
        });
    }
    let from = Side { file: &input, at };
    from.place()?;
    if input.ops().dir_path().is_some() || isize::try_from(count).is_err() {
        return Err(Errno::EINVAL);
    }
    let out = FDS.get(out)?;
    out.writable()?;
    let mut len = count.min(MAX_RW_COUNT);
    if len == 0 {
        return Ok(0);
    }
    match out.downcast::<PipeEnd>() {
        // One filling of the pipe, whose reader may be this very thread.
        Some(p) => len = len.min(p.room(nonblock(&out))?),
        None if appends(&out) => return Err(Errno::EINVAL),
        None => {}
    }
    let to = Side {
        file: &out,
        at: None,
    };
    copy(from, to, len)
}

/// `copy_file_range`: between regular files, each at the place the caller
/// named or at its own offset.
pub fn copy_file_range(
    input: i32,
    from: Option<&mut i64>,
    out: i32,
    to: Option<&mut i64>,
    len: usize,
    flags: u32,
) -> SysResult<usize> {
    let (input, out) = (FDS.get(input)?, FDS.get(out)?);
    if flags != 0 {
        return Err(Errno::EINVAL);
    }
    let (st_in, st_out) = (input.stat()?, out.stat()?);
    for st in [&st_in, &st_out] {
        match st.mode & S_IFMT {
            S_IFREG => {}
            S_IFDIR => return Err(Errno::EISDIR),
            _ => return Err(Errno::EINVAL),
        }
    }
    input.readable()?;
    out.writable()?;
    if appends(&out) {
        return Err(Errno::EBADF);
    }
    let from = Side {
        file: &input,
        at: from,
    };
    let to = Side { file: &out, at: to };
    let (a, b) = (from.place()?, to.place()?);
    let left = usize::try_from(st_in.size.saturating_sub(a)).unwrap_or(0);
    let len = len.min(MAX_RW_COUNT).min(left);
    // The two ranges of one file must not touch.
    if (st_in.dev, st_in.ino) == (st_out.dev, st_out.ino) && a.abs_diff(b) < len as u64 {
        return Err(Errno::EINVAL);
    }
    copy(from, to, len)
}

/// `splice`: from a pipe to a file, a socket or another pipe, or from a
/// file or a socket to a pipe. Moves what is there, or what fits, and
/// waits only for the first byte of it.
pub fn splice(
    input: i32,
    from: Option<&mut i64>,
    out: i32,
    to: Option<&mut i64>,
    len: usize,
    flags: u32,
) -> SysResult<usize> {
    if len == 0 {
        return Ok(0);
    }
    if flags & !SPLICE_F_ALL != 0 {
        return Err(Errno::EINVAL);
    }
    let (input, out) = (FDS.get(input)?, FDS.get(out)?);
    input.readable()?;
    out.writable()?;
    let (pipe_in, pipe_out) = (input.downcast::<PipeEnd>(), out.downcast::<PipeEnd>());
    if pipe_in.is_some() && from.is_some() || pipe_out.is_some() && to.is_some() {
        return Err(Errno::ESPIPE);
    }
    if [&from, &to]
        .iter()
        .any(|at| at.as_ref().is_some_and(|a| **a < 0))
    {
        return Err(Errno::EINVAL);
    }
    match (pipe_in, pipe_out) {
        (None, None) => return Err(Errno::EINVAL),
        (Some(a), Some(b)) if a.same_pipe(b)? => return Err(Errno::EINVAL),
        (Some(_), None) if appends(&out) => return Err(Errno::EINVAL),
        _ => {}
    }
    let wait = |f: &OpenFile| flags & SPLICE_F_NONBLOCK == 0 && !nonblock(f);
    let mut len = len.min(MAX_RW_COUNT);
    if let Some(p) = pipe_out {
        len = len.min(p.room(!wait(&out))?);
    }
    let mut from = Side {
        file: &input,
        at: from,
    };
    let mut to = Side { file: &out, at: to };
    let Some(pipe) = pipe_in else {
        // The room of the pipe `out`, waited for above.
        let mut buf = vec![0u8; len];
        let n = from.read(&mut buf)?;
        if let Some(p) = pipe_out.filter(|_| n > 0) {
            p.put(&buf[..n])?;
        }
        return Ok(n);
    };
    let mut buf = vec![0u8; len.min(PIPE_CAPACITY)];
    let n = pipe.take(UserBuf::from_mut(&mut buf), !wait(&input))?;
    if n == 0 {
        return Ok(0);
    }
    let written = to.write(&buf[..n]);
    pipe.give_back(&buf[written.unwrap_or(0)..n])?;
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::{self, tests::test_dir};
    use crate::linux::fcntl::*;
    use crate::pipe::pipe2;

    fn file(path: &str, flags: u32, data: &[u8]) -> i32 {
        let fd = fs::openat(AT_FDCWD, path.as_bytes(), O_RDWR | O_CREAT, 0o644).unwrap();
        assert_eq!(fs::write(fd, UserBuf::from_ref(data)), Ok(data.len()));
        fs::close(fd).unwrap();
        fs::openat(AT_FDCWD, path.as_bytes(), flags, 0).unwrap()
    }

    fn all(fd: i32) -> Vec<u8> {
        let mut b = vec![0u8; fs::fstat(fd).unwrap().size as usize + 1];
        let n = fs::pread(fd, UserBuf::from_mut(&mut b), 0).unwrap();
        b.truncate(n);
        b
    }

    fn offset(fd: i32) -> i64 {
        fs::lseek(fd, 0, SEEK_CUR).unwrap()
    }

    fn close(fds: &[i32]) {
        for fd in fds {
            fs::close(*fd).unwrap();
        }
    }

    /// Bytes that show a chunk in the wrong place.
    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    #[test]
    fn sendfile_copies_a_file_to_a_file() {
        let d = test_dir("sendfile");
        let data = pattern(2 * CHUNK + 1000);
        let a = file(&format!("{d}/a"), O_RDONLY, &data);
        let b = file(&format!("{d}/b"), O_RDWR, b"");
        // At the files' offsets, more than there is.
        assert_eq!(sendfile(b, a, None, data.len() + 5), Ok(data.len()));
        assert!(all(b) == data);
        assert_eq!(
            (offset(a), offset(b)),
            (data.len() as i64, data.len() as i64)
        );
        assert_eq!(sendfile(b, a, None, 10), Ok(0));
        // At a place: it moves, the file's offset does not.
        let mut at = 100;
        assert_eq!(sendfile(b, a, Some(&mut at), 50), Ok(50));
        assert_eq!((at, offset(a)), (150, data.len() as i64));
        assert!(all(b)[data.len()..] == data[100..150]);

        let mut below = -1;
        assert_eq!(sendfile(b, a, Some(&mut below), 1), Err(Errno::EINVAL));
        assert_eq!(sendfile(a, b, None, 1), Err(Errno::EBADF));
        let append = file(&format!("{d}/c"), O_WRONLY | O_APPEND, b"");
        assert_eq!(sendfile(append, a, None, 1), Err(Errno::EINVAL));
        assert_eq!(sendfile(b, append, None, 1), Err(Errno::EBADF));
        let dir = fs::openat(AT_FDCWD, d.as_bytes(), O_RDONLY | O_DIRECTORY, 0).unwrap();
        assert_eq!(sendfile(b, dir, None, 1), Err(Errno::EINVAL));
        let [r, w] = pipe2(0).unwrap();
        assert_eq!(sendfile(b, r, None, 1), Err(Errno::EINVAL));
        assert_eq!(sendfile(b, r, Some(&mut 0), 1), Err(Errno::ESPIPE));
        close(&[a, b, append, dir, r, w]);
    }

    /// A pipe takes one filling; what it did not take is still to come.
    #[test]
    fn sendfile_fills_a_pipe_once() {
        let d = test_dir("sendfile-pipe");
        let data = pattern(PIPE_CAPACITY + 500);
        let a = file(&format!("{d}/a"), O_RDONLY, &data);
        let [r, w] = pipe2(O_NONBLOCK).unwrap();
        assert_eq!(sendfile(w, a, None, data.len()), Ok(PIPE_CAPACITY));
        assert_eq!(offset(a), PIPE_CAPACITY as i64);
        assert_eq!(sendfile(w, a, None, 500), Err(Errno::EAGAIN));
        let mut b = vec![0u8; PIPE_CAPACITY];
        assert_eq!(fs::read(r, UserBuf::from_mut(&mut b)), Ok(PIPE_CAPACITY));
        assert!(b == data[..PIPE_CAPACITY]);
        assert_eq!(sendfile(w, a, None, 1000), Ok(500));
        close(&[a, r, w]);
    }

    #[test]
    fn copy_file_range_copies_between_places() {
        let d = test_dir("copy-range");
        let a = file(&format!("{d}/a"), O_RDWR, b"0123456789");
        let b = file(&format!("{d}/b"), O_RDWR, b"abcdefghij");
        let (mut from, mut to) = (2, 5);
        assert_eq!(
            copy_file_range(a, Some(&mut from), b, Some(&mut to), 3, 0),
            Ok(3)
        );
        assert_eq!((from, to, offset(a), offset(b)), (5, 8, 0, 0));
        assert_eq!(all(b), b"abcde234ij");
        // At the files' own offsets, to the end of the first.
        assert_eq!(copy_file_range(a, None, b, None, 100, 0), Ok(10));
        assert_eq!(all(b), b"0123456789");
        assert_eq!(copy_file_range(a, None, b, None, 100, 0), Ok(0));
        // Inside one file: apart, not over each other.
        let (mut from, mut to) = (0, 5);
        assert_eq!(
            copy_file_range(a, Some(&mut from), a, Some(&mut to), 6, 0),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            copy_file_range(a, Some(&mut from), a, Some(&mut to), 5, 0),
            Ok(5)
        );
        assert_eq!(all(a), b"0123401234");
        assert_eq!(copy_file_range(a, None, b, None, 1, 1), Err(Errno::EINVAL));
        let [r, w] = pipe2(0).unwrap();
        assert_eq!(copy_file_range(r, None, b, None, 1, 0), Err(Errno::EINVAL));
        close(&[a, b, r, w]);
    }

    /// The way `android.os.FileUtils.copy` empties a pipe into a file and
    /// fills one from a file.
    #[test]
    fn splice_between_a_pipe_and_a_file() {
        let d = test_dir("splice");
        let data = pattern(PIPE_CAPACITY + 10);
        let a = file(&format!("{d}/a"), O_RDONLY, &data);
        let b = file(&format!("{d}/b"), O_RDWR, b"");
        let [r, w] = pipe2(0).unwrap();
        // One filling, though nobody reads and more was asked for.
        assert_eq!(splice(a, None, w, None, 1 << 20, 5), Ok(PIPE_CAPACITY));
        assert_eq!(
            splice(a, None, w, None, 1, SPLICE_F_NONBLOCK),
            Err(Errno::EAGAIN)
        );
        assert_eq!(splice(r, None, b, None, 1 << 20, 5), Ok(PIPE_CAPACITY));
        let mut at = PIPE_CAPACITY as i64;
        assert_eq!(splice(a, Some(&mut at), w, None, 100, 0), Ok(10));
        assert_eq!((at, offset(a)), (data.len() as i64, PIPE_CAPACITY as i64));
        assert_eq!(splice(r, None, b, None, 4, 0), Ok(4));
        assert_eq!(splice(r, None, b, None, 100, 0), Ok(6));
        assert_eq!(
            splice(r, None, b, None, 1, SPLICE_F_NONBLOCK),
            Err(Errno::EAGAIN)
        );
        assert!(all(b) == data);
        fs::close(w).unwrap();
        // Every write end is closed: the end.
        assert_eq!(splice(r, None, b, None, 1, 0), Ok(0));

        assert_eq!(splice(a, None, b, None, 1, 0), Err(Errno::EINVAL));
        assert_eq!(splice(r, None, b, None, 1, 0x10), Err(Errno::EINVAL));
        assert_eq!(splice(r, Some(&mut 0), b, None, 1, 0), Err(Errno::ESPIPE));
        close(&[a, b, r]);
    }

    /// Between sockets that do not block, as Go's `net` copies one
    /// connection to another: what the receiving socket has no room for
    /// stays in the pipe.
    #[test]
    fn splice_keeps_what_a_full_socket_does_not_take() {
        use crate::socket::{AF_UNIX, SOCK_NONBLOCK, SOCK_STREAM, socketpair};
        let [out, peer] = socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0).unwrap();
        let [input, source] = socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0).unwrap();
        let [r, w] = pipe2(O_NONBLOCK).unwrap();
        assert_eq!(splice(input, None, w, None, 100, 0), Err(Errno::EAGAIN));

        let mut sent = Vec::new();
        let mut got = Vec::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut full = false;
        for round in 0..64u8 {
            let data = vec![round; 9000];
            assert_eq!(fs::write(source, UserBuf::from_ref(&data)), Ok(9000));
            sent.extend(data);
            assert_eq!(splice(input, None, w, None, 9000, 0), Ok(9000));
            loop {
                match splice(r, None, out, None, 1 << 16, 0) {
                    Ok(_) => {}
                    Err(Errno::EAGAIN) => {
                        let left = &mut 0i32;
                        let p = left as *mut i32 as usize;
                        crate::fd::ioctl(r, crate::linux::ioctl::FIONREAD, p).unwrap();
                        if *left == 0 {
                            break;
                        }
                        // The socket is full: its reader makes room.
                        full = true;
                        let n = fs::read(peer, UserBuf::from_mut(&mut buf)).unwrap();
                        got.extend_from_slice(&buf[..n]);
                    }
                    Err(e) => panic!("{e:?}"),
                }
            }
        }
        while let Ok(n) = fs::read(peer, UserBuf::from_mut(&mut buf)) {
            got.extend_from_slice(&buf[..n]);
        }
        assert!(full, "the socket never filled up");
        assert!(got == sent);
        close(&[out, peer, input, source, r, w]);
    }
}
