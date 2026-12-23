//! Cameras brokered by sysd (ADR 0151): the app process never opens a
//! camera itself. It lists the PC's cameras and asks sysd to capture over
//! two private channels sysd gave it ([`set_channels`]); sysd ([`serve`])
//! checks the package's `CAMERA` grant (asking the user when that is due),
//! opens the device with Media Foundation ([`crate::camera`]) and sends
//! the frames back (NV12, tightly packed).
//!
//! The channels are message-mode pipes, as for audio capture
//! ([`crate::remote`]): requests and replies on the control channel (one
//! request at a time), frames on the data channel. Every message starts
//! with `kind: u16, reserved: u16, stream: u32` (little endian):
//!
//! | kind | channel | body |
//! | --- | --- | --- |
//! | `LIST` 1 | control | none |
//! | `OPEN` 2 | control | `device, width, height, max_fps` (u32 each) |
//! | `START` 3, `STOP` 4, `CLOSE` 5 | control | none |
//! | `PICTURE` 6 | control | none: the stream's next start takes a picture ([`RemoteCamera::picture`]) |
//! | `FOCUS` 7 | control | `op: u32` ([`Op`]), `number: u32` (1 to 255): focuses ([`RemoteCamera::focus`]) |
//! | `REPLY` 0x81 | control | `status: i32`, then for `LIST` the devices ([`encode_list`]), for `OPEN` `width, height, fps` |
//! | `FRAME` 0x82 | data | `sequence, total, offset, width, height` (u32 each), `time_ns: i64`, then bytes `offset..` of the frame |
//! | `GONE` 0x83 | data | none: the device went away |
//!
//! A `FRAME`'s `reserved` is how the last focus request stands
//! ([`crate::camera_focus::state_word`]).
//!
//! A frame larger than one message ([`CHUNK`]) comes in pieces of the same
//! sequence; the app keeps the newest complete frame of each stream.
//!
//! Which camera an app sees under which facing is decided here
//! ([`logical`]): per the compatibility policy, a PC camera is offered both
//! as a back and as a front camera.
//!
//! While the user allows it (ADR 0175), sysd lists one more camera, "Andruna
//! image", and a stream may get an image the user chose in place of the
//! device ([`serve_with`], [`ImageSource`], [`crate::camera_image`]). An
//! `OPEN` then opens no device and asks nothing: it replies with the mode
//! the stream will have, and the first `START` asks the user and opens the
//! device or the image. Apps open cameras only to read their parameters.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::camera::{Device, Mode, Panel};
use crate::camera_focus::{Op, Requests};
use crate::errno;

const LIST: u16 = 1;
const OPEN: u16 = 2;
const START: u16 = 3;
const STOP: u16 = 4;
const CLOSE: u16 = 5;
const PICTURE: u16 = 6;
const FOCUS: u16 = 7;
const REPLY: u16 = 0x81;
const FRAME: u16 = 0x82;
const GONE: u16 = 0x83;

/// The most frame bytes in one data message.
pub const CHUNK: usize = 256 * 1024;
/// Bytes before the frame bytes of a `FRAME` message.
const FRAME_HEADER: usize = 8 + 5 * 4 + 8;
/// The largest message.
const MAX_MESSAGE: usize = CHUNK + FRAME_HEADER;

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

fn word(b: &[u8], i: usize) -> Option<u32> {
    b.get(i * 4..i * 4 + 4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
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

/// The device list as `REPLY` carries it: `count`, then per device
/// `panel` (with [`AUTOFOCUS`] when it focuses by itself), `name_len`, the
/// UTF-8 name, `mode_count`, and per mode `width,
/// height, max_fps, min_fps`.
const AUTOFOCUS: u32 = 0x100;

pub fn encode_list(devices: &[Device]) -> Vec<u8> {
    let mut v = Vec::new();
    put(&mut v, devices.len() as u32);
    for d in devices {
        put(
            &mut v,
            d.panel.code() | if d.autofocus { AUTOFOCUS } else { 0 },
        );
        let name = &d.name.as_bytes()[..d.name.len().min(255)];
        put(&mut v, name.len() as u32);
        v.extend_from_slice(name);
        put(&mut v, d.modes.len().min(64) as u32);
        for m in d.modes.iter().take(64) {
            for x in [m.width, m.height, m.max_fps, m.min_fps] {
                put(&mut v, x);
            }
        }
    }
    v
}

/// The inverse of [`encode_list`] (devices without their interface path).
pub fn decode_list(b: &[u8]) -> Option<Vec<Device>> {
    let mut at = 0usize;
    let mut next = |n: usize| -> Option<&[u8]> {
        let s = b.get(at..at + n)?;
        at += n;
        Some(s)
    };
    let u = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    let count = u(next(4)?) as usize;
    let mut out = Vec::new();
    for _ in 0..count.min(64) {
        let panel = u(next(4)?);
        let autofocus = panel & AUTOFOCUS != 0;
        let panel = Panel::from_code(panel & !AUTOFOCUS);
        let len = u(next(4)?) as usize;
        let name = String::from_utf8_lossy(next(len.min(255))?).into_owned();
        let modes_n = u(next(4)?) as usize;
        let mut modes = Vec::new();
        for _ in 0..modes_n.min(64) {
            let (w, h, mx, mn) = (u(next(4)?), u(next(4)?), u(next(4)?), u(next(4)?));
            modes.push(Mode {
                width: w,
                height: h,
                max_fps: mx,
                min_fps: mn,
            });
        }
        out.push(Device {
            name,
            link: String::new(),
            panel,
            modes,
            autofocus,
        });
    }
    Some(out)
}

/// The direction a camera faces, as apps see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Facing {
    Back = 0,
    Front = 1,
    External = 2,
}

/// A camera as apps see it: a device under a facing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Logical {
    pub device: usize,
    pub facing: Facing,
}

/// The cameras apps see for these devices (policy: a PC camera is offered
/// both as a back and as a front camera). Built-in cameras keep their
/// panel (a camera on another panel counts as front); when no built-in
/// camera faces back, the first built-in one is offered as the back camera
/// too, and likewise for the front. Cameras plugged into the PC are
/// external, except that on a PC without a built-in camera the first one
/// is offered as back and front instead. Back cameras come first, then
/// front, then external, as on Android (id 0 back, id 1 front).
/// The image the user chooses in place of a camera ([`Panel::Image`], ADR
/// 0175) comes last, as a back camera, and is not counted above: alone,
/// it is the only camera.
pub fn logical(panels: &[Panel]) -> Vec<Logical> {
    let builtin: Vec<(usize, Facing)> = panels
        .iter()
        .enumerate()
        .filter(|(_, p)| !matches!(**p, Panel::External | Panel::Image))
        .map(|(i, p)| {
            (
                i,
                if *p == Panel::Back {
                    Facing::Back
                } else {
                    Facing::Front
                },
            )
        })
        .collect();
    let external: Vec<usize> = panels
        .iter()
        .enumerate()
        .filter(|(_, p)| **p == Panel::External)
        .map(|(i, _)| i)
        .collect();
    let mut back: Vec<usize> = builtin
        .iter()
        .filter(|(_, f)| *f == Facing::Back)
        .map(|(i, _)| *i)
        .collect();
    let mut front: Vec<usize> = builtin
        .iter()
        .filter(|(_, f)| *f == Facing::Front)
        .map(|(i, _)| *i)
        .collect();
    let mut ext = external.clone();
    if builtin.is_empty() {
        if let Some(first) = external.first() {
            back.push(*first);
            front.push(*first);
            ext.remove(0);
        }
    } else {
        if back.is_empty() {
            back.push(front[0]);
        }
        if front.is_empty() {
            front.push(back[0]);
        }
    }
    let mut out = Vec::new();
    out.extend(back.into_iter().map(|device| Logical {
        device,
        facing: Facing::Back,
    }));
    out.extend(front.into_iter().map(|device| Logical {
        device,
        facing: Facing::Front,
    }));
    out.extend(ext.into_iter().map(|device| Logical {
        device,
        facing: Facing::External,
    }));
    out.extend(
        panels
            .iter()
            .enumerate()
            .filter(|(_, p)| **p == Panel::Image)
            .map(|(device, _)| Logical {
                device,
                facing: Facing::Back,
            }),
    );
    out
}

// --- the app's side -------------------------------------------------------

/// A frame the app received.
#[derive(Default)]
struct Latest {
    data: Vec<u8>,
    width: u32,
    height: u32,
    time_ns: i64,
    sequence: u64,
    focus: u16,
    /// The sequence and bytes of a frame being assembled into `next`.
    assembling: Option<(u32, usize)>,
    /// The frame being assembled; swapped with `data` when complete, so a
    /// reader never copies a frame half overwritten by the next.
    next: Vec<u8>,
}

struct StreamState {
    latest: Latest,
    started: bool,
    gone: bool,
    closed: bool,
    /// The last start failed because the app does not get the camera (the
    /// user cancelled, another program holds it): reads give `ENODEV`.
    refused: bool,
    /// Stops and closes asked for so far.
    stops: u64,
}

struct Shared {
    m: Mutex<StreamState>,
    cv: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, StreamState> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The app process's end of the camera channels.
pub struct Client {
    control: Mutex<File>,
    streams: Mutex<HashMap<u32, Weak<Shared>>>,
    next: AtomicU32,
    dead: AtomicBool,
    /// The devices sysd listed, and the cameras apps see.
    list: Mutex<Option<(Vec<Device>, Vec<Logical>)>>,
}

static CLIENT: Mutex<Option<Arc<Client>>> = Mutex::new(None);

/// Sets the camera channels sysd gave the process (andruna-app, at start).
/// Without them, the process sees no camera.
pub fn set_channels(control: File, data: File) {
    let c = Arc::new(Client {
        control: Mutex::new(control),
        streams: Mutex::new(HashMap::new()),
        next: AtomicU32::new(1),
        dead: AtomicBool::new(false),
        list: Mutex::new(None),
    });
    let c2 = c.clone();
    if std::thread::Builder::new()
        .name("andruna-camera-data".into())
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
    fn stream(&self, id: u32) -> Option<Arc<Shared>> {
        self.streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .and_then(Weak::upgrade)
    }

    fn read_loop(self: Arc<Self>, mut r: File) {
        let mut buf = vec![0u8; MAX_MESSAGE];
        loop {
            let n = match r.read(&mut buf) {
                Ok(0) => break,
                Err(e) => {
                    crate::log(true, format_args!("camera data channel: {e}"));
                    break;
                }
                Ok(n) => n,
            };
            let Some((kind, id, body)) = split(&buf[..n]) else {
                continue;
            };
            let Some(s) = self.stream(id) else {
                continue;
            };
            match kind {
                GONE => {
                    s.lock().gone = true;
                    s.cv.notify_all();
                }
                FRAME => {
                    let (Some(seq), Some(total), Some(offset), Some(w), Some(h)) = (
                        word(body, 0),
                        word(body, 1),
                        word(body, 2),
                        word(body, 3),
                        word(body, 4),
                    ) else {
                        continue;
                    };
                    let Some(t) = body.get(20..28) else {
                        continue;
                    };
                    let time_ns = i64::from_le_bytes(t.try_into().unwrap_or([0; 8]));
                    let bytes = &body[28..];
                    let focus = u16::from_le_bytes([buf[2], buf[3]]);
                    let (total, offset) = (total as usize, offset as usize);
                    if offset + bytes.len() > total || total > 64 << 20 {
                        continue;
                    }
                    let mut st = s.lock();
                    let l = &mut st.latest;
                    if offset == 0 {
                        l.assembling = Some((seq, 0));
                        if l.next.len() != total {
                            l.next.resize(total, 0);
                        }
                    }
                    match l.assembling {
                        Some((sq, got)) if sq == seq && got == offset => {
                            l.next[offset..offset + bytes.len()].copy_from_slice(bytes);
                            let got = offset + bytes.len();
                            if got == total {
                                std::mem::swap(&mut l.data, &mut l.next);
                                l.assembling = None;
                                l.width = w;
                                l.height = h;
                                l.time_ns = time_ns;
                                l.focus = focus;
                                l.sequence += 1;
                                drop(st);
                                s.cv.notify_all();
                            } else {
                                l.assembling = Some((seq, got));
                            }
                        }
                        // A piece of a frame whose start was missed.
                        _ => l.assembling = None,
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
            s.lock().gone = true;
            s.cv.notify_all();
        }
    }

    /// Sends a request and returns its reply's body after the status.
    fn request(&self, m: &[u8]) -> Result<Vec<u8>, i32> {
        let mut c = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if self.dead.load(Ordering::SeqCst) {
            return Err(errno::EIO);
        }
        let n = c.write(m).map_err(|_| errno::EIO)?;
        if n != m.len() {
            return Err(errno::EIO);
        }
        let mut b = vec![0u8; 64 * 1024];
        let n = c.read(&mut b).map_err(|_| errno::EIO)?;
        let (kind, _, body) = split(&b[..n]).ok_or(errno::EIO)?;
        if kind != REPLY {
            return Err(errno::EIO);
        }
        let status = word(body, 0).ok_or(errno::EIO)? as i32;
        if status < 0 {
            Err(status)
        } else {
            Ok(body[4..].to_vec())
        }
    }

    /// The devices and the cameras apps see (listed once per process, as
    /// on Android). A list sysd could not make (Media Foundation failed)
    /// is not kept: the next call asks again, so a moment's failure at the
    /// first list does not hide the cameras for the process's lifetime.
    fn cameras(&self) -> (Vec<Device>, Vec<Logical>) {
        let mut l = self.list.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = &*l {
            return v.clone();
        }
        let Some(devices) = self
            .request(&header(LIST, 0))
            .ok()
            .and_then(|b| decode_list(&b))
        else {
            return (Vec::new(), Vec::new());
        };
        let panels: Vec<Panel> = devices.iter().map(|d| d.panel).collect();
        let v = (devices, logical(&panels));
        *l = Some(v.clone());
        v
    }
}

/// A camera as the host functions describe it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraInfo {
    pub id: u32,
    pub facing: Facing,
    pub device: u32,
    pub name: String,
    pub modes: Vec<Mode>,
    pub autofocus: bool,
}

/// The cameras this process sees (none without the channels).
pub fn cameras() -> Vec<CameraInfo> {
    let Some(c) = client() else {
        return vec![];
    };
    let (devices, logical) = c.cameras();
    logical
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let d = devices.get(l.device)?;
            Some(CameraInfo {
                id: i as u32,
                facing: l.facing,
                device: l.device as u32,
                name: d.name.clone(),
                modes: d.modes.clone(),
                autofocus: d.autofocus,
            })
        })
        .collect()
}

/// A frame copied out of a [`RemoteCamera`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameInfo {
    pub width: u32,
    pub height: u32,
    pub sequence: u64,
    pub time_ns: i64,
    /// [`crate::camera_focus::state_word`].
    pub focus: u16,
}

/// A camera sysd captures from for this process.
pub struct RemoteCamera {
    client: Arc<Client>,
    id: u32,
    sh: Arc<Shared>,
    pub mode: Mode,
}

impl RemoteCamera {
    /// Opens camera `camera` (an id of [`cameras`]) at `want`'s size (the
    /// best rate up to `want.max_fps`). May wait for the user (the
    /// permission dialog). Errors: `EACCES` without the permission (or
    /// refused by Windows), `ENODEV` for no such camera, `EINVAL` for a
    /// size it does not have, `EBUSY` when it is held by another program.
    pub fn open(camera: u32, want: Mode) -> Result<RemoteCamera, i32> {
        let client = client().ok_or(errno::ENODEV)?;
        let (_, logical) = client.cameras();
        let l = logical.get(camera as usize).ok_or(errno::ENODEV)?;
        let id = client.next.fetch_add(1, Ordering::Relaxed);
        let mut m = header(OPEN, id);
        for x in [l.device as u32, want.width, want.height, want.max_fps] {
            put(&mut m, x);
        }
        let sh = Arc::new(Shared {
            m: Mutex::new(StreamState {
                latest: Latest::default(),
                started: false,
                gone: false,
                closed: false,
                refused: false,
                stops: 0,
            }),
            cv: Condvar::new(),
        });
        client
            .streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Arc::downgrade(&sh));
        let r = client.request(&m);
        let b = match r {
            Ok(b) => b,
            Err(e) => {
                client
                    .streams
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                return Err(e);
            }
        };
        let (Some(w), Some(h), Some(fps)) = (word(&b, 0), word(&b, 1), word(&b, 2)) else {
            return Err(errno::EIO);
        };
        Ok(RemoteCamera {
            client,
            id,
            sh,
            mode: Mode {
                width: w,
                height: h,
                max_fps: fps,
                min_fps: fps,
            },
        })
    }

    /// Starts the frames. While an image may take the camera's place (ADR
    /// 0175) the first start may wait for the user's answer and opens the
    /// device: it can fail with `ECANCELED` (the user cancelled) and with
    /// the errors of opening a device. A stop or close that another thread
    /// asks for meanwhile wins: the start then fails with `ECANCELED`.
    /// Tells sysd that the next start takes a picture (the legacy API's
    /// `takePicture`). With an image in place of the camera (ADR 0175),
    /// every picture after the first one of an answer asks the user for
    /// the image again. 0 or a negative errno.
    pub fn picture(&self) -> i32 {
        if self.sh.lock().gone {
            return errno::ENODEV;
        }
        match self.client.request(&header(PICTURE, self.id)) {
            Ok(_) => 0,
            Err(e) => e,
        }
    }

    /// Asks the camera to focus; the frames that follow carry `number` and
    /// how it stands. 0 or a negative errno.
    pub fn focus(&self, op: u32, number: u8) -> i32 {
        let mut m = header(FOCUS, self.id);
        put(&mut m, op);
        put(&mut m, number.into());
        self.client.request(&m).map_or_else(|e| e, |_| 0)
    }

    pub fn start(&self) -> i32 {
        let stops = {
            let mut st = self.sh.lock();
            if st.gone {
                return errno::ENODEV;
            }
            st.refused = false;
            st.stops
        };
        let r = self.client.request(&header(START, self.id));
        let mut st = self.sh.lock();
        match r {
            Ok(_) if st.stops != stops => errno::ECANCELED,
            Ok(_) => {
                st.started = true;
                0
            }
            Err(e) => {
                st.refused = matches!(
                    e,
                    errno::ECANCELED | errno::EBUSY | errno::EACCES | errno::EPERM | errno::ENODEV
                );
                e
            }
        }
    }

    pub fn stop(&self) -> i32 {
        self.sh.lock().stops += 1;
        let r = self.client.request(&header(STOP, self.id));
        self.sh.lock().started = false;
        self.sh.cv.notify_all();
        r.map_or_else(|e| e, |_| 0)
    }

    /// Copies the next frame newer than sequence `after` into `dst` (NV12),
    /// waiting up to `timeout`. Errors: `ETIMEDOUT`, `ENODEV` (the device
    /// went away, or the start did not get it), `EINVAL` (stopped or
    /// closed), `ENOSPC` (`dst` too small).
    pub fn frame(&self, after: u64, dst: &mut [u8], timeout: Duration) -> Result<FrameInfo, i32> {
        let deadline = Instant::now() + timeout;
        let mut st = self.sh.lock();
        loop {
            if st.latest.sequence > after && !st.latest.data.is_empty() {
                let l = &st.latest;
                if dst.len() < l.data.len() {
                    return Err(errno::ENOSPC);
                }
                dst[..l.data.len()].copy_from_slice(&l.data);
                return Ok(FrameInfo {
                    width: l.width,
                    height: l.height,
                    sequence: l.sequence,
                    time_ns: l.time_ns,
                    focus: l.focus,
                });
            }
            if st.gone || st.refused {
                return Err(errno::ENODEV);
            }
            if st.closed || !st.started {
                return Err(errno::EINVAL);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(errno::ETIMEDOUT);
            }
            st = self
                .sh
                .cv
                .wait_timeout(st, (deadline - now).min(Duration::from_millis(100)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Closes the camera (sysd closes the device).
    pub fn close(&self) {
        let mut st = self.sh.lock();
        if st.closed {
            return;
        }
        st.closed = true;
        st.stops += 1;
        drop(st);
        self.sh.cv.notify_all();
        let _ = self.client.request(&header(CLOSE, self.id));
        self.client
            .streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

impl Drop for RemoteCamera {
    fn drop(&mut self) {
        self.close();
    }
}

// --- sysd's side ----------------------------------------------------------

/// A stream sysd serves to the app; frames go out while `started`.
struct Served {
    /// Stops the capture when dropped. `None`: the stream waits for its
    /// first start, which asks the user and opens the device (ADR 0175).
    capture: Slot,
    /// The stream ended because the app was not in use any more.
    ended: Arc<AtomicBool>,
    /// The device index.
    device: usize,
    started: Arc<AtomicBool>,
    /// Frames sent to the app.
    sent: Arc<AtomicU32>,
    /// The mode the app was told.
    mode: Mode,
    /// The mode the app asked for.
    want: Mode,
    /// Whether the frames are an image's ([`Choice::Image`]).
    image: bool,
    /// What the app asks of the lens, for the capture's thread.
    focus: Arc<Requests>,
}

/// The running capture of a stream; who takes it closes the device.
type Slot = Arc<Mutex<Option<Box<dyn Send>>>>;

fn take(slot: &Slot) -> Option<Box<dyn Send>> {
    slot.lock().unwrap_or_else(|e| e.into_inner()).take()
}

impl Served {
    fn captures(&self) -> bool {
        self.capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    fn run(&self, capture: Box<dyn Send>) {
        *self.capture.lock().unwrap_or_else(|e| e.into_inner()) = Some(capture);
        // It ended before it was here.
        if self.ended.load(Ordering::SeqCst)
            && let Some(c) = take(&self.capture)
        {
            drop_apart(c);
        }
    }
}

/// Opens device captures for [`serve`]; the production one is
/// [`crate::camera::Capture::open`] (tests give a synthetic device).
pub trait Opener: Send + Sync {
    fn devices(&self) -> Vec<Device>;
    /// [`Opener::devices`], or the error when they could not be listed
    /// (the list then is not an answer: an app asks again).
    fn try_devices(&self) -> Result<Vec<Device>, i32> {
        Ok(self.devices())
    }
    /// Opens `device`; `sink` gets each frame, `ended` is called when the
    /// device went away. Returns what stops the capture when dropped, and
    /// the mode it runs at.
    fn open(
        &self,
        device: &Device,
        want: Mode,
        sink: crate::camera::Sink,
        ended: Box<dyn FnOnce() + Send>,
    ) -> Result<(Box<dyn Send>, Mode), i32>;
    /// [`Opener::open`], for a device that focuses: the capture carries out
    /// `focus`, and its frames say how a request stands.
    fn open_focusing(
        &self,
        device: &Device,
        want: Mode,
        sink: crate::camera::Sink,
        ended: Box<dyn FnOnce() + Send>,
        focus: Arc<Requests>,
    ) -> Result<(Box<dyn Send>, Mode), i32> {
        let _ = focus;
        self.open(device, want, sink, ended)
    }
}

/// The PC's cameras through Media Foundation.
pub struct MediaFoundation;

impl Opener for MediaFoundation {
    fn devices(&self) -> Vec<Device> {
        crate::camera::devices()
    }
    fn try_devices(&self) -> Result<Vec<Device>, i32> {
        crate::camera::try_devices()
    }
    fn open(
        &self,
        device: &Device,
        want: Mode,
        sink: crate::camera::Sink,
        ended: Box<dyn FnOnce() + Send>,
    ) -> Result<(Box<dyn Send>, Mode), i32> {
        self.open_focusing(device, want, sink, ended, Arc::default())
    }
    fn open_focusing(
        &self,
        device: &Device,
        want: Mode,
        sink: crate::camera::Sink,
        ended: Box<dyn FnOnce() + Send>,
        focus: Arc<Requests>,
    ) -> Result<(Box<dyn Send>, Mode), i32> {
        let c = crate::camera::Capture::open(&device.link, want, sink, ended, focus)?;
        let mode = c.mode;
        Ok((Box::new(c), mode))
    }
}

/// Sends one frame as `FRAME` messages.
fn send_frame(w: &Mutex<File>, id: u32, seq: u32, f: &crate::camera::Frame<'_>) -> bool {
    let total = f.data.len();
    let mut offset = 0;
    while offset < total || (total == 0 && offset == 0) {
        let n = (total - offset).min(CHUNK);
        let mut m = header(FRAME, id);
        m[2..4].copy_from_slice(&f.focus.to_le_bytes());
        for x in [seq, total as u32, offset as u32, f.width, f.height] {
            put(&mut m, x);
        }
        m.extend_from_slice(&f.time_ns.to_le_bytes());
        m.extend_from_slice(&f.data[offset..offset + n]);
        if let Err(e) = send(w, &m) {
            crate::log(true, format_args!("camera frame not sent: {e}"));
            return false;
        }
        offset += n;
        if total == 0 {
            break;
        }
    }
    true
}

/// What a stream of a camera gets (ADR 0175).
#[derive(Clone)]
pub enum Choice {
    /// The device itself.
    Camera,
    /// An image the user chose, in place of the device.
    Image(Arc<crate::camera_image::Image>),
    /// The user cancelled: the start fails with `ECANCELED`.
    Cancel,
}

/// Whether an image the user chooses may take a camera's place (ADR
/// 0175), and asking the user for it. sysd's is the user's setting and
/// the manager's dialogs; [`NoImages`] never offers one.
pub trait ImageSource: Send + Sync {
    /// Whether the user allows it (the setting, read at each list and each
    /// open): the camera "Andruna image" is listed, and a stream's question
    /// waits for its first start.
    fn offers_image(&self) -> bool;
    /// An app starts the PC camera `camera` (its `CAMERA` check was at the
    /// open): asks whether it gets the camera or an image.
    /// [`Choice::Camera`] without asking while the setting is off.
    /// `frame` is the size of the frames it gets.
    fn ask(&self, camera: &str, frame: (u32, u32)) -> Choice;
    /// An app starts the camera "Andruna image": the image the user picks
    /// ([`Choice::Image`]) for frames of the size `frame`, else
    /// [`Choice::Cancel`].
    fn pick(&self, frame: (u32, u32)) -> Choice;
}

/// No image in place of a camera.
pub struct NoImages;

impl ImageSource for NoImages {
    fn offers_image(&self) -> bool {
        false
    }
    fn ask(&self, _camera: &str, _frame: (u32, u32)) -> Choice {
        Choice::Camera
    }
    fn pick(&self, _frame: (u32, u32)) -> Choice {
        Choice::Cancel
    }
}

/// What an app process does with a camera, for sysd's log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// Opened at this mode; `waits`: no device is open and nothing was
    /// asked until the first start (ADR 0175).
    Opened { mode: Mode, waits: bool },
    /// Frames start; `image`: an image's, in place of the device's.
    Started { image: bool },
    /// The start failed with this errno.
    NotStarted(i32),
    /// Closed after this many frames.
    Closed { frames: u32 },
}

/// What sysd does around an app's cameras.
pub trait Hooks: Send + Sync {
    /// The app process used the camera `camera` (its name).
    fn used(&self, camera: &str, what: Use) {
        let _ = (camera, what);
    }

    /// While it is `true` the process may not use a camera, as Android
    /// refuses one to an app that is not in use (ADR 0248): a stream does
    /// not start, and one that runs ends as if the camera went away. Read
    /// once, before the first open.
    fn blocked(&self) -> Arc<AtomicBool> {
        Arc::default()
    }

    /// Whether the process may use a camera now; an open that may not fails
    /// with `EPERM`, and nobody is asked. May wait a little for an app that
    /// is only just coming up.
    fn ready(&self) -> bool {
        !self.blocked().load(Ordering::SeqCst)
    }
}

/// The hooks of [`serve`]: none.
pub struct NoHooks;

impl Hooks for NoHooks {}

/// How long an answer is kept after the app closed the camera: an app
/// that changes the preview or picture size closes the camera and opens it
/// again at once, and the answer holds for that (ADR 0175). A Cancel is
/// kept as long, for every camera ([`Answers::cancelled`]).
pub const ANSWER_KEPT: Duration = Duration::from_secs(5);

/// The answer given for one device of one app process.
struct Answer {
    choice: Choice,
    /// Streams of the device running with it.
    open: u32,
    /// When the last of them was closed.
    closed: Option<Instant>,
    /// Pictures taken with it ([`Answers::picture`]).
    pictures: u32,
}

/// A Cancel that still holds.
struct Cancelled {
    /// When the user cancelled, or a start or open was last refused for it.
    at: Instant,
    /// The devices whose start it refused.
    devices: HashSet<usize>,
}

/// The answers of one app process, by device index.
#[derive(Default)]
pub struct Answers {
    devices: HashMap<usize, Answer>,
    cancel: Option<Cancelled>,
}

impl Answers {
    /// The answer that still holds for `device` at `now`: while a stream
    /// of it is open, or within [`ANSWER_KEPT`] after the last one closed.
    pub fn held(&self, device: usize, now: Instant) -> Option<Choice> {
        let a = self.devices.get(&device)?;
        let recent = |t: Instant| now.duration_since(t) < ANSWER_KEPT;
        let holds = a.open > 0 || a.closed.is_some_and(recent);
        holds.then(|| a.choice.clone())
    }

    /// A stream of `device` runs with `choice`.
    pub fn opened(&mut self, device: usize, choice: Choice) {
        let a = self.devices.entry(device).or_insert(Answer {
            choice: choice.clone(),
            open: 0,
            closed: None,
            pictures: 0,
        });
        a.choice = choice;
        a.open += 1;
        a.closed = None;
    }

    /// The user answered for `device` anew: no picture was taken with it.
    pub fn asked(&mut self, device: usize) {
        if let Some(a) = self.devices.get_mut(&device) {
            a.pictures = 0;
        }
    }

    /// A picture of `device` is about to be taken at `now`. With an image
    /// the user chose in place of it, the first picture of that answer is
    /// that image, as its preview showed; each further one asks the user
    /// (`ask`) for the image again, since a picture of the same image is
    /// not a new picture: a document app photographs a card's front and
    /// back with the camera kept open. A Cancel keeps the image. Returns
    /// whether the answer changed. A camera's pictures need no question.
    pub fn picture(&mut self, device: usize, now: Instant, ask: impl FnOnce() -> Choice) -> bool {
        if self.held(device, now).is_none() {
            return false;
        }
        let Some(a) = self.devices.get_mut(&device) else {
            return false;
        };
        if !matches!(a.choice, Choice::Image(_)) {
            return false;
        }
        a.pictures += 1;
        if a.pictures == 1 {
            return false;
        }
        match ask() {
            Choice::Cancel => false,
            c => {
                a.choice = c;
                a.pictures = 1;
                true
            }
        }
    }

    /// A stream of `device` closed at `now`.
    pub fn closed(&mut self, device: usize, now: Instant) {
        if let Some(a) = self.devices.get_mut(&device) {
            a.open = a.open.saturating_sub(1);
            if a.open == 0 {
                a.closed = Some(now);
            }
        }
    }

    /// The user cancelled the question for `device` at `now`. It holds for
    /// every camera of the process for [`ANSWER_KEPT`], so an app that
    /// falls back to its next camera does not ask again at once.
    pub fn cancelled(&mut self, device: usize, now: Instant) {
        self.cancel = Some(Cancelled {
            at: now,
            devices: HashSet::from([device]),
        });
    }

    fn cancel_at(&mut self, now: Instant) -> Option<&mut Cancelled> {
        self.cancel
            .as_mut()
            .filter(|c| now.saturating_duration_since(c.at) < ANSWER_KEPT)
    }

    /// Whether a start of `device` at `now` is refused without asking, for
    /// a Cancel that still holds. Each refusal renews it: a library that
    /// opens the camera again every second or so after an error does not
    /// ask again until it has been quiet for [`ANSWER_KEPT`].
    pub fn refuses_start(&mut self, device: usize, now: Instant) -> bool {
        if self.held(device, now).is_some() {
            return false;
        }
        let Some(c) = self.cancel_at(now) else {
            return false;
        };
        c.at = now;
        c.devices.insert(device);
        true
    }

    /// Whether an open of `device` at `now` is refused: its start was
    /// refused for a Cancel that still holds. To the app the camera is not
    /// available; an open that succeeds tells a library that opens it
    /// again after an error that the camera is back, and it would start
    /// its retries anew each time.
    pub fn refuses_open(&mut self, device: usize, now: Instant) -> bool {
        if self.held(device, now).is_some() {
            return false;
        }
        match self.cancel_at(now) {
            Some(c) if c.devices.contains(&device) => {
                c.at = now;
                true
            }
            _ => false,
        }
    }
}

/// The devices an app sees: the opener's, then the camera "Andruna
/// image" when offered. An error when the opener could not list them.
fn listed(opener: &dyn Opener, images: &dyn ImageSource) -> Result<Vec<Device>, i32> {
    let mut d = opener.try_devices()?;
    if images.offers_image() {
        d.push(crate::camera_image::device());
    }
    Ok(d)
}

/// The devices of this channel: listed at its first need and kept once
/// listed; a failed list is tried again at the next need.
fn listed_once<'a>(
    devices: &'a mut Option<Vec<Device>>,
    opener: &dyn Opener,
    images: &dyn ImageSource,
) -> Result<&'a [Device], i32> {
    if devices.is_none() {
        *devices = Some(listed(opener, images)?);
    }
    Ok(devices.as_deref().unwrap_or_default())
}

/// Serves one app process's camera channels until the process closes them
/// (sysd runs it on a thread of its own). `allow` decides each open: the
/// package's `CAMERA` check (it may ask the user).
pub fn serve(control: File, data: File, allow: impl Fn() -> bool, opener: &dyn Opener) {
    serve_with(control, data, allow, opener, &NoImages, &NoHooks);
}

/// [`serve`], with an image in place of a camera when the user allows it
/// (ADR 0175): `images` lists the camera "Andruna image" and asks which
/// source a stream gets, at its first start. The answer holds until the
/// app closes the camera ([`Answers`]). `hooks` is told what the app does.
pub fn serve_with(
    mut control: File,
    data: File,
    allow: impl Fn() -> bool,
    opener: &dyn Opener,
    images: &dyn ImageSource,
    hooks: &dyn Hooks,
) {
    let writer = Arc::new(Mutex::new(data));
    let blocked = hooks.blocked();
    let mut streams: HashMap<u32, Served> = HashMap::new();
    let mut devices: Option<Vec<Device>> = None;
    let mut answers = Answers::default();
    let mut buf = vec![0u8; 4096];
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
            LIST => match listed(opener, images) {
                Ok(d) => {
                    put(&mut reply, 0);
                    reply.extend_from_slice(&encode_list(&d));
                    devices = Some(d);
                    if control.write(&reply).is_err() {
                        break;
                    }
                    continue;
                }
                Err(e) => {
                    crate::log(true, format_args!("cameras not listed: {e}"));
                    e
                }
            },
            OPEN => {
                let d = match listed_once(&mut devices, opener, images) {
                    Ok(d) => d,
                    Err(e) => {
                        put(&mut reply, e as u32);
                        if control.write(&reply).is_err() {
                            break;
                        }
                        continue;
                    }
                };
                let t0 = Instant::now();
                let ctx = OpenContext {
                    allow: &allow,
                    opener,
                    images,
                    devices: d,
                    writer: &writer,
                    blocked: &blocked,
                    hooks,
                };
                let r = open_served(id, body, &ctx, &streams, &mut answers);
                match &r {
                    Ok(s) => {
                        crate::log(
                            true,
                            format_args!(
                                "camera {id} opened at {}x{} {} fps in {} ms",
                                s.mode.width,
                                s.mode.height,
                                s.mode.max_fps,
                                t0.elapsed().as_millis()
                            ),
                        );
                        hooks.used(
                            name_of(d, s.device),
                            Use::Opened {
                                mode: s.mode,
                                waits: !s.captures(),
                            },
                        );
                    }
                    Err(e) => crate::log(true, format_args!("camera {id} not opened: {e}")),
                }
                match r {
                    Ok(s) => {
                        let mode = s.mode;
                        streams.insert(id, s);
                        put(&mut reply, 0);
                        for x in [mode.width, mode.height, mode.max_fps] {
                            put(&mut reply, x);
                        }
                        if control.write(&reply).is_err() {
                            break;
                        }
                        continue;
                    }
                    Err(e) => e,
                }
            }
            START => match streams.get_mut(&id) {
                Some(s) => {
                    let d = match listed_once(&mut devices, opener, images) {
                        Ok(d) => d,
                        Err(e) => {
                            put(&mut reply, e as u32);
                            if control.write(&reply).is_err() {
                                break;
                            }
                            continue;
                        }
                    };
                    let ctx = OpenContext {
                        allow: &allow,
                        opener,
                        images,
                        devices: d,
                        writer: &writer,
                        blocked: &blocked,
                        hooks,
                    };
                    let r = if s.ended.load(Ordering::SeqCst) {
                        Err(errno::ENODEV)
                    } else if blocked.load(Ordering::SeqCst) {
                        Err(errno::EPERM)
                    } else if s.captures() {
                        Ok(())
                    } else {
                        first_start(id, s, &ctx, &mut answers)
                    };
                    let name = name_of(d, s.device);
                    match r {
                        Ok(()) => {
                            s.started.store(true, Ordering::SeqCst);
                            hooks.used(name, Use::Started { image: s.image });
                            0
                        }
                        Err(e) => {
                            crate::log(true, format_args!("camera {id} not started: {e}"));
                            hooks.used(name, Use::NotStarted(e));
                            e
                        }
                    }
                }
                None => errno::EINVAL,
            },
            PICTURE => match streams.get_mut(&id) {
                Some(s) => {
                    let d = match listed_once(&mut devices, opener, images) {
                        Ok(d) => d,
                        Err(e) => {
                            put(&mut reply, e as u32);
                            if control.write(&reply).is_err() {
                                break;
                            }
                            continue;
                        }
                    };
                    let Some(device) = d.get(s.device) else {
                        put(&mut reply, errno::ENODEV as u32);
                        if control.write(&reply).is_err() {
                            break;
                        }
                        continue;
                    };
                    let frame = (s.mode.width, s.mode.height);
                    let changed = answers.picture(s.device, Instant::now(), || {
                        if device.panel == Panel::Image {
                            images.pick(frame)
                        } else {
                            images.ask(&device.name, frame)
                        }
                    });
                    // The next start opens what the new answer names.
                    if changed && let Some(c) = take(&s.capture) {
                        s.started.store(false, Ordering::SeqCst);
                        drop_apart(c);
                    }
                    0
                }
                None => errno::EINVAL,
            },
            FOCUS => match (streams.get(&id), word(body, 0).and_then(Op::from_code)) {
                (Some(s), Some(op)) => {
                    // An image has no lens, nor has every camera.
                    let lens = devices
                        .as_ref()
                        .and_then(|d| d.get(s.device))
                        .is_some_and(|d| d.autofocus);
                    if lens && !s.image {
                        s.focus.ask(op, word(body, 1).unwrap_or(0) as u8);
                        0
                    } else {
                        errno::EOPNOTSUPP
                    }
                }
                _ => errno::EINVAL,
            },
            STOP => match streams.get(&id) {
                Some(s) => {
                    s.started.store(false, Ordering::SeqCst);
                    0
                }
                None => errno::EINVAL,
            },
            CLOSE => match streams.remove(&id) {
                Some(s) => {
                    // A stream that never ran has no answer to end.
                    if s.captures() {
                        answers.closed(s.device, Instant::now());
                    }
                    let frames = s.sent.load(Ordering::SeqCst);
                    if let Some(d) = &devices {
                        hooks.used(name_of(d, s.device), Use::Closed { frames });
                    }
                    crate::log(
                        true,
                        format_args!(
                            "camera {id} ({}x{}) closed after {} frames",
                            s.mode.width, s.mode.height, frames
                        ),
                    );
                    // Closing a device can take seconds (Media Foundation
                    // shuts the source down); the app and its next open do
                    // not wait for it.
                    if let Some(c) = take(&s.capture) {
                        drop_apart(c);
                    }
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
    streams.clear();
}

/// The name of device `index`.
fn name_of(devices: &[Device], index: usize) -> &str {
    devices.get(index).map_or("", |d| &d.name)
}

/// Drops a capture (closing its device) on a thread of its own.
fn drop_apart(capture: Box<dyn Send>) {
    let _ = std::thread::Builder::new()
        .name("camera-close".into())
        .spawn(move || drop(capture));
}

/// What [`open_served`] opens with.
struct OpenContext<'a, A: Fn() -> bool> {
    allow: &'a A,
    opener: &'a dyn Opener,
    images: &'a dyn ImageSource,
    devices: &'a [Device],
    writer: &'a Arc<Mutex<File>>,
    blocked: &'a Arc<AtomicBool>,
    hooks: &'a dyn Hooks,
}

impl<A: Fn() -> bool> OpenContext<'_, A> {
    /// The source of a stream of `device`: the answer that holds, else the
    /// user is asked.
    fn choose(
        &self,
        index: usize,
        device: &Device,
        frame: (u32, u32),
        answers: &Answers,
    ) -> Choice {
        match answers.held(index, Instant::now()) {
            Some(c) => c,
            None if device.panel == Panel::Image => self.images.pick(frame),
            None => self.images.ask(&device.name, frame),
        }
    }
}

/// The mode a stream of `device` gets for `want`, whose size the device
/// has: the best rate up to the one asked for, else the lowest.
fn promised(device: &Device, want: Mode) -> Mode {
    let (mut top, mut low) = (0, u32::MAX);
    for m in &device.modes {
        if m.width == want.width && m.height == want.height {
            top = top.max(m.max_fps);
            low = low.min(m.min_fps);
        }
    }
    let low = low.min(top);
    let fps = if want.max_fps == 0 && device.panel == Panel::Image {
        top
    } else {
        want.max_fps.clamp(low, top)
    };
    Mode {
        max_fps: fps,
        min_fps: fps,
        ..want
    }
}

/// An `OPEN`: checks the camera, the size and the permission. While the
/// user allows an image in place of a camera nothing else happens until
/// the first start ([`first_start`]); else the device is opened.
fn open_served<A: Fn() -> bool>(
    id: u32,
    body: &[u8],
    ctx: &OpenContext<'_, A>,
    streams: &HashMap<u32, Served>,
    answers: &mut Answers,
) -> Result<Served, i32> {
    let (Some(dev), Some(w), Some(h), Some(fps)) =
        (word(body, 0), word(body, 1), word(body, 2), word(body, 3))
    else {
        return Err(errno::EINVAL);
    };
    if streams.contains_key(&id) {
        return Err(errno::EINVAL);
    }
    let index = dev as usize;
    let device = ctx.devices.get(index).ok_or(errno::ENODEV)?;
    if !device.modes.iter().any(|m| m.width == w && m.height == h) {
        return Err(errno::EINVAL);
    }
    let waits = ctx.images.offers_image();
    if waits && answers.refuses_open(index, Instant::now()) {
        return Err(errno::ECANCELED);
    }
    if !ctx.hooks.ready() {
        return Err(errno::EPERM);
    }
    if !(ctx.allow)() {
        return Err(errno::EACCES);
    }
    let want = Mode {
        width: w,
        height: h,
        max_fps: fps,
        min_fps: fps,
    };
    let mut s = Served {
        capture: Slot::default(),
        ended: Arc::default(),
        device: index,
        started: Arc::new(AtomicBool::new(false)),
        sent: Arc::new(AtomicU32::new(0)),
        mode: promised(device, want),
        want,
        image: false,
        focus: Arc::default(),
    };
    if waits {
        return Ok(s);
    }
    let choice = ctx.choose(index, device, (w, h), answers);
    let (capture, mode) = connect(id, &s, device, &choice, ctx)?;
    s.run(capture);
    s.mode = mode;
    s.image = matches!(choice, Choice::Image(_));
    answers.opened(index, choice);
    Ok(s)
}

/// The first start of a stream whose open opened nothing: asks the user
/// for its source (unless an answer holds) and opens it.
fn first_start<A: Fn() -> bool>(
    id: u32,
    s: &mut Served,
    ctx: &OpenContext<'_, A>,
    answers: &mut Answers,
) -> Result<(), i32> {
    let device = ctx.devices.get(s.device).ok_or(errno::ENODEV)?;
    if answers.refuses_start(s.device, Instant::now()) {
        return Err(errno::ECANCELED);
    }
    let fresh = answers.held(s.device, Instant::now()).is_none();
    let choice = ctx.choose(s.device, device, (s.mode.width, s.mode.height), answers);
    if matches!(choice, Choice::Cancel) {
        answers.cancelled(s.device, Instant::now());
        return Err(errno::ECANCELED);
    }
    // The answer holds whether or not the device opens: an app that tries
    // again at once does not ask again.
    answers.opened(s.device, choice.clone());
    if fresh {
        answers.asked(s.device);
    }
    let opened = connect(id, s, device, &choice, ctx).and_then(|(capture, mode)| {
        if (mode.width, mode.height) == (s.mode.width, s.mode.height) {
            return Ok(capture);
        }
        // The app sized its buffers for the mode it was told.
        crate::log(
            true,
            format_args!(
                "camera {id} gives {}x{}, not {}x{}",
                mode.width, mode.height, s.mode.width, s.mode.height
            ),
        );
        drop_apart(capture);
        Err(errno::EIO)
    });
    match opened {
        Ok(capture) => {
            s.run(capture);
            s.image = matches!(choice, Choice::Image(_));
            Ok(())
        }
        Err(e) => {
            answers.closed(s.device, Instant::now());
            Err(e)
        }
    }
}

/// Opens the source `choice` names for the stream `s`; its frames go out
/// while `s` is started.
fn connect<A: Fn() -> bool>(
    id: u32,
    s: &Served,
    device: &Device,
    choice: &Choice,
    ctx: &OpenContext<'_, A>,
) -> Result<(Box<dyn Send>, Mode), i32> {
    let (s2, w2, w3, n2) = (
        s.started.clone(),
        ctx.writer.clone(),
        ctx.writer.clone(),
        s.sent.clone(),
    );
    let (blocked, ended) = (ctx.blocked.clone(), s.ended.clone());
    let capture = Arc::downgrade(&s.capture);
    let w4 = ctx.writer.clone();
    let mut seq = 0u32;
    let sink: crate::camera::Sink = Box::new(move |f| {
        if ended.load(Ordering::SeqCst) {
            return;
        }
        if blocked.load(Ordering::SeqCst) {
            crate::log(
                true,
                format_args!("camera {id} ended: the app is not in use"),
            );
            ended.store(true, Ordering::SeqCst);
            s2.store(false, Ordering::SeqCst);
            let _ = send(&w4, &header(GONE, id));
            // Not here: the capture waits for this call when it ends.
            if let Some(c) = capture.upgrade().and_then(|c| take(&c)) {
                drop_apart(c);
            }
            return;
        }
        if s2.load(Ordering::SeqCst) {
            seq = seq.wrapping_add(1);
            if send_frame(&w2, id, seq, f) {
                n2.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    match choice {
        Choice::Cancel => Err(errno::ECANCELED),
        Choice::Camera if device.panel == Panel::Image => Err(errno::ENODEV),
        Choice::Camera => ctx.opener.open_focusing(
            device,
            s.want,
            sink,
            Box::new(move || {
                let _ = send(&w3, &header(GONE, id));
            }),
            s.focus.clone(),
        ),
        Choice::Image(img) => {
            // At most the rate the camera has at this size.
            let top = device
                .modes
                .iter()
                .filter(|m| m.width == s.want.width && m.height == s.want.height)
                .map(|m| m.max_fps)
                .max()
                .unwrap_or(crate::camera_image::FPS);
            let want = Mode {
                max_fps: if s.want.max_fps == 0 {
                    top
                } else {
                    s.want.max_fps.min(top)
                },
                ..s.want
            };
            let (i, mode) = crate::camera_image::stream(img, want, sink)?;
            Ok((Box::new(i), mode))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pc_camera_is_offered_as_back_and_front() {
        use Facing::*;
        let l = |p: &[Panel]| -> Vec<(usize, Facing)> {
            logical(p).iter().map(|l| (l.device, l.facing)).collect()
        };
        // A laptop's user-facing camera: back (id 0) and front (id 1).
        assert_eq!(l(&[Panel::Front]), vec![(0, Back), (0, Front)]);
        // A tablet with both: each keeps its panel.
        assert_eq!(l(&[Panel::Front, Panel::Back]), vec![(1, Back), (0, Front)]);
        // A desktop with a USB camera: offered as back and front.
        assert_eq!(l(&[Panel::External]), vec![(0, Back), (0, Front)]);
        // A laptop with a USB camera too: the USB one is external.
        assert_eq!(
            l(&[Panel::External, Panel::Front]),
            vec![(1, Back), (1, Front), (0, External)]
        );
        assert!(l(&[]).is_empty());
    }

    #[test]
    fn the_image_camera_comes_last_as_a_back_camera() {
        use Facing::*;
        let l = |p: &[Panel]| -> Vec<(usize, Facing)> {
            logical(p).iter().map(|l| (l.device, l.facing)).collect()
        };
        // No PC camera: the image camera alone, id 0.
        assert_eq!(l(&[Panel::Image]), vec![(0, Back)]);
        // After the PC's cameras, which keep their ids.
        assert_eq!(
            l(&[Panel::Front, Panel::Image]),
            vec![(0, Back), (0, Front), (1, Back)]
        );
        assert_eq!(
            l(&[Panel::External, Panel::Front, Panel::Image]),
            vec![(1, Back), (1, Front), (0, External), (2, Back)]
        );
    }

    #[test]
    fn a_picture_after_the_first_asks_for_the_image_again() {
        let t0 = Instant::now();
        let img = |w| {
            Choice::Image(Arc::new(crate::camera_image::Image {
                width: w,
                height: 1,
                bgra: vec![0; 4 * w as usize],
            }))
        };
        let width = |a: &Answers| match a.held(0, t0) {
            Some(Choice::Image(i)) => i.width,
            _ => 0,
        };
        let mut a = Answers::default();
        // No answer yet: nothing to ask (the start asks).
        assert!(!a.picture(0, t0, || unreachable!()));
        a.opened(0, img(1));
        a.asked(0);
        // The first picture is the image the preview showed.
        assert!(!a.picture(0, t0, || unreachable!()));
        // The next asks; Cancel keeps the image.
        let mut asked = 0;
        assert!(!a.picture(0, t0, || {
            asked += 1;
            Choice::Cancel
        }));
        assert_eq!((asked, width(&a)), (1, 1));
        // Another image: the answer changes, and is that picture's.
        assert!(a.picture(0, t0, || img(2)));
        assert_eq!(width(&a), 2);
        assert!(a.picture(0, t0, || img(3)));
        assert_eq!(width(&a), 3);
        // A camera's pictures are its own: never asked.
        let mut c = Answers::default();
        c.opened(0, Choice::Camera);
        assert!(!c.picture(0, t0, || unreachable!()));
        assert!(!c.picture(0, t0, || unreachable!()));
        // Closed for good: the answer no longer holds; the start asks.
        a.closed(0, t0);
        assert!(!a.picture(0, t0 + ANSWER_KEPT, || unreachable!()));
    }

    #[test]
    fn an_answer_holds_until_the_camera_is_closed() {
        let t0 = Instant::now();
        let mut a = Answers::default();
        assert!(a.held(0, t0).is_none());
        a.opened(0, Choice::Camera);
        assert!(matches!(a.held(0, t0), Some(Choice::Camera)));
        // Another device is asked on its own.
        assert!(a.held(1, t0).is_none());
        // Two streams (preview and picture): held while either is open.
        a.opened(0, Choice::Camera);
        a.closed(0, t0);
        assert!(a.held(0, t0 + ANSWER_KEPT * 3).is_some());
        // Closed and opened again at another size at once: still held.
        a.closed(0, t0);
        assert!(a.held(0, t0 + Duration::from_millis(300)).is_some());
        // Closed for good: asked again next time.
        assert!(a.held(0, t0 + ANSWER_KEPT).is_none());
    }

    #[test]
    fn a_cancel_holds_for_every_camera_a_short_time() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut a = Answers::default();
        assert!(!a.refuses_start(0, t0) && !a.refuses_open(0, t0));
        a.cancelled(0, t0);
        // The camera whose start was refused does not open again; the next
        // one opens, and its start is refused without asking.
        assert!(a.refuses_open(0, t0 + ms(10)));
        assert!(!a.refuses_open(1, t0 + ms(20)));
        assert!(a.refuses_start(1, t0 + ms(30)));
        assert!(a.refuses_open(1, t0 + ms(40)));
        // Quiet for that time: asked again.
        let t1 = t0 + ms(40) + ANSWER_KEPT;
        assert!(!a.refuses_open(0, t1) && !a.refuses_start(0, t1));
        // An app that keeps trying is refused until it stops.
        a.cancelled(0, t1);
        let mut t = t1;
        for _ in 0..20 {
            t += ms(1000);
            assert!(a.refuses_open(0, t));
        }
        assert!(!a.refuses_start(0, t + ANSWER_KEPT));
        // A camera that runs with an answer keeps it.
        a.opened(2, Choice::Camera);
        a.cancelled(0, t);
        assert!(!a.refuses_start(2, t) && !a.refuses_open(2, t));
    }

    #[test]
    fn an_open_promises_the_mode_the_device_gives() {
        let mode = |max_fps, min_fps| Mode {
            width: 640,
            height: 480,
            max_fps,
            min_fps,
        };
        let pc = Device {
            name: "Integrated Camera".into(),
            link: "x".into(),
            panel: Panel::Front,
            modes: vec![mode(30, 15)],
            autofocus: false,
        };
        let fps = |d: &Device, want| promised(d, mode(want, want)).max_fps;
        assert_eq!((fps(&pc, 60), fps(&pc, 30), fps(&pc, 10)), (30, 30, 15));
        // The lowest rate, as Media Foundation is asked for it.
        assert_eq!(fps(&pc, 0), 15);
        let image = crate::camera_image::device();
        assert_eq!((fps(&image, 0), fps(&image, 60)), (30, 30));
        assert_eq!(promised(&image, mode(30, 30)).width, 640);
    }

    #[test]
    fn device_lists_round_trip() {
        let d = vec![Device {
            name: "Integrated Camera".into(),
            link: "x".into(),
            panel: Panel::Front,
            modes: vec![Mode {
                width: 1280,
                height: 720,
                max_fps: 30,
                min_fps: 15,
            }],
            autofocus: true,
        }];
        let back = decode_list(&encode_list(&d)).unwrap();
        assert_eq!(back[0].name, d[0].name);
        assert_eq!(back[0].panel, Panel::Front);
        assert!(back[0].autofocus);
        assert_eq!(back[0].modes, d[0].modes);
        assert!(back[0].link.is_empty());
        assert!(decode_list(&[1, 0]).is_none());
    }
}
