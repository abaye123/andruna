//! The socket system calls on netlink sockets ([`crate::netlink`]).
//! [`super::syscall_ext::dispatch`] forwards a socket call here when its
//! descriptor is a netlink socket.
//!
//! # Safety
//!
//! As for [`super::syscall`]: pointer arguments satisfy the contract of
//! the system call named by the number.

use super::inet::{addr_bytes, scatter};
use super::syscall_ext::{MsgHdr, iovecs, user_bytes, write_addr};
use super::{read_arg, write_arg};
use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, OpenFile};
use crate::linux::syscall_nr::Sysno;
use crate::netlink::{Netlink, sockaddr};
use crate::pipe;
use crate::util::UserBuf;

/// Dispatches a socket call on the netlink socket `a[0]`.
///
/// # Safety
///
/// See the module documentation.
pub(crate) unsafe fn dispatch(sysno: Sysno, a: [i64; 6]) -> SysResult<i64> {
    let int = |i: usize| a[i] as i32;
    let uint = |i: usize| a[i] as u32;
    let ptr = |i: usize| a[i] as usize;
    let file = FDS.get(int(0))?;
    let s = file.downcast::<Netlink>().ok_or(Errno::ENOTSOCK)?;
    // SAFETY: every call below forwards pointer arguments under the
    // contract of this function.
    unsafe {
        match sysno {
            // Android's policy: an app may not bind a netlink socket.
            Sysno::Bind => Err(Errno::EACCES),
            Sysno::Connect => s.connect(&addr_bytes(ptr(1), uint(2))?).map(|()| 0),
            Sysno::Getsockname => write_addr(ptr(1), ptr(2), &s.local_addr()).map(|()| 0),
            Sysno::Getpeername => write_addr(ptr(1), ptr(2), &sockaddr(0)).map(|()| 0),
            Sysno::Sendto => {
                let data = user_bytes(ptr(1), ptr(2))?;
                let to = if ptr(4) == 0 {
                    None
                } else {
                    Some(addr_bytes(ptr(4), uint(5))?)
                };
                s.send(&data, to.as_deref(), int(3)).map(|n| n as i64)
            }
            Sysno::Recvfrom => {
                let r = s.recv(&file, ptr(2), int(3))?;
                pipe::copy_to_user(UserBuf::new(ptr(1) as *mut u8, ptr(2)), 0, &r.data)?;
                if ptr(4) != 0 {
                    write_addr(ptr(4), ptr(5), &sockaddr(0))?;
                }
                Ok(r.len as i64)
            }
            Sysno::Sendmsg => {
                let m = read_arg(ptr(1) as *const MsgHdr)?;
                let data = gather(&iovecs(m.iov, m.iovlen)?)?;
                let to = if m.name == 0 {
                    None
                } else {
                    Some(addr_bytes(m.name as usize, m.namelen)?)
                };
                s.send(&data, to.as_deref(), int(2)).map(|n| n as i64)
            }
            Sysno::Recvmsg => {
                let mut m = read_arg(ptr(1) as *const MsgHdr)?;
                let iov = iovecs(m.iov, m.iovlen)?;
                let total: usize = iov.iter().map(|v| v[1] as usize).sum();
                let r = s.recv(&file, total, int(2))?;
                scatter(&iov, &r.data)?;
                m.controllen = 0;
                m.flags = r.flags;
                if m.name != 0 {
                    let from = sockaddr(0);
                    let n = from.len().min(m.namelen as usize);
                    pipe::copy_to_user(UserBuf::new(m.name as *mut u8, n), 0, &from[..n])?;
                    m.namelen = from.len() as u32;
                }
                write_arg(ptr(1) as *mut MsgHdr, m)?;
                Ok(r.len as i64)
            }
            Sysno::Setsockopt => {
                let val = user_bytes(ptr(3), ptr(4).min(256))?;
                s.setsockopt(int(1), int(2), &val).map(|()| 0)
            }
            Sysno::Getsockopt => {
                let v = s.getsockopt(int(1), int(2))?;
                let len = read_arg(ptr(4) as *const i32)?;
                if len < 0 {
                    return Err(Errno::EINVAL);
                }
                let n = v.len().min(len as usize);
                pipe::copy_to_user(UserBuf::new(ptr(3) as *mut u8, n), 0, &v[..n])?;
                write_arg(ptr(4) as *mut i32, n as i32).map(|()| 0)
            }
            // listen, accept, accept4, shutdown.
            _ => Err(Errno::EOPNOTSUPP),
        }
    }
}

/// The caller's buffers as one message.
///
/// # Safety
///
/// Each iovec is a readable buffer.
unsafe fn gather(iov: &[[u64; 2]]) -> SysResult<Vec<u8>> {
    let mut data = Vec::new();
    for &[base, len] in iov {
        // SAFETY: each iovec is a readable buffer (contract).
        data.extend(unsafe { user_bytes(base as usize, len as usize) }?);
    }
    Ok(data)
}

/// `readv`/`writev` on a netlink socket: the buffers as one message.
///
/// # Safety
///
/// Each iovec is a valid buffer.
pub(crate) unsafe fn iov(
    file: &OpenFile,
    s: &Netlink,
    iov: &[[u64; 2]],
    write: bool,
) -> SysResult<i64> {
    if write {
        // SAFETY: contract.
        let data = unsafe { gather(iov) }?;
        return s.send(&data, None, 0).map(|n| n as i64);
    }
    let total: usize = iov.iter().map(|v| v[1] as usize).sum();
    let r = s.recv(file, total, 0)?;
    // SAFETY: contract.
    unsafe { scatter(iov, &r.data) }?;
    Ok(r.data.len() as i64)
}
