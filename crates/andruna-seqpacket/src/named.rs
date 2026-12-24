//! Pipes that another process finds by their name: the server end of one
//! ([`Instance`]), opening it ([`SeqPacket::open`]) and who is on the other
//! side, as Windows says ([`SeqPacket::peer_pid`]).
//!
//! A name is `\\.\pipe\LOCAL\<name>`. In an AppContainer Windows keeps such
//! names in the container's own directory, so no other container finds them
//! or can take one, whatever it asks for. The pipe admits whom the process's
//! own objects admit (the token's default DACL): not everybody for reading,
//! which is what Windows gives a pipe without a descriptor.

use std::io;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::time::Duration;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Security::{
    ACL, GetTokenInformation, InitializeSecurityDescriptor, PSECURITY_DESCRIPTOR,
    SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl, TOKEN_DEFAULT_DACL,
    TOKEN_QUERY, TokenDefaultDacl,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeInfo, GetNamedPipeServerProcessId, NAMED_PIPE_MODE, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_SERVER_END, PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, INFINITE, OpenProcessToken, SetEvent, WaitForMultipleObjects,
};
use windows::core::PCWSTR;

use crate::{Error, SeqPacket, event, raw, wide, win_err};

fn path(name: &str) -> Vec<u16> {
    wide(&format!(r"\\.\pipe\LOCAL\{name}"))
}

/// The bytes of the process token's `TOKEN_DEFAULT_DACL`, aligned for it.
fn default_dacl() -> io::Result<Vec<u64>> {
    let mut token = HANDLE::default();
    // SAFETY: the pseudo handle of this process and a valid out pointer.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }?;
    let mut len = 0u32;
    // SAFETY: asks for the size only.
    let _ = unsafe { GetTokenInformation(token, TokenDefaultDacl, None, 0, &mut len) };
    let mut buf = vec![0u64; (len as usize).div_ceil(8).max(2)];
    // SAFETY: a live token and a buffer of at least `len` bytes.
    let r = unsafe {
        GetTokenInformation(
            token,
            TokenDefaultDacl,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 8) as u32,
            &mut len,
        )
    };
    // SAFETY: the token opened above, closed once.
    let _ = unsafe { CloseHandle(token) };
    r?;
    Ok(buf)
}

/// Ends waits for a client, from any thread, once and for all.
#[derive(Debug)]
pub struct Stop(OwnedHandle);

impl Stop {
    pub fn new() -> io::Result<Stop> {
        event().map(Stop)
    }

    pub fn set(&self) {
        // SAFETY: a live event handle owned by this value.
        let _ = unsafe { SetEvent(raw(&self.0)) };
    }
}

/// The server end of a named pipe that nobody has opened yet. The name is
/// taken while a server end with it is open, and free at once when the last
/// is closed or its process ended, whatever its clients still hold.
#[derive(Debug)]
pub struct Instance {
    pipe: OwnedHandle,
}

impl Instance {
    /// Takes `name`; `None` when it is taken already. `buffer` is what the
    /// pipe holds in each direction.
    pub fn claim(name: &str, buffer: u32) -> io::Result<Option<Instance>> {
        match Self::create(name, buffer, true) {
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) => Ok(None),
            r => r.map(Some),
        }
    }

    /// One more instance of a name this process has.
    pub fn another(name: &str, buffer: u32) -> io::Result<Instance> {
        Self::create(name, buffer, false)
    }

    fn create(name: &str, buffer: u32, first: bool) -> io::Result<Instance> {
        let name = path(name);
        let dacl = default_dacl()?;
        // SAFETY: `default_dacl` filled the buffer with this structure.
        let acl: *const ACL =
            unsafe { (*dacl.as_ptr().cast::<TOKEN_DEFAULT_DACL>()).DefaultDacl }.cast_const();
        let mut sd = SECURITY_DESCRIPTOR::default();
        let psd = PSECURITY_DESCRIPTOR((&raw mut sd).cast());
        // SAFETY: a descriptor on the stack, made here (revision 1); the
        // list lives in `dacl` until the pipe is made. A token without one
        // gives none, and the pipe then admits everybody, as every object
        // such a process makes.
        unsafe {
            InitializeSecurityDescriptor(psd, 1)?;
            SetSecurityDescriptorDacl(psd, true, Some(acl), false)?;
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: psd.0,
            bInheritHandle: false.into(),
        };
        let mut open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: `name` is NUL-terminated, `sa` and what it points to live
        // through the call; the handle is checked and owned.
        let h = unsafe {
            CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                open,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                buffer,
                buffer,
                0,
                Some(&sa),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Instance {
            // SAFETY: a new handle that nothing else owns.
            pipe: unsafe { OwnedHandle::from_raw_handle(h.0) },
        })
    }

    /// Waits until a process opens the pipe, at most `timeout` (`None`: no
    /// limit) or until `stop`. The name stays taken; then
    /// [`Instance::into_pipe`] or [`Instance::disconnect`].
    pub fn accept(&self, stop: Option<&Stop>, timeout: Option<Duration>) -> Result<(), Error> {
        loop {
            match self.accept_one(stop, timeout) {
                // One that came and went before this looked.
                Err(Error::Closed) => self.disconnect(),
                r => return r,
            }
        }
    }

    /// Whether a process has opened the pipe, also one that has closed it
    /// again: what it sent is there to be read.
    pub fn was_opened(&self) -> Result<(), Error> {
        match self.accept_one(None, Some(Duration::ZERO)) {
            Err(Error::Closed) => Ok(()),
            r => r,
        }
    }

    fn accept_one(&self, stop: Option<&Stop>, timeout: Option<Duration>) -> Result<(), Error> {
        let done = event()?;
        let mut ov = OVERLAPPED {
            hEvent: raw(&done),
            ..Default::default()
        };
        // SAFETY: an overlapped server end; `ov` lives until the operation
        // has ended (it is waited for, or cancelled and waited for).
        match unsafe { ConnectNamedPipe(raw(&self.pipe), Some(&mut ov)) } {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(()),
            Err(e) if e.code() == ERROR_NO_DATA.to_hresult() => Err(Error::Closed),
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                let ms = timeout.map_or(INFINITE, |t| {
                    t.as_millis().min(u128::from(INFINITE - 1)) as u32
                });
                let mut on = vec![raw(&done)];
                on.extend(stop.map(|s| raw(&s.0)));
                // SAFETY: live events.
                let w = unsafe { WaitForMultipleObjects(&on, false, ms) };
                let mut n = 0u32;
                // SAFETY: `ov` belongs to the operation above, which is
                // waited for here in any case.
                let r = unsafe {
                    if w != WAIT_OBJECT_0 {
                        let _ = CancelIoEx(raw(&self.pipe), Some(&ov));
                    }
                    GetOverlappedResult(raw(&self.pipe), &ov, &mut n, true)
                };
                match r {
                    Ok(()) => Ok(()),
                    // Cancelled: at the limit or by `stop`.
                    Err(_) if w != WAIT_OBJECT_0 => Err(Error::Timeout),
                    Err(e) => Err(win_err(e)),
                }
            }
            Err(e) => Err(Error::Io(e.into())),
        }
    }

    /// Sends the client away; the instance can be opened again.
    pub fn disconnect(&self) {
        // SAFETY: a server end this value owns, with no operation on it.
        let _ = unsafe { DisconnectNamedPipe(raw(&self.pipe)) };
    }

    /// The pipe to the client that [`Instance::accept`] waited for.
    pub fn into_pipe(self) -> io::Result<SeqPacket> {
        SeqPacket::wrap(self.pipe)
    }
}

/// What opening a name found.
#[derive(Debug)]
pub enum Opened {
    Pipe(SeqPacket),
    /// The name is there and its process has no free instance just now.
    Busy,
    /// Nobody has the name, or it is not for this process.
    None,
}

impl SeqPacket {
    /// Opens the pipe `name`. Its server may identify this process and
    /// nothing more.
    pub fn open(name: &str) -> io::Result<Opened> {
        let name = path(name);
        // SAFETY: `name` is NUL-terminated; the handle is checked and owned.
        let h = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(
                    FILE_FLAG_OVERLAPPED.0 | SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0,
                ),
                None,
            )
        };
        match h {
            // SAFETY: a new handle that nothing else owns.
            Ok(h) => SeqPacket::from_handle(unsafe { OwnedHandle::from_raw_handle(h.0) })
                .map(Opened::Pipe),
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => Ok(Opened::Busy),
            Err(_) => Ok(Opened::None),
        }
    }

    /// The process that made the other end, as Windows recorded it when the
    /// pipe was connected.
    pub fn peer_pid(&self) -> io::Result<u32> {
        let mut flags = NAMED_PIPE_MODE(0);
        let mut pid = 0u32;
        // SAFETY: a pipe handle this value owns, and valid out pointers.
        unsafe {
            GetNamedPipeInfo(self.h(), Some(&mut flags), None, None, None)?;
            if flags.0 & PIPE_SERVER_END.0 != 0 {
                GetNamedPipeClientProcessId(self.h(), &mut pid)?;
            } else {
                GetNamedPipeServerProcessId(self.h(), &mut pid)?;
            }
        }
        Ok(pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Send;

    fn name(what: &str) -> String {
        format!("andruna-named-test-{}-{what}", std::process::id())
    }

    fn opened(name: &str) -> SeqPacket {
        match SeqPacket::open(name).unwrap() {
            Opened::Pipe(p) => p,
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn a_name_is_taken_once_and_is_free_when_its_pipes_are_gone() {
        let n = name("claim");
        assert!(matches!(SeqPacket::open(&n).unwrap(), Opened::None));
        let first = Instance::claim(&n, 4096).unwrap().expect("free");
        assert!(Instance::claim(&n, 4096).unwrap().is_none());
        let c = opened(&n);
        assert!(matches!(SeqPacket::open(&n).unwrap(), Opened::Busy));
        let next = Instance::another(&n, 4096).unwrap();
        first.accept(None, None).unwrap();
        let s = first.into_pipe().unwrap();
        assert_eq!(s.peer_pid().unwrap(), std::process::id());
        assert_eq!(c.peer_pid().unwrap(), std::process::id());
        c.send(b"hello", Send::Block).unwrap();
        assert_eq!(s.recv(None).unwrap(), b"hello");
        // The answer outlives the server's end.
        s.send(b"answer", Send::NonBlock).unwrap();
        drop(s);
        assert_eq!(c.recv(None).unwrap(), b"answer");
        assert!(Instance::claim(&n, 4096).unwrap().is_none());
        // A client that stays does not keep the name.
        drop(next);
        assert!(Instance::claim(&n, 4096).unwrap().is_some());
        drop(c);
        assert!(matches!(SeqPacket::open(&n).unwrap(), Opened::None));
    }

    #[test]
    fn a_client_that_is_gone_leaves_what_it_sent() {
        let i = Instance::claim(&name("left"), 4096).unwrap().unwrap();
        assert!(matches!(i.was_opened(), Err(Error::Timeout)));
        let c = opened(&name("left"));
        c.send(b"bye", Send::NonBlock).unwrap();
        drop(c);
        i.was_opened().unwrap();
        let s = i.into_pipe().unwrap();
        assert_eq!(s.peer_pid().unwrap(), std::process::id());
        assert_eq!(s.recv(None).unwrap(), b"bye");
        assert!(matches!(s.recv(None), Err(Error::Closed)));
    }

    #[test]
    fn a_wait_for_a_client_ends() {
        let n = name("stop");
        let i = Instance::claim(&n, 4096).unwrap().unwrap();
        assert!(matches!(
            i.accept(None, Some(Duration::from_millis(20))),
            Err(Error::Timeout)
        ));
        // One that is gone already is not a client.
        drop(opened(&n));
        assert!(matches!(
            i.accept(None, Some(Duration::from_millis(20))),
            Err(Error::Timeout)
        ));
        let c = opened(&n);
        assert!(matches!(i.was_opened(), Ok(())));
        drop(c);
        i.disconnect();
        let stop = std::sync::Arc::new(Stop::new().unwrap());
        let s = stop.clone();
        let t = std::thread::spawn(move || i.accept(Some(&s), None).is_err());
        std::thread::sleep(Duration::from_millis(20));
        stop.set();
        assert!(t.join().unwrap());
    }
}
