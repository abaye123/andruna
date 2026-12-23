//! Sockets connected to another process: an `AF_UNIX`, `SOCK_SEQPACKET`
//! socket whose peer is an end of an `andruna_seqpacket::SeqPacket` (a
//! message-mode pipe) held by another Windows process (ADR 0053).
//!
//! This is how a guest process gets its end of an `InputChannel` from the
//! compositor: the guest sees an ordinary socket descriptor (`send`,
//! `recv`, `sendmsg`, `poll`, `epoll`, `fcntl` behave as for a socket
//! pair), and two host threads move messages between the pipe and the
//! socket's peer inside lx:
//!
//! - the reader takes each message from the pipe and queues it for the
//!   guest, blocking while the guest's receive queue is full (so the
//!   pipe fills and the remote sender sees `WOULD_BLOCK`, as with a
//!   socket buffer);
//! - the writer takes each message the guest sends and writes it to the
//!   pipe.
//!
//! The remote end closing is seen by the guest as its peer closing (a
//! `recv` of 0 bytes, `POLLIN | POLLRDHUP | POLLHUP`) once the queued
//! messages are read; the guest closing its descriptor closes the pipe.
//!
//! An end of a socket pair of this process becomes such a socket when
//! Binder passes it to another process ([`export`], ADR 0260), as the
//! status channel of `ParcelFileDescriptor.createReliablePipe`.
//!
//! # Deviations from a socket pair
//!
//! - Descriptors cannot be sent over such a socket (`SCM_RIGHTS` data is
//!   sent, the descriptors are dropped); `InputChannel` sends none.
//! - Credentials (`SO_PEERCRED`) are this process's own.

use std::collections::HashMap;
use std::os::windows::io::{OwnedHandle, RawHandle};
use std::sync::{Arc, Mutex};

use andruna_seqpacket::{Send, SeqPacket};

use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, OpenFile};
use crate::linux::fcntl::O_RDWR;
use crate::linux::poll::POLLRDHUP;
use crate::socket::{MSG_NOSIGNAL, SHUT_RDWR, SOCK_SEQPACKET, SendAnc, Socket, pair_objects};
use crate::util::lock;

/// The pipes behind open bridged sockets, by the guest socket's inode.
static BRIDGES: Mutex<Option<HashMap<u64, Arc<SeqPacket>>>> = Mutex::new(None);

/// Installs a descriptor for the guest end of `pipe` (at the lowest free
/// number not below `min_fd`) and starts its bridge threads.
pub fn adopt(pipe: SeqPacket, cloexec: bool, min_fd: usize) -> SysResult<i32> {
    let (guest, bridge) = pair_objects(SOCK_SEQPACKET);
    let ino = guest.ino();
    let pipe = Arc::new(pipe);
    let bridge = Arc::new(OpenFile::new(Box::new(bridge), O_RDWR));
    let gfile = Arc::new(OpenFile::new(Box::new(guest), O_RDWR));
    let fd = FDS.insert(gfile, cloexec, min_fd)?;
    lock(&BRIDGES)
        .get_or_insert_with(HashMap::new)
        .insert(ino, pipe.clone());
    if let Err(e) = start(pipe, bridge, ino) {
        let _ = FDS.close(fd);
        return Err(e);
    }
    Ok(fd)
}

/// Starts the threads between `pipe` and the socket `bridge`.
fn start(pipe: Arc<SeqPacket>, bridge: Arc<OpenFile>, ino: u64) -> SysResult<()> {
    let (p, b) = (pipe.clone(), bridge.clone());
    let reader = std::thread::Builder::new()
        .name("lx-hostsock-rd".into())
        .spawn(move || read_loop(&p, &b));
    let (p, b) = (pipe.clone(), bridge);
    let writer = std::thread::Builder::new()
        .name("lx-hostsock-wr".into())
        .spawn(move || write_loop(&p, &b, ino));
    if reader.is_err() || writer.is_err() {
        pipe.shutdown();
        return Err(Errno::EAGAIN);
    }
    Ok(())
}

/// The handle to pass to another process in place of `file`, a connected
/// `SOCK_SEQPACKET` socket of this process; `None` for other files. The
/// threads that serve it stand for the end that was passed.
pub fn export(file: &OpenFile) -> Option<OwnedHandle> {
    let s = file.downcast::<Socket>()?;
    if s.ty() != SOCK_SEQPACKET || !s.has_peer() {
        return None;
    }
    let (here, there) = SeqPacket::pair().ok()?;
    let bridge = Arc::new(OpenFile::new(Box::new(s.another()), O_RDWR));
    start(Arc::new(here), bridge, s.ino()).ok()?;
    Some(there.into_handle())
}

/// [`adopt`] for a handle received from another process (inherited or
/// duplicated into this one). Fails with `EINVAL` if the handle is not a
/// sequenced-packet pipe.
pub fn adopt_handle(handle: OwnedHandle, cloexec: bool, min_fd: usize) -> SysResult<i32> {
    let pipe = SeqPacket::from_handle(handle).map_err(|_| Errno::EINVAL)?;
    adopt(pipe, cloexec, min_fd)
}

/// Whether a handle received from another process is a sequenced-packet
/// pipe end, to be installed with [`adopt_handle`].
pub fn is_host_socket_handle(h: RawHandle) -> bool {
    andruna_seqpacket::is_seqpacket(h)
}

/// The pipe handle behind a bridged socket, for passing the descriptor to
/// another process (Binder duplicates it). `None` for other files.
pub fn host_handle(file: &OpenFile) -> Option<RawHandle> {
    let s = file.downcast::<Socket>()?;
    lock(&BRIDGES)
        .as_ref()?
        .get(&s.ino())
        .map(|p| p.as_raw_handle())
}

fn bridge_socket(f: &OpenFile) -> &Socket {
    f.downcast::<Socket>().expect("bridge end is a socket")
}

fn read_loop(pipe: &SeqPacket, bridge: &OpenFile) {
    let s = bridge_socket(bridge);
    loop {
        match pipe.recv(None) {
            Ok(m) => {
                if s.send(bridge, &m, SendAnc::default(), None, MSG_NOSIGNAL)
                    .is_err()
                {
                    // The guest closed its end.
                    break;
                }
            }
            Err(andruna_seqpacket::Error::TooLarge) => continue,
            Err(_) => break,
        }
    }
    // The remote end is gone: shut the bridge both ways, so the writer
    // stops too and the bridge socket closes. The guest then sees its peer
    // closed (POLLHUP, as on Linux when the other end of a socket pair is
    // closed; the framework's Looper callback disposes the channel on it)
    // after the messages already queued.
    let _ = s.shutdown(SHUT_RDWR);
}

fn write_loop(pipe: &SeqPacket, bridge: &OpenFile, ino: u64) {
    let s = bridge_socket(bridge);
    while let Ok(r) = s.recv(bridge, andruna_seqpacket::MAX_MESSAGE, 0) {
        if r.data.is_empty() && crate::fd::FileOps::poll(s) & POLLRDHUP != 0 {
            break;
        }
        if pipe.send(&r.data, Send::Block).is_err() {
            break;
        }
    }
    if let Some(m) = lock(&BRIDGES).as_mut() {
        m.remove(&ino);
    }
    // Ends the reader's wait; the pipe closes when both threads are done.
    pipe.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::poll::{POLLIN, POLLOUT};
    use std::time::{Duration, Instant};

    fn send(fd: i32, data: &[u8]) -> SysResult<usize> {
        let f = FDS.get(fd)?;
        f.downcast::<Socket>()
            .unwrap()
            .send(&f, data, SendAnc::default(), None, MSG_NOSIGNAL)
    }

    fn recv(fd: i32) -> SysResult<Vec<u8>> {
        let f = FDS.get(fd)?;
        f.downcast::<Socket>()
            .unwrap()
            .recv(&f, 65536, 0)
            .map(|r| r.data)
    }

    fn poll(fd: i32) -> u32 {
        crate::fd::FileOps::poll(FDS.get(fd).unwrap().ops())
    }

    #[test]
    fn guest_socket_talks_to_the_pipe() {
        let (host, remote) = SeqPacket::pair().unwrap();
        let fd = adopt_handle(remote.into_handle(), true, 0).unwrap();
        assert!(host_handle(&FDS.get(fd).unwrap()).is_some());
        assert_eq!(poll(fd) & POLLIN, 0);
        assert_ne!(poll(fd) & POLLOUT, 0);

        host.send(b"event 1", Send::Block).unwrap();
        host.send(b"event 2", Send::Block).unwrap();
        assert_eq!(recv(fd).unwrap(), b"event 1");
        assert_eq!(recv(fd).unwrap(), b"event 2");

        send(fd, b"finished").unwrap();
        assert_eq!(
            host.recv(Some(Duration::from_secs(2))).unwrap(),
            b"finished"
        );

        // The host closing its end is a hang-up for the guest.
        drop(host);
        let t = Instant::now();
        loop {
            if poll(fd) & crate::linux::poll::POLLHUP != 0 {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(2));
            std::thread::yield_now();
        }
        assert_eq!(recv(fd).unwrap(), b"");
        FDS.close(fd).unwrap();
    }

    #[test]
    fn an_exported_end_of_a_pair_talks_to_its_peer() {
        let (a, b) = pair_objects(SOCK_SEQPACKET);
        let open = |s| {
            // Non-blocking: that is the guest's, not the bridge's.
            let flags = O_RDWR | crate::linux::fcntl::O_NONBLOCK;
            let f = Arc::new(OpenFile::new(Box::new(s), flags));
            FDS.insert(f, true, 0).unwrap()
        };
        let (a, b) = (open(a), open(b));
        let h = export(&FDS.get(a).unwrap()).unwrap();
        FDS.close(a).unwrap();
        let there = adopt_handle(h, true, 0).unwrap();
        // It is passed on as what it is, not bridged twice.
        assert!(host_handle(&FDS.get(there).unwrap()).is_some());
        send(b, b"status").unwrap();
        assert_eq!(recv(there).unwrap(), b"status");
        send(there, b"answer").unwrap();
        let until = |fd: i32, ev: u32| {
            let t = Instant::now();
            while poll(fd) & ev == 0 {
                assert!(t.elapsed() < Duration::from_secs(2));
                std::thread::yield_now();
            }
        };
        until(b, POLLIN);
        assert_eq!(recv(b).unwrap(), b"answer");
        // What was sent before the close arrives before the end.
        send(b, b"last").unwrap();
        FDS.close(b).unwrap();
        until(there, crate::linux::poll::POLLHUP);
        assert_eq!(recv(there).unwrap(), b"last");
        assert_eq!(recv(there).unwrap(), b"");
        FDS.close(there).unwrap();
    }

    #[test]
    fn guest_close_closes_the_pipe() {
        let (host, remote) = SeqPacket::pair().unwrap();
        let fd = adopt(remote, true, 0).unwrap();
        let ino = FDS.get(fd).unwrap().downcast::<Socket>().unwrap().ino();
        FDS.close(fd).unwrap();
        assert!(matches!(
            host.recv(Some(Duration::from_secs(2))),
            Err(andruna_seqpacket::Error::Closed)
        ));
        let t = Instant::now();
        while lock(&BRIDGES)
            .as_ref()
            .is_some_and(|m| m.contains_key(&ino))
        {
            assert!(t.elapsed() < Duration::from_secs(2));
            std::thread::yield_now();
        }
    }

    #[test]
    fn round_trip_through_the_bridge() {
        let (host, remote) = SeqPacket::pair().unwrap();
        let fd = adopt(remote, true, 0).unwrap();
        let echo = std::thread::spawn(move || {
            while let Ok(m) = recv(fd) {
                if m.is_empty() {
                    break;
                }
                if send(fd, &m).is_err() {
                    break;
                }
            }
            let _ = FDS.close(fd);
        });
        let n = 1000;
        let start = Instant::now();
        for i in 0..n {
            let m = [i as u8; 96];
            host.send(&m, Send::Block).unwrap();
            assert_eq!(host.recv(Some(Duration::from_secs(2))).unwrap(), m);
        }
        println!(
            "pipe -> lx socket -> pipe round trip: {:?}",
            start.elapsed() / n
        );
        drop(host);
        echo.join().unwrap();
    }
}
