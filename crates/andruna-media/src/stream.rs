//! One Android audio stream on one WASAPI stream: a ring buffer between
//! the guest's writer (or reader) and a render (or capture) thread.
//!
//! Output: the guest writes app frames into the ring (blocking while the
//! ring holds `threshold` frames and the stream plays); the render thread
//! wakes on WASAPI's event, converts as many frames as the endpoint buffer
//! takes (two periods on a low-latency stream, the whole buffer otherwise)
//! and keeps the position and its time stamp from `IAudioClock`.
//! Input: the capture thread converts each packet into the app's format
//! and appends it to the ring; the guest reads from it.
//!
//! The stream follows the default endpoint: on a change (or when the
//! endpoint goes away) it reopens on the new default, the frames that were
//! in the old endpoint's buffer counting as played; a stream opened with
//! `disconnect_on_change` reports a disconnection instead, as AAudio
//! streams do. With no endpoint at all, when it is opened or later, an
//! output consumes its frames in real time (a null sink) until one appears,
//! so apps play on a PC without one and writers never hang.
//!
//! An output may play faster or slower, higher or lower (`set_rate`): the
//! render thread then sends the app's frames through [`Tempo`], and the
//! position stays the app's, which a [`Timeline`] maps from the endpoint's.

use std::collections::VecDeque;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::errno;

/// How long a gain change takes (a linear ramp).
const RAMP_MS: f32 = 20.0;
use crate::format::{self, Encoding};
use crate::ring::Ring;
use crate::tempo::{self, Tempo};
use crate::wasapi::{self, Client, Event, Flow, Open};

/// What a stream does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Direction {
    Output = 0,
    Input = 1,
    /// Capture of what the default output plays (tests, measurements).
    Loopback = 2,
}

/// How a stream is opened.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub direction: Direction,
    /// Frames per second; 0 for the endpoint's rate.
    pub rate: u32,
    pub channels: u32,
    pub encoding: Encoding,
    /// The ring's capacity in frames; 0 for 100 ms.
    pub capacity_frames: u32,
    pub low_latency: bool,
    /// Report a disconnection when the endpoint changes instead of
    /// following the default.
    pub disconnect_on_change: bool,
}

/// What was opened.
#[derive(Clone, Copy, Debug, Default)]
pub struct Info {
    pub rate: u32,
    pub channels: u32,
    pub capacity_frames: u32,
    /// The endpoint's period, in frames of the stream's rate.
    pub burst_frames: u32,
    /// The engine's rate.
    pub device_rate: u32,
    /// The latency Windows reports for the stream, in frames.
    pub latency_frames: u32,
    pub device_id: u32,
    /// Opened with the engine's smallest period.
    pub low_latency: bool,
}

/// A stream's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum State {
    Open = 0,
    Started = 1,
    Paused = 2,
    /// Output: playing what is queued, then stopped.
    Stopping = 3,
    Stopped = 4,
}

/// A snapshot of a stream.
#[derive(Clone, Copy, Debug, Default)]
pub struct Status {
    pub state: i32,
    /// Frames into the ring (output: written by the app; input: captured).
    pub written: u64,
    /// Frames out of the ring (output: given to the endpoint or dropped by
    /// a flush; input: read by the app).
    pub read: u64,
    /// Output: frames presented; input: frames captured.
    pub position: u64,
    /// `CLOCK_MONOTONIC` time of `position`, ns (0 when unknown).
    pub position_ns: i64,
    pub underruns: u32,
    pub device_id: u32,
    pub disconnected: bool,
    /// Frames the writer may queue (the threshold).
    pub buffer_frames: u32,
    /// Frames in the ring now.
    pub queued_frames: u32,
}

struct Inner {
    ring: Ring,
    threshold: usize,
    state: State,
    flush: bool,
    close: bool,
    written: u64,
    read: u64,
    position: u64,
    position_ns: i64,
    underruns: u32,
    overruns: u32,
    starved: bool,
    /// Low latency: the frames the render thread asks for now.
    demand: usize,
    /// The gain asked for, and the gain applied now (it moves to the gain
    /// asked for in `RAMP_MS`).
    gain: [f32; 2],
    gain_now: [f32; 2],
    /// Speed and pitch.
    rate: (f32, f32),
    disconnected: bool,
    info: Info,
}

struct Shared {
    cfg: Config,
    /// Opens the current default endpoint.
    endpoint: OpenEndpoint,
    frame: usize,
    m: Mutex<Inner>,
    cv: Condvar,
    wake: Arc<Event>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// An open stream; closed on drop.
pub struct Stream {
    sh: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

fn now_ns() -> i64 {
    andruna_lx::time::monotonic_ns() as i64
}

/// The `CLOCK_MONOTONIC` time of a performance counter value (100 ns).
fn qpc_to_mono(qpc: u64) -> i64 {
    let now_q = wasapi::qpc_100ns();
    now_ns() - (now_q.saturating_sub(qpc) as i64) * 100
}

impl Stream {
    pub fn open(cfg: Config) -> Result<Stream, i32> {
        Stream::open_on(cfg, open_endpoint)
    }

    fn open_on(cfg: Config, endpoint: OpenEndpoint) -> Result<Stream, i32> {
        if !(1..=8).contains(&cfg.channels)
            || (cfg.rate != 0 && !(4000..=192_000).contains(&cfg.rate))
        {
            return Err(errno::EINVAL);
        }
        let frame = cfg.encoding.bytes() * cfg.channels as usize;
        let wake = Arc::new(Event::new().map_err(|_| errno::ENOMEM)?);
        crate::devices::subscribe(&wake);
        let sh = Arc::new(Shared {
            cfg,
            endpoint,
            frame,
            m: Mutex::new(Inner {
                ring: Ring::new(1, frame),
                threshold: 1,
                state: State::Open,
                flush: false,
                close: false,
                written: 0,
                read: 0,
                position: 0,
                position_ns: 0,
                underruns: 0,
                overruns: 0,
                starved: false,
                demand: 0,
                gain: [1.0, 1.0],
                gain_now: [1.0, 1.0],
                rate: NORMAL,
                disconnected: false,
                info: Info::default(),
            }),
            cv: Condvar::new(),
            wake,
        });
        let (tx, rx) = channel();
        let s2 = sh.clone();
        let thread = std::thread::Builder::new()
            .name(match cfg.direction {
                Direction::Output => "andruna-audio-out".into(),
                _ => "andruna-audio-in".into(),
            })
            .spawn(move || run(s2, tx))
            .map_err(|_| errno::ENOMEM)?;
        match rx.recv() {
            Ok(Ok(())) => Ok(Stream {
                sh,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(errno::EIO)
            }
        }
    }

    pub fn info(&self) -> Info {
        self.sh.lock().info
    }

    pub fn frame_bytes(&self) -> usize {
        self.sh.frame
    }

    fn command(&self, f: impl FnOnce(&mut Inner)) {
        f(&mut self.sh.lock());
        self.sh.wake.set();
        self.sh.cv.notify_all();
    }

    pub fn start(&self) -> i32 {
        let mut r = 0;
        self.command(|i| {
            if i.disconnected {
                r = errno::ENODEV;
            } else {
                i.state = State::Started;
                i.starved = false;
            }
        });
        r
    }

    pub fn pause(&self) {
        self.command(|i| {
            if matches!(i.state, State::Started | State::Stopping) {
                i.state = State::Paused;
            }
        });
    }

    /// Output: plays what is queued, then stops (paused: drops it).
    /// Input: stops now.
    pub fn stop(&self) {
        let input = self.sh.cfg.direction != Direction::Output;
        self.command(|i| match i.state {
            State::Started if !input => i.state = State::Stopping,
            State::Stopping => {}
            prev => {
                i.state = State::Stopped;
                if input || prev == State::Paused {
                    flush_ring(i);
                }
            }
        });
    }

    /// Stops now and drops what is queued.
    pub fn stop_now(&self) {
        self.command(|i| {
            i.state = State::Stopped;
            flush_ring(i);
        });
    }

    /// Drops what is queued (not while playing).
    pub fn flush(&self) -> i32 {
        let mut r = 0;
        self.command(|i| {
            if matches!(i.state, State::Started | State::Stopping) {
                r = errno::EBUSY;
            } else {
                flush_ring(i);
            }
        });
        r
    }

    pub fn set_gain(&self, left: f32, right: f32) {
        let clamp = |v: f32| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        let mut i = self.sh.lock();
        i.gain = [clamp(left), clamp(right)];
        if i.read == 0 {
            // Nothing played yet: the stream starts at this gain.
            i.gain_now = i.gain;
        }
    }

    /// Output: plays from now on `speed` times as fast and `pitch` times as
    /// high; `EINVAL` for what no output plays.
    pub fn set_rate(&self, speed: f32, pitch: f32) -> i32 {
        if self.sh.cfg.direction != Direction::Output || !tempo::is_valid(speed, pitch) {
            return errno::EINVAL;
        }
        self.command(|i| i.rate = (speed, pitch));
        0
    }

    /// Sets how many frames the writer may queue (1 to the capacity);
    /// returns the value set.
    pub fn set_threshold(&self, frames: u32) -> u32 {
        let mut i = self.sh.lock();
        let cap = i.ring.capacity();
        i.threshold = (frames as usize).clamp(1, cap);
        self.sh.cv.notify_all();
        i.threshold as u32
    }

    pub fn status(&self) -> Status {
        let i = self.sh.lock();
        Status {
            state: i.state as i32,
            written: i.written,
            read: i.read,
            position: i.position,
            position_ns: i.position_ns,
            underruns: if self.sh.cfg.direction == Direction::Output {
                i.underruns
            } else {
                i.overruns
            },
            device_id: i.info.device_id,
            disconnected: i.disconnected,
            buffer_frames: i.threshold as u32,
            queued_frames: i.ring.frames() as u32,
        }
    }

    /// Frames the writer may queue now. A playing low-latency output takes
    /// what the render thread asks for (its demand) plus the threshold
    /// beyond one period: a callback client then computes each period
    /// just before the endpoint needs it.
    fn room(&self, i: &Inner) -> usize {
        if self.sh.cfg.low_latency && i.state == State::Started {
            let extra = i.threshold.saturating_sub(i.info.burst_frames as usize);
            // At a higher speed a period may ask for more than fits.
            (i.demand + extra)
                .min(i.ring.capacity())
                .saturating_sub(i.ring.frames())
        } else {
            i.threshold.saturating_sub(i.ring.frames())
        }
    }

    /// Output: queues whole frames of `src`; waits for room while the
    /// stream plays, up to `timeout` (`None`: until all are queued).
    /// Returns the frames queued.
    pub fn write(&self, src: &[u8], timeout: Option<Duration>) -> Result<usize, i32> {
        let f = self.sh.frame;
        let frames = src.len() / f;
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut done = 0;
        let mut i = self.sh.lock();
        loop {
            if i.close {
                return if done > 0 {
                    Ok(done)
                } else {
                    Err(errno::EINVAL)
                };
            }
            if i.disconnected {
                return if done > 0 {
                    Ok(done)
                } else {
                    Err(errno::ENODEV)
                };
            }
            let room = self.room(&i);
            let n = room.min(frames - done);
            if n > 0 {
                i.ring.push(&src[done * f..(done + n) * f]);
                i.written += n as u64;
                done += n;
                // A low-latency render thread may be waiting for these.
                self.sh.cv.notify_all();
            }
            if done == frames || !matches!(i.state, State::Started | State::Stopping) {
                break;
            }
            let wait = match deadline {
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        break;
                    }
                    (d - now).min(Duration::from_millis(50))
                }
                None => Duration::from_millis(50),
            };
            i = self
                .sh
                .cv
                .wait_timeout(i, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        Ok(done)
    }

    /// Input: moves whole frames into `dst`; waits for them while the
    /// stream runs, up to `timeout` (`None`: until `dst` is full).
    pub fn read(&self, dst: &mut [u8], timeout: Option<Duration>) -> Result<usize, i32> {
        let f = self.sh.frame;
        let frames = dst.len() / f;
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut done = 0;
        let mut i = self.sh.lock();
        loop {
            let n = i.ring.pop(&mut dst[done * f..frames * f]);
            i.read += n as u64;
            done += n;
            if i.disconnected && done == 0 {
                return Err(errno::ENODEV);
            }
            if done == frames || i.state != State::Started || i.disconnected || i.close {
                break;
            }
            let wait = match deadline {
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        break;
                    }
                    (d - now).min(Duration::from_millis(50))
                }
                None => Duration::from_millis(50),
            };
            i = self
                .sh
                .cv
                .wait_timeout(i, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        Ok(done)
    }

    /// Waits until `frames` frames can be written (output) or read
    /// (input), up to `timeout`; returns the frames that can be, or an
    /// error once the stream is disconnected.
    pub fn wait(&self, frames: u32, timeout: Duration) -> Result<u32, i32> {
        let deadline = Instant::now() + timeout;
        let output = self.sh.cfg.direction == Direction::Output;
        let mut i = self.sh.lock();
        loop {
            if i.close {
                return Err(errno::EINVAL);
            }
            if i.disconnected {
                return Err(errno::ENODEV);
            }
            let n = if output {
                self.room(&i)
            } else {
                i.ring.frames()
            } as u32;
            let now = Instant::now();
            if n >= frames || now >= deadline {
                return Ok(n);
            }
            i = self
                .sh
                .cv
                .wait_timeout(i, (deadline - now).min(Duration::from_millis(50)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

impl Stream {
    /// Ends the stream: its thread stops and waiting writers and readers
    /// return. The stream is released when the last reference drops.
    pub fn shutdown(&self) {
        self.command(|i| i.close = true);
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.command(|i| i.close = true);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn flush_ring(i: &mut Inner) {
    i.ring.clear();
    i.read = i.written;
    i.position = i.read;
    i.flush = true;
}

/// The current endpoint of a stream thread.
struct Endpoint {
    client: Client,
    key: String,
}

type OpenEndpoint =
    fn(&windows::Win32::Media::Audio::IMMDeviceEnumerator, &Config) -> Result<Endpoint, i32>;

/// The rate of an output that asks for the endpoint's and has none.
const NULL_RATE: u32 = 48_000;

/// The speed and pitch of a stream that plays as it is.
const NORMAL: (f32, f32) = (1.0, 1.0);

/// Which of the app's frames the endpoint has reached: for frames given to
/// it, how far the app's had been played by their end.
struct Timeline {
    /// (the endpoint's frames, the app's frames), both growing.
    marks: VecDeque<(u64, u64)>,
}

impl Timeline {
    /// An endpoint at its start, `app` frames of the app played.
    fn new(app: u64) -> Timeline {
        Timeline {
            marks: VecDeque::from([(0, app)]),
        }
    }

    /// `frames` more were given to the endpoint and bring the app to `app`.
    fn gave(&mut self, frames: u64, app: u64) {
        let &(end, played) = self.marks.back().expect("it has a start");
        self.marks.push_back((end + frames, app.max(played)));
    }

    /// The app's position when the endpoint is at `position`.
    fn at(&mut self, position: u64) -> u64 {
        while self.marks.len() > 1 && self.marks[1].0 <= position {
            self.marks.pop_front();
        }
        let from = self.marks[0];
        match self.marks.get(1) {
            Some(to) => {
                let part = u128::from(position.saturating_sub(from.0)) * u128::from(to.1 - from.1);
                from.1 + (part / u128::from(to.0 - from.0)) as u64
            }
            None => from.1,
        }
    }
}

fn open_endpoint(
    e: &windows::Win32::Media::Audio::IMMDeviceEnumerator,
    cfg: &Config,
) -> Result<Endpoint, i32> {
    let flow = match cfg.direction {
        Direction::Input => Flow::Capture,
        _ => Flow::Render,
    };
    let d = wasapi::default_device(e, flow).map_err(|err| {
        crate::log(false, format_args!("no default endpoint: {err}"));
        errno::ENODEV
    })?;
    let key = wasapi::device_id(&d).map_err(|_| errno::ENODEV)?;
    let client = Client::open(
        &d,
        Open {
            flow,
            loopback: cfg.direction == Direction::Loopback,
            rate: (cfg.rate != 0).then_some(cfg.rate),
            low_latency: cfg.low_latency,
        },
    )
    .map_err(|err| {
        crate::log(true, format_args!("cannot open the endpoint: {err}"));
        // E_ACCESSDENIED: the microphone is not allowed (privacy settings).
        if err.code() == windows::Win32::Foundation::E_ACCESSDENIED {
            errno::EACCES
        } else {
            errno::EIO
        }
    })?;
    crate::log(
        false,
        format_args!(
            "opened {:?} at {} Hz ({} Hz engine), {} ch, period {} frames, buffer {}, latency {} frames, low latency {}",
            cfg.direction,
            client.rate,
            client.mix_rate,
            client.channels,
            client.period_frames,
            client.buffer_frames,
            client.latency_frames,
            client.low_latency
        ),
    );
    Ok(Endpoint { client, key })
}

fn run(sh: Arc<Shared>, ready: Sender<Result<(), i32>>) {
    let _com = wasapi::ComThread::init();
    let _mmcss = wasapi::Mmcss::pro_audio();
    let e = match wasapi::enumerator() {
        Ok(e) => e,
        Err(_) => {
            let _ = ready.send(Err(errno::ENODEV));
            return;
        }
    };
    let cfg = sh.cfg;
    let ep = match (sh.endpoint)(&e, &cfg) {
        Ok(ep) => Some(ep),
        // No output on this PC: it plays into nothing until one appears.
        Err(errno::ENODEV) if cfg.direction == Direction::Output => None,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };
    {
        let mut i = sh.lock();
        let mut info = match &ep {
            Some(Endpoint { client: c, key }) => Info {
                rate: c.rate,
                burst_frames: c.period_frames,
                device_rate: c.mix_rate,
                latency_frames: c.latency_frames,
                device_id: crate::devices::id_of(key),
                low_latency: c.low_latency,
                ..Info::default()
            },
            None => {
                let rate = if cfg.rate == 0 { NULL_RATE } else { cfg.rate };
                Info {
                    rate,
                    // Windows' period.
                    burst_frames: rate / 100,
                    device_rate: rate,
                    ..Info::default()
                }
            }
        };
        info.channels = cfg.channels;
        info.capacity_frames = if cfg.capacity_frames == 0 {
            info.rate / 10
        } else {
            cfg.capacity_frames
        }
        .max(info.burst_frames);
        i.ring = Ring::new(info.capacity_frames as usize, sh.frame);
        i.threshold = info.capacity_frames as usize;
        i.info = info;
    }
    let _ = ready.send(Ok(()));
    match cfg.direction {
        Direction::Output => output(&sh, &e, ep),
        _ => input(&sh, &e, ep),
    }
}

/// The endpoint to use after a change: `None` to keep the current one.
fn changed_endpoint(
    e: &windows::Win32::Media::Audio::IMMDeviceEnumerator,
    cfg: &Config,
    cur: &Option<Endpoint>,
) -> bool {
    let flow = if cfg.direction == Direction::Input {
        Flow::Capture
    } else {
        Flow::Render
    };
    let def = wasapi::default_device(e, flow)
        .and_then(|d| wasapi::device_id(&d))
        .ok();
    match cur {
        Some(ep) => def.as_deref() != Some(ep.key.as_str()),
        None => def.is_some(),
    }
}

/// How long an endpoint may hold frames without playing any before the
/// stream goes on without it. A Bluetooth headset may need two seconds to
/// start.
const STALL: Duration = Duration::from_secs(3);
/// How long a stream plays into nothing before it tries such an endpoint
/// again.
const STALL_RETRY: Duration = Duration::from_secs(30);

/// Notices an endpoint that takes frames and plays none: some drivers do so
/// (and Windows' own players hang with them). The writer would wait for ever.
#[derive(Default)]
struct Watch {
    position: u64,
    still: Duration,
    seen: Option<Instant>,
}

impl Watch {
    /// Whether an endpoint that plays (`busy`: it was started and holds
    /// frames) has stood still at `position` for [`STALL`]. Only time this
    /// thread ran counts: after the PC slept, the endpoint gets its time.
    fn stalled(&mut self, now: Instant, busy: bool, position: u64) -> bool {
        let step = self
            .seen
            .replace(now)
            .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
        if !busy || position != self.position {
            self.position = position;
            self.still = Duration::ZERO;
            return false;
        }
        self.still += step.min(Duration::from_millis(100));
        self.still >= STALL
    }
}

fn output(
    sh: &Shared,
    e: &windows::Win32::Media::Audio::IMMDeviceEnumerator,
    first: Option<Endpoint>,
) {
    // The next endpoint plays at the rate the app was told.
    let cfg = Config {
        rate: sh.lock().info.rate,
        ..sh.cfg
    };
    let mut cur = first;
    let mut running = false;
    let mut line = Timeline::new(0);
    // The sound at another speed or pitch, and what of it is due now.
    let mut tempo = Tempo::new(cfg.channels as usize, cfg.rate);
    let (mut changed, mut due) = (Vec::new(), Vec::new());
    let mut seen_gen = crate::devices::generation();
    let mut lost = false;
    let mut null_clock: Option<(Instant, u64)> = None;
    let mut null_speed = 1.0;
    let mut retry = Instant::now();
    let mut watch = Watch::default();
    // The endpoint stands still: play into nothing for now.
    let mut stalled = false;
    loop {
        let handles: Vec<_> = match &cur {
            Some(ep) => vec![ep.client.event.handle(), sh.wake.handle()],
            None => vec![sh.wake.handle()],
        };
        let ms = cur.as_ref().map_or(10, |ep| {
            (2000 * ep.client.period_frames / ep.client.rate.max(1)).clamp(5, 50)
        });
        wasapi::wait_any(&handles, ms);

        let g = crate::devices::generation();
        let mut reroute = lost;
        if g != seen_gen {
            seen_gen = g;
            reroute |= changed_endpoint(e, &cfg, &cur);
        }
        // A client that handles a change itself is not told that the same
        // endpoint is back: only a real change disconnects it.
        let again = !(stalled && cfg.disconnect_on_change);
        if cur.is_none() && !reroute && again && Instant::now() >= retry {
            reroute = changed_endpoint(e, &cfg, &cur);
            retry = Instant::now() + Duration::from_millis(500);
        }

        let mut i = sh.lock();
        if i.close {
            break;
        }
        if reroute {
            stalled = false;
            watch = Watch::default();
        }
        if reroute && !i.disconnected {
            lost = false;
            if let Some(ep) = cur.take() {
                let _ = ep.client.stop();
            }
            running = false;
            // What the old endpoint held counts as played.
            tempo.clear();
            line = Timeline::new(i.read);
            i.position = i.read;
            if cfg.disconnect_on_change {
                i.disconnected = true;
                crate::log(false, format_args!("output disconnected"));
            } else {
                drop(i);
                let next = (sh.endpoint)(e, &cfg).ok();
                i = sh.lock();
                i.demand = 0;
                if let Some(ep) = &next {
                    i.info.device_id = crate::devices::id_of(&ep.key);
                    i.info.burst_frames = ep.client.period_frames;
                    i.info.latency_frames = ep.client.latency_frames;
                    null_clock = None;
                } else {
                    null_clock = Some((Instant::now(), i.read));
                }
                cur = next;
            }
        }
        if i.disconnected {
            sh.cv.notify_all();
            continue;
        }
        if i.flush && !matches!(i.state, State::Started | State::Stopping) {
            i.flush = false;
            if let Some(ep) = &cur {
                if running {
                    let _ = ep.client.stop();
                    running = false;
                }
                let _ = ep.client.reset();
            }
            tempo.clear();
            line = Timeline::new(i.read);
            i.position = i.read;
            null_clock = None;
        }
        let normal = i.rate == NORMAL && tempo.held() == 0;
        if !normal {
            tempo.set(i.rate.0, i.rate.1);
        }
        let want = matches!(i.state, State::Started | State::Stopping);
        // Low latency: the endpoint holds one period. When the ring lacks
        // what the period needs, wake the writer (a callback client waits
        // for room) and give it a moment to deliver, instead of queueing a
        // period in the ring ahead of time.
        if want
            && cfg.low_latency
            && running
            && i.state == State::Started
            && let Some(ep) = &cur
            && let Ok(pad) = ep.client.padding()
        {
            let c = &ep.client;
            let need = c.period_frames.saturating_sub(pad) as usize;
            let need = if normal {
                need
            } else {
                tempo.missing(need).min(i.ring.capacity())
            };
            if need > 0 && i.ring.frames() < need {
                i.demand = need;
                sh.cv.notify_all();
                let us = (250_000 * u64::from(c.period_frames) / u64::from(c.rate.max(1)))
                    .clamp(500, 3000);
                let deadline = Instant::now() + Duration::from_micros(us);
                while i.ring.frames() < need && !i.close && i.state == State::Started {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    i = sh
                        .cv
                        .wait_timeout(i, deadline - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                i.demand = 0;
            }
        }
        let r: windows::core::Result<()> = (|| {
            let Some(ep) = &cur else {
                return Ok(());
            };
            let c = &ep.client;
            if want {
                let pad = c.padding()?;
                let target = if cfg.low_latency {
                    c.period_frames.min(c.buffer_frames)
                } else {
                    c.buffer_frames
                };
                let free = target.saturating_sub(pad) as usize;
                let cin = cfg.channels as usize;
                let n = if normal {
                    free.min(i.ring.frames())
                } else {
                    let missing = tempo.missing(free);
                    let given = missing.min(i.ring.frames());
                    let (a, b) = i.ring.peek(given);
                    for part in [a, b] {
                        let samples = part.len() / cfg.encoding.bytes();
                        tempo.push((0..samples).map(|k| cfg.encoding.get(part, k)));
                    }
                    i.ring.consume(given);
                    i.read += given as u64;
                    // Nothing more comes, or not in time: what is held for
                    // the sound after it is played out.
                    let end =
                        given < missing && (i.state == State::Stopping || pad < c.period_frames);
                    changed.clear();
                    let n = tempo.take(free, end, &mut changed);
                    due.clear();
                    due.extend(changed.iter().flat_map(|v| v.to_le_bytes()));
                    n
                };
                if n > 0 {
                    let ch = usize::from(c.channels);
                    // A volume change ramps over RAMP_MS, as a mixer
                    // does, instead of stepping (a click).
                    let g0 = i.gain_now;
                    let max_step = n as f32 / (c.rate as f32 * RAMP_MS / 1000.0);
                    let toward =
                        |now: f32, want: f32| now + (want - now).clamp(-max_step, max_step);
                    let g1 = [toward(g0[0], i.gain[0]), toward(g0[1], i.gain[1])];
                    i.gain_now = g1;
                    let (encoding, (a, b)) = if normal {
                        (cfg.encoding, i.ring.peek(n))
                    } else {
                        (Encoding::Float, (&due[..], &due[..0]))
                    };
                    let fa = a.len() / (encoding.bytes() * cin);
                    let at = |k: usize| {
                        let t = k as f32 / n as f32;
                        [g0[0] + (g1[0] - g0[0]) * t, g0[1] + (g1[1] - g0[1]) * t]
                    };
                    let mid = at(fa);
                    c.write(n as u32, |dst| {
                        format::render(encoding, a, cin, &mut dst[..fa * ch], ch, fa, g0, mid);
                        format::render(encoding, b, cin, &mut dst[fa * ch..], ch, n - fa, mid, g1);
                    })?;
                    if normal {
                        i.ring.consume(n);
                        i.read += n as u64;
                    }
                    line.gave(n as u64, i.read.saturating_sub(tempo.held()));
                    i.starved = false;
                } else if pad == 0
                    && running
                    && i.state == State::Started
                    && i.read > 0
                    && !i.starved
                {
                    i.starved = true;
                    i.underruns += 1;
                }
                if !running {
                    c.start()?;
                    running = true;
                }
                if i.state == State::Stopping
                    && i.ring.frames() == 0
                    && tempo.held() == 0
                    && c.padding()? == 0
                {
                    c.stop()?;
                    running = false;
                    i.state = State::Stopped;
                }
            } else if running {
                c.stop()?;
                running = false;
            }
            let (p, qpc) = c.position()?;
            let busy = running && c.padding()? > 0;
            stalled = watch.stalled(Instant::now(), busy, p);
            let pos = line.at(p);
            if pos != i.position || i.position_ns == 0 || running {
                i.position = pos;
                i.position_ns = qpc_to_mono(qpc);
            }
            Ok(())
        })();
        if let Err(err) = r {
            if wasapi::is_invalidated(&err) {
                crate::log(false, format_args!("output endpoint lost: {err}"));
                lost = true;
                sh.wake.set();
            } else {
                crate::log(true, format_args!("output: {err}"));
            }
        }
        if stalled && let Some(ep) = cur.take() {
            crate::log(
                true,
                format_args!("the output endpoint plays nothing: the stream goes on without it"),
            );
            let _ = ep.client.stop();
            running = false;
            // What it held counts as played, as for a lost endpoint.
            tempo.clear();
            i.position = i.read;
            null_clock = None;
            retry = Instant::now() + STALL_RETRY;
        }
        if cur.is_none() {
            // A null sink: consume in real time. A low-latency writer
            // delivers what is asked for: a period at a time.
            let speed = f64::from(i.rate.0);
            i.demand = (f64::from(i.info.burst_frames) * speed).ceil() as usize;
            if speed != null_speed {
                null_speed = speed;
                null_clock = None;
            }
            if want {
                let (t0, r0) = *null_clock.get_or_insert((Instant::now(), i.read));
                let until =
                    r0 + (t0.elapsed().as_secs_f64() * f64::from(i.info.rate) * speed) as u64;
                let n = (until.saturating_sub(i.read) as usize).min(i.ring.frames());
                i.ring.consume(n);
                i.read += n as u64;
                i.position = i.read;
                i.position_ns = now_ns();
                if i.state == State::Stopping && i.ring.frames() == 0 {
                    i.state = State::Stopped;
                }
                if n == 0 && i.ring.frames() == 0 {
                    null_clock = Some((Instant::now(), i.read));
                }
            } else {
                null_clock = None;
            }
        }
        drop(i);
        sh.cv.notify_all();
    }
    if let Some(ep) = cur
        && running
    {
        let _ = ep.client.stop();
    }
}

fn input(
    sh: &Shared,
    e: &windows::Win32::Media::Audio::IMMDeviceEnumerator,
    first: Option<Endpoint>,
) {
    let cfg = sh.cfg;
    let mut cur = first;
    let mut running = false;
    let mut seen_gen = crate::devices::generation();
    let mut lost = false;
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        let handles: Vec<_> = match &cur {
            Some(ep) => vec![ep.client.event.handle(), sh.wake.handle()],
            None => vec![sh.wake.handle()],
        };
        let ms = cur.as_ref().map_or(50, |ep| {
            (1000 * ep.client.period_frames / ep.client.rate.max(1)).clamp(2, 20)
        });
        wasapi::wait_any(&handles, ms);
        let g = crate::devices::generation();
        let mut reroute = lost;
        if g != seen_gen {
            seen_gen = g;
            reroute |= changed_endpoint(e, &cfg, &cur);
        }
        let mut i = sh.lock();
        if i.close {
            break;
        }
        if reroute && !i.disconnected {
            lost = false;
            if let Some(ep) = cur.take() {
                let _ = ep.client.stop();
            }
            running = false;
            if cfg.disconnect_on_change {
                i.disconnected = true;
            } else {
                drop(i);
                let next = (sh.endpoint)(e, &cfg).ok();
                i = sh.lock();
                if let Some(ep) = &next {
                    i.info.device_id = crate::devices::id_of(&ep.key);
                } else {
                    i.disconnected = true;
                }
                cur = next;
            }
        }
        if i.flush {
            i.flush = false;
        }
        let want = i.state == State::Started && !i.disconnected;
        let r: windows::core::Result<()> = (|| {
            let Some(ep) = &cur else {
                return Ok(());
            };
            let c = &ep.client;
            if want && !running {
                c.start()?;
                running = true;
            } else if !want && running {
                c.stop()?;
                running = false;
            }
            while running && !i.close {
                let ch = usize::from(c.channels);
                let cout = cfg.channels as usize;
                let frame = sh.frame;
                let mut got = 0usize;
                let mut at = 0u64;
                let more = c.read(|pkt, n, qpc| {
                    got = n;
                    at = qpc;
                    bytes.resize(n * frame, 0);
                    match pkt {
                        Some(s) => format::capture(s, ch, cfg.encoding, &mut bytes, cout, n),
                        None => {
                            let z = vec![0f32; n * ch];
                            format::capture(&z, ch, cfg.encoding, &mut bytes, cout, n);
                        }
                    }
                })?;
                if !more {
                    break;
                }
                let pushed = i.ring.push(&bytes[..got * frame]);
                if pushed < got {
                    i.overruns += 1;
                }
                i.written += pushed as u64;
                // The time of the packet's first frame: `position` names
                // the frame after the ring's newest, so the time of the
                // frame at `position - got`.
                i.position += got as u64;
                i.position_ns = if at != 0 { qpc_to_mono(at) } else { now_ns() }
                    + (got as i64 * 1_000_000_000 / i64::from(c.rate.max(1)));
            }
            Ok(())
        })();
        if let Err(err) = r {
            if wasapi::is_invalidated(&err) {
                lost = true;
                sh.wake.set();
            } else {
                crate::log(true, format_args!("input: {err}"));
            }
        }
        drop(i);
        sh.cv.notify_all();
    }
    if let Some(ep) = cur
        && running
    {
        let _ = ep.client.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `w` for `ms`, asked every 10 ms, from `t`; when it said stalled.
    fn run(w: &mut Watch, t: &mut Instant, ms: u64, busy: bool, pos: impl Fn(u64) -> u64) -> bool {
        (0..ms / 10).any(|k| {
            *t += Duration::from_millis(10);
            w.stalled(*t, busy, pos(k))
        })
    }

    #[test]
    fn an_endpoint_that_plays_nothing_is_noticed() {
        let (mut w, mut t) = (Watch::default(), Instant::now());
        // It plays, or has nothing to play, or is not started.
        assert!(!run(&mut w, &mut t, 10_000, true, |k| k * 480));
        assert!(!run(&mut w, &mut t, 10_000, false, |_| 7));
        // It stands still.
        assert!(!run(&mut w, &mut t, 2_900, true, |_| 7));
        assert!(run(&mut w, &mut t, 200, true, |_| 7));
        // A slow start is none.
        let mut w = Watch::default();
        assert!(!run(&mut w, &mut t, 2_900, true, |_| 0));
        assert!(!run(&mut w, &mut t, 10_000, true, |k| 1 + k));
    }

    /// An output of a PC that has none.
    fn silent(rate: u32, low_latency: bool) -> Stream {
        let cfg = Config {
            direction: Direction::Output,
            rate,
            channels: 2,
            encoding: Encoding::Pcm16,
            capacity_frames: 0,
            low_latency,
            disconnect_on_change: false,
        };
        Stream::open_on(cfg, |_, _| Err(errno::ENODEV)).expect("an output without an endpoint")
    }

    /// Writes `ms` of silence; the time until it was played.
    fn plays(s: &Stream, ms: u64) -> Duration {
        let frames = u64::from(s.info().rate) * ms / 1000;
        let t = Instant::now();
        assert_eq!(s.start(), 0);
        let written = s
            .write(
                &vec![0; frames as usize * s.frame_bytes()],
                Some(Duration::from_secs(10)),
            )
            .unwrap();
        assert_eq!(written as u64, frames, "all of it is taken");
        s.stop();
        while s.status().state != State::Stopped as i32 {
            assert!(t.elapsed() < Duration::from_secs(20), "{:?}", s.status());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(s.status().position, frames);
        t.elapsed()
    }

    #[test]
    fn a_pc_without_an_output_plays_into_nothing_in_real_time() {
        let s = silent(0, false);
        let i = s.info();
        assert_eq!((i.rate, i.capacity_frames, i.device_id), (48_000, 4_800, 0));
        let t = plays(&s, 600);
        assert!(
            (Duration::from_millis(550)..Duration::from_millis(1500)).contains(&t),
            "{t:?}"
        );
        // The rate asked for, and again after the stop.
        let s = silent(8_000, false);
        assert_eq!(s.info().rate, 8_000);
        for _ in 0..2 {
            s.stop_now();
            assert_eq!(s.flush(), 0);
            assert_eq!(s.start(), 0);
            let from = s.status().position;
            s.write(&vec![0; 800 * s.frame_bytes()], None).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(s.status().position - from, 800);
        }
    }

    #[test]
    fn a_low_latency_writer_goes_on_without_an_output() {
        let s = silent(48_000, true);
        // One period queued, as a callback client plays.
        assert_eq!(s.set_threshold(s.info().burst_frames), 480);
        let t = plays(&s, 300);
        assert!(
            (Duration::from_millis(250)..Duration::from_millis(1500)).contains(&t),
            "{t:?}"
        );
    }

    #[test]
    fn a_speed_takes_its_share_of_the_time_without_an_output() {
        for low_latency in [false, true] {
            let s = silent(48_000, low_latency);
            if low_latency {
                s.set_threshold(s.info().burst_frames);
            }
            assert_eq!(s.set_rate(2.0, 1.0), 0);
            let t = plays(&s, 800);
            assert!(
                (Duration::from_millis(350)..Duration::from_millis(750)).contains(&t),
                "low latency {low_latency}: {t:?}"
            );
        }
        // From the middle on: 400 ms, and what is left of them doubled.
        let s = silent(48_000, false);
        s.start();
        let t = Instant::now();
        let second = vec![0; 4_800 * s.frame_bytes()];
        for k in 0..8 {
            if k == 4 {
                assert_eq!(s.set_rate(0.5, 1.0), 0);
            }
            assert_eq!(s.write(&second, None), Ok(4_800));
        }
        s.stop();
        while s.status().state != State::Stopped as i32 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(s.status().position, 38_400);
        let t = t.elapsed();
        assert!(
            (Duration::from_millis(1_050)..Duration::from_millis(2_000)).contains(&t),
            "{t:?}"
        );
        // What no output plays leaves it as it was.
        for (speed, pitch) in [(0.0, 1.0), (-1.0, 1.0), (1.0, 0.0), (30.0, 1.0)] {
            assert_eq!(s.set_rate(speed, pitch), errno::EINVAL);
        }
        assert_eq!(s.sh.lock().rate, (0.5, 1.0));
    }

    /// The app's frames for the endpoint's, across changes of the speed.
    #[test]
    fn the_position_is_in_the_apps_frames() {
        let mut t = Timeline::new(1_000);
        assert_eq!((t.at(0), t.at(500)), (1_000, 1_000));
        // Twice as fast, then as it is, then half as fast.
        t.gave(480, 1_960);
        t.gave(480, 2_440);
        t.gave(480, 2_680);
        for (endpoint, app) in [
            (0, 1_000),
            (240, 1_480),
            (480, 1_960),
            (720, 2_200),
            (960, 2_440),
            (1_200, 2_560),
            (1_440, 2_680),
            (9_999, 2_680),
        ] {
            assert_eq!(t.at(endpoint), app, "at {endpoint}");
        }
        // It does not go back, whatever the speed code still holds.
        t.gave(480, 2_600);
        assert_eq!(t.at(1_900), 2_680);
    }

    /// On this PC's own output, with silence: the position runs at the
    /// speed, across a change, and ends at the last frame.
    #[test]
    #[ignore = "opens this PC's audio output; run it by name"]
    fn a_speed_on_the_real_output() {
        let cfg = silent(48_000, false).sh.cfg;
        let Ok(s) = Stream::open(cfg) else { return };
        if s.info().device_id == 0 {
            return;
        }
        assert_eq!(s.set_rate(2.0, 1.0), 0);
        let t = plays(&s, 1_600);
        assert!(
            (Duration::from_millis(750)..Duration::from_millis(1_500)).contains(&t),
            "{t:?}"
        );
        s.stop_now();
        s.flush();
        assert_eq!(s.set_rate(1.0, 1.5), 0);
        s.start();
        let from = s.status().position;
        let part = vec![0; 24_000 * s.frame_bytes()];
        s.write(&part, None).unwrap();
        assert_eq!(s.set_rate(1.0, 1.0), 0);
        s.write(&part, None).unwrap();
        s.stop();
        let t = Instant::now();
        while s.status().state != State::Stopped as i32 {
            assert!(t.elapsed() < Duration::from_secs(5), "{:?}", s.status());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(s.status().position - from, 48_000);
    }

    #[test]
    fn no_microphone_is_an_error() {
        let cfg = Config {
            direction: Direction::Input,
            ..silent(0, false).sh.cfg
        };
        let r = Stream::open_on(cfg, |_, _| Err(errno::ENODEV));
        assert_eq!(r.err(), Some(errno::ENODEV));
    }

    #[test]
    fn time_the_pc_slept_does_not_count() {
        let (mut w, mut t) = (Watch::default(), Instant::now());
        assert!(!run(&mut w, &mut t, 1_000, true, |_| 7));
        t += Duration::from_secs(3600);
        assert!(!w.stalled(t, true, 7));
        assert!(!run(&mut w, &mut t, 1_500, true, |_| 7));
        assert!(run(&mut w, &mut t, 1_000, true, |_| 7));
    }
}
