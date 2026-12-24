//! `/dev/andruna-handle/<value>`: a Windows handle that another process
//! duplicated into this one, adopted as a descriptor (ADR 0089).
//!
//! sysd passes the system server open handles it made for it: the broker
//! channel (a sequenced-packet pipe, ADR 0073) and the files a document
//! grant opens (ADR 0074). Java code in the system server has no way to
//! name a Windows handle, but it can open a path: `open` of
//! `/dev/andruna-handle/<decimal value>` takes ownership of that handle and
//! returns a descriptor for it, as the Binder device does for handles that
//! arrive in a transaction:
//!
//! - a sequenced-packet pipe end becomes an `AF_UNIX`, `SOCK_SEQPACKET`
//!   socket ([`crate::hostsock`]);
//! - a disk file becomes a regular file, with the access mode of the
//!   `open` flags;
//! - a section becomes a shared memory object ([`crate::shm`]).
//!
//! Anything else (a process, a thread, an event, an invalid value) fails
//! with `ENXIO` and the handle is left as it was.
//!
//! With `O_PATH` ("only to pass on", as on Linux) any handle becomes a
//! [`HeldHandle`]: a descriptor that only holds it, with no reader or
//! writer, for passing it on through Binder. The system server opens the
//! task window's `InputChannel` pipe this way: a socket bridge there would
//! read the pipe too, and take the app's input events (two readers of one
//! pipe).
//!
//! `/dev/andruna-handle/stream-<value>` is the same for a pipe end that is a
//! stream to who gets it (a Bluetooth socket, ADR 0268), and only to pass on.
//!
//! The path exists only in a process whose host called [`enable`] (the
//! system server); elsewhere it is an ordinary missing file. Adopting gives
//! no access the process does not already hold: the handle is in its own
//! handle table. A handle is adopted once: the descriptor owns it and
//! closes it, so a second `open` of the same value fails or names whatever
//! Windows reused the value for, exactly as using a closed descriptor
//! number would.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_TYPE_DISK, GetFileType};

use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, FileOps, OpenFile};
use crate::fs::file::RegularFile;
use crate::fs::path::LinuxPath;
use crate::linux::fcntl::{O_CLOEXEC, O_PATH};
use crate::shm::Shm;

/// The directory below `/dev`.
pub const DIR: &[u8] = b"andruna-handle";

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Makes `/dev/andruna-handle/<value>` available in this process.
pub fn enable() {
    ENABLED.store(true, Ordering::SeqCst);
}

/// Whether [`enable`] was called.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

/// The handle value a path names, if it is `/dev/andruna-handle/<n>`
/// with `n` a decimal number without sign or leading zeros.
fn value_of(p: &LinuxPath) -> Option<usize> {
    if p.components.len() != 3 || p.components[0] != b"dev" || p.components[1] != DIR {
        return None;
    }
    value_in(&p.components[2])
}

fn value_in(digits: &[u8]) -> Option<usize> {
    let s = std::str::from_utf8(digits).ok()?;
    if s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) || s.starts_with('0')
    {
        return None;
    }
    s.parse().ok()
}

/// `open` of a path below `/dev/andruna-handle` in a process with the path
/// enabled: `None` for any other path.
pub(crate) fn open(p: &LinuxPath, flags: u32) -> Option<SysResult<i32>> {
    if !enabled() || p.components.len() < 2 || p.components[1] != DIR || p.components[0] != b"dev" {
        return None;
    }
    let stream = p.components.get(2).and_then(|c| c.strip_prefix(b"stream-"));
    let v = match stream {
        Some(digits) => value_in(digits).filter(|_| p.components.len() == 3),
        None => value_of(p),
    };
    let Some(v) = v else {
        return Some(Err(Errno::ENOENT));
    };
    if stream.is_some() {
        return Some(hold(v, true, flags & O_CLOEXEC != 0));
    }
    Some(adopt(v, flags))
}

/// A handle held only to be passed on (`O_PATH`): reading and writing fail
/// with `EBADF`, as for a Linux `O_PATH` descriptor; Binder passes the
/// handle itself. Unlike Linux's, its status flags can be set (`fcntl`).
#[derive(Debug)]
pub struct HeldHandle {
    handle: std::os::windows::io::OwnedHandle,
    stream: bool,
}

impl HeldHandle {
    /// The handle, for passing it to another process.
    pub fn raw_handle(&self) -> std::os::windows::io::RawHandle {
        std::os::windows::io::AsRawHandle::as_raw_handle(&self.handle)
    }

    /// Whether it is a [`crate::hostsock::Kind::Stream`].
    pub fn is_stream(&self) -> bool {
        self.stream
    }
}

impl FileOps for HeldHandle {
    fn read(&self, _file: &OpenFile, _buf: crate::util::UserBuf) -> SysResult<usize> {
        Err(Errno::EBADF)
    }

    fn write(&self, _file: &OpenFile, _buf: crate::util::UserBuf) -> SysResult<usize> {
        Err(Errno::EBADF)
    }

    fn stat(&self) -> SysResult<crate::linux::stat::StatData> {
        Ok(crate::linux::stat::StatData {
            dev: 5,
            mode: crate::linux::stat::S_IFSOCK | 0o600,
            nlink: 1,
            blksize: 4096,
            ..Default::default()
        })
    }
}

/// Takes ownership of handle value `v` only to pass it on.
fn hold(v: usize, stream: bool, cloexec: bool) -> SysResult<i32> {
    let h = HANDLE(v as *mut _);
    // SAFETY: GetHandleInformation only reads the handle table entry;
    // a value that names no handle is refused before it is owned.
    if unsafe { windows::Win32::Foundation::GetHandleInformation(h, &mut 0u32) }.is_err() {
        return Err(Errno::ENXIO);
    }
    // SAFETY: a handle in this process's table that the caller hands
    // over by opening its path; owned by the descriptor from here.
    let owned = unsafe { std::os::windows::io::FromRawHandle::from_raw_handle(h.0) };
    // Status flags of a read-write descriptor, so `fcntl(F_SETFL)` works:
    // libinput's InputChannel sets O_NONBLOCK on the descriptor it wraps
    // (Linux refuses that on an O_PATH descriptor; reading and writing
    // still fail here).
    let file = Arc::new(OpenFile::new(
        Box::new(HeldHandle {
            handle: owned,
            stream,
        }),
        crate::linux::fcntl::O_RDWR,
    ));
    FDS.insert(file, cloexec, 0)
}

/// Takes ownership of handle value `v` and installs a descriptor for it.
fn adopt(v: usize, flags: u32) -> SysResult<i32> {
    let cloexec = flags & O_CLOEXEC != 0;
    let h = HANDLE(v as *mut _);
    if flags & O_PATH != 0 {
        return hold(v, false, cloexec);
    }
    if crate::hostsock::is_host_socket_handle(h.0) {
        // SAFETY: a pipe end in this process's handle table that the caller
        // hands over by opening its path; owned by the descriptor from here.
        let owned = unsafe { std::os::windows::io::FromRawHandle::from_raw_handle(h.0) };
        return crate::hostsock::adopt_handle(owned, crate::hostsock::Kind::Plain, cloexec, 0);
    }
    // SAFETY: GetFileType only reads the handle's object type; an invalid
    // value reports FILE_TYPE_UNKNOWN.
    let ops: Box<dyn FileOps> = if unsafe { GetFileType(h) } == FILE_TYPE_DISK {
        // SAFETY: a file handle the caller hands over (see above).
        Box::new(unsafe { RegularFile::from_raw_handle(h) })
    } else {
        // SAFETY: as above; `None` leaves the handle untouched.
        match unsafe { Shm::adopt_raw(h) } {
            Some(shm) => Box::new(shm),
            None => return Err(Errno::ENXIO),
        }
    };
    let file = Arc::new(OpenFile::new(ops, flags & !O_CLOEXEC));
    FDS.insert(file, cloexec, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs;
    use crate::linux::fcntl::*;
    use crate::util::UserBuf;
    use std::os::windows::io::{AsRawHandle, IntoRawHandle};

    fn path(v: usize) -> Vec<u8> {
        format!("/dev/andruna-handle/{v}").into_bytes()
    }

    #[test]
    fn names() {
        let p = |s: &str| fs::path::normalize(b"/", s.as_bytes()).unwrap();
        assert_eq!(value_of(&p("/dev/andruna-handle/420")), Some(420));
        assert_eq!(value_of(&p("/dev/andruna-handle/0420")), None);
        assert_eq!(value_of(&p("/dev/andruna-handle/0")), None);
        assert_eq!(value_of(&p("/dev/andruna-handle/-4")), None);
        assert_eq!(value_of(&p("/dev/andruna-handle/x")), None);
        assert_eq!(value_of(&p("/dev/andruna-handle")), None);
        assert_eq!(value_of(&p("/dev/other/4")), None);
    }

    /// Files, pipes and refusals in one test: [`enable`] is process-wide.
    #[test]
    fn adopts_files_and_seqpackets() {
        enable();
        // A file: read and written through the descriptor, closed with it.
        let dir = std::env::temp_dir().join(format!("lx-handles-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fp = dir.join("doc.txt");
        std::fs::write(&fp, "\u{5e9}\u{5dc}\u{5d5}\u{5dd}").unwrap();
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fp)
            .unwrap();
        let v = f.into_raw_handle() as usize;
        let fd = fs::openat(AT_FDCWD, &path(v), O_RDWR | O_CLOEXEC, 0).unwrap();
        assert_eq!(FDS.cloexec(fd), Ok(true));
        let mut b = [0u8; 32];
        let n = fs::read(fd, UserBuf::from_mut(&mut b)).unwrap();
        assert_eq!(
            std::str::from_utf8(&b[..n]).unwrap(),
            "\u{5e9}\u{5dc}\u{5d5}\u{5dd}"
        );
        assert_eq!(fs::write(fd, UserBuf::from_ref(b"!")), Ok(1));
        assert_eq!(fs::fstat(fd).unwrap().size, 9);
        fs::close(fd).unwrap();
        assert_eq!(std::fs::read(&fp).unwrap().len(), 9);
        // The descriptor closed the handle: the file can be deleted now.
        std::fs::remove_file(&fp).unwrap();

        // A read-only open of a writable handle reads only.
        std::fs::write(&fp, "abc").unwrap();
        let v = std::fs::File::open(&fp).unwrap().into_raw_handle() as usize;
        let fd = fs::openat(AT_FDCWD, &path(v), O_RDONLY, 0).unwrap();
        assert_eq!(fs::write(fd, UserBuf::from_ref(b"x")), Err(Errno::EBADF));
        fs::close(fd).unwrap();

        // A sequenced-packet pipe end becomes a socket.
        let (mine, theirs) = andruna_seqpacket::SeqPacket::pair().unwrap();
        let v = theirs.into_handle().into_raw_handle() as usize;
        let fd = fs::openat(AT_FDCWD, &path(v), O_RDWR | O_CLOEXEC, 0).unwrap();
        mine.send(b"hello", andruna_seqpacket::Send::Block).unwrap();
        let mut b = [0u8; 16];
        let n = fs::read(fd, UserBuf::from_mut(&mut b)).unwrap();
        assert_eq!(&b[..n], b"hello");
        assert_eq!(fs::write(fd, UserBuf::from_ref(b"back")), Ok(4));
        assert_eq!(
            mine.recv(Some(std::time::Duration::from_secs(5))).unwrap(),
            b"back"
        );
        fs::close(fd).unwrap();

        // Anything else is refused and left alone.
        let ev = std::process::Command::new("cmd")
            .args(["/c", "exit"])
            .spawn()
            .unwrap();
        let v = ev.as_raw_handle() as usize;
        assert_eq!(fs::openat(AT_FDCWD, &path(v), O_RDWR, 0), Err(Errno::ENXIO));
        assert_eq!(
            fs::openat(AT_FDCWD, b"/dev/andruna-handle/abc", O_RDWR, 0),
            Err(Errno::ENOENT)
        );
        drop(ev);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// O_PATH holds a pipe end without reading it: what the other end sends
    /// stays in the pipe for the process the handle is passed to.
    #[test]
    fn o_path_holds_a_pipe_without_reading_it() {
        use std::os::windows::io::FromRawHandle;
        enable();
        let (mine, theirs) = andruna_seqpacket::SeqPacket::pair().unwrap();
        let v = theirs.into_handle().into_raw_handle() as usize;
        let fd = fs::openat(AT_FDCWD, &path(v), O_PATH | O_CLOEXEC, 0).unwrap();
        let f = FDS.get(fd).unwrap();
        let held = f.downcast::<HeldHandle>().expect("a held handle");
        let mut buf = [0u8; 8];
        // SAFETY: `buf` outlives the call.
        let ub = unsafe { UserBuf::new(buf.as_mut_ptr(), buf.len()) };
        assert_eq!(f.ops().read(&f, ub), Err(Errno::EBADF));
        mine.send(b"key", andruna_seqpacket::Send::Block).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        // The receiving process's end: a duplicate of the held handle.
        let mut dup = HANDLE::default();
        // SAFETY: duplicates a handle of this process into this process.
        unsafe {
            windows::Win32::Foundation::DuplicateHandle(
                windows::Win32::System::Threading::GetCurrentProcess(),
                HANDLE(held.raw_handle()),
                windows::Win32::System::Threading::GetCurrentProcess(),
                &mut dup,
                0,
                false,
                windows::Win32::Foundation::DUPLICATE_SAME_ACCESS,
            )
            .unwrap();
        }
        // SAFETY: the duplicate is owned from here.
        let other = andruna_seqpacket::SeqPacket::from_handle(unsafe {
            std::os::windows::io::OwnedHandle::from_raw_handle(dup.0)
        })
        .unwrap();
        assert_eq!(
            other.recv(Some(std::time::Duration::from_secs(2))).unwrap(),
            b"key",
            "the message was left for the receiver"
        );
        FDS.close(fd).unwrap();
    }
}
