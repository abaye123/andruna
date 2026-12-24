//! Display events for guest code (ADR 0087).
//!
//! The framework's `DisplayEventReceiver` (Choreographer) gets its vsync
//! from the compositor: guest code calls the host function
//! `__andruna_display_events_open(flags)`, which asks the compositor for a
//! display event connection on the window channel (`--compositor`) and
//! installs its end as a sequenced-packet socket of the guest
//! (`andruna_lx::hostsock`). The socket carries libgui's
//! `DisplayEventReceiver::Event` records one way and the receiver's
//! requests the other (`andruna_compositor::display_event`).
//!
//! The result is the descriptor, or a negative errno: `-EIO` when the
//! compositor did not answer or no connection could be made.
//!
//! A process without a window channel (started for background work: a
//! broadcast, a service, a job) has no display to pace to, but on Android
//! Choreographer always has a vsync source, and app code calls
//! `Choreographer.getInstance()` early (for example androidx's
//! `InitializationProvider` during `bindApplication`). Such a process
//! serves its connections itself, from a timer at the primary display's
//! refresh rate, or 60 Hz when that is unknown
//! (`DisplayEventServer::start_timer`; ADR 0087, amendment of 2026-12-06).
//!
//! With sysd's `window_owner` setting at `app` (ADR 0172) the process runs
//! the compositor for its own window ([`crate::window_host`]) and serves
//! its connections itself at all times: a thread's Choreographer opens one
//! connection and keeps it, while windows open and close (ADR 0187, stage
//! 6). While there is a window the vsyncs are the compositor clock's at the
//! rate of the window's display ([`follow_window`]; with several windows the
//! fastest of their displays, ADR 0270), else the timer's
//! ([`window_gone`]). Only with sysd's compositor is the connection opened
//! on the window channel. [`check`] opens a connection the same way and
//! waits for vsyncs (`andruna-app --window-host --check-display-events`).

use std::collections::BTreeMap;
use std::os::windows::io::OwnedHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use andruna_compositor::display_event::{Clock, DisplayEventServer, Event, Request};
use andruna_compositor::sys::vsync::TargetId;
use andruna_lx::errno::Errno;
use andruna_seqpacket::{Send as How, SeqPacket};

/// How long opening a connection waits for the compositor's answer.
const OPEN_WAIT: Duration = Duration::from_secs(5);

/// `ISurfaceComposer.EventRegistration.modeChanged`.
const REGISTERED_MODE_CHANGES: u32 = 1 << 0;

/// A display event connection's handle: from sysd's compositor when the
/// process's window is there, else from this process's own server.
/// `flags`: the receiver's `EventRegistration` bits.
fn open_handle(flags: u32) -> Result<OwnedHandle, Errno> {
    crate::task_windows::sysd_compositor()
        .and_then(|c| c.open_display_events(OPEN_WAIT))
        .map_or_else(|| open_local(flags), Ok)
}

/// The displays of the process's own windows, by window; without one the
/// process's server runs from the timer.
static CLOCKS: Mutex<BTreeMap<u64, Clock>> = Mutex::new(BTreeMap::new());
static SERVER: OnceLock<Option<DisplayEventServer>> = OnceLock::new();

/// The clock for windows on the displays `clocks`: a thread has one
/// Choreographer for all of them, so the fastest display's, and no window
/// draws at less than its own rate. A rate that is not known counts as the
/// slowest.
fn clock_for(clocks: &BTreeMap<u64, Clock>) -> Clock {
    let period = |c: &Clock| match c {
        Clock::Display {
            period_ns: Some(p), ..
        } => *p,
        _ => i64::MAX,
    };
    clocks
        .values()
        .copied()
        .min_by_key(period)
        .unwrap_or_else(timer)
}

fn timer() -> Clock {
    Clock::Timer(andruna_compositor::vsync::primary_period_ns())
}

/// The process's own display event server, started with the first
/// connection.
fn local_server() -> Option<&'static DisplayEventServer> {
    SERVER
        .get_or_init(|| {
            let g = CLOCKS.lock().unwrap_or_else(|e| e.into_inner());
            DisplayEventServer::start_with(clock_for(&g)).ok()
        })
        .as_ref()
}

/// `window` is on the display `clock` stands for, or gone (`None`).
fn follow(window: u64, clock: Option<Clock>) {
    // Held while the server is told, so the last clock set is the one it
    // has. A server that starts meanwhile reads it under the same lock.
    let mut g = CLOCKS.lock().unwrap_or_else(|e| e.into_inner());
    match clock {
        Some(c) => g.insert(window, c),
        None => g.remove(&window),
    };
    let clock = clock_for(&g);
    if let Some(Some(s)) = SERVER.get() {
        s.follow(clock);
        return;
    }
    drop(g);
    if let Some(Some(s)) = SERVER.get() {
        // It started between the two looks, on this clock or the one
        // before.
        s.follow(clock);
    }
}

/// A key for [`follow_window`] no other window of the process has.
pub(crate) fn new_window() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The process's own window `window` is on the display `target` with the
/// refresh period `period_ns`.
pub(crate) fn follow_window(window: u64, target: Option<TargetId>, period_ns: Option<i64>) {
    follow(window, Some(Clock::Display { target, period_ns }));
}

/// The process's own window `window` is gone: the connections go on from
/// the displays of the others, or from the timer.
pub(crate) fn window_gone(window: u64) {
    follow(window, None);
}

/// A connection to [`local_server`]: the app's end.
fn open_local(flags: u32) -> Result<OwnedHandle, Errno> {
    let server = local_server().ok_or(Errno::EIO)?;
    // The server keeps its end (and the connection) until the app closes
    // the other.
    let (_conn, app) = server
        .connect_following(flags & REGISTERED_MODE_CHANGES != 0)
        .map_err(|_| Errno::EIO)?;
    Ok(app.into_handle())
}

/// Opens a display event connection; the descriptor or `-errno`.
fn open(flags: u32) -> i32 {
    let h = match open_handle(flags) {
        Ok(h) => h,
        Err(e) => return -e.0,
    };
    match andruna_lx::hostsock::adopt_handle(h, andruna_lx::hostsock::Kind::Plain, true, 0) {
        Ok(fd) => fd,
        Err(e) => -e.0,
    }
}

/// What [`check`] saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checked {
    /// Vsync records received, one per request.
    pub vsyncs: u32,
    /// The display's refresh period the last one carried.
    pub period_ns: i64,
}

/// Opens a display event connection on the process's window channel (or
/// its own timer source without one) as the guest's
/// `DisplayEventReceiver` does, and asks for `frames` vsyncs
/// one after the other, as Choreographer does while it draws. An error
/// when no connection opens or a vsync does not come within `wait`.
pub fn check(frames: u32, wait: Duration) -> Result<Checked, String> {
    let h = open_handle(0).map_err(|e| format!("no display event connection (errno {})", e.0))?;
    let pipe = SeqPacket::from_handle(h).map_err(|e| format!("not a display event pipe: {e}"))?;
    let mut seen = Checked {
        vsyncs: 0,
        period_ns: 0,
    };
    while seen.vsyncs < frames {
        pipe.send(&Request::Next.encode(), How::Block)
            .map_err(|e| format!("request not sent: {e}"))?;
        let end = Instant::now() + wait;
        loop {
            let left = end
                .checked_duration_since(Instant::now())
                .ok_or_else(|| format!("no vsync after {} in {wait:?}", seen.vsyncs))?;
            let m = pipe
                .recv(Some(left))
                .map_err(|e| format!("no vsync after {}: {e}", seen.vsyncs))?;
            match Event::decode(&m) {
                Some(Event::Vsync(_, v)) => {
                    seen.vsyncs += 1;
                    seen.period_ns = v.frame_interval;
                    break;
                }
                Some(Event::ModeChange(..)) => {}
                None => return Err(format!("not a display event record: {} bytes", m.len())),
            }
        }
    }
    Ok(seen)
}

macro_rules! guest_fn {
    ($name:ident($($a:ident: $t:ty),*) -> $r:ty $body:block) => {
        #[cfg(target_arch = "x86_64")]
        unsafe extern "sysv64" fn $name($($a: $t),*) -> $r $body
        #[cfg(not(target_arch = "x86_64"))]
        unsafe extern "C" fn $name($($a: $t),*) -> $r $body
    };
}

guest_fn! {
    // `int __andruna_display_events_open(uint32_t flags)`: `flags` are
    // the receiver's `EventRegistration` bits. A connection to sysd's
    // compositor gets mode changes whatever they say.
    display_events_open(flags: u32) -> i32 {
        andruna_linker::host::guard(-Errno::EIO.0, || open(flags))
    }
}

/// Adds `__andruna_display_events_open` to the linker's host table (once,
/// before the guest starts).
pub fn register() {
    static R: Once = Once::new();
    R.call_once(|| {
        andruna_linker::host::register(&[(
            "__andruna_display_events_open",
            display_events_open as usize as u64,
        )])
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_window_channel_vsync_comes_from_a_timer() {
        // No `--compositor` in the test process: the connection is this
        // process's own, at the primary display's rate (or 60 Hz).
        let seen = check(5, Duration::from_secs(2)).expect("vsyncs without a window");
        assert_eq!(seen.vsyncs, 5);
        assert_eq!(
            seen.period_ns,
            andruna_compositor::vsync::primary_period_ns()
        );
        register();
        register();
    }

    #[test]
    fn the_clock_follows_the_window_and_returns_to_the_timer() {
        let h = open_handle(0).unwrap();
        let pipe = SeqPacket::from_handle(h).unwrap();
        let next = || {
            pipe.send(&Request::Next.encode(), How::Block).unwrap();
            loop {
                let m = pipe.recv(Some(Duration::from_secs(2))).expect("a record");
                if let Some(Event::Vsync(_, v)) = Event::decode(&m) {
                    return v.frame_interval;
                }
            }
        };
        let (a, b) = (new_window(), new_window());
        assert_ne!(a, b);
        follow_window(a, None, Some(11_111_111));
        assert_eq!(next(), 11_111_111);
        // Two windows: the faster display, until its window is gone.
        follow_window(b, None, Some(8_333_333));
        assert_eq!(next(), 8_333_333);
        follow_window(a, None, Some(11_111_111));
        assert_eq!(next(), 8_333_333);
        window_gone(b);
        assert_eq!(next(), 11_111_111);
        window_gone(a);
        assert_eq!(next(), andruna_compositor::vsync::primary_period_ns());
    }
}
