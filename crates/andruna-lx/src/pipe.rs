//! Pipes (`pipe2`, and with a name [`crate::fs::fifo`]): a byte channel
//! inside this process, and between processes once an end is passed to
//! another one (ADR 0260).
//!
//! Semantics follow Linux: 64 KiB capacity, writes of at most `PIPE_BUF`
//! bytes are atomic, reads return what is there (0 at end of file once
//! every write end is closed), a write with no read end left raises
//! `SIGPIPE` and fails with `EPIPE`, `O_NONBLOCK` gives `EAGAIN`, and a
//! blocked call returns `EINTR` when a signal arrives.
//!
//! An end that Binder passes on becomes an end of a Windows pipe
//! ([`PipeEnd::export`]); a thread here moves the bytes between that and
//! the lx pipe, in the place of the end that was passed. The receiver does
//! the same with the handle it gets ([`adopt`]), from its first use of it:
//! an end that is only passed on moves nothing.
//!
//! # Deviations from Linux
//!
//! - Between processes the capacity is larger than 64 KiB (the pipe on each
//!   side and Windows' own), so a write can complete although the reader
//!   has not come that far, a writer learns one write late that the
//!   reader is gone, and what a process wrote just before it ended abruptly
//!   can be lost. `O_NONBLOCK` is not passed along with an end.
//! - A child process started by
//!   `execve` after `vfork` (ADR 0225) gets a Windows pipe in its place,
//!   and a thread of this process copies between the two
//!   ([`crate::child`]): the data and the end-of-file arrive as on Linux,
//!   but a write in the child completes once the copy thread has taken it,
//!   so the capacity seen by the child is larger than 64 KiB. Of a named
//!   pipe opened for both directions the child gets the write end.
//! - An end of a named pipe opened for both directions cannot be passed to
//!   another process.
//! - `O_DIRECT` (packet mode) is refused with `EINVAL`.
//! - Opening `/proc/self/fd/N` of a pipe again is not supported.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, FileOps, OpenFile};
use crate::linux::fcntl::{O_ACCMODE, O_CLOEXEC, O_DIRECT, O_NONBLOCK, O_RDONLY, O_WRONLY};
use crate::linux::poll::*;
use crate::linux::stat::{S_IFIFO, StatData};
use crate::sys::{OwnedHandle, hostpipe};
use crate::util::{UserBuf, lock};
use crate::waitq;

/// `PIPE_BUF`: writes up to this size are atomic.
pub const PIPE_BUF: usize = 4096;
/// The capacity of a pipe (Linux's default, 16 pages).
pub const PIPE_CAPACITY: usize = 65536;

/// Inode numbers of pipes and sockets (`pipefs`, `sockfs`).
pub(crate) fn next_ino() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0x10000);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Default)]
struct State {
    buf: VecDeque<u8>,
    readers: usize,
    writers: usize,
    /// How many readers and writers there have been.
    readers_ever: u64,
    writers_ever: u64,
    /// The pumps that write here what another process sends: they stop
    /// waiting for it when no reader is left.
    sources: Vec<Weak<hostpipe::Reader>>,
}

impl State {
    /// How many bytes fit. (`give_back` can fill a pipe over its capacity.)
    fn free(&self) -> usize {
        PIPE_CAPACITY.saturating_sub(self.buf.len())
    }

    /// Counts a new end.
    fn open(&mut self, read: bool, write: bool) {
        self.readers += usize::from(read);
        self.readers_ever += u64::from(read);
        self.writers += usize::from(write);
        self.writers_ever += u64::from(write);
    }
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<State>,
    /// Event generation for edge-triggered epoll.
    events: AtomicU64,
}

/// The open pipes with a name, by volume and file id. An open end keeps
/// the file, so its id is not given to another.
static NAMED: Mutex<BTreeMap<(u64, u64), Weak<Shared>>> = Mutex::new(BTreeMap::new());

impl Shared {
    /// The pipe of the file `id`, a new one when no end of it is open.
    fn named(id: (u64, u64)) -> Arc<Self> {
        let mut all = lock(&NAMED);
        all.retain(|_, s| s.strong_count() > 0);
        if let Some(s) = all.get(&id).and_then(Weak::upgrade) {
            return s;
        }
        let s = Arc::<Self>::default();
        all.insert(id, Arc::downgrade(&s));
        s
    }

    /// Reports a state change of the pipe.
    fn changed(&self) {
        self.events.fetch_add(1, Ordering::SeqCst);
        waitq::notify();
    }
}

/// One end of an lx pipe, or both of one with a name, counted among its
/// readers or writers.
#[derive(Debug)]
struct Local {
    shared: Arc<Shared>,
    read: bool,
    write: bool,
}

/// What an end is an end of.
#[derive(Debug)]
enum Side {
    /// A pipe of this process.
    Local(Arc<Local>),
    /// A Windows pipe that another process has the other end of, or gets
    /// it; nothing here has used it yet.
    Host(Arc<OwnedHandle>),
}

/// The file of a pipe with a name.
#[derive(Debug)]
struct Name {
    file: OwnedHandle,
    path: Vec<u8>,
    /// Opened with no writer there, how many there had been: until the
    /// next one a reader is not told of a hang-up.
    no_writer_since: Option<u64>,
}

/// One end of a pipe, or both of one with a name (`O_RDWR`).
#[derive(Debug)]
pub struct PipeEnd {
    side: Mutex<Side>,
    read: bool,
    write: bool,
    ino: u64,
    name: Option<Name>,
}

impl PipeEnd {
    /// Opens a pipe with a name: `file` is its file, `id` the file's
    /// volume and id, `flags` those of `open`. One direction waits for
    /// the other, unless `O_NONBLOCK` is set.
    pub(crate) fn open(
        id: (u64, u64),
        file: OwnedHandle,
        path: Vec<u8>,
        flags: u32,
    ) -> SysResult<Self> {
        let nonblock = flags & O_NONBLOCK != 0;
        let (read, write) = match flags & O_ACCMODE {
            O_RDONLY => (true, false),
            O_WRONLY => (false, true),
            _ => (true, true),
        };
        let shared = Shared::named(id);
        // Who is there now can be gone before the wait below: this end is
        // counted under the lock that looks.
        let (there, readers, writers) = {
            let mut s = lock(&shared.state);
            if nonblock && !read && s.readers == 0 {
                return Err(Errno::ENXIO);
            }
            let there = if read { s.writers > 0 } else { s.readers > 0 };
            let before = (there, s.readers_ever, s.writers_ever);
            s.open(read, write);
            before
        };
        let local = Arc::new(Local {
            shared,
            read,
            write,
        });
        local.shared.changed();
        if !nonblock && read != write && !there {
            waitq::wait_until(None, || {
                let s = lock(&local.shared.state);
                // One that came and went counts too.
                let came = if read {
                    s.writers_ever != writers
                } else {
                    s.readers_ever != readers
                };
                Ok(came.then_some(()))
            })?;
        }
        Ok(Self {
            side: Mutex::new(Side::Local(local)),
            read,
            write,
            ino: id.1,
            name: Some(Name {
                file,
                path,
                no_writer_since: (read && !there).then_some(writers),
            }),
        })
    }

    /// The file of a pipe with a name.
    pub(crate) fn file(&self) -> Option<windows::Win32::Foundation::HANDLE> {
        self.name.as_ref().map(|n| n.file.raw())
    }

    /// Whether this is the write end.
    pub fn is_write_end(&self) -> bool {
        self.write
    }

    /// The lx pipe of this end; an end from another process gets one, and
    /// the thread that connects the two, here.
    fn local(&self) -> SysResult<Arc<Local>> {
        let mut side = lock(&self.side);
        let host = match &*side {
            Side::Local(l) => return Ok(l.clone()),
            Side::Host(h) => h.clone(),
        };
        let (r, w) = local_pair();
        let (mine, other) = if self.write { (w, r) } else { (r, w) };
        pump(other, host)?;
        let mine = Arc::new(mine);
        *side = Side::Local(mine.clone());
        Ok(mine)
    }

    /// The Windows handle to pass to another process in place of this end.
    /// It stays valid until this end is used here again or closed. An end
    /// that is shared with another process by both using it (one of them
    /// reads some of the data, the other the rest) works as on Linux: who
    /// gets which bytes is open.
    pub fn export(&self) -> SysResult<Arc<OwnedHandle>> {
        if self.read && self.write {
            return Err(Errno::EOPNOTSUPP);
        }
        let mut side = lock(&self.side);
        let local = match &*side {
            Side::Host(h) => return Ok(h.clone()),
            Side::Local(l) => l.clone(),
        };
        let (r, w) = hostpipe::pair()?;
        let (mine, other) = if self.write { (w, r) } else { (r, w) };
        // The pump is a reader or writer in the place of this end.
        pump(Local::another(&local), Arc::new(other))?;
        let mine = Arc::new(mine);
        *side = Side::Host(mine.clone());
        Ok(mine)
    }

    /// Whether `other` is an end of the same pipe.
    pub(crate) fn same_pipe(&self, other: &PipeEnd) -> SysResult<bool> {
        Ok(Arc::ptr_eq(&self.local()?.shared, &other.local()?.shared))
    }

    /// Waits until something fits into the pipe; how much does.
    pub(crate) fn room(&self, nonblock: bool) -> SysResult<usize> {
        let l = self.local()?;
        let r = waitq::wait_until(None, || {
            let s = lock(&l.shared.state);
            match s.free() {
                _ if s.readers == 0 => Err(Errno::EPIPE),
                0 if nonblock => Err(Errno::EAGAIN),
                0 => Ok(None),
                n => Ok(Some(n)),
            }
        });
        if r == Err(Errno::EPIPE) {
            raise_sigpipe();
        }
        r
    }

    /// Puts all of `data` in, for which there was [`Self::room`]; another
    /// writer may have been quicker, so the pipe can get fuller than it
    /// should.
    pub(crate) fn put(&self, data: &[u8]) -> SysResult<()> {
        let l = self.local()?;
        {
            let mut s = lock(&l.shared.state);
            if s.readers > 0 {
                s.buf.extend(data);
                drop(s);
                l.shared.changed();
                return Ok(());
            }
        }
        raise_sigpipe();
        Err(Errno::EPIPE)
    }

    /// Reads what is there, up to the length of `buf` (0 at the end).
    pub(crate) fn take(&self, buf: UserBuf, nonblock: bool) -> SysResult<usize> {
        self.local()?.shared.read(buf, nonblock)
    }

    /// Puts bytes just taken back to the front.
    pub(crate) fn give_back(&self, data: &[u8]) -> SysResult<()> {
        if data.is_empty() {
            return Ok(());
        }
        let l = self.local()?;
        {
            let mut s = lock(&l.shared.state);
            for b in data.iter().rev() {
                s.buf.push_front(*b);
            }
        }
        l.shared.changed();
        Ok(())
    }
}

impl Local {
    /// One more end like `l`.
    fn another(l: &Local) -> Local {
        lock(&l.shared.state).open(l.read, l.write);
        Local {
            shared: l.shared.clone(),
            read: l.read,
            write: l.write,
        }
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        let sources = {
            let mut s = lock(&self.shared.state);
            s.readers -= usize::from(self.read);
            s.writers -= usize::from(self.write);
            if s.readers == 0 && s.writers == 0 {
                s.buf.clear();
            }
            if s.readers == 0 {
                std::mem::take(&mut s.sources)
            } else {
                Vec::new()
            }
        };
        for r in sources.iter().filter_map(Weak::upgrade) {
            r.stop();
        }
        self.shared.changed();
    }
}

/// Moves bytes between `end` of an lx pipe and the Windows pipe `host`, on
/// a thread of its own, until either is at its end; both are then given up.
fn pump(end: Local, host: Arc<OwnedHandle>) -> SysResult<()> {
    const CHUNK: usize = PIPE_CAPACITY;
    let run: Box<dyn FnOnce() + Send> = if end.write {
        let source = Arc::new(hostpipe::Reader::new(host)?);
        {
            let mut s = lock(&end.shared.state);
            if s.readers == 0 {
                source.stop();
            }
            s.sources.push(Arc::downgrade(&source));
        }
        Box::new(move || {
            let mut buf = vec![0u8; CHUNK];
            while let Ok(n @ 1..) = source.read(&mut buf) {
                match end.shared.write(UserBuf::from_ref(&buf[..n]), false) {
                    Ok((_, false)) => {}
                    _ => break,
                }
            }
        })
    } else {
        Box::new(move || {
            let mut buf = vec![0u8; CHUNK];
            loop {
                match end.shared.read(UserBuf::from_mut(&mut buf), false) {
                    Ok(0) => break,
                    Ok(n) if hostpipe::write_all(host.raw(), &buf[..n]).is_ok() => {}
                    Err(Errno::EINTR) => {}
                    _ => break,
                }
            }
        })
    };
    std::thread::Builder::new()
        .name("lx-pipe".into())
        .spawn(run)
        .map(|_| ())
        .map_err(|_| Errno::EAGAIN)
}

/// Copies `src` to the caller's buffer.
pub(crate) fn copy_to_user(buf: UserBuf, at: usize, src: &[u8]) -> SysResult<()> {
    if src.is_empty() {
        return Ok(());
    }
    if buf.ptr().is_null() {
        return Err(Errno::EFAULT);
    }
    // SAFETY: `at + src.len() <= buf.len()` (callers), inside the caller's
    // buffer (UserBuf contract).
    unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), buf.ptr().add(at), src.len()) };
    Ok(())
}

/// Reads `len` bytes from the caller's buffer at `at`.
pub(crate) fn copy_from_user(buf: UserBuf, at: usize, len: usize) -> SysResult<Vec<u8>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    if buf.ptr().is_null() {
        return Err(Errno::EFAULT);
    }
    // SAFETY: `at + len <= buf.len()` (callers), inside the caller's
    // buffer (UserBuf contract).
    Ok(unsafe { core::slice::from_raw_parts(buf.ptr().add(at), len) }.to_vec())
}

fn nonblock(file: &OpenFile) -> bool {
    file.status_flags() & O_NONBLOCK != 0
}

/// Raises `SIGPIPE` for the calling thread, as a write to a broken pipe or
/// socket does.
pub(crate) fn raise_sigpipe() {
    let _ = crate::signal::tgkill(
        None,
        crate::process::gettid(),
        crate::linux::signal::SIGPIPE,
        None,
    );
}

impl Shared {
    fn read(&self, buf: UserBuf, nonblock: bool) -> SysResult<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = waitq::wait_until(None, || {
            let mut s = lock(&self.state);
            if !s.buf.is_empty() {
                let n = buf.len().min(s.buf.len());
                let (a, b) = s.buf.as_slices();
                let first = n.min(a.len());
                copy_to_user(buf, 0, &a[..first])?;
                copy_to_user(buf, first, &b[..n - first])?;
                s.buf.drain(..n);
                return Ok(Some(n));
            }
            if s.writers == 0 {
                return Ok(Some(0));
            }
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            Ok(None)
        })?;
        if n > 0 {
            self.changed();
        }
        Ok(n)
    }

    /// The bytes taken, and whether the pipe has no reader any more (the
    /// caller raises the signal); `EPIPE` when that is so from the start.
    fn write(&self, buf: UserBuf, nonblock: bool) -> SysResult<(usize, bool)> {
        let len = buf.len();
        if len == 0 {
            return Ok((0, false));
        }
        let mut done = 0usize;
        loop {
            let r = waitq::wait_until(None, || {
                let mut s = lock(&self.state);
                if s.readers == 0 {
                    return Err(Errno::EPIPE);
                }
                let free = s.free();
                let left = len - done;
                // Atomic writes wait for room for all of it.
                let need = if left <= PIPE_BUF { left } else { 1 };
                if free >= need {
                    let n = left.min(free);
                    let data = copy_from_user(buf, done, n)?;
                    s.buf.extend(data);
                    return Ok(Some(n));
                }
                if nonblock {
                    return Err(Errno::EAGAIN);
                }
                Ok(None)
            });
            match r {
                Ok(n) => {
                    done += n;
                    self.changed();
                    if done == len {
                        return Ok((done, false));
                    }
                }
                Err(Errno::EPIPE) if done > 0 => return Ok((done, true)),
                Err(e) if done > 0 && (e == Errno::EAGAIN || e == Errno::EINTR) => {
                    return Ok((done, false));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

impl FileOps for PipeEnd {
    fn read(&self, file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        self.local()?.shared.read(buf, nonblock(file))
    }

    fn write(&self, file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let r = self.local()?.shared.write(buf, nonblock(file));
        if matches!(r, Err(Errno::EPIPE) | Ok((_, true))) {
            raise_sigpipe();
        }
        r.map(|(n, _)| n)
    }

    fn stat(&self) -> SysResult<StatData> {
        if let Some(file) = self.file() {
            let info = crate::sys::file::info(file)?;
            return Ok(crate::fs::file::stat_from_info(&info));
        }
        Ok(StatData {
            // pipefs.
            dev: 0xc,
            ino: self.ino,
            mode: S_IFIFO | 0o600,
            nlink: 1,
            uid: crate::process::uid(),
            gid: crate::process::gid(),
            blksize: 4096,
            ..StatData::default()
        })
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(match &self.name {
            Some(n) => n.path.clone(),
            None => format!("pipe:[{}]", self.ino).into_bytes(),
        })
    }

    fn poll_generation(&self) -> u64 {
        // Without its thread nothing has happened to the end yet.
        self.local()
            .map_or(0, |l| l.shared.events.load(Ordering::SeqCst))
    }

    /// `FIONREAD`: the bytes in the pipe (Linux answers on either end).
    fn ioctl(&self, _file: &OpenFile, cmd: u32, arg: usize) -> SysResult<i64> {
        match cmd {
            crate::linux::ioctl::FIONREAD => {
                let n = lock(&self.local()?.shared.state).buf.len();
                crate::fd::put_int(arg, n as i32)
            }
            _ => Err(Errno::ENOTTY),
        }
    }

    fn poll(&self) -> u32 {
        let Ok(l) = self.local() else {
            return POLLERR;
        };
        let s = lock(&l.shared.state);
        let mut ev = 0;
        if self.read {
            if !s.buf.is_empty() {
                ev |= POLLIN | POLLRDNORM;
            }
            let none = self.name.as_ref().and_then(|n| n.no_writer_since);
            if s.writers == 0 && none != Some(s.writers_ever) {
                ev |= POLLHUP;
            }
        }
        if self.write {
            if s.free() >= PIPE_BUF {
                ev |= POLLOUT | POLLWRNORM;
            }
            if s.readers == 0 {
                ev |= POLLERR;
            }
        }
        ev
    }
}

/// The read and the write end of a new lx pipe.
fn local_pair() -> (Local, Local) {
    let shared = Arc::<Shared>::default();
    lock(&shared.state).open(true, true);
    let end = |write: bool| Local {
        shared: shared.clone(),
        read: !write,
        write,
    };
    (end(false), end(true))
}

fn open_file(side: Side, write: bool, ino: u64, status: u32) -> Arc<OpenFile> {
    let end = PipeEnd {
        side: Mutex::new(side),
        read: !write,
        write,
        ino,
        name: None,
    };
    let mode = if write { O_WRONLY } else { O_RDONLY };
    Arc::new(OpenFile::new(Box::new(end), mode | status))
}

/// `pipe2`: returns the read and write descriptors.
pub fn pipe2(flags: u32) -> SysResult<[i32; 2]> {
    if flags & O_DIRECT != 0 || flags & !(O_CLOEXEC | O_NONBLOCK | O_DIRECT) != 0 {
        return Err(Errno::EINVAL);
    }
    let status = flags & O_NONBLOCK;
    let cloexec = flags & O_CLOEXEC != 0;
    let ino = next_ino();
    let (r, w) = local_pair();
    let r = open_file(Side::Local(Arc::new(r)), false, ino, status);
    let w = open_file(Side::Local(Arc::new(w)), true, ino, status);
    let rfd = FDS.insert(r, cloexec, 0)?;
    match FDS.insert(w, cloexec, 0) {
        Ok(wfd) => Ok([rfd, wfd]),
        Err(e) => {
            let _ = FDS.close(rfd);
            Err(e)
        }
    }
}

/// Whether a handle from another process is an end of a pipe that
/// [`adopt`] takes: `Some(true)` for the write end. (A sequenced-packet
/// pipe is a socket: [`crate::hostsock`].)
pub fn host_end(h: windows::Win32::Foundation::HANDLE) -> Option<bool> {
    if crate::hostsock::is_host_socket_handle(h.0) {
        return None;
    }
    hostpipe::is_write_end(h)
}

/// The open file of a pipe end that another process passed here.
///
/// # Safety
///
/// `h` is a handle of this process that nothing else owns, and `write` is
/// what [`host_end`] says of it.
pub unsafe fn adopt(h: windows::Win32::Foundation::HANDLE, write: bool) -> Arc<OpenFile> {
    let side = Side::Host(Arc::new(OwnedHandle::from_raw(h)));
    open_file(side, write, next_ino(), 0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fs;

    #[test]
    fn data_eof_and_epipe() {
        let [r, w] = pipe2(O_CLOEXEC).unwrap();
        assert_eq!(fs::write(w, UserBuf::from_ref(b"hello")), Ok(5));
        let mut b = [0u8; 16];
        assert_eq!(fs::read(r, UserBuf::from_mut(&mut b)), Ok(5));
        assert_eq!(&b[..5], b"hello");
        assert_eq!(FDS.get(r).unwrap().ops().poll(), 0);
        assert_eq!(FDS.get(w).unwrap().ops().poll(), POLLOUT | POLLWRNORM);
        // A blocked reader gets the data written later.
        let t = std::thread::spawn(move || {
            let mut b = [0u8; 4];
            let n = fs::read(r, UserBuf::from_mut(&mut b));
            (n, b)
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(fs::write(w, UserBuf::from_ref(b"abcd")), Ok(4));
        let (n, got) = t.join().unwrap();
        assert_eq!(n, Ok(4));
        assert_eq!(&got, b"abcd");
        fs::close(w).unwrap();
        assert_eq!(fs::read(r, UserBuf::from_mut(&mut b)), Ok(0));
        assert_eq!(FDS.get(r).unwrap().ops().poll(), POLLHUP);
        fs::close(r).unwrap();
    }

    #[test]
    fn nonblocking_and_full() {
        let [r, w] = pipe2(O_NONBLOCK).unwrap();
        let mut b = [0u8; 8];
        assert_eq!(fs::read(r, UserBuf::from_mut(&mut b)), Err(Errno::EAGAIN));
        let big = vec![1u8; PIPE_CAPACITY + 100];
        assert_eq!(fs::write(w, UserBuf::from_ref(&big)), Ok(PIPE_CAPACITY));
        assert_eq!(
            fs::write(w, UserBuf::from_ref(&big[..1])),
            Err(Errno::EAGAIN)
        );
        let st = fs::fstat(r).unwrap();
        assert_eq!(st.mode & crate::linux::stat::S_IFMT, S_IFIFO);
        fs::close(r).unwrap();
        fs::close(w).unwrap();
        assert_eq!(pipe2(O_DIRECT), Err(Errno::EINVAL));
        assert_eq!(pipe2(0x1), Err(Errno::EINVAL));
    }

    #[test]
    fn ioctls_on_pipes() {
        use crate::fd::ioctl;
        use crate::linux::ioctl::*;
        let [r, w] = pipe2(0).unwrap();
        let mut n = -1i32;
        let np = &mut n as *mut i32 as usize;
        assert_eq!(ioctl(r, FIONREAD, np), Ok(0));
        assert_eq!(n, 0);
        assert_eq!(fs::write(w, UserBuf::from_ref(b"hello")), Ok(5));
        assert_eq!(ioctl(r, FIONREAD, np), Ok(0));
        assert_eq!(n, 5);
        n = -1;
        assert_eq!(ioctl(w, FIONREAD, np), Ok(0));
        assert_eq!(n, 5);
        // Not a terminal: tcgetattr fails with ENOTTY.
        let mut termios = [0u8; 60];
        let tp = termios.as_mut_ptr() as usize;
        assert_eq!(ioctl(r, TCGETS, tp), Err(Errno::ENOTTY));
        // The requests every descriptor has.
        let mut on = 1i32;
        assert_eq!(ioctl(r, FIONBIO, &mut on as *mut i32 as usize), Ok(0));
        assert_ne!(FDS.get(r).unwrap().status_flags() & O_NONBLOCK, 0);
        on = 0;
        assert_eq!(ioctl(r, FIONBIO, &mut on as *mut i32 as usize), Ok(0));
        assert_eq!(FDS.get(r).unwrap().status_flags() & O_NONBLOCK, 0);
        assert_eq!(ioctl(r, FIOCLEX, 0), Ok(0));
        assert!(FDS.cloexec(r).unwrap());
        assert_eq!(ioctl(r, FIONCLEX, 0), Ok(0));
        assert!(!FDS.cloexec(r).unwrap());
        assert_eq!(ioctl(r, FIONREAD, 0), Err(Errno::EFAULT));
        fs::close(r).unwrap();
        fs::close(w).unwrap();
        // A closed descriptor. Not `r`: a test running in parallel may get
        // its number for a new descriptor; the table's last slot is never
        // used by the tests.
        let closed = crate::fd::NOFILE_MAX as i32 - 1;
        assert_eq!(ioctl(closed, FIONREAD, np), Err(Errno::EBADF));
    }

    /// What Binder does with a descriptor passed to another process: the
    /// receiver gets a duplicate of the handle. Both are in this process
    /// here, which the code cannot tell.
    pub(crate) fn pass(fd: i32) -> i32 {
        use windows::Win32::Foundation::*;
        use windows::Win32::System::Threading::GetCurrentProcess;
        let f = FDS.get(fd).unwrap();
        let h = f.downcast::<PipeEnd>().unwrap().export().unwrap();
        let mut dup = HANDLE::default();
        // SAFETY: duplicates a live handle within this process.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                h.raw(),
                GetCurrentProcess(),
                &mut dup,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
            .unwrap();
        }
        let write = host_end(dup).expect("a pipe end");
        // SAFETY: the duplicate made above.
        let file = unsafe { adopt(dup, write) };
        FDS.insert(file, true, 0).unwrap()
    }

    fn read_all(fd: i32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut b = vec![0u8; 10_000];
        loop {
            match fs::read(fd, UserBuf::from_mut(&mut b)).unwrap() {
                0 => return out,
                n => out.extend_from_slice(&b[..n]),
            }
        }
    }

    fn eventually(what: &str, f: impl Fn() -> bool) {
        let t = std::time::Instant::now();
        while !f() {
            assert!(t.elapsed().as_secs() < 5, "{what}");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn a_read_end_passed_on_gets_everything_and_the_end() {
        let data: Vec<u8> = (0..1_000_000u32).map(|i| (i % 251) as u8).collect();
        for passes in 1..=2 {
            let [r, w] = pipe2(O_CLOEXEC).unwrap();
            assert_eq!(fs::write(w, UserBuf::from_ref(&data[..100])), Ok(100));
            let mut remote = r;
            for _ in 0..passes {
                let next = pass(remote);
                fs::close(remote).unwrap();
                remote = next;
            }
            let rest = data[100..].to_vec();
            let t = std::thread::spawn(move || {
                assert_eq!(fs::write(w, UserBuf::from_ref(&rest)), Ok(rest.len()));
                fs::close(w).unwrap();
            });
            assert!(read_all(remote) == data, "{passes}");
            t.join().unwrap();
            assert_ne!(FDS.get(remote).unwrap().ops().poll() & POLLHUP, 0);
            fs::close(remote).unwrap();
        }
    }

    #[test]
    fn a_write_end_passed_on_counts_as_a_writer() {
        let [r, w] = pipe2(O_CLOEXEC).unwrap();
        let remote = pass(w);
        let f = FDS.get(remote).unwrap();
        assert!(f.downcast::<PipeEnd>().unwrap().is_write_end());
        drop(f);
        fs::close(w).unwrap();
        assert_eq!(fs::write(remote, UserBuf::from_ref(b"from there")), Ok(10));
        let mut b = [0u8; 32];
        assert_eq!(fs::read(r, UserBuf::from_mut(&mut b)), Ok(10));
        assert_eq!(FDS.get(r).unwrap().ops().poll(), 0, "a writer is left");
        fs::close(remote).unwrap();
        assert_eq!(read_all(r), b"");
        fs::close(r).unwrap();
    }

    #[test]
    fn closing_the_reader_reaches_the_writer_of_the_other_process() {
        let broken = |fd: i32| FDS.get(fd).unwrap().ops().poll() & POLLERR != 0;
        let write = |fd: i32| {
            let f = FDS.get(fd).unwrap();
            let l = f.downcast::<PipeEnd>().unwrap().local().unwrap();
            let _ = l.shared.write(UserBuf::from_ref(b"x"), true);
        };
        // The write end is remote and its reader here closes, while the
        // pump waits for data.
        let [r, w] = pipe2(O_CLOEXEC).unwrap();
        let remote = pass(w);
        fs::close(w).unwrap();
        fs::close(r).unwrap();
        eventually("EPIPE for a remote writer", || {
            write(remote);
            broken(remote)
        });
        fs::close(remote).unwrap();
        // The read end is remote and closes, used and unused.
        for used in [false, true] {
            let [r, w] = pipe2(O_CLOEXEC).unwrap();
            let remote = pass(r);
            fs::close(r).unwrap();
            if used {
                assert_eq!(FDS.get(remote).unwrap().ops().poll(), 0);
            }
            fs::close(remote).unwrap();
            eventually("EPIPE for a local writer", || {
                write(w);
                broken(w)
            });
            fs::close(w).unwrap();
        }
    }

    #[test]
    fn a_reader_that_closes_early_ends_a_waiting_writer() {
        use std::time::{Duration, Instant};
        for round in 0..300u32 {
            let [r, w] = pipe2(O_CLOEXEC).unwrap();
            let remote = pass(r);
            fs::close(r).unwrap();
            let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let d = done.clone();
            let writer = std::thread::spawn(move || {
                // More than the buffers on the way hold.
                let data = vec![7u8; 1_000_000];
                let f = FDS.get(w).unwrap();
                let l = f.downcast::<PipeEnd>().unwrap().local().unwrap();
                let r = l.shared.write(UserBuf::from_ref(&data), false);
                d.store(true, std::sync::atomic::Ordering::SeqCst);
                r
            });
            let mut b = [0u8; 5];
            if round % 3 != 0 {
                assert!(fs::read(remote, UserBuf::from_mut(&mut b)).unwrap() > 0);
            }
            if round % 2 == 0 {
                std::thread::sleep(Duration::from_micros(u64::from(round % 700)));
            }
            fs::close(remote).unwrap();
            let t = Instant::now();
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                assert!(
                    t.elapsed() < Duration::from_secs(5),
                    "round {round}: the writer waits on"
                );
                std::thread::sleep(Duration::from_micros(200));
            }
            let got = writer.join().unwrap();
            assert!(
                matches!(got, Ok((_, true)) | Err(Errno::EPIPE)),
                "round {round}: {got:?}"
            );
            fs::close(w).unwrap();
        }
    }

    #[test]
    fn an_end_that_stays_open_here_works_on() {
        let [r, w] = pipe2(O_CLOEXEC).unwrap();
        // Passed, but the receiver never came to use it.
        fs::close(pass(r)).unwrap();
        assert_eq!(fs::write(w, UserBuf::from_ref(b"kept")), Ok(4));
        let mut b = [0u8; 8];
        assert_eq!(fs::read(r, UserBuf::from_mut(&mut b)), Ok(4));
        assert_eq!(&b[..4], b"kept");
        fs::close(w).unwrap();
        assert_eq!(read_all(r), b"");
        fs::close(r).unwrap();
    }

    #[test]
    fn other_handles_are_no_pipe_ends() {
        use std::os::windows::io::AsRawHandle;
        let f = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let h = windows::Win32::Foundation::HANDLE(f.as_raw_handle());
        assert_eq!(host_end(h), None);
        let (a, _b) = andruna_seqpacket::SeqPacket::pair().unwrap();
        let h = windows::Win32::Foundation::HANDLE(a.as_raw_handle());
        assert_eq!(host_end(h), None);
    }
}
