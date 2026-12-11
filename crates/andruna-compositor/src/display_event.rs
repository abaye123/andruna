//! Display events for Choreographer: vsync from the compositor clock on a
//! sequenced-packet channel per receiver (ADR 0087).
//!
//! On a device each `DisplayEventReceiver` (Choreographer, AChoreographer)
//! has a connection to SurfaceFlinger's event thread: a socket on which it
//! reads `DisplayEventReceiver::Event` records (libgui's `BitTube`), and a
//! Binder interface to ask for the next vsync (`requestNextVsync`) or for
//! every n-th one (`setVsyncRate`). Here:
//!
//! - the records are libgui's own 224-byte `Event` ([`Event`], with the
//!   layout asserted below), written by the compositor;
//! - the requests travel on the same channel the other way, as 8-byte
//!   [`Request`] records, because the app has no Binder connection to sysd;
//! - each connection follows the display its window is on: a tick goes to
//!   it when its display's refresh period has elapsed since the last one it
//!   got (the compositor clock runs at the fastest display's rate), and a
//!   mode change record tells it when that period changes.
//!
//! [`DisplayEventServer`] owns one subscription to the [`VsyncSource`],
//! held only while some connection waits for a vsync: no app drawing means
//! no wakeups, as with SurfaceFlinger's event thread. A process without
//! a window serves its own connections from a timer source instead
//! ([`DisplayEventServer::start_timer`]), and one that owns its window
//! changes that server's clock when the window opens and closes
//! ([`DisplayEventServer::follow`]): a thread's Choreographer keeps its one
//! connection for the life of the process. A connection ends when the app
//! closes its end, not with its window or the server: the process may go
//! on without one, and Choreographer throws when it cannot ask for a vsync.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::Duration;

use andruna_seqpacket::{Error as PipeError, Send as How, SeqPacket};

use crate::sys::vsync::TargetId;
use crate::vsync::{VsyncEvent, VsyncSource};

/// Size of libgui's `DisplayEventReceiver::Event`.
pub const EVENT_SIZE: usize = 224;
/// `VsyncEventData::kFrameTimelinesCapacity`.
pub const FRAME_TIMELINES_CAPACITY: usize = 7;
/// Frame timelines Andruna offers per vsync.
pub const FRAME_TIMELINES: usize = 4;
/// Size of a [`Request`] record.
pub const REQUEST_SIZE: usize = 8;

const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) << 24 | (b as u32) << 16 | (c as u32) << 8 | d as u32
}

/// `DisplayEventType::DISPLAY_EVENT_VSYNC`.
pub const TYPE_VSYNC: u32 = fourcc(b'v', b's', b'y', b'n');
/// `DisplayEventType::DISPLAY_EVENT_HOTPLUG`.
pub const TYPE_HOTPLUG: u32 = fourcc(b'p', b'l', b'u', b'g');
/// `DisplayEventType::DISPLAY_EVENT_MODE_AND_FRAME_RATE_CHANGE`.
pub const TYPE_MODE_CHANGE: u32 = fourcc(b'm', b'o', b'f', b'r');

/// Request: deliver the next vsync once (`requestNextVsync`).
pub const REQUEST_NEXT: u32 = fourcc(b'n', b'e', b'x', b't');
/// Request: deliver every `count`-th vsync, 0 to stop (`setVsyncRate`).
pub const REQUEST_RATE: u32 = fourcc(b'r', b'a', b't', b'e');

/// The display mode id Andruna reports for a monitor's current mode
/// (`DisplayInfo.modeId` of the `display` service).
pub const MODE_ID: i32 = 1;

/// libgui's `DisplayEventReceiver::Event` in memory (x86_64 and arm64
/// layout, which libgui makes identical with explicit alignments).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub kind: u32,
    pub _pad: u32,
    pub display_id: u64,
    pub timestamp: i64,
}

/// `VsyncEventData::FrameTimeline`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameTimeline {
    pub vsync_id: i64,
    pub deadline_timestamp: i64,
    pub expected_presentation_time: i64,
}

/// `DisplayEventReceiver::Event::VSync` with its `VsyncEventData`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VSync {
    pub count: u32,
    pub _pad: u32,
    pub frame_interval: i64,
    pub preferred_frame_timeline_index: u32,
    pub frame_timelines_length: u32,
    pub number_queued_buffers: u32,
    pub _pad2: u32,
    pub frame_timelines: [FrameTimeline; FRAME_TIMELINES_CAPACITY],
}

/// `DisplayEventReceiver::Event::ModeChange`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeChange {
    pub mode_id: i32,
    pub _pad: u32,
    pub vsync_period: i64,
    pub app_vsync_offset: i64,
    pub presentation_deadline: i64,
}

const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<Header>() == 24);
    assert!(offset_of!(Header, display_id) == 8);
    assert!(offset_of!(Header, timestamp) == 16);
    assert!(size_of::<FrameTimeline>() == 24);
    // The union starts after the header.
    assert!(size_of::<Header>() + size_of::<VSync>() == EVENT_SIZE);
    assert!(offset_of!(VSync, frame_interval) == 8);
    assert!(offset_of!(VSync, preferred_frame_timeline_index) == 16);
    assert!(offset_of!(VSync, frame_timelines_length) == 20);
    assert!(offset_of!(VSync, number_queued_buffers) == 24);
    assert!(offset_of!(VSync, frame_timelines) == 32);
    assert!(offset_of!(ModeChange, vsync_period) == 8);
    assert!(offset_of!(ModeChange, presentation_deadline) == 24);
};

/// One display event record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Vsync(Header, VSync),
    ModeChange(Header, ModeChange),
}

fn put_i64(b: &mut [u8], at: usize, v: i64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn put_u32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn get_i64(b: &[u8], at: usize) -> i64 {
    i64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn get_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

impl Event {
    /// The record as libgui reads it (little endian, both guest
    /// architectures).
    pub fn encode(&self) -> [u8; EVENT_SIZE] {
        let mut b = [0u8; EVENT_SIZE];
        let h = match self {
            Event::Vsync(h, _) | Event::ModeChange(h, _) => h,
        };
        put_u32(&mut b, 0, h.kind);
        put_i64(&mut b, 8, h.display_id as i64);
        put_i64(&mut b, 16, h.timestamp);
        match self {
            Event::Vsync(_, v) => {
                put_u32(&mut b, 24, v.count);
                put_i64(&mut b, 32, v.frame_interval);
                put_u32(&mut b, 40, v.preferred_frame_timeline_index);
                put_u32(&mut b, 44, v.frame_timelines_length);
                put_u32(&mut b, 48, v.number_queued_buffers);
                for (i, t) in v.frame_timelines.iter().enumerate() {
                    let at = 56 + i * 24;
                    put_i64(&mut b, at, t.vsync_id);
                    put_i64(&mut b, at + 8, t.deadline_timestamp);
                    put_i64(&mut b, at + 16, t.expected_presentation_time);
                }
            }
            Event::ModeChange(_, m) => {
                put_u32(&mut b, 24, m.mode_id as u32);
                put_i64(&mut b, 32, m.vsync_period);
                put_i64(&mut b, 40, m.app_vsync_offset);
                put_i64(&mut b, 48, m.presentation_deadline);
            }
        }
        b
    }

    /// Reads a record (tests, and hosts that read the channel in Rust).
    pub fn decode(b: &[u8]) -> Option<Event> {
        if b.len() != EVENT_SIZE {
            return None;
        }
        let h = Header {
            kind: get_u32(b, 0),
            _pad: 0,
            display_id: get_i64(b, 8) as u64,
            timestamp: get_i64(b, 16),
        };
        match h.kind {
            TYPE_VSYNC => {
                let mut v = VSync {
                    count: get_u32(b, 24),
                    frame_interval: get_i64(b, 32),
                    preferred_frame_timeline_index: get_u32(b, 40),
                    frame_timelines_length: get_u32(b, 44),
                    number_queued_buffers: get_u32(b, 48),
                    ..Default::default()
                };
                for (i, t) in v.frame_timelines.iter_mut().enumerate() {
                    let at = 56 + i * 24;
                    *t = FrameTimeline {
                        vsync_id: get_i64(b, at),
                        deadline_timestamp: get_i64(b, at + 8),
                        expected_presentation_time: get_i64(b, at + 16),
                    };
                }
                Some(Event::Vsync(h, v))
            }
            TYPE_MODE_CHANGE => Some(Event::ModeChange(
                h,
                ModeChange {
                    mode_id: get_u32(b, 24) as i32,
                    _pad: 0,
                    vsync_period: get_i64(b, 32),
                    app_vsync_offset: get_i64(b, 40),
                    presentation_deadline: get_i64(b, 48),
                },
            )),
            _ => None,
        }
    }
}

/// A receiver's request (app to compositor).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// The next vsync, once.
    Next,
    /// Every `n`-th vsync; 0 stops continuous delivery.
    Rate(u32),
}

impl Request {
    pub fn encode(self) -> [u8; REQUEST_SIZE] {
        let mut b = [0u8; REQUEST_SIZE];
        match self {
            Request::Next => put_u32(&mut b, 0, REQUEST_NEXT),
            Request::Rate(n) => {
                put_u32(&mut b, 0, REQUEST_RATE);
                put_u32(&mut b, 4, n);
            }
        }
        b
    }

    pub fn decode(b: &[u8]) -> Option<Request> {
        if b.len() != REQUEST_SIZE {
            return None;
        }
        match get_u32(b, 0) {
            REQUEST_NEXT => Some(Request::Next),
            REQUEST_RATE => Some(Request::Rate(get_u32(b, 4))),
            _ => None,
        }
    }
}

/// The physical display id the records carry for a display target
/// (stable while the monitor stays connected; 0 when unknown).
pub fn display_id(target: Option<TargetId>) -> u64 {
    target.map_or(0, |t| {
        ((t.adapter as u64) << 8) ^ u64::from(t.source) ^ 0x0A00_0000_0000_0000
    })
}

/// What one connection wants and has had.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pacing {
    /// A one-shot request is pending.
    pub pending: bool,
    /// Continuous delivery of every n-th vsync (0: off).
    pub rate: u32,
    /// Vsyncs of this connection's display since the last delivered one
    /// (for rates above 1).
    pub skipped: u32,
    /// Vsync events delivered (the record's `count`).
    pub count: u32,
    /// The connection's display, and its refresh period when known.
    pub target: Option<TargetId>,
    pub period_ns: Option<i64>,
    /// When the last vsync of this connection's display was (delivered
    /// or not), uptime clock.
    pub last_ts: Option<i64>,
}

impl Pacing {
    /// Whether the connection waits for vsyncs.
    pub fn wants(&self) -> bool {
        self.pending || self.rate > 0
    }

    pub fn apply(&mut self, r: Request) {
        match r {
            Request::Next => self.pending = true,
            Request::Rate(n) => {
                self.rate = n;
                self.skipped = 0;
            }
        }
    }

    /// The record for compositor tick `e`, if this connection gets one.
    /// The tick counts as a vsync of the connection's display when that
    /// display's period has elapsed since the previous one (within half a
    /// compositor period); a slower display than the compositor clock gets
    /// every second (or n-th) tick.
    pub fn on_tick(&mut self, e: &VsyncEvent) -> Option<Event> {
        let clock = e.period_ns.max(1);
        // The display's period in this frame (it changes with dynamic
        // refresh rates), else the last known one, else the clock's.
        let period = self
            .target
            .and_then(|t| e.displays.iter().find(|d| d.target == t))
            .map(|d| d.period_ns)
            .or(self.period_ns)
            .filter(|p| *p > 0)
            .unwrap_or(clock)
            .max(1);
        if let Some(last) = self.last_ts
            && e.timestamp_ns - last < period - clock / 2
        {
            return None;
        }
        self.last_ts = Some(e.timestamp_ns);
        if !self.wants() {
            return None;
        }
        if !self.pending {
            // Continuous: every rate-th vsync.
            self.skipped += 1;
            if self.skipped < self.rate {
                return None;
            }
            self.skipped = 0;
        }
        self.pending = false;
        self.count = self.count.wrapping_add(1);
        Some(vsync_record(e, period, self.target, self.count))
    }
}

/// The vsync record of tick `e` for a display with refresh `period`.
///
/// Frame timeline `i` is the frame an app starting now would have shown
/// `i` vsyncs later: it must be handed to the compositor by the vsync
/// after it (`deadline`) and is on screen one composition later
/// (`expected presentation`); its id is the tick's id plus `i`.
pub fn vsync_record(e: &VsyncEvent, period: i64, target: Option<TargetId>, count: u32) -> Event {
    let mut v = VSync {
        count,
        frame_interval: period,
        preferred_frame_timeline_index: 0,
        frame_timelines_length: FRAME_TIMELINES as u32,
        number_queued_buffers: 0,
        ..Default::default()
    };
    for i in 0..FRAME_TIMELINES {
        let deadline = e.timestamp_ns + (i as i64 + 1) * period;
        v.frame_timelines[i] = FrameTimeline {
            vsync_id: e.frame_id as i64 + i as i64,
            deadline_timestamp: deadline,
            expected_presentation_time: deadline + period,
        };
    }
    Event::Vsync(
        Header {
            kind: TYPE_VSYNC,
            _pad: 0,
            display_id: display_id(target),
            timestamp: e.timestamp_ns,
        },
        v,
    )
}

/// The mode change record for a display whose refresh period is
/// `period` (sent when a connection's window moves to another monitor or
/// the monitor's rate changes).
pub fn mode_record(target: Option<TargetId>, period: i64, now_ns: i64) -> Event {
    Event::ModeChange(
        Header {
            kind: TYPE_MODE_CHANGE,
            _pad: 0,
            display_id: display_id(target),
            timestamp: now_ns,
        },
        ModeChange {
            mode_id: MODE_ID,
            _pad: 0,
            vsync_period: period,
            app_vsync_offset: 0,
            presentation_deadline: period,
        },
    )
}

/// One receiver's connection, held by the server and by its window.
pub struct Connection {
    pipe: SeqPacket,
    pacing: Mutex<Pacing>,
    /// The receiver registered for mode changes. libgui's AChoreographer
    /// does not, and aborts the process when it gets one.
    mode_changes: bool,
    server: Weak<Shared>,
    closed: std::sync::atomic::AtomicBool,
}

impl Connection {
    fn lock(&self) -> MutexGuard<'_, Pacing> {
        self.pacing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The connection's display (its window's monitor) and that display's
    /// refresh period. A changed period is announced with a mode change
    /// record to a receiver that registered for them.
    pub fn set_display(&self, target: Option<TargetId>, period_ns: Option<i64>) {
        let announce = {
            let mut p = self.lock();
            let old = p.period_ns;
            p.target = target;
            p.period_ns = period_ns;
            match (old, period_ns) {
                (Some(a), Some(b)) if a != b => Some(b),
                _ => None,
            }
        };
        if let Some(period) = announce.filter(|_| self.mode_changes) {
            let rec = mode_record(target, period, crate::clock::uptime_ns()).encode();
            let _ = self.pipe.send(&rec, How::NonBlock);
        }
    }

    /// A snapshot of the connection's pacing state.
    pub fn pacing(&self) -> Pacing {
        self.lock().clone()
    }

    /// Whether the connection ended (the app closed its end).
    pub fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// What the vsyncs of a server come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// A timer with this period: no window.
    Timer(i64),
    /// The compositor clock, at the rate of the display the window is on
    /// (its refresh period when known).
    Display {
        target: Option<TargetId>,
        period_ns: Option<i64>,
    },
}

impl Clock {
    /// The timer's period, `None` for the compositor clock.
    fn timer(self) -> Option<i64> {
        match self {
            Clock::Timer(p) => Some(p),
            Clock::Display { .. } => None,
        }
    }

    fn display(self) -> (Option<TargetId>, Option<i64>) {
        match self {
            Clock::Timer(p) => (None, Some(p)),
            Clock::Display { target, period_ns } => (target, period_ns),
        }
    }
}

struct ServerState {
    conns: Vec<Arc<Connection>>,
    clock: Clock,
    /// The server was dropped: the dispatcher ends with the last connection.
    stop: bool,
}

struct Shared {
    state: Mutex<ServerState>,
    wake: Condvar,
    /// Tests: runs once when the dispatcher found no connection waiting
    /// and is about to sleep, with the server's lock held.
    #[cfg(test)]
    before_sleep: Mutex<Option<Box<dyn FnOnce() + std::marker::Send>>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, ServerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The display event connections of a compositor and the thread that
/// feeds them from the vsync source.
pub struct DisplayEventServer {
    shared: Arc<Shared>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl DisplayEventServer {
    /// Starts the dispatch thread; the vsync source starts with the first
    /// request.
    pub fn start() -> std::io::Result<DisplayEventServer> {
        Self::start_with(Clock::Display {
            target: None,
            period_ns: None,
        })
    }

    /// A server fed by a timer source ticking every `period_ns`
    /// ([`VsyncSource::start_timer`]), for a process without a window.
    pub fn start_timer(period_ns: i64) -> std::io::Result<DisplayEventServer> {
        Self::start_with(Clock::Timer(period_ns))
    }

    /// A server on `clock`, which [`DisplayEventServer::follow`] changes.
    pub fn start_with(clock: Clock) -> std::io::Result<DisplayEventServer> {
        let shared = Arc::new(Shared {
            state: Mutex::new(ServerState {
                conns: Vec::new(),
                clock,
                stop: false,
            }),
            wake: Condvar::new(),
            #[cfg(test)]
            before_sleep: Mutex::new(None),
        });
        let s = shared.clone();
        let join = std::thread::Builder::new()
            .name("display-events".into())
            .spawn(move || dispatch(s))?;
        Ok(DisplayEventServer {
            shared,
            join: Some(join),
        })
    }

    /// Puts every connection, and those opened later with
    /// [`DisplayEventServer::connect_following`], on `clock`. One whose
    /// refresh period changes hears it with a mode change record, if it
    /// registered for them; a request
    /// that waits for a vsync gets it from the new clock.
    pub fn follow(&self, clock: Clock) {
        let conns = {
            let mut g = self.shared.lock();
            g.clock = clock;
            g.conns.clone()
        };
        let (target, period_ns) = clock.display();
        for c in conns {
            c.set_display(target, period_ns);
        }
        self.shared.wake.notify_all();
    }

    /// [`DisplayEventServer::connect`] on the server's clock
    /// ([`DisplayEventServer::follow`]). `mode_changes`: the receiver
    /// registered for mode change records.
    pub fn connect_following(
        &self,
        mode_changes: bool,
    ) -> std::io::Result<(Arc<Connection>, SeqPacket)> {
        let clock = self.shared.lock().clock;
        let (target, period_ns) = clock.display();
        let r = self.open(target, period_ns, mode_changes)?;
        // The clock may have changed before the connection was listed.
        let now = self.shared.lock().clock;
        if now != clock {
            let (target, period_ns) = now.display();
            r.0.set_display(target, period_ns);
        }
        Ok(r)
    }

    /// A new connection: the server keeps one end, the other is returned
    /// for the app (duplicate it into the app's process).
    pub fn connect(
        &self,
        target: Option<TargetId>,
        period_ns: Option<i64>,
    ) -> std::io::Result<(Arc<Connection>, SeqPacket)> {
        self.open(target, period_ns, true)
    }

    fn open(
        &self,
        target: Option<TargetId>,
        period_ns: Option<i64>,
        mode_changes: bool,
    ) -> std::io::Result<(Arc<Connection>, SeqPacket)> {
        let (ours, theirs) = SeqPacket::pair()?;
        let c = Arc::new(Connection {
            pipe: ours,
            pacing: Mutex::new(Pacing {
                target,
                period_ns,
                ..Default::default()
            }),
            mode_changes,
            server: Arc::downgrade(&self.shared),
            closed: std::sync::atomic::AtomicBool::new(false),
        });
        let reader = c.clone();
        std::thread::Builder::new()
            .name("display-events-rd".into())
            .spawn(move || read_requests(reader))?;
        self.shared.lock().conns.push(c.clone());
        Ok((c, theirs))
    }

    /// Open connections.
    pub fn connections(&self) -> usize {
        self.shared.lock().conns.len()
    }
}

impl Drop for DisplayEventServer {
    fn drop(&mut self) {
        let ends = {
            let mut g = self.shared.lock();
            g.stop = true;
            g.conns.is_empty()
        };
        self.shared.wake.notify_all();
        // The dispatcher goes on for the connections still open.
        if let Some(j) = self.join.take().filter(|_| ends) {
            let _ = j.join();
        }
    }
}

/// Reads one connection's requests until the app closes its end.
fn read_requests(c: Arc<Connection>) {
    loop {
        match c.pipe.recv(None) {
            Ok(m) => {
                // Unknown records are ignored: the app is untrusted and
                // can only affect its own connection.
                if let Some(r) = Request::decode(&m) {
                    // The dispatcher checks whether a connection waits
                    // and goes to sleep under the server's lock. The
                    // request is applied under it too, or it can land
                    // between that check and the sleep and its wakeup be
                    // lost: the vsync would never come. Lock order:
                    // server, then connection, as in the dispatcher.
                    let server = c.server.upgrade();
                    let guard = server.as_ref().map(|s| s.lock());
                    c.lock().apply(r);
                    drop(guard);
                    if let Some(s) = server {
                        s.wake.notify_all();
                    }
                }
            }
            Err(PipeError::Timeout) => {}
            Err(_) => break,
        }
    }
    c.closed.store(true, std::sync::atomic::Ordering::Release);
    if let Some(s) = c.server.upgrade() {
        s.lock().conns.retain(|x| !Arc::ptr_eq(x, &c));
        s.wake.notify_all();
    }
}

/// Compositor ticks the dispatcher keeps its vsync subscription after the
/// last request (about 100 ms at 120 Hz): Choreographer asks for each
/// frame after the previous one, and resubscribing every frame would miss
/// ticks. SurfaceFlinger keeps its vsync on for a while the same way.
const IDLE_TICKS: u32 = 12;

fn dispatch(shared: Arc<Shared>) {
    let mut timer = shared.lock().clock.timer();
    let mut source: Option<VsyncSource> = None;
    let mut rx: Option<Receiver<VsyncEvent>> = None;
    let mut idle = 0u32;
    loop {
        let (conns, clock) = {
            let mut g = shared.lock();
            loop {
                if g.stop && g.conns.is_empty() {
                    return;
                }
                let wants = g.conns.iter().any(|c| c.lock().wants());
                if wants {
                    idle = 0;
                    break;
                }
                if rx.is_some() && idle < IDLE_TICKS {
                    break;
                }
                // Nobody waits: drop the subscription (the vsync thread
                // idles) and sleep until a request.
                rx = None;
                idle = 0;
                #[cfg(test)]
                if let Some(f) = shared.before_sleep.lock().unwrap().take() {
                    f();
                }
                g = shared.wake.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            (g.conns.clone(), g.clock.timer())
        };
        if clock != timer {
            // Another clock: the old subscription ends with its source.
            timer = clock;
            rx = None;
            source = None;
        }
        if rx.is_none() {
            if source.is_none() {
                let started = match timer {
                    Some(p) => VsyncSource::start_timer(p),
                    None => VsyncSource::start(),
                };
                match started {
                    Ok(s) => source = Some(s),
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                }
            }
            rx = source.as_ref().map(VsyncSource::subscribe);
        }
        let Some(r) = rx.as_ref() else { continue };
        match r.recv_timeout(Duration::from_millis(100)) {
            Ok(e) => {
                // The source can wake shortly before the vsync it reports
                // (its time is the grid's): deliver at the vsync, never
                // with a time in the receiver's future, as SurfaceFlinger.
                let early = e.timestamp_ns - crate::clock::uptime_ns();
                if early > 0 && early < e.period_ns {
                    std::thread::sleep(Duration::from_nanos(early as u64));
                }
                let mut any = false;
                for c in &conns {
                    let rec = {
                        let mut p = c.lock();
                        any |= p.wants();
                        p.on_tick(&e)
                    };
                    if let Some(rec) = rec {
                        // A full channel drops the vsync, as a full BitTube
                        // does: the app is not reading.
                        let _ = c.pipe.send(&rec.encode(), How::NonBlock);
                    }
                }
                idle = if any { 0 } else { idle + 1 };
            }
            Err(RecvTimeoutError::Timeout) => idle += 1,
            Err(RecvTimeoutError::Disconnected) => rx = None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vsync::DisplayTiming;

    const P120: i64 = 8_333_333;
    const P60: i64 = 16_666_667;

    fn tick(id: u64, ts: i64, period: i64, displays: Vec<DisplayTiming>) -> VsyncEvent {
        VsyncEvent {
            frame_id: id,
            timestamp_ns: ts,
            expected_present_ns: ts + period,
            period_ns: period,
            displays,
        }
    }

    #[test]
    fn records_have_libgui_layout() {
        let e = tick(41, 1_000_000_000, P120, vec![]);
        let r = vsync_record(&e, P120, None, 3);
        let b = r.encode();
        assert_eq!(b.len(), 224);
        assert_eq!(&b[0..4], &TYPE_VSYNC.to_le_bytes());
        assert_eq!(u32::from_le_bytes(b[0..4].try_into().unwrap()), 0x7673_796E);
        assert_eq!(
            i64::from_le_bytes(b[16..24].try_into().unwrap()),
            1_000_000_000
        );
        assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), 3);
        assert_eq!(i64::from_le_bytes(b[32..40].try_into().unwrap()), P120);
        assert_eq!(u32::from_le_bytes(b[44..48].try_into().unwrap()), 4);
        // First timeline: id, deadline at the next vsync, shown one
        // composition later.
        assert_eq!(i64::from_le_bytes(b[56..64].try_into().unwrap()), 41);
        assert_eq!(
            i64::from_le_bytes(b[64..72].try_into().unwrap()),
            1_000_000_000 + P120
        );
        assert_eq!(
            i64::from_le_bytes(b[72..80].try_into().unwrap()),
            1_000_000_000 + 2 * P120
        );
        assert_eq!(Event::decode(&b), Some(r));
        let m = mode_record(None, P60, 5);
        let mb = m.encode();
        assert_eq!(
            u32::from_le_bytes(mb[0..4].try_into().unwrap()),
            0x6D6F_6672
        );
        assert_eq!(i64::from_le_bytes(mb[32..40].try_into().unwrap()), P60);
        assert_eq!(Event::decode(&mb), Some(m));
        assert_eq!(Event::decode(&b[..100]), None);
    }

    #[test]
    fn requests_round_trip() {
        for r in [Request::Next, Request::Rate(0), Request::Rate(2)] {
            assert_eq!(Request::decode(&r.encode()), Some(r));
        }
        assert_eq!(Request::decode(b"nextnex"), None);
        assert_eq!(Request::decode(&[0u8; 8]), None);
    }

    #[test]
    fn one_shot_and_continuous_delivery() {
        let mut p = Pacing::default();
        assert_eq!(p.on_tick(&tick(1, 0, P120, vec![])), None);
        p.apply(Request::Next);
        assert!(p.on_tick(&tick(2, P120, P120, vec![])).is_some());
        // One shot: the next tick is not delivered.
        assert_eq!(p.on_tick(&tick(3, 2 * P120, P120, vec![])), None);
        p.apply(Request::Rate(2));
        let got: Vec<bool> = (4..10)
            .map(|i| p.on_tick(&tick(i, i as i64 * P120, P120, vec![])).is_some())
            .collect();
        assert_eq!(got, [false, true, false, true, false, true]);
        assert_eq!(p.count, 4);
        p.apply(Request::Rate(0));
        assert!(!p.wants());
    }

    /// A connection opened without a window follows the window's display
    /// while there is one and goes back to the timer after it: every
    /// request is answered on either clock.
    #[test]
    fn a_connection_moves_between_the_timer_and_a_display() {
        let timer = 20_000_000;
        let server = DisplayEventServer::start_timer(timer).unwrap();
        let (conn, app) = server.connect_following(true).unwrap();
        let next = |want: i64| {
            app.send(&Request::Next.encode(), How::Block).unwrap();
            let mut changed = None;
            loop {
                let m = app.recv(Some(Duration::from_secs(2))).expect("a record");
                match Event::decode(&m).unwrap() {
                    Event::Vsync(_, v) => {
                        assert_eq!(v.frame_interval, want);
                        return changed;
                    }
                    Event::ModeChange(_, m) => changed = Some(m.vsync_period),
                }
            }
        };
        assert_eq!(next(timer), None);
        for _ in 0..3 {
            server.follow(Clock::Display {
                target: None,
                period_ns: Some(P60),
            });
            assert_eq!(conn.pacing().period_ns, Some(P60));
            assert_eq!(next(P60), Some(P60));
            assert_eq!(next(P60), None);
            server.follow(Clock::Timer(timer));
            assert_eq!(next(timer), Some(timer));
        }
        // One opened now is on the clock the server has now.
        server.follow(Clock::Display {
            target: None,
            period_ns: Some(P120),
        });
        let (later, app) = server.connect_following(false).unwrap();
        assert_eq!(later.pacing().period_ns, Some(P120));
        // It did not register for mode changes, and hears of none.
        server.follow(Clock::Timer(timer));
        app.send(&Request::Next.encode(), How::Block).unwrap();
        let m = app.recv(Some(Duration::from_secs(2))).expect("a record");
        assert!(matches!(Event::decode(&m), Some(Event::Vsync(_, v)) if v.frame_interval == timer));
    }

    #[test]
    fn a_slower_display_gets_its_own_rate() {
        let t60 = TargetId {
            adapter: 1,
            source: 2,
        };
        let displays = vec![DisplayTiming {
            target: t60,
            period_ns: P60,
        }];
        let mut p = Pacing {
            target: Some(t60),
            rate: 1,
            ..Default::default()
        };
        let mut delivered = Vec::new();
        for i in 0..12u64 {
            let ts = 1_000_000 + i as i64 * P120;
            if let Some(Event::Vsync(h, v)) = p.on_tick(&tick(i, ts, P120, displays.clone())) {
                assert_eq!(v.frame_interval, P60);
                delivered.push(h.timestamp);
            }
        }
        assert_eq!(delivered.len(), 6, "{delivered:?}");
        for w in delivered.windows(2) {
            assert_eq!(w[1] - w[0], 2 * P120);
        }
        // A display at the clock's rate gets every tick.
        let mut q = Pacing {
            rate: 1,
            ..Default::default()
        };
        let n = (0..12u64)
            .filter(|i| {
                q.on_tick(&tick(*i, *i as i64 * P120, P120, vec![]))
                    .is_some()
            })
            .count();
        assert_eq!(n, 12);
    }

    #[test]
    fn mode_change_on_another_period() {
        let server = DisplayEventServer::start().unwrap();
        let (c, app) = server.connect(None, Some(P120)).unwrap();
        assert_eq!(server.connections(), 1);
        c.set_display(None, Some(P120));
        c.set_display(None, Some(P60));
        let m = app.recv(Some(Duration::from_secs(2))).unwrap();
        match Event::decode(&m) {
            Some(Event::ModeChange(_, mc)) => {
                assert_eq!(mc.vsync_period, P60);
                assert_eq!(mc.mode_id, MODE_ID);
            }
            other => panic!("{other:?}"),
        }
        // Requests reach the connection.
        app.send(&Request::Rate(3).encode(), How::Block).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while c.pacing().rate != 3 && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(c.pacing().rate, 3);
        app.send(&Request::Rate(0).encode(), How::Block).unwrap();
        // The app closing its end removes the connection.
        drop(app);
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while server.connections() > 0 && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(server.connections(), 0);
    }

    #[test]
    fn a_timer_server_serves_a_process_without_a_window() {
        let server = DisplayEventServer::start_timer(P60).unwrap();
        let (_conn, app) = server.connect(None, Some(P60)).unwrap();
        let mut last = None;
        for _ in 0..3 {
            app.send(&Request::Next.encode(), How::Block).unwrap();
            let m = app.recv(Some(Duration::from_secs(2))).expect("a vsync");
            match Event::decode(&m) {
                Some(Event::Vsync(h, v)) => {
                    assert_eq!(v.frame_interval, P60);
                    assert!(h.timestamp <= crate::clock::uptime_ns());
                    if let Some(l) = last {
                        assert!(h.timestamp > l);
                    }
                    last = Some(h.timestamp);
                }
                other => panic!("not a vsync: {other:?}"),
            }
        }
        assert_eq!(server.connections(), 1);
    }

    #[test]
    fn a_connection_outlives_its_server() {
        let server = DisplayEventServer::start_timer(P60).unwrap();
        let (conn, app) = server.connect(None, Some(P60)).unwrap();
        let shared = Arc::downgrade(&server.shared);
        drop(server);
        for _ in 0..3 {
            app.send(&Request::Next.encode(), How::Block).unwrap();
            let m = app.recv(Some(Duration::from_secs(2))).expect("a vsync");
            assert!(matches!(Event::decode(&m), Some(Event::Vsync(..))));
        }
        // The app closes its end: the dispatcher ends as well.
        drop(app);
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while (shared.strong_count() > 0 || !conn.is_closed()) && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(shared.strong_count(), 0);
        assert!(conn.is_closed());
    }

    #[test]
    fn a_request_as_the_dispatcher_goes_to_sleep_is_not_lost() {
        // The dispatcher finds no connection waiting and is about to
        // sleep when the app asks for a vsync: the request must still
        // wake it (a windowless app's first frame waited forever).
        let server = DisplayEventServer::start_timer(P60).unwrap();
        let (c, app) = server.connect(None, None).unwrap();
        let (at_tx, at_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        *server.shared.before_sleep.lock().unwrap() = Some(Box::new(move || {
            let _ = at_tx.send(());
            let _ = done_rx.recv_timeout(Duration::from_secs(2));
        }));
        // Wake the dispatcher with a request that wants nothing, so it
        // goes back to sleep through the hook.
        app.send(&Request::Rate(0).encode(), How::Block).unwrap();
        at_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the dispatcher goes to sleep");
        app.send(&Request::Next.encode(), How::Block).unwrap();
        // Give the request time to land before the dispatcher sleeps.
        let end = std::time::Instant::now() + Duration::from_millis(300);
        while !c.pacing().pending && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        done_tx.send(()).unwrap();
        let m = app
            .recv(Some(Duration::from_secs(2)))
            .expect("the vsync asked for while the dispatcher went to sleep");
        assert!(matches!(Event::decode(&m), Some(Event::Vsync(..))));
    }
}
