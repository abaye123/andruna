//! The socket system calls on internet sockets ([`crate::inet`]).
//! [`super::syscall_ext::dispatch`] forwards a socket call here when its
//! descriptor is an internet socket.
//!
//! # Safety
//!
//! As for [`super::syscall`]: pointer arguments satisfy the contract of
//! the system call named by the number.

use super::syscall_ext::{MsgHdr, iovecs, user_bytes, write_addr};
use super::{read_arg, write_arg};
use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, OpenFile};
use crate::inet::{self, InetSocket};
use crate::linux::syscall_nr::Sysno;
use crate::pipe;
use crate::util::UserBuf;

/// The longest address a caller can pass (`sizeof(struct sockaddr_storage)`).
const ADDR_MAX: u32 = 128;

fn with_inet<T>(fd: i32, f: impl FnOnce(&OpenFile, &InetSocket) -> SysResult<T>) -> SysResult<T> {
    let file = inet::inet_of(fd)?;
    let s = file.downcast::<InetSocket>().ok_or(Errno::ENOTSOCK)?;
    f(&file, s)
}

/// # Safety
///
/// `p` is NULL or readable for `len` bytes.
pub(super) unsafe fn addr_bytes(p: usize, len: u32) -> SysResult<Vec<u8>> {
    if len > ADDR_MAX {
        return Err(Errno::EINVAL);
    }
    if p == 0 {
        return Err(Errno::EFAULT);
    }
    // SAFETY: contract.
    unsafe { user_bytes(p, len as usize) }
}

/// Dispatches a socket call on the internet socket `a[0]`.
///
/// # Safety
///
/// See the module documentation.
pub(crate) unsafe fn dispatch(sysno: Sysno, a: [i64; 6]) -> SysResult<i64> {
    let int = |i: usize| a[i] as i32;
    let uint = |i: usize| a[i] as u32;
    let ptr = |i: usize| a[i] as usize;
    let fd = int(0);
    // SAFETY: every call below forwards pointer arguments under the
    // contract of this function.
    unsafe {
        match sysno {
            Sysno::Bind => {
                let addr = addr_bytes(ptr(1), uint(2))?;
                with_inet(fd, |_, s| s.bind(&addr)).map(|()| 0)
            }
            Sysno::Listen => with_inet(fd, |_, s| s.listen(int(1))).map(|()| 0),
            Sysno::Connect => {
                let addr = addr_bytes(ptr(1), uint(2))?;
                with_inet(fd, |f, s| s.connect(f, &addr)).map(|()| 0)
            }
            Sysno::Accept | Sysno::Accept4 => {
                let flags = if sysno == Sysno::Accept4 { int(3) } else { 0 };
                let (nfd, peer) = inet::accept4(fd, flags)?;
                if let Err(e) = write_addr(ptr(1), ptr(2), &peer) {
                    let _ = FDS.close(nfd);
                    return Err(e);
                }
                Ok(i64::from(nfd))
            }
            Sysno::Getsockname => {
                let b = with_inet(fd, |_, s| Ok(s.local_addr()))?;
                write_addr(ptr(1), ptr(2), &b).map(|()| 0)
            }
            Sysno::Getpeername => {
                let b = with_inet(fd, |_, s| s.peer_addr())?;
                write_addr(ptr(1), ptr(2), &b).map(|()| 0)
            }
            Sysno::Sendto => {
                let data = user_bytes(ptr(1), ptr(2))?;
                let to = if ptr(4) == 0 {
                    None
                } else {
                    Some(addr_bytes(ptr(4), uint(5))?)
                };
                with_inet(fd, |f, s| s.send(f, &data, to.as_deref(), int(3))).map(|n| n as i64)
            }
            Sysno::Recvfrom => {
                let r = with_inet(fd, |f, s| s.recv(f, ptr(2), int(3)))?;
                pipe::copy_to_user(UserBuf::new(ptr(1) as *mut u8, ptr(2)), 0, &r.data)?;
                if ptr(4) != 0 {
                    match &r.from {
                        Some(b) => write_addr(ptr(4), ptr(5), b)?,
                        // A stream socket gives no address; Linux sets
                        // the length to 0.
                        None => write_arg(ptr(5) as *mut i32, 0)?,
                    }
                }
                Ok(r.len as i64)
            }
            Sysno::Sendmsg => sys_sendmsg(fd, ptr(1), int(2)),
            Sysno::Recvmsg => sys_recvmsg(fd, ptr(1), int(2)),
            Sysno::Shutdown => with_inet(fd, |_, s| s.shutdown(int(1))).map(|()| 0),
            Sysno::Setsockopt => {
                if int(4) < 0 {
                    return Err(Errno::EINVAL);
                }
                let val = user_bytes(ptr(3), ptr(4).min(256))?;
                with_inet(fd, |_, s| s.setsockopt(int(1), int(2), &val)).map(|()| 0)
            }
            Sysno::Getsockopt => {
                let v = with_inet(fd, |_, s| s.getsockopt(int(1), int(2)))?;
                let len = read_arg(ptr(4) as *const i32)?;
                if len < 0 {
                    return Err(Errno::EINVAL);
                }
                let n = v.len().min(len as usize);
                pipe::copy_to_user(UserBuf::new(ptr(3) as *mut u8, n), 0, &v[..n])?;
                write_arg(ptr(4) as *mut i32, n as i32).map(|()| 0)
            }
            _ => Err(Errno::ENOSYS),
        }
    }
}

/// `readv`/`writev` on an internet socket: the buffers as one message (a
/// datagram stays whole).
///
/// # Safety
///
/// Each iovec is a valid buffer.
pub(crate) unsafe fn iov(
    file: &OpenFile,
    s: &InetSocket,
    iov: &[[u64; 2]],
    write: bool,
) -> SysResult<i64> {
    if write {
        let mut data = Vec::new();
        for &[base, len] in iov {
            // SAFETY: each iovec is a readable buffer (contract).
            data.extend(unsafe { user_bytes(base as usize, len as usize) }?);
        }
        return s.send(file, &data, None, 0).map(|n| n as i64);
    }
    let total: usize = iov.iter().map(|v| v[1] as usize).sum();
    let r = s.recv(file, total, 0)?;
    // SAFETY: contract.
    unsafe { scatter(iov, &r.data) }?;
    Ok(r.data.len() as i64)
}

/// Copies `data` into the caller's buffers in order.
///
/// # Safety
///
/// Each iovec is a writable buffer.
pub(super) unsafe fn scatter(iov: &[[u64; 2]], data: &[u8]) -> SysResult<()> {
    let mut off = 0;
    for &[base, len] in iov {
        if off >= data.len() {
            break;
        }
        let n = (len as usize).min(data.len() - off);
        // SAFETY: each iovec is a writable buffer (contract).
        let buf = unsafe { UserBuf::new(base as *mut u8, n) };
        pipe::copy_to_user(buf, 0, &data[off..off + n])?;
        off += n;
    }
    Ok(())
}

/// # Safety
///
/// `msg` is a readable `struct msghdr` with valid buffers.
unsafe fn sys_sendmsg(fd: i32, msg: usize, flags: i32) -> SysResult<i64> {
    // SAFETY: contract.
    let m = unsafe { read_arg(msg as *const MsgHdr) }?;
    let mut data = Vec::new();
    // SAFETY: contract.
    for [base, len] in unsafe { iovecs(m.iov, m.iovlen) }? {
        // SAFETY: each iovec is a readable buffer (contract).
        data.extend(unsafe { user_bytes(base as usize, len as usize) }?);
    }
    // No control message is supported on internet sockets (IP_PKTINFO,
    // IP_TOS, ... have no Winsock path here); refuse rather than ignore.
    if m.controllen >= 16 {
        return Err(Errno::EINVAL);
    }
    let to = if m.name == 0 {
        None
    } else {
        // SAFETY: contract.
        Some(unsafe { addr_bytes(m.name as usize, m.namelen) }?)
    };
    with_inet(fd, |f, s| s.send(f, &data, to.as_deref(), flags)).map(|n| n as i64)
}

/// # Safety
///
/// `msg` is a readable and writable `struct msghdr` with valid buffers.
unsafe fn sys_recvmsg(fd: i32, msg: usize, flags: i32) -> SysResult<i64> {
    // SAFETY: contract.
    let mut m = unsafe { read_arg(msg as *const MsgHdr) }?;
    // SAFETY: contract.
    let iov = unsafe { iovecs(m.iov, m.iovlen) }?;
    let total: usize = iov.iter().map(|v| v[1] as usize).sum();
    let r = with_inet(fd, |f, s| s.recv(f, total, flags))?;
    // SAFETY: contract.
    unsafe { scatter(&iov, &r.data) }?;
    m.controllen = 0;
    m.flags = r.flags;
    if m.name != 0 {
        match &r.from {
            Some(a) => {
                let n = a.len().min(m.namelen as usize);
                // SAFETY: the caller's name buffer of `namelen` bytes.
                pipe::copy_to_user(unsafe { UserBuf::new(m.name as *mut u8, n) }, 0, &a[..n])?;
                m.namelen = a.len() as u32;
            }
            None => m.namelen = 0,
        }
    }
    // SAFETY: contract.
    unsafe { write_arg(msg as *mut MsgHdr, m) }?;
    Ok(r.len as i64)
}
