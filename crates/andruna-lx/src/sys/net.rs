//! Winsock: the sockets behind lx's `AF_INET` and `AF_INET6` sockets
//! ([`crate::inet`]) and the host's name resolution.
//!
//! Addresses cross this module as Windows `SOCKADDR` bytes; errors as the
//! Winsock error code (`WSAGetLastError`). Converting both to Linux is the
//! caller's job.

use core::ffi::c_void;
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Networking::WinSock as ws;
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
use windows::core::PCWSTR;

use super::OwnedHandle;

/// A Winsock error code.
pub type WsaError = i32;
/// `WSAEWOULDBLOCK`.
pub const WOULDBLOCK: WsaError = ws::WSAEWOULDBLOCK.0;
/// `sizeof(SOCKADDR_STORAGE)`.
const STORAGE: usize = 128;

fn last_error() -> WsaError {
    // SAFETY: reads the calling thread's Winsock error; no arguments.
    unsafe { ws::WSAGetLastError() }.0
}

/// Initializes Winsock once for the process (version 2.2).
pub fn startup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let mut data = ws::WSADATA::default();
        // SAFETY: `data` is a valid out structure. A failure leaves every
        // later call failing with WSANOTINITIALISED, which callers report.
        let _ = unsafe { ws::WSAStartup(0x0202, &mut data) };
    });
}

/// `poll` bits of [`Sock::poll`] (`WSAPOLLFD` values).
pub mod pollbits {
    pub const RDNORM: i16 = 0x100;
    pub const WRNORM: i16 = 0x10;
    pub const ERR: i16 = 0x1;
    pub const HUP: i16 = 0x2;
}

/// Network event bits of [`Sock::enum_events`] (`FD_*`).
pub mod fd {
    pub const READ: i32 = 0x1;
    pub const WRITE: i32 = 0x2;
    pub const ACCEPT: i32 = 0x8;
    pub const CONNECT: i32 = 0x10;
    pub const CLOSE: i32 = 0x20;
    pub const ALL: i32 = READ | WRITE | ACCEPT | CONNECT | CLOSE;
    pub const CONNECT_BIT: usize = 4;
    pub const CLOSE_BIT: usize = 5;
}

/// An owned Winsock socket, closed on drop. The socket behind it can be
/// replaced once by one another process connected ([`Sock::adopt`]).
#[derive(Debug)]
pub struct Sock {
    current: AtomicUsize,
    /// The socket [`Sock::adopt`] replaced, `INVALID_SOCKET` before. It
    /// stays open until this value is dropped: another thread may have
    /// read its handle just before the swap (the inet watcher does, for
    /// `WSAEnumNetworkEvents`), and a handle closed under it is used
    /// after close: a contained process ended with `STATUS_INVALID_HANDLE`
    /// in that window, and the value could also have named another object
    /// by then.
    retired: AtomicUsize,
}

// SAFETY: a SOCKET is a kernel handle value; Winsock calls on it are safe
// from any thread.
unsafe impl Send for Sock {}
// SAFETY: as above; every method takes `&self` and Winsock serializes
// concurrent calls on one socket itself.
unsafe impl Sync for Sock {}

impl Drop for Sock {
    fn drop(&mut self) {
        for s in [*self.current.get_mut(), *self.retired.get_mut()] {
            if s != ws::INVALID_SOCKET.0 {
                // SAFETY: the sockets are owned by this value and each is
                // closed once. A failure cannot be reported from drop.
                let _ = unsafe { ws::closesocket(ws::SOCKET(s)) };
            }
        }
    }
}

fn check(r: i32) -> Result<(), WsaError> {
    if r == ws::SOCKET_ERROR {
        Err(last_error())
    } else {
        Ok(())
    }
}

fn count(r: i32) -> Result<usize, WsaError> {
    if r == ws::SOCKET_ERROR {
        Err(last_error())
    } else {
        Ok(r as usize)
    }
}

impl Sock {
    fn wrap(s: ws::SOCKET) -> Self {
        Self {
            current: AtomicUsize::new(s.0),
            retired: AtomicUsize::new(ws::INVALID_SOCKET.0),
        }
    }

    fn raw(&self) -> ws::SOCKET {
        ws::SOCKET(self.current.load(Ordering::Acquire))
    }

    /// A socket another process duplicated into this one
    /// (`WSADuplicateSocketW`'s `WSAPROTOCOL_INFOW` bytes), not inherited
    /// by child processes.
    pub fn from_protocol_info(info: &[u8]) -> Result<Self, WsaError> {
        startup();
        if info.len() != size_of::<ws::WSAPROTOCOL_INFOW>() {
            return Err(ws::WSAEINVAL.0);
        }
        let mut pi = ws::WSAPROTOCOL_INFOW::default();
        // SAFETY: `info` holds exactly one WSAPROTOCOL_INFOW (checked
        // above), a plain-data structure; copied into an aligned one.
        unsafe {
            core::ptr::copy_nonoverlapping(
                info.as_ptr(),
                &mut pi as *mut ws::WSAPROTOCOL_INFOW as *mut u8,
                info.len(),
            )
        };
        // SAFETY: `pi` is a valid protocol info structure for the call's
        // duration; Winsock takes the family, type and protocol from it.
        let s = unsafe {
            ws::WSASocketW(
                ws::FROM_PROTOCOL_INFO,
                ws::FROM_PROTOCOL_INFO,
                ws::FROM_PROTOCOL_INFO,
                Some(&pi),
                0,
                ws::WSA_FLAG_OVERLAPPED | ws::WSA_FLAG_NO_HANDLE_INHERIT,
            )
        };
        s.map(Self::wrap).map_err(|_| last_error())
    }

    /// The socket as a stream of Rust's, which owns it from here on.
    pub fn into_stream(self) -> std::net::TcpStream {
        use std::os::windows::io::FromRawSocket;
        let raw = self.current.swap(ws::INVALID_SOCKET.0, Ordering::AcqRel);
        // SAFETY: a live socket this value owned and no longer has.
        unsafe { std::net::TcpStream::from_raw_socket(raw as u64) }
    }

    /// Puts `other`'s socket behind this value. The one that was there
    /// stays open, unused, until this value is dropped, so that calls
    /// another thread makes on it at the same time see a live socket.
    pub fn adopt(&self, other: Sock) {
        let new = other.current.swap(ws::INVALID_SOCKET.0, Ordering::AcqRel);
        let old = self.current.swap(new, Ordering::AcqRel);
        let earlier = self.retired.swap(old, Ordering::AcqRel);
        // A socket replaced before (not done today) closes with `other`.
        other.current.store(earlier, Ordering::Release);
    }

    /// `WSASocketW` with Windows family, type and protocol numbers. The
    /// handle is not inherited by child processes.
    pub fn new(family: i32, ty: i32, protocol: i32) -> Result<Self, WsaError> {
        startup();
        // SAFETY: plain values; no protocol info structure.
        let s = unsafe {
            ws::WSASocketW(
                family,
                ty,
                protocol,
                None,
                0,
                ws::WSA_FLAG_OVERLAPPED | ws::WSA_FLAG_NO_HANDLE_INHERIT,
            )
        };
        s.map(Self::wrap).map_err(|_| last_error())
    }

    /// Makes `event` signaled when any of the network events `mask`
    /// ([`fd`]) happens; also makes the socket non-blocking.
    pub fn event_select(&self, event: &OwnedHandle, mask: i32) -> Result<(), WsaError> {
        let ev = ws::WSAEVENT(event.raw().0 as isize);
        // SAFETY: a live socket and a live event handle; the association
        // ends when the socket is closed, before the event is (the event
        // lives for the whole process).
        check(unsafe { ws::WSAEventSelect(self.raw(), Some(ev), mask) })
    }

    /// The network events recorded since the last call (clearing them),
    /// with the error code of each event bit.
    pub fn enum_events(&self) -> Option<(i32, [i32; 10])> {
        let mut ne = ws::WSANETWORKEVENTS::default();
        // SAFETY: a live socket; no event to reset; `ne` is a valid out
        // structure.
        let r = unsafe { ws::WSAEnumNetworkEvents(self.raw(), ws::WSAEVENT(0), &mut ne) };
        (r == 0).then_some((ne.lNetworkEvents, ne.iErrorCode))
    }

    /// `WSAPoll` of this one socket without waiting: the `revents`
    /// ([`pollbits`]), 0 when the call fails.
    pub fn poll(&self, events: i16) -> i16 {
        let mut p = ws::WSAPOLLFD {
            fd: self.raw(),
            events: ws::WSAPOLL_EVENT_FLAGS(events),
            revents: ws::WSAPOLL_EVENT_FLAGS(0),
        };
        // SAFETY: one valid entry, no wait.
        let r = unsafe { ws::WSAPoll(&mut p, 1, 0) };
        if r > 0 { p.revents.0 } else { 0 }
    }

    pub fn bind(&self, addr: &[u8]) -> Result<(), WsaError> {
        // SAFETY: `addr` is readable for its length, which is passed.
        check(unsafe {
            ws::bind(
                self.raw(),
                addr.as_ptr() as *const ws::SOCKADDR,
                addr.len() as i32,
            )
        })
    }

    pub fn listen(&self, backlog: i32) -> Result<(), WsaError> {
        // SAFETY: plain values.
        check(unsafe { ws::listen(self.raw(), backlog) })
    }

    pub fn connect(&self, addr: &[u8]) -> Result<(), WsaError> {
        // SAFETY: `addr` is readable for its length, which is passed.
        check(unsafe {
            ws::connect(
                self.raw(),
                addr.as_ptr() as *const ws::SOCKADDR,
                addr.len() as i32,
            )
        })
    }

    /// `accept`: the new socket and the peer's address.
    pub fn accept(&self) -> Result<(Self, Vec<u8>), WsaError> {
        let mut buf = [0u8; STORAGE];
        let mut len = STORAGE as i32;
        // SAFETY: `buf` is writable for `len` bytes; `len` is in-out.
        let s = unsafe {
            ws::accept(
                self.raw(),
                Some(buf.as_mut_ptr() as *mut ws::SOCKADDR),
                Some(&mut len),
            )
        };
        let s = s.map_err(|_| last_error())?;
        Ok((Self::wrap(s), buf[..(len as usize).min(STORAGE)].to_vec()))
    }

    pub fn send(&self, data: &[u8], flags: i32) -> Result<usize, WsaError> {
        let data = &data[..data.len().min(i32::MAX as usize)];
        // SAFETY: `data` is readable for its length.
        count(unsafe { ws::send(self.raw(), data, ws::SEND_RECV_FLAGS(flags)) })
    }

    pub fn sendto(&self, data: &[u8], flags: i32, to: &[u8]) -> Result<usize, WsaError> {
        let data = &data[..data.len().min(i32::MAX as usize)];
        // SAFETY: both buffers are readable for their lengths.
        count(unsafe {
            ws::sendto(
                self.raw(),
                data,
                flags,
                to.as_ptr() as *const ws::SOCKADDR,
                to.len() as i32,
            )
        })
    }

    pub fn recv(&self, buf: &mut [u8], flags: i32) -> Result<usize, WsaError> {
        let n = buf.len().min(i32::MAX as usize);
        // SAFETY: `buf` is writable for its length.
        count(unsafe { ws::recv(self.raw(), &mut buf[..n], ws::SEND_RECV_FLAGS(flags)) })
    }

    /// `recvfrom`: the length and the sender's address.
    pub fn recvfrom(&self, buf: &mut [u8], flags: i32) -> Result<(usize, Vec<u8>), WsaError> {
        let n = buf.len().min(i32::MAX as usize);
        let mut from = [0u8; STORAGE];
        let mut len = STORAGE as i32;
        // SAFETY: both buffers are writable for their lengths; `len` is
        // in-out.
        let r = count(unsafe {
            ws::recvfrom(
                self.raw(),
                &mut buf[..n],
                flags,
                Some(from.as_mut_ptr() as *mut ws::SOCKADDR),
                Some(&mut len),
            )
        })?;
        Ok((r, from[..(len as usize).min(STORAGE)].to_vec()))
    }

    /// `getsockopt` into `buf` (zeroed first): the length Windows wrote.
    pub fn getsockopt(&self, level: i32, opt: i32, buf: &mut [u8]) -> Result<usize, WsaError> {
        buf.fill(0);
        let mut len = buf.len() as i32;
        // SAFETY: `buf` is writable for `len` bytes; `len` is in-out.
        check(unsafe {
            ws::getsockopt(
                self.raw(),
                level,
                opt,
                windows::core::PSTR(buf.as_mut_ptr()),
                &mut len,
            )
        })?;
        Ok((len.max(0) as usize).min(buf.len()))
    }

    pub fn setsockopt(&self, level: i32, opt: i32, val: &[u8]) -> Result<(), WsaError> {
        // SAFETY: `val` is readable for its length.
        check(unsafe { ws::setsockopt(self.raw(), level, opt, Some(val)) })
    }

    fn name_with(
        &self,
        f: unsafe fn(ws::SOCKET, *mut ws::SOCKADDR, *mut i32) -> i32,
    ) -> Result<Vec<u8>, WsaError> {
        let mut buf = [0u8; STORAGE];
        let mut len = STORAGE as i32;
        // SAFETY: `buf` is writable for `len` bytes; `len` is in-out.
        check(unsafe { f(self.raw(), buf.as_mut_ptr() as *mut ws::SOCKADDR, &mut len) })?;
        Ok(buf[..(len as usize).min(STORAGE)].to_vec())
    }

    pub fn sockname(&self) -> Result<Vec<u8>, WsaError> {
        self.name_with(ws::getsockname)
    }

    pub fn peername(&self) -> Result<Vec<u8>, WsaError> {
        self.name_with(ws::getpeername)
    }

    /// `shutdown(SD_SEND)`.
    pub fn shutdown_send(&self) -> Result<(), WsaError> {
        // SAFETY: plain values.
        check(unsafe { ws::shutdown(self.raw(), ws::SD_SEND) })
    }

    /// `ioctlsocket(FIONREAD)`: bytes that can be read now.
    pub fn nread(&self) -> Result<u32, WsaError> {
        let mut n = 0u32;
        // SAFETY: `n` is a valid in-out argument.
        check(unsafe { ws::ioctlsocket(self.raw(), ws::FIONREAD, &mut n) })?;
        Ok(n)
    }

    fn ioctl_in(&self, code: u32, input: &[u8]) -> Result<(), WsaError> {
        let mut ret = 0u32;
        // SAFETY: `input` is readable for its length; no output buffer;
        // synchronous (no overlapped structure or routine).
        check(unsafe {
            ws::WSAIoctl(
                self.raw(),
                code,
                Some(input.as_ptr() as *const c_void),
                input.len() as u32,
                None,
                0,
                &mut ret,
                None,
                None,
            )
        })
    }

    /// Turns off the reports of ICMP port unreachable as `WSAECONNRESET`
    /// on later receives (`SIO_UDP_CONNRESET`), which Linux does not make
    /// on unconnected datagram sockets.
    pub fn no_udp_connreset(&self) -> Result<(), WsaError> {
        self.ioctl_in(ws::SIO_UDP_CONNRESET, &0u32.to_ne_bytes())
    }

    /// No SYN retransmission when the peer answers with a reset
    /// (`SIO_TCP_INITIAL_RTO`), so that a refused loopback connection
    /// fails at once as on Linux instead of after Windows' retries.
    pub fn no_syn_retransmissions(&self) -> Result<(), WsaError> {
        let p = ws::TCP_INITIAL_RTO_PARAMETERS {
            // TCP_INITIAL_RTO_UNSPECIFIED_RTT ((USHORT)-1).
            Rtt: u16::MAX,
            // TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS ((USHORT)-2) in the
            // UCHAR field.
            MaxSynRetransmissions: ws::TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS as u8,
        };
        let mut b = [0u8; 4];
        b[..2].copy_from_slice(&p.Rtt.to_ne_bytes());
        b[2] = p.MaxSynRetransmissions;
        self.ioctl_in(
            ws::SIO_TCP_INITIAL_RTO,
            &b[..size_of::<ws::TCP_INITIAL_RTO_PARAMETERS>()],
        )
    }

    /// Bytes sent and not acknowledged yet (`SIO_TCP_INFO`, version 0).
    pub fn tcp_unacked(&self) -> Result<u32, WsaError> {
        let mut info = ws::TCP_INFO_v0::default();
        let version = 0u32;
        let mut ret = 0u32;
        // SAFETY: the input is the version number, the output a valid
        // TCP_INFO_v0; synchronous.
        check(unsafe {
            ws::WSAIoctl(
                self.raw(),
                ws::SIO_TCP_INFO,
                Some(&version as *const u32 as *const c_void),
                4,
                Some(&mut info as *mut ws::TCP_INFO_v0 as *mut c_void),
                size_of::<ws::TCP_INFO_v0>() as u32,
                &mut ret,
                None,
                None,
            )
        })?;
        Ok(info.BytesInFlight)
    }
}

/// Waits for an event without limit.
pub fn wait(event: &OwnedHandle) {
    // SAFETY: a live event handle.
    let _ = unsafe { WaitForSingleObject(HANDLE(event.raw().0), INFINITE) };
}

/// The `internetClient` capability SID, `S-1-15-3-1`, in its binary
/// form: revision 1, two sub-authorities, authority 15 (app package
/// authority), sub-authorities 3 (capability) and 1.
const INTERNET_CLIENT_SID: [u8; 16] = [1, 2, 0, 0, 0, 0, 0, 15, 3, 0, 0, 0, 1, 0, 0, 0];

/// The `privateNetworkClientServer` capability SID, `S-1-15-3-3`.
const PRIVATE_NETWORK_SID: [u8; 16] = [1, 2, 0, 0, 0, 0, 0, 15, 3, 0, 0, 0, 3, 0, 0, 0];

/// What this process's token says about network access: `None` when the
/// process does not run in an AppContainer, otherwise whether the token
/// holds the `internetClient` capability. A failure to read the token
/// counts as an AppContainer without it.
pub fn app_container_internet() -> Option<bool> {
    app_container_has(INTERNET_CLIENT_SID)
}

/// [`app_container_internet`] for the local network's capability.
pub fn app_container_private_network() -> Option<bool> {
    app_container_has(PRIVATE_NETWORK_SID)
}

fn app_container_has(want: [u8; 16]) -> Option<bool> {
    use windows::Win32::Security::{
        EqualSid, GetTokenInformation, PSID, TOKEN_GROUPS, TOKEN_QUERY, TokenCapabilities,
        TokenIsAppContainer,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut raw = HANDLE::default();
    // SAFETY: the pseudo handle of this process and a valid out pointer;
    // the token handle is owned by `token` from here on.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) }.is_err() {
        return Some(false);
    }
    let token = OwnedHandle::from_raw(raw);
    let mut is_ac = 0u32;
    let mut len = 0u32;
    // SAFETY: a live token handle and a 4-byte buffer for the 4-byte
    // `TokenIsAppContainer` value.
    let r = unsafe {
        GetTokenInformation(
            token.raw(),
            TokenIsAppContainer,
            Some(&mut is_ac as *mut u32 as *mut c_void),
            4,
            &mut len,
        )
    };
    if r.is_err() {
        return Some(false);
    }
    if is_ac == 0 {
        return None;
    }
    // The capabilities: a TOKEN_GROUPS whose SIDs point into the same
    // buffer. A u64 buffer keeps it aligned for the structure.
    let mut need = 0u32;
    // SAFETY: a size query (no buffer); it fails with
    // ERROR_INSUFFICIENT_BUFFER and sets `need`.
    let _ = unsafe { GetTokenInformation(token.raw(), TokenCapabilities, None, 0, &mut need) };
    if (need as usize) < size_of::<TOKEN_GROUPS>() {
        return Some(false);
    }
    let mut buf = vec![0u64; (need as usize).div_ceil(8)];
    // SAFETY: `buf` has at least `need` writable bytes.
    let r = unsafe {
        GetTokenInformation(
            token.raw(),
            TokenCapabilities,
            Some(buf.as_mut_ptr() as *mut c_void),
            need,
            &mut need,
        )
    };
    if r.is_err() {
        return Some(false);
    }
    // SAFETY: Windows wrote a TOKEN_GROUPS at the start of the aligned
    // buffer, followed by `GroupCount` entries and the SIDs they point to,
    // all inside `buf`, which outlives the slice.
    let groups = unsafe {
        let g = &*(buf.as_ptr() as *const TOKEN_GROUPS);
        std::slice::from_raw_parts(g.Groups.as_ptr(), g.GroupCount as usize)
    };
    let found = groups.iter().any(|g| {
        // SAFETY: both are valid SIDs: one from the token, one constant
        // that lives for the call; EqualSid only reads them.
        unsafe { EqualSid(g.Sid, PSID(want.as_ptr() as *mut c_void)) }.is_ok()
    });
    Some(found)
}

/// One result of [`getaddrinfo`], with Windows numbers and address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddrInfo {
    pub flags: i32,
    pub family: i32,
    pub socktype: i32,
    pub protocol: i32,
    pub addr: Vec<u8>,
    pub canonname: Option<String>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// `GetAddrInfoW` with Windows hint values. The error is the
/// `GetAddrInfoW` result (a `WSA*` / `EAI_*` code).
pub fn getaddrinfo(
    node: Option<&str>,
    service: Option<&str>,
    hints: (i32, i32, i32, i32),
) -> Result<Vec<AddrInfo>, i32> {
    startup();
    let (n, s) = (node.map(wide), service.map(wide));
    let h = ws::ADDRINFOW {
        ai_flags: hints.0,
        ai_family: hints.1,
        ai_socktype: hints.2,
        ai_protocol: hints.3,
        ..Default::default()
    };
    let p = |v: &Option<Vec<u16>>| v.as_ref().map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr()));
    let mut res: *mut ws::ADDRINFOW = core::ptr::null_mut();
    // SAFETY: NUL-terminated strings (or NULL) and valid hints; the list
    // is freed below.
    let r = unsafe { ws::GetAddrInfoW(p(&n), p(&s), Some(&h), &mut res) };
    if r != 0 {
        return Err(r);
    }
    let mut out = Vec::new();
    let mut cur = res;
    while !cur.is_null() {
        // SAFETY: a node of the list Windows returned, alive until freed.
        let ai = unsafe { &*cur };
        let addr = if ai.ai_addr.is_null() {
            Vec::new()
        } else {
            // SAFETY: Windows' address of `ai_addrlen` bytes.
            unsafe {
                core::slice::from_raw_parts(ai.ai_addr as *const u8, ai.ai_addrlen.min(STORAGE))
            }
            .to_vec()
        };
        let canonname = if ai.ai_canonname.is_null() {
            None
        } else {
            // SAFETY: a NUL-terminated wide string of the list.
            unsafe { ai.ai_canonname.to_string() }.ok()
        };
        out.push(AddrInfo {
            flags: ai.ai_flags,
            family: ai.ai_family,
            socktype: ai.ai_socktype,
            protocol: ai.ai_protocol,
            addr,
            canonname,
        });
        cur = ai.ai_next;
    }
    // SAFETY: the list returned above, freed once.
    unsafe { ws::FreeAddrInfoW(Some(res)) };
    Ok(out)
}

/// `GetNameInfoW` for the host name of a Windows address (`NI_NAMEREQD`).
pub fn host_name_of(addr: &[u8]) -> Result<String, i32> {
    startup();
    const NI_NAMEREQD: i32 = 0x4;
    let mut host = [0u16; 1025];
    // SAFETY: `addr` is readable for its length; the buffer is writable.
    let r = unsafe {
        ws::GetNameInfoW(
            addr.as_ptr() as *const ws::SOCKADDR,
            ws::socklen_t(addr.len() as i32),
            Some(&mut host),
            None,
            NI_NAMEREQD,
        )
    };
    if r != 0 {
        return Err(r);
    }
    let end = host.iter().position(|&c| c == 0).unwrap_or(host.len());
    Ok(String::from_utf16_lossy(&host[..end]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::GetHandleInformation;

    fn tcp() -> Sock {
        Sock::new(
            i32::from(ws::AF_INET.0),
            ws::SOCK_STREAM.0,
            ws::IPPROTO_TCP.0,
        )
        .unwrap()
    }

    /// A thread that read the socket's handle just before [`Sock::adopt`]
    /// (the inet watcher) still uses a live socket: the replaced one
    /// stays open until the value is dropped.
    #[test]
    fn the_replaced_socket_stays_open_while_the_value_lives() {
        let a = tcp();
        let b = tcp();
        let old = a.raw();
        let new = b.raw();
        a.adopt(b);
        assert_eq!(a.raw(), new);
        let mut flags = 0u32;
        // SAFETY: only asks whether the value names an open handle.
        let open = unsafe { GetHandleInformation(HANDLE(old.0 as *mut c_void), &mut flags) };
        assert!(
            open.is_ok(),
            "the replaced socket was closed under its readers"
        );
        let mut ne = ws::WSANETWORKEVENTS::default();
        // SAFETY: as the watcher calls it; `ne` is a valid out structure.
        let r = unsafe { ws::WSAEnumNetworkEvents(old, ws::WSAEVENT(0), &mut ne) };
        assert_eq!(r, 0, "the replaced socket is not a socket any more");
    }
}
