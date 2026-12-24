//! Capture brokered by sysd (ADR 0114, ADR 0134): guest code never opens
//! an input endpoint in its own process. The app process sends its
//! capture requests over private channels sysd gave it ([`set_channels`]);
//! sysd ([`serve`]) checks the package's `RECORD_AUDIO` grant (asking the
//! user when that is due), opens the default microphone itself and sends
//! the captured frames back. Loopback (what other programs play) is never
//! offered.
//!
//! Two message-mode pipes: the control channel carries requests and their
//! replies (one request at a time, each side reads and writes it from one
//! thread), the data channel carries captured frames from sysd to the app
//! only. (I/O on a synchronous pipe handle is serialized: a reader blocked
//! on one channel never holds up a writer of the other.) Every message
//! starts with `kind: u16, reserved: u16, stream: u32` (little endian):
//!
//! | kind | channel | body |
//! | --- | --- | --- |
//! | `OPEN` 1 | control, app to sysd | `rate, channels, encoding, capacity_frames, flags` (u32 each) |
//! | `START` 2, `STOP` 3, `CLOSE` 4 | control, app to sysd | none |
//! | `REPLY` 0x81 | control, sysd to app | `status: i32` (0 or a negative errno), then for `OPEN` the [`Info`] fields (u32 each) |
//! | `DATA` 0x82 | data | captured frames in the stream's format |
//! | `GONE` 0x83 | data | none: the stream ended (its endpoint went away) |

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::errno;
use crate::format::Encoding;
use crate::privacy::Consent;
use crate::ring::Ring;
use crate::stream::{Config, Direction, Info, State, Status, Stream};

const OPEN: u16 = 1;
const START: u16 = 2;
const STOP: u16 = 3;
const CLOSE: u16 = 4;
const REPLY: u16 = 0x81;
const DATA: u16 = 0x82;
const GONE: u16 = 0x83;

/// The largest message (data messages are smaller).
const MAX_MESSAGE: usize = 64 * 1024;
/// The most captured bytes in one data message.
const MAX_DATA: usize = 16 * 1024;

fn header(kind: u16, id: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(64);
    v.extend_from_slice(&kind.to_le_bytes());
    v.extend_from_slice(&0u16.to_le_bytes());
    v.extend_from_slice(&id.to_le_bytes());
    v
}

fn put(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn split(m: &[u8]) -> Option<(u16, u32, &[u8])> {
    if m.len() < 8 {
        return None;
    }
    let kind = u16::from_le_bytes([m[0], m[1]]);
    let id = u32::from_le_bytes([m[4], m[5], m[6], m[7]]);
    Some((kind, id, &m[8..]))
}

fn words(b: &[u8]) -> Vec<u32> {
    b.chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

/// Writes one message (message-mode pipe: one write is one message).
fn send(w: &Mutex<File>, m: &[u8]) -> std::io::Result<()> {
    let mut f = w.lock().unwrap_or_else(|e| e.into_inner());
    let n = f.write(m)?;
    if n != m.len() {
        return Err(std::io::Error::other("short message write"));
    }
    Ok(())
}

// --- the app's side -------------------------------------------------------

struct Inner {
    ring: Ring,
    threshold: usize,
    state: State,
    close: bool,
    disconnected: bool,
    written: u64,
    read: u64,
    position: u64,
    position_ns: i64,
    overruns: u32,
}

struct Shared {
    m: Mutex<Inner>,
    cv: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The app process's end of the channels.
pub struct Client {
    /// The control channel; held for a whole request and its reply.
    control: Mutex<File>,
    streams: Mutex<HashMap<u32, Weak<Shared>>>,
    next: AtomicU32,
    dead: AtomicBool,
}

static CLIENT: Mutex<Option<Arc<Client>>> = Mutex::new(None);

/// Sets the capture channels sysd gave the process (andruna-app, at
/// start). Without them, capture is refused (`-EACCES`).
pub fn set_channels(control: File, data: File) {
    let c = Arc::new(Client {
        control: Mutex::new(control),
        streams: Mutex::new(HashMap::new()),
        next: AtomicU32::new(1),
        dead: AtomicBool::new(false),
    });
    let c2 = c.clone();
    if std::thread::Builder::new()
        .name("andruna-capture".into())
        .spawn(move || c2.read_loop(data))
        .is_ok()
    {
        *CLIENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(c);
    }
}

fn client() -> Option<Arc<Client>> {
    CLIENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

impl Client {
    fn read_loop(self: Arc<Self>, mut r: File) {
        let mut buf = vec![0u8; MAX_MESSAGE];
        loop {
            let n = match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let Some((kind, id, body)) = split(&buf[..n]) else {
                continue;
            };
            match kind {
                DATA | GONE => {
                    let s = self
                        .streams
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&id)
                        .and_then(Weak::upgrade);
                    if let Some(s) = s {
                        let mut i = s.lock();
                        if kind == GONE {
                            i.disconnected = true;
                        } else if i.state == State::Started {
                            let frame = i.ring.frame_bytes();
                            let frames = body.len() / frame;
                            let n = i.ring.push(&body[..frames * frame]);
                            if n < frames {
                                i.overruns += 1;
                            }
                            i.written += n as u64;
                            i.position += frames as u64;
                            i.position_ns = andruna_lx::time::monotonic_ns() as i64;
                        }
                        drop(i);
                        s.cv.notify_all();
                    }
                }
                _ => {}
            }
        }
        self.dead.store(true, Ordering::SeqCst);
        for s in self
            .streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter_map(Weak::upgrade)
        {
            s.lock().disconnected = true;
            s.cv.notify_all();
        }
    }

    /// Sends a request and waits for its reply's body (after the status).
    /// An open may wait for the user (a permission dialog).
    fn request(&self, m: &[u8]) -> Result<Vec<u32>, i32> {
        let mut c = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if self.dead.load(Ordering::SeqCst) {
            return Err(errno::EIO);
        }
        let n = c.write(m).map_err(|_| errno::EIO)?;
        if n != m.len() {
            return Err(errno::EIO);
        }
        let mut b = vec![0u8; 256];
        let n = c.read(&mut b).map_err(|_| errno::EIO)?;
        let (kind, _, body) = split(&b[..n]).ok_or(errno::EIO)?;
        if kind != REPLY {
            return Err(errno::EIO);
        }
        let w = words(body);
        let status = *w.first().ok_or(errno::EIO)? as i32;
        if status < 0 {
            Err(status)
        } else {
            Ok(w[1..].to_vec())
        }
    }
}

/// A capture stream sysd runs for this process.
pub struct RemoteStream {
    client: Arc<Client>,
    id: u32,
    sh: Arc<Shared>,
    info: Info,
    frame: usize,
}

impl RemoteStream {
    /// Opens a capture of the default microphone through sysd (`cfg`'s
    /// direction must be input).
    pub fn open(cfg: &Config) -> Result<RemoteStream, i32> {
        if cfg.direction != Direction::Input {
            return Err(errno::EINVAL);
        }
        if !(1..=8).contains(&cfg.channels)
            || (cfg.rate != 0 && !(4000..=192_000).contains(&cfg.rate))
        {
            return Err(errno::EINVAL);
        }
        let client = client().ok_or(errno::EACCES)?;
        let id = client.next.fetch_add(1, Ordering::Relaxed);
        let mut m = header(OPEN, id);
        put(&mut m, cfg.rate);
        put(&mut m, cfg.channels);
        put(&mut m, cfg.encoding as u32);
        put(&mut m, cfg.capacity_frames);
        put(&mut m, u32::from(cfg.low_latency));
        let w = client.request(&m)?;
        if w.len() < 8 {
            return Err(errno::EIO);
        }
        let info = Info {
            rate: w[0],
            channels: w[1],
            capacity_frames: w[2],
            burst_frames: w[3],
            device_rate: w[4],
            latency_frames: w[5],
            device_id: w[6],
            low_latency: w[7] != 0,
        };
        let frame = cfg.encoding.bytes() * cfg.channels as usize;
        // Room for what arrives while the app is between reads.
        let cap = (info.capacity_frames as usize)
            .max(info.rate as usize / 2)
            .max(1);
        let sh = Arc::new(Shared {
            m: Mutex::new(Inner {
                ring: Ring::new(cap, frame),
                threshold: info.capacity_frames.max(1) as usize,
                state: State::Open,
                close: false,
                disconnected: false,
                written: 0,
                read: 0,
                position: 0,
                position_ns: 0,
                overruns: 0,
            }),
            cv: Condvar::new(),
        });
        client
            .streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Arc::downgrade(&sh));
        Ok(RemoteStream {
            client,
            id,
            sh,
            info,
            frame,
        })
    }

    pub fn info(&self) -> Info {
        self.info
    }

    pub fn frame_bytes(&self) -> usize {
        self.frame
    }

    pub fn start(&self) -> i32 {
        if self.sh.lock().disconnected {
            return errno::ENODEV;
        }
        match self.client.request(&header(START, self.id)) {
            Ok(_) => {
                self.sh.lock().state = State::Started;
                self.sh.cv.notify_all();
                0
            }
            Err(e) => e,
        }
    }

    /// Input stops now (also for pause: capture has no pause).
    pub fn stop(&self) {
        let _ = self.client.request(&header(STOP, self.id));
        let mut i = self.sh.lock();
        i.state = State::Stopped;
        i.ring.clear();
        i.read = i.written;
        drop(i);
        self.sh.cv.notify_all();
    }

    pub fn flush(&self) -> i32 {
        let mut i = self.sh.lock();
        if i.state == State::Started {
            return errno::EBUSY;
        }
        i.ring.clear();
        i.read = i.written;
        0
    }

    pub fn set_threshold(&self, frames: u32) -> u32 {
        let mut i = self.sh.lock();
        let cap = i.ring.capacity();
        i.threshold = (frames as usize).clamp(1, cap);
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
            underruns: i.overruns,
            device_id: self.info.device_id,
            disconnected: i.disconnected,
            buffer_frames: i.threshold as u32,
            queued_frames: i.ring.frames() as u32,
        }
    }

    /// Moves whole frames into `dst`; waits for them while the stream
    /// runs, up to `timeout` (`None`: until `dst` is full).
    pub fn read(&self, dst: &mut [u8], timeout: Option<Duration>) -> Result<usize, i32> {
        let f = self.frame;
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

    /// Waits until `frames` frames can be read, up to `timeout`.
    pub fn wait(&self, frames: u32, timeout: Duration) -> Result<u32, i32> {
        let deadline = Instant::now() + timeout;
        let mut i = self.sh.lock();
        loop {
            if i.close {
                return Err(errno::EINVAL);
            }
            if i.disconnected {
                return Err(errno::ENODEV);
            }
            let n = i.ring.frames() as u32;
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

    /// Ends the stream: sysd closes its capture; waiting readers return.
    pub fn shutdown(&self) {
        let mut i = self.sh.lock();
        if i.close {
            return;
        }
        i.close = true;
        drop(i);
        self.sh.cv.notify_all();
        let _ = self.client.request(&header(CLOSE, self.id));
        self.client
            .streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

impl Drop for RemoteStream {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// --- sysd's side ----------------------------------------------------------

/// A capture sysd runs for the app.
struct Served {
    stream: Arc<Stream>,
    stop: Arc<AtomicBool>,
    pump: Option<std::thread::JoinHandle<()>>,
}

impl Served {
    fn end(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.stream.shutdown();
        if let Some(t) = self.pump.take() {
            let _ = t.join();
        }
    }
}

/// What sysd does around an app's captures besides opening the microphone
/// (ADR 0176).
pub trait Hooks {
    /// Windows' microphone privacy setting, read before each open: a
    /// capture it refuses fails with `-EACCES`, as when the app lacks
    /// `RECORD_AUDIO`.
    fn consent(&self) -> Consent {
        crate::privacy::microphone()
    }

    /// Called with `true` when the process's first capture starts and
    /// with `false` when its last one stops or closes (sysd shows that the
    /// app uses the microphone in between).
    fn in_use(&self, active: bool) {
        let _ = active;
    }

    /// While it is `true` the process gets silence in place of what the
    /// microphone hears, as Android gives an app that is not in use (ADR
    /// 0248). Read once, before the first open.
    fn silenced(&self) -> Arc<AtomicBool> {
        Arc::default()
    }

    /// While it is set, the app's captures deliver silence
    /// (`AudioManager.setMicrophoneMute`, ADR 0273).
    fn muted(&self) -> Arc<AtomicBool> {
        Arc::default()
    }
}

/// The hooks of [`serve`]: Windows' setting, nothing shown.
pub struct DefaultHooks;

impl Hooks for DefaultHooks {}

/// Serves one app process's capture channels until the process closes
/// them (sysd runs it on a thread of its own). `allow` decides each open:
/// the package's `RECORD_AUDIO` check (it may ask the user). Only the
/// default microphone is opened; loopback never.
pub fn serve(control: File, data: File, allow: impl Fn() -> bool) {
    serve_with(control, data, allow, &DefaultHooks)
}

/// The streams of the process that run now; tells `hooks` when the first
/// starts and the last stops.
struct InUse<'a> {
    running: std::collections::HashSet<u32>,
    hooks: &'a dyn Hooks,
}

impl InUse<'_> {
    fn started(&mut self, id: u32) {
        if self.running.insert(id) && self.running.len() == 1 {
            self.hooks.in_use(true);
        }
    }

    fn stopped(&mut self, id: u32) {
        if self.running.remove(&id) && self.running.is_empty() {
            self.hooks.in_use(false);
        }
    }
}

/// [`serve`] with the given hooks.
pub fn serve_with(mut control: File, data: File, allow: impl Fn() -> bool, hooks: &dyn Hooks) {
    let writer = Arc::new(Mutex::new(data));
    let silenced = hooks.silenced();
    let mut streams: HashMap<u32, Served> = HashMap::new();
    let mut use_ = InUse {
        running: Default::default(),
        hooks,
    };
    let mut buf = vec![0u8; MAX_MESSAGE];
    loop {
        let n = match control.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let Some((kind, id, body)) = split(&buf[..n]) else {
            break;
        };
        let mut reply = header(REPLY, id);
        let status: i32 = match kind {
            OPEN => match open_served(id, body, &allow, hooks, &silenced, &writer, &streams) {
                Ok((s, info)) => {
                    streams.insert(id, s);
                    put(&mut reply, 0);
                    for v in [
                        info.rate,
                        info.channels,
                        info.capacity_frames,
                        info.burst_frames,
                        info.device_rate,
                        info.latency_frames,
                        info.device_id,
                        u32::from(info.low_latency),
                    ] {
                        put(&mut reply, v);
                    }
                    if control.write(&reply).is_err() {
                        break;
                    }
                    continue;
                }
                Err(e) => e,
            },
            START => match streams.get(&id) {
                Some(s) => {
                    let r = s.stream.start();
                    if r == 0 {
                        use_.started(id);
                    }
                    r
                }
                None => errno::EINVAL,
            },
            STOP => match streams.get(&id) {
                Some(s) => {
                    s.stream.stop();
                    use_.stopped(id);
                    0
                }
                None => errno::EINVAL,
            },
            CLOSE => match streams.remove(&id) {
                Some(s) => {
                    s.end();
                    use_.stopped(id);
                    0
                }
                None => errno::EINVAL,
            },
            _ => errno::EINVAL,
        };
        put(&mut reply, status as u32);
        if control.write(&reply).is_err() {
            break;
        }
    }
    for (id, s) in streams.drain() {
        s.end();
        use_.stopped(id);
    }
}

/// The `DATA` message with the captured `bytes`, or with as much silence.
fn data_message(id: u32, encoding: Encoding, bytes: &[u8], silenced: bool) -> Vec<u8> {
    let mut m = header(DATA, id);
    let at = m.len();
    m.extend_from_slice(bytes);
    if silenced {
        encoding.silence(&mut m[at..]);
    }
    m
}

fn open_served(
    id: u32,
    body: &[u8],
    allow: &impl Fn() -> bool,
    hooks: &dyn Hooks,
    silenced: &Arc<AtomicBool>,
    writer: &Arc<Mutex<File>>,
    streams: &HashMap<u32, Served>,
) -> Result<(Served, Info), i32> {
    let w = words(body);
    if w.len() < 5 || streams.contains_key(&id) {
        return Err(errno::EINVAL);
    }
    let encoding = Encoding::from_u32(w[2]).ok_or(errno::EINVAL)?;
    if !allow() {
        return Err(errno::EACCES);
    }
    // Windows' own switch: refused as Android refuses a capture, never
    // opened to deliver silence (ADR 0176).
    let consent = hooks.consent();
    if !consent.allowed() {
        crate::log(
            true,
            format_args!(
                "capture refused: Windows' microphone setting ({})",
                consent.name()
            ),
        );
        return Err(errno::EACCES);
    }
    let cfg = Config {
        direction: Direction::Input,
        rate: w[0],
        channels: w[1],
        encoding,
        capacity_frames: w[3],
        low_latency: w[4] & 1 != 0,
        disconnect_on_change: false,
    };
    let stream = Arc::new(Stream::open(cfg)?);
    let info = stream.info();
    let stop = Arc::new(AtomicBool::new(false));
    let (s2, stop2, w2) = (stream.clone(), stop.clone(), writer.clone());
    let silenced = silenced.clone();
    let frame = stream.frame_bytes();
    let muted = hooks.muted();
    let pump = std::thread::Builder::new()
        .name(format!("andruna-capture-{id}"))
        .spawn(move || {
            let per = (MAX_DATA / frame).max(1) * frame;
            let mut buf = vec![0u8; per];
            while !stop2.load(Ordering::SeqCst) {
                let n = match s2.read(&mut buf, Some(Duration::from_millis(20))) {
                    Ok(n) => n,
                    Err(_) => {
                        let _ = send(&w2, &header(GONE, id));
                        break;
                    }
                };
                if n == 0 {
                    // Not started: nothing to send.
                    if s2.status().state != State::Started as i32 {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    continue;
                }
                let silent = silenced.load(Ordering::SeqCst) || muted.load(Ordering::SeqCst);
                let m = data_message(id, encoding, &buf[..n * frame], silent);
                if send(&w2, &m).is_err() {
                    break;
                }
            }
        })
        .map_err(|_| errno::ENOMEM)?;
    Ok((
        Served {
            stream,
            stop,
            pump: Some(pump),
        },
        info,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_that_is_not_in_use_gets_as_much_silence() {
        let heard = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let on = data_message(7, Encoding::Pcm16, &heard, false);
        let off = data_message(7, Encoding::Pcm16, &heard, true);
        assert_eq!(on.len(), off.len());
        let (head, body) = on.split_at(on.len() - heard.len());
        assert_eq!(body, heard);
        assert_eq!(off.split_at(head.len()), (head, &[0u8; 8][..]));
        assert_eq!(
            data_message(7, Encoding::Pcm16, &[], true).len(),
            data_message(7, Encoding::Pcm16, &[], false).len()
        );
    }
}
