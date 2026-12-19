//! [`Readers`] on Windows' smart card API (WinSCard).

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    SCARD_E_NO_READERS_AVAILABLE, SCARD_E_NO_SERVICE, SCARD_E_NO_SMARTCARD,
    SCARD_E_READER_UNAVAILABLE, SCARD_E_SERVICE_STOPPED, SCARD_E_SHARING_VIOLATION,
    SCARD_E_TIMEOUT, SCARD_E_UNKNOWN_READER, SCARD_W_REMOVED_CARD, SCARD_W_RESET_CARD,
    SCARD_W_UNPOWERED_CARD, SCARD_W_UNRESPONSIVE_CARD,
};
use windows::Win32::Security::Credentials::{
    SCARD_IO_REQUEST, SCARD_LEAVE_CARD, SCARD_PROTOCOL_T0, SCARD_PROTOCOL_T1, SCARD_READERSTATEW,
    SCARD_RESET_CARD, SCARD_SCOPE_USER, SCARD_SHARE_EXCLUSIVE, SCARD_SHARE_SHARED, SCARD_STATE,
    SCARD_STATE_PRESENT, SCardBeginTransaction, SCardConnectW, SCardDisconnect,
    SCardEndTransaction, SCardEstablishContext, SCardGetStatusChangeW, SCardListReadersW,
    SCardReconnect, SCardReleaseContext, SCardTransmit,
};
use windows::core::{HRESULT, PCWSTR, PWSTR};

use crate::pcsc::{Card, Error, ReaderState, Readers, contactless_name};

/// The pseudo reader whose state changes when a reader comes or goes; the
/// high word of its state is the number of readers.
const PNP: &str = r"\\?PnP?\Notification";

/// The longest response: an extended APDU's 64 KiB and the status word.
const MAX_RESPONSE: usize = 65_538;

/// How long another program may keep the card (Windows looks at a new card
/// for its drivers) before the connection is shared.
const EXCLUSIVE_TRIES: u32 = 10;
const EXCLUSIVE_WAIT: Duration = Duration::from_millis(50);

/// How often the readers are looked at when Windows does not wait.
const POLL: Duration = Duration::from_millis(250);

fn check(status: i32) -> Result<(), Error> {
    if status == 0 {
        return Ok(());
    }
    let s = HRESULT(status);
    Err(
        if [
            SCARD_W_REMOVED_CARD,
            SCARD_W_RESET_CARD,
            SCARD_E_NO_SMARTCARD,
            SCARD_W_UNPOWERED_CARD,
            SCARD_W_UNRESPONSIVE_CARD,
            SCARD_E_UNKNOWN_READER,
            SCARD_E_READER_UNAVAILABLE,
        ]
        .contains(&s)
        {
            Error::Lost
        } else if s == SCARD_E_NO_SERVICE || s == SCARD_E_SERVICE_STOPPED {
            Error::NoService
        } else {
            Error::Other(status)
        },
    )
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// A resource manager context, released when dropped.
struct Context(usize);

impl Context {
    fn new() -> Result<Self, Error> {
        let mut h = 0usize;
        // SAFETY: `h` is written; the reserved arguments are none.
        check(unsafe { SCardEstablishContext(SCARD_SCOPE_USER, None, None, &mut h) })?;
        Ok(Self(h))
    }

    /// The readers' names.
    fn readers(&self) -> Result<Vec<String>, Error> {
        let mut len = 0u32;
        // SAFETY: a length query; null groups mean every reader.
        let s = unsafe { SCardListReadersW(self.0, PCWSTR::null(), None, &mut len) };
        if HRESULT(s) == SCARD_E_NO_READERS_AVAILABLE {
            return Ok(Vec::new());
        }
        check(s)?;
        let mut buf = vec![0u16; len as usize];
        // SAFETY: `buf` has `len` characters.
        let s = unsafe {
            SCardListReadersW(
                self.0,
                PCWSTR::null(),
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
        };
        if HRESULT(s) == SCARD_E_NO_READERS_AVAILABLE {
            return Ok(Vec::new());
        }
        check(s)?;
        buf.truncate(len as usize);
        Ok(buf
            .split(|&c| c == 0)
            .filter(|n| !n.is_empty())
            .map(String::from_utf16_lossy)
            .collect())
    }

    /// Waits for a change of `states` (name, known state), at most
    /// `timeout`; the new states and ATRs.
    fn status(
        &self,
        states: &[(&str, u32)],
        timeout: Duration,
    ) -> Result<Vec<(u32, Vec<u8>)>, Error> {
        let names: Vec<Vec<u16>> = states.iter().map(|(n, _)| wide(n)).collect();
        let mut raw: Vec<SCARD_READERSTATEW> = states
            .iter()
            .zip(&names)
            .map(|((_, s), n)| SCARD_READERSTATEW {
                szReader: PCWSTR(n.as_ptr()),
                dwCurrentState: SCARD_STATE(*s),
                ..Default::default()
            })
            .collect();
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: `raw` holds `raw.len()` states, whose names (`names`)
        // outlive the call.
        let s = unsafe { SCardGetStatusChangeW(self.0, ms, raw.as_mut_ptr(), raw.len() as u32) };
        if HRESULT(s) != SCARD_E_TIMEOUT {
            check(s)?;
        }
        Ok(raw
            .iter()
            .map(|r| {
                let n = (r.cbAtr as usize).min(r.rgbAtr.len());
                (r.dwEventState.0, r.rgbAtr[..n].to_vec())
            })
            .collect())
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: the context this value owns.
        unsafe { SCardReleaseContext(self.0) };
    }
}

/// The PC's readers.
#[derive(Default)]
pub struct WinReaders {
    /// Readers a contactless card was on: contactless whatever their name.
    seen: Mutex<BTreeSet<String>>,
}

impl WinReaders {
    /// The readers now, each with its raw state for the next wait.
    fn now(&self, ctx: &Context) -> Result<Vec<(ReaderState, u32)>, Error> {
        let names = ctx.readers()?;
        if names.is_empty() {
            return Ok(Vec::new());
        }
        // Unaware (0): the current states, at once.
        let ask: Vec<(&str, u32)> = names.iter().map(|n| (n.as_str(), 0)).collect();
        let states = ctx.status(&ask, Duration::ZERO)?;
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        Ok(names
            .into_iter()
            .zip(states)
            .map(|(name, (state, atr))| {
                if crate::atr::is_contactless(&atr) {
                    seen.insert(name.clone());
                }
                let r = ReaderState {
                    contactless: contactless_name(&name) || seen.contains(&name),
                    present: state & SCARD_STATE_PRESENT.0 != 0 && !atr.is_empty(),
                    count: (state >> 16) as u16,
                    name,
                    atr,
                };
                (r, state)
            })
            .collect())
    }
}

impl Readers for WinReaders {
    fn wait(&self, last: &[ReaderState], timeout: Duration) -> Result<Vec<ReaderState>, Error> {
        let ctx = Context::new()?;
        let (now, raw): (Vec<_>, Vec<_>) = self.now(&ctx)?.into_iter().unzip();
        if now != last || timeout.is_zero() {
            return Ok(now);
        }
        // Waits for anything after what was just read.
        let mut ask: Vec<(&str, u32)> = now.iter().map(|r| r.name.as_str()).zip(raw).collect();
        ask.push((PNP, (now.len() as u32) << 16));
        let end = Instant::now() + timeout;
        ctx.status(&ask, timeout)?;
        // Windows also wakes for what is not a change here (another
        // program connected to the card) and, without readers, at once:
        // then it is asked again at intervals.
        loop {
            let now: Vec<_> = self.now(&ctx)?.into_iter().map(|(r, _)| r).collect();
            let left = end.saturating_duration_since(Instant::now());
            if now != last || left.is_zero() {
                return Ok(now);
            }
            std::thread::sleep(left.min(POLL));
        }
    }

    fn connect(&self, reader: &str) -> Result<Box<dyn Card>, Error> {
        let ctx = Context::new()?;
        let name = wide(reader);
        let mut card = WinCard {
            handle: 0,
            protocol: 0,
            share: SCARD_SHARE_EXCLUSIVE,
            _ctx: ctx,
        };
        let mut tries = 0;
        loop {
            // SAFETY: `name` is zero terminated; the handle and protocol
            // are written.
            let s = unsafe {
                SCardConnectW(
                    card._ctx.0,
                    PCWSTR(name.as_ptr()),
                    card.share,
                    SCARD_PROTOCOL_T0 | SCARD_PROTOCOL_T1,
                    &mut card.handle,
                    &mut card.protocol,
                )
            };
            if HRESULT(s) == SCARD_E_SHARING_VIOLATION && card.share == SCARD_SHARE_EXCLUSIVE {
                tries += 1;
                if tries < EXCLUSIVE_TRIES {
                    std::thread::sleep(EXCLUSIVE_WAIT);
                } else {
                    card.share = SCARD_SHARE_SHARED;
                }
                continue;
            }
            check(s)?;
            return Ok(Box::new(card));
        }
    }
}

/// A card connected through WinSCard. Its own context: calls on it do not
/// wait for the watcher's.
struct WinCard {
    /// 0 until connected.
    handle: usize,
    protocol: u32,
    share: u32,
    _ctx: Context,
}

impl Card for WinCard {
    fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>, Error> {
        let pci = SCARD_IO_REQUEST {
            dwProtocol: self.protocol,
            cbPciLength: size_of::<SCARD_IO_REQUEST>() as u32,
        };
        let mut out = vec![0u8; MAX_RESPONSE];
        let mut len = out.len() as u32;
        let shared = self.share == SCARD_SHARE_SHARED;
        if shared {
            // SAFETY: the connected card this value owns.
            check(unsafe { SCardBeginTransaction(self.handle) })?;
        }
        // SAFETY: the connected card; `out` has `len` bytes.
        let s = unsafe { SCardTransmit(self.handle, &pci, apdu, None, out.as_mut_ptr(), &mut len) };
        if shared {
            // SAFETY: ends the transaction begun above.
            unsafe { SCardEndTransaction(self.handle, SCARD_LEAVE_CARD) };
        }
        check(s)?;
        out.truncate(len as usize);
        Ok(out)
    }

    fn reset(&mut self) -> Result<(), Error> {
        // SAFETY: the connected card; the protocol is written.
        check(unsafe {
            SCardReconnect(
                self.handle,
                self.share,
                SCARD_PROTOCOL_T0 | SCARD_PROTOCOL_T1,
                SCARD_RESET_CARD,
                Some(&mut self.protocol),
            )
        })
    }
}

impl Drop for WinCard {
    fn drop(&mut self) {
        if self.handle != 0 {
            // SAFETY: the connected card this value owns.
            unsafe { SCardDisconnect(self.handle, SCARD_RESET_CARD) };
        }
    }
}
