//! Apps' RFCOMM sockets (ADR 0268). An app holds one end of a pipe that it
//! sees as a stream; sysd holds the other and moves bytes between it and
//! the radio. What Android's `BluetoothSocket` reads first is Android's
//! own: the channel (or 0 and an error), then a signal of 28 bytes for the
//! connection, or for each one that a listening socket takes, which comes
//! with the connection's descriptor.
//!
//! Every end closes the rest: the app's end of the pipe goes with its
//! socket and with its process, the device's with the link.

use std::cell::{Cell, RefCell};
use std::io;
use std::os::windows::io::OwnedHandle;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_seqpacket::{Error, Send as How, SeqPacket};

use crate::classic::{Classic, Fail, Link, Listener, Offer, Target};

/// The first byte of what sysd sends (`andruna_lx::hostsock`).
const BYTES: u8 = 0;
const PASSED: u8 = 1;

/// `BluetoothSocketException`'s error codes.
const SECURITY_FAILURE: u8 = 3;
const OFF: u8 = 15;
const CLOSED: u8 = 17;
const CONNECTION_FAILURE: u8 = 18;

/// The size of Android's `SOCK_CONNECTION_SIGNAL_SIZE`.
const SIGNAL: usize = 28;
/// What Android's stack gives as the largest RFCOMM packet.
const MAX_PACKET: u16 = 990;
/// Data moved at a time.
const CHUNK: usize = 16 * 1024;

/// The most sockets of one app, and of all.
const MAX_OF_APP: usize = 16;
const MAX_ALL: usize = 64;

/// How long a device that takes no data may hold up what an app wrote
/// before it closed its socket.
const DRAIN: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// For an app's process to fetch a connection; it does so on its own as
/// soon as it hears of it.
const FETCH: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });

/// Keeps an end of a pipe for an app's processes (its uid) and gives the
/// number under which they fetch it, and what gives it up when dropped, if
/// nobody has by then.
pub type Keep = Arc<dyn Fn(OwnedHandle, u32) -> io::Result<(u128, Box<dyn Send>)> + Send + Sync>;

/// A connection an app asked for that was not made. The device's address is
/// the user's and not in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub uid: u32,
    pub target: Target,
    pub secure: bool,
    pub why: Fail,
    pub after: Duration,
}

/// Hears of each [`Failure`]: the app itself only learns that it failed.
pub type Failed = Arc<dyn Fn(Failure) + Send + Sync>;

type Uids = Arc<Mutex<Vec<u32>>>;

/// One socket of an app, for as long as something of it is there.
struct Turn(Uids, u32);

impl Turn {
    fn take(all: &Uids, uid: u32) -> Option<Self> {
        let mut u = all.lock().unwrap_or_else(|e| e.into_inner());
        let own = u.iter().filter(|x| **x == uid).count();
        if own >= MAX_OF_APP || u.len() >= MAX_ALL {
            return None;
        }
        u.push(uid);
        Some(Self(all.clone(), uid))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut u = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = u.iter().position(|x| *x == self.1) {
            u.swap_remove(i);
        }
    }
}

pub struct Sockets {
    radio: Arc<dyn Classic>,
    keep: Keep,
    failed: Failed,
    uids: Uids,
}

fn signal(link: &dyn Link) -> [u8; SIGNAL] {
    let mut s = [0; SIGNAL];
    s[..2].copy_from_slice(&(SIGNAL as u16).to_le_bytes());
    s[2..8].copy_from_slice(&link.peer().to_be_bytes()[2..]);
    s[8..12].copy_from_slice(&i32::from(link.channel()).to_le_bytes());
    // 12..16: the status, 0. 20..28: the number of a socket that the radio
    // itself serves; none.
    s[16..18].copy_from_slice(&MAX_PACKET.to_le_bytes());
    s[18..20].copy_from_slice(&MAX_PACKET.to_le_bytes());
    s
}

fn say(pipe: &SeqPacket, bytes: &[u8]) -> Result<(), Error> {
    let mut m = Vec::with_capacity(bytes.len() + 1);
    m.push(BYTES);
    m.extend_from_slice(bytes);
    pipe.send(&m, How::Block)
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let b = std::thread::Builder::new().name(name.into());
    b.spawn(f).map(drop)
}

/// Moves bytes both ways until one side ends. Returns then, with the pipe
/// let go: the app reads what came before the end, and the device gets what
/// the app wrote before it closed.
fn pump(link: Arc<dyn Link>, pipe: SeqPacket, turn: Turn) {
    let pipe = Arc::new(pipe);
    let (l, p) = (link.clone(), pipe.clone());
    let out = spawn("bt-socket-out", move || {
        let closed = Cell::new(None);
        // Nothing for the app: tells whether it still has its end.
        let go_on = || match p.send(&[BYTES], How::NonBlock) {
            Ok(()) | Err(Error::WouldBlock) => true,
            Err(_) => {
                let since = closed.get().unwrap_or_else(Instant::now);
                closed.set(Some(since));
                since.elapsed() < DRAIN
            }
        };
        loop {
            match p.recv(None) {
                Ok(m) => {
                    if l.send(&m, &go_on).is_err() {
                        break;
                    }
                }
                Err(Error::TooLarge) => {}
                Err(_) => break,
            }
        }
        l.end();
    });
    if out.is_ok() {
        let mut b = vec![0; CHUNK];
        let mut heard = true;
        while let Ok(n @ 1..) = link.recv(&mut b) {
            // An app that has closed hears no more, but what it wrote is
            // still on its way: the other thread ends the link.
            heard = heard && say(&pipe, &b[..n]).is_ok();
        }
    }
    link.end();
    // Wakes the other thread, so that both let go of the pipe.
    pipe.shutdown();
    drop(turn);
}

impl Sockets {
    pub fn new(radio: Arc<dyn Classic>, keep: Keep, failed: Failed) -> Self {
        Self {
            radio,
            keep,
            failed,
            uids: Uids::default(),
        }
    }

    /// How many there are.
    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.uids.lock().unwrap().len()
    }

    /// A socket of `uid` that connects; the app's end, which hears how it
    /// goes.
    pub fn connect(
        &self,
        uid: u32,
        address: u64,
        target: Target,
        secure: bool,
    ) -> Result<SeqPacket, Fail> {
        let turn = Turn::take(&self.uids, uid).ok_or(Fail::Busy)?;
        let (here, there) = SeqPacket::pair().map_err(|_| Fail::Other(0))?;
        let radio = self.radio.clone();
        let failed = self.failed.clone();
        spawn("bt-socket", move || {
            let start = Instant::now();
            // The app closes its end when it no longer wants it.
            let wanted = || here.has_message().is_ok();
            match radio.connect(address, target, secure, &wanted) {
                Ok(link) => {
                    let channel = i32::from(link.channel()).to_le_bytes();
                    if say(&here, &channel).is_ok() && say(&here, &signal(&*link)).is_ok() {
                        pump(link, here, turn);
                    } else {
                        link.end();
                    }
                }
                Err(f) => {
                    if f != Fail::Cancelled {
                        failed(Failure {
                            uid,
                            target,
                            secure,
                            why: f,
                            after: start.elapsed(),
                        });
                    }
                    let code = match f {
                        Fail::Off => OFF,
                        Fail::Security => SECURITY_FAILURE,
                        Fail::Cancelled => CLOSED,
                        _ => CONNECTION_FAILURE,
                    };
                    let _ = say(&here, &[0, 0, 0, 0, code]);
                }
            }
        })
        .map_err(|_| Fail::Busy)?;
        Ok(there)
    }

    /// A socket of `uid` that waits for connections; the app's end.
    pub fn listen(&self, uid: u32, offer: &Offer) -> Result<SeqPacket, Fail> {
        let turn = Turn::take(&self.uids, uid).ok_or(Fail::Busy)?;
        let (here, there) = SeqPacket::pair().map_err(|_| Fail::Other(0))?;
        let listener = self.radio.listen(offer)?;
        let channel = i32::from(listener.channel()).to_le_bytes();
        say(&here, &channel).map_err(|_| Fail::Other(0))?;
        let (uids, keep) = (self.uids.clone(), self.keep.clone());
        spawn("bt-listen", move || {
            let _turn = turn;
            accept_all(&*listener, &here, uid, &uids, &keep);
        })
        .map_err(|_| Fail::Busy)?;
        Ok(there)
    }
}

fn accept_all(listener: &dyn Listener, here: &SeqPacket, uid: u32, uids: &Uids, keep: &Keep) {
    // Android's `accept` says when it starts and stops waiting, which
    // changes nothing here. Until the app's end is closed.
    let kept: RefCell<Vec<(Instant, Box<dyn Send>)>> = RefCell::default();
    let wanted = || {
        kept.borrow_mut().retain(|k| k.0.elapsed() < FETCH);
        loop {
            match here.has_message() {
                Ok(true) => drop(here.recv(Some(Duration::from_millis(1)))),
                Ok(false) => return true,
                Err(_) => return false,
            }
        }
    };
    while let Ok(link) = listener.accept(&wanted) {
        // Over the limit: the device sees the connection close.
        let Some(turn) = Turn::take(uids, uid) else {
            link.end();
            continue;
        };
        let passed =
            SeqPacket::pair().and_then(|(near, far)| Ok((near, keep(far.into_handle(), uid)?)));
        let Ok((near, (number, guard))) = passed else {
            link.end();
            continue;
        };
        let mut m = vec![PASSED];
        m.extend(number.to_le_bytes());
        m.extend(signal(&*link));
        if here.send(&m, How::Block).is_err() {
            link.end();
            return;
        }
        kept.borrow_mut().push((Instant::now(), guard));
        let l = link.clone();
        if spawn("bt-socket", move || pump(link, near, turn)).is_err() {
            l.end();
        }
    }
}

#[cfg(test)]
#[path = "sockets_tests.rs"]
pub(crate) mod tests;
