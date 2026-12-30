//! The serialized form of input events between the compositor and an app
//! process.
//!
//! Until Binder and `InputChannel` exist, the compositor delivers events
//! through a [`channel`](crate::channel) as messages in this format. It
//! carries what Android's `InputMessage` carries (all `MotionEvent` and
//! `KeyEvent` fields, historical samples, a sequence number) plus IME and
//! focus messages, and the app's "finished" reply that the compositor uses
//! for flow control and responsiveness. When the real `InputChannel`
//! arrives, the same events are written as `InputMessage`s instead; this
//! module and the channel are the parts that get replaced.
//!
//! Layout (little endian), each message:
//!
//! ```text
//! u32 length      total bytes including this header
//! u16 kind        1 motion, 2 key, 3 ime, 4 focus, 0x81 finished
//! u16 version     VERSION
//! u32 seq         sequence number, chosen by the sender
//! ...body
//! ```
//!
//! - motion: i32 device, u32 source, i32 action, i32 action_button,
//!   i32 flags, i32 meta, i32 buttons, i32 classification, i64 down_time,
//!   f32 raw_x, f32 raw_y, u16 pointers, u16 samples, pointers x (i32 id,
//!   i32 tool), samples x (i64 time, pointers x (u8 n, n x (u8 axis,
//!   f32 value)))
//! - key: i32 device, u32 source, i32 action, i32 flags, i32 key_code,
//!   i32 scan_code, i32 meta, i32 repeat, i64 down_time, i64 event_time
//! - ime: u8 op (1 composing, 2 commit, 3 finish), i32 cursor,
//!   i32 target_start, i32 target_end (-1 when none), u32 n, n bytes UTF-8
//! - focus: u8 has_focus
//! - finished: u8 handled, i64 consume_time
//!
//! Surface messages (seq 0) carry the surface handshake between the
//! compositor and the producer of a surface (see
//! [`producer`](crate::producer)):
//!
//! - attach (5, compositor to app): u64 surface, u64 handle (a composition
//!   surface handle already duplicated into the app process, owned by the
//!   app from now on), u32 width, u32 height, i32 z
//! - resize (6, compositor to app): u64 surface, u32 width, u32 height
//! - detach (7, compositor to app): u64 surface
//! - configuration (8, compositor to app): u32 changes, i32 width_px,
//!   i32 height_px (the content area), u32 density_dpi, i32 width_dp,
//!   i32 height_dp, i32 orientation, i64 vsync_period_ns
//! - input channel (9, compositor to app): u64 handle (the app's end of
//!   the window's `InputChannel`, a sequenced-packet pipe already
//!   duplicated into the app process and owned by the app; ADR 0053)
//! - presented (0x82, app to compositor): u64 surface, u32 width,
//!   u32 height, u8 flags (bit 0: bottom-up content, as OpenGL renders;
//!   bit 1: stretch the buffer to the surface's size, the producer's
//!   scale-to-window scaling mode)
//! - open display events (0xA0, app to compositor): u32 request (chosen
//!   by the app): asks for a display event connection (ADR 0087)
//! - display events (0x20, compositor to app): u32 request, u64 handle
//!   (the app's end of a display event channel, a sequenced-packet pipe
//!   already duplicated into the app process and owned by it; 0 when the
//!   compositor could not make one)
//! - create child (0xA1, app to compositor): u32 request (chosen by the
//!   app), u64 parent, u32 width, u32 height, u8 opaque: asks for a child
//!   surface of one of the window's surfaces (ADR 0120)
//! - child created (0x21, compositor to app): u32 request, u64 surface (0
//!   when refused); the surface's attach comes first
//! - child geometry (0xA2, app to compositor): u64 surface, i32 x, i32 y
//!   (in the parent's pixels), f32 scale_x, f32 scale_y, i32 sub_z (below
//!   the parent when negative), u8 visible, f32 alpha, u8 cropped, i32
//!   crop left, top, right, bottom (buffer pixels, top-down), u32 width,
//!   u32 height (the buffer size)
//! - remove child (0xA3, app to compositor): u64 surface
//! - adopt child (0xA4, app to compositor): u32 request, u64 hwnd: asks
//!   the compositor to make the app's top-level window `hwnd` a child
//!   window of the task window (a WebView's window, ADR 0116)
//! - child adopted (0x22, compositor to app): u32 request, u8 ok
//! - occluders (0x23, compositor to app): u8 n (at most 8), n x (u64
//!   surface, i32 left, top, right, bottom): the task's surfaces drawn above
//!   its main surface, the lowest first, with their rectangles in the task
//!   window's client pixels; an app clips its WebView windows by those above
//!   the window they are in (ADR 0116); then i32 left, top,
//!   right, bottom, f32 scale: the app's area in the client area (below
//!   the title bar and above the bottom bar, ADR 0163, inside a letterbox;
//!   all 0 before the first layout) and app pixels to client pixels, so
//!   the app places its WebView windows in client pixels and keeps them
//!   inside that area

use crate::input::{
    ImeEvent, InputEvent, KeyEvent, MotionEvent, MotionSample, PointerCoords, PointerProperties,
};

pub const VERSION: u16 = 1;
pub const HEADER_LEN: usize = 12;
/// Upper bound on pointers and samples per motion event (Android allows
/// 16 pointers).
pub const MAX_POINTERS: usize = 16;
pub const MAX_SAMPLES: usize = 256;

const KIND_MOTION: u16 = 1;
const KIND_KEY: u16 = 2;
const KIND_IME: u16 = 3;
const KIND_FOCUS: u16 = 4;
const KIND_FINISHED: u16 = 0x81;
const KIND_ATTACH: u16 = 5;
const KIND_RESIZE: u16 = 6;
const KIND_DETACH: u16 = 7;
const KIND_CONFIGURATION: u16 = 8;
const KIND_INPUT_CHANNEL: u16 = 9;
const KIND_PRESENTED: u16 = 0x82;
const KIND_DISPLAY_EVENTS: u16 = 0x20;
const KIND_OPEN_DISPLAY_EVENTS: u16 = 0xA0;
const KIND_CHILD_CREATED: u16 = 0x21;
const KIND_CREATE_CHILD: u16 = 0xA1;
const KIND_CHILD_GEOMETRY: u16 = 0xA2;
const KIND_REMOVE_CHILD: u16 = 0xA3;
const KIND_CHILD_ADOPTED: u16 = 0x22;
const KIND_ADOPT_CHILD: u16 = 0xA4;
const KIND_OCCLUDERS: u16 = 0x23;
/// The most occluder rectangles one message carries.
pub const MAX_OCCLUDERS: usize = 8;

/// The window configuration an app process gets with each change (a
/// compact form of [`crate::config::WindowLayout`] until the framework's
/// `Configuration` travels in a `ClientTransaction`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WireConfiguration {
    /// `ActivityInfo.CONFIG_*` bits; 0 for the first configuration.
    pub changes: u32,
    /// The content area (where the app's surfaces go), in app pixels.
    pub width_px: i32,
    pub height_px: i32,
    pub density_dpi: u32,
    pub width_dp: i32,
    pub height_dp: i32,
    /// `Configuration.ORIENTATION_*`.
    pub orientation: i32,
    /// The refresh period of the window's display (the compositor clock).
    pub vsync_period_ns: i64,
}

/// Where a child surface is shown (ADR 0120), as the app's layer tree
/// computed it: relative to its parent surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChildGeometry {
    pub surface: u64,
    /// The position of the buffer's top left corner in the parent's
    /// pixels.
    pub x: i32,
    pub y: i32,
    /// Buffer pixels to parent pixels.
    pub scale_x: f32,
    pub scale_y: f32,
    /// The order among the parent's children; negative: below the
    /// parent's own content (seen through its transparent pixels).
    pub sub_z: i32,
    pub visible: bool,
    /// 0 (transparent) to 1.
    pub alpha: f32,
    /// The part of the buffer shown (left, top, right, bottom in buffer
    /// pixels, top-down); `None`: all of it.
    pub crop: Option<(i32, i32, i32, i32)>,
    /// The buffer size the producer renders at.
    pub width: u32,
    pub height: u32,
}

/// The surface handshake ([`crate::producer`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SurfaceMessage {
    /// A new surface for the app. `handle` is a composition surface
    /// handle valid in the app process; the app owns it.
    Attach {
        surface: u64,
        handle: u64,
        width: u32,
        height: u32,
        z: i32,
        /// The producer presents premultiplied alpha (ADR 0108). The
        /// compositor sends it for every surface of an app (ADR 0120): an
        /// opaque one gets an opaque black backing below it, which shows
        /// what ignoring alpha would.
        translucent: bool,
    },
    /// The size the compositor wants the surface's buffers to have.
    Resize {
        surface: u64,
        width: u32,
        height: u32,
    },
    /// The surface is gone (window closed or surface removed).
    Detach {
        surface: u64,
    },
    Configuration(WireConfiguration),
    /// The window's `InputChannel` (ADR 0053): `handle` is the app's end,
    /// valid in the app process and owned by it. Input events then arrive
    /// there as `InputMessage`s instead of on this channel.
    InputChannel {
        handle: u64,
    },
    /// The producer presented a buffer of this size; `bottom_up` content
    /// (OpenGL row order) is shown flipped. Sent on the first present and
    /// whenever one of the values changes.
    Presented {
        surface: u64,
        width: u32,
        height: u32,
        bottom_up: bool,
        /// The producer sized its buffers itself and wants them stretched
        /// to the surface (`ANativeWindow_setBuffersGeometry` with a size).
        scale_to_window: bool,
    },
    /// The app asks for a display event connection (vsync for a
    /// `DisplayEventReceiver`, ADR 0087); `request` comes back in the
    /// answer.
    OpenDisplayEvents {
        request: u32,
    },
    /// The answer: `handle` is the app's end of the connection, valid in
    /// the app process and owned by it, or 0 when there is none.
    DisplayEvents {
        request: u32,
        handle: u64,
    },
    /// The app asks for a child surface of `parent`, one of the window's
    /// surfaces (a `SurfaceView`'s, ADR 0120), with a buffer of this size.
    /// It is hidden until its first [`SurfaceMessage::ChildGeometry`].
    CreateChild {
        request: u32,
        parent: u64,
        width: u32,
        height: u32,
        /// Alpha is ignored (an opaque layer).
        opaque: bool,
    },
    /// The answer: the new surface (attached just before), or 0.
    ChildCreated {
        request: u32,
        surface: u64,
    },
    /// Places a child surface.
    ChildGeometry(ChildGeometry),
    /// Removes a child surface (its layer was removed or released).
    RemoveChild {
        surface: u64,
    },
    /// The app asks for its top-level window `hwnd` to become a child
    /// window of the task window (ADR 0116); `request` comes back in the
    /// answer.
    AdoptChild {
        request: u32,
        hwnd: u64,
    },
    /// The answer: whether `hwnd` is a child of the task window now.
    ChildAdopted {
        request: u32,
        ok: bool,
    },
    /// The task's surfaces above its main surface (ADR 0116), the lowest
    /// first: the first `count` of `surfaces` (their ids) and `rects` (left,
    /// top, right, bottom in client pixels), and
    /// the app's area (left, top, right, bottom in client pixels; empty
    /// before the first layout) and its scale (app pixels to client
    /// pixels).
    Occluders {
        count: u8,
        surfaces: [u64; MAX_OCCLUDERS],
        rects: [[i32; 4]; MAX_OCCLUDERS],
        area: [i32; 4],
        scale: f32,
    },
}

/// A message on the channel.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Event {
        seq: u32,
        event: InputEvent,
    },
    /// The app finished handling event `seq`.
    Finished {
        seq: u32,
        handled: bool,
        consume_time_ns: i64,
    },
    /// The surface handshake (sequence number 0).
    Surface(SurfaceMessage),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    BadLength,
    UnknownKind(u16),
    Version(u16),
    TooMany,
    BadUtf8,
    BadValue,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid input message: {self:?}")
    }
}

impl std::error::Error for DecodeError {}

struct W(Vec<u8>);

impl W {
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
}

struct R<'a>(&'a [u8]);

impl R<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        if self.0.len() < N {
            return Err(DecodeError::Truncated);
        }
        let (a, b) = self.0.split_at(N);
        self.0 = b;
        Ok(a.try_into().unwrap())
    }
    fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(i32::from_le_bytes(self.take()?))
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(self.take()?))
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take::<1>()?[0])
    }
    fn i64(&mut self) -> Result<i64, DecodeError> {
        Ok(i64::from_le_bytes(self.take()?))
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.take()?))
    }
    fn f32(&mut self) -> Result<f32, DecodeError> {
        Ok(f32::from_le_bytes(self.take()?))
    }
    fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::BadValue),
        }
    }
    fn bytes(&mut self, n: usize) -> Result<&[u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
}

/// Serializes a message.
pub fn encode(msg: &Message) -> Vec<u8> {
    let mut w = W(Vec::with_capacity(64));
    w.u32(0);
    let seq = match msg {
        Message::Event { seq, event } => {
            w.u16(match event {
                InputEvent::Motion(_) => KIND_MOTION,
                InputEvent::Key(_) => KIND_KEY,
                InputEvent::Ime(_) => KIND_IME,
                InputEvent::Focus { .. } => KIND_FOCUS,
            });
            *seq
        }
        Message::Finished { seq, .. } => {
            w.u16(KIND_FINISHED);
            *seq
        }
        Message::Surface(m) => {
            w.u16(match m {
                SurfaceMessage::Attach { .. } => KIND_ATTACH,
                SurfaceMessage::Resize { .. } => KIND_RESIZE,
                SurfaceMessage::Detach { .. } => KIND_DETACH,
                SurfaceMessage::Configuration(_) => KIND_CONFIGURATION,
                SurfaceMessage::InputChannel { .. } => KIND_INPUT_CHANNEL,
                SurfaceMessage::Presented { .. } => KIND_PRESENTED,
                SurfaceMessage::OpenDisplayEvents { .. } => KIND_OPEN_DISPLAY_EVENTS,
                SurfaceMessage::DisplayEvents { .. } => KIND_DISPLAY_EVENTS,
                SurfaceMessage::CreateChild { .. } => KIND_CREATE_CHILD,
                SurfaceMessage::ChildCreated { .. } => KIND_CHILD_CREATED,
                SurfaceMessage::ChildGeometry(_) => KIND_CHILD_GEOMETRY,
                SurfaceMessage::RemoveChild { .. } => KIND_REMOVE_CHILD,
                SurfaceMessage::AdoptChild { .. } => KIND_ADOPT_CHILD,
                SurfaceMessage::ChildAdopted { .. } => KIND_CHILD_ADOPTED,
                SurfaceMessage::Occluders { .. } => KIND_OCCLUDERS,
            });
            0
        }
    };
    w.u16(VERSION);
    w.u32(seq);
    match msg {
        Message::Event { event, .. } => match event {
            InputEvent::Motion(m) => encode_motion(&mut w, m),
            InputEvent::Key(k) => {
                w.i32(k.device_id);
                w.u32(k.source);
                w.i32(k.action);
                w.i32(k.flags);
                w.i32(k.key_code);
                w.i32(k.scan_code);
                w.i32(k.meta_state);
                w.i32(k.repeat_count);
                w.i64(k.down_time_ns);
                w.i64(k.event_time_ns);
            }
            InputEvent::Ime(i) => {
                let (op, cursor, target, text) = match i {
                    ImeEvent::Composing {
                        text,
                        cursor,
                        target,
                    } => (1, *cursor, *target, text.as_str()),
                    ImeEvent::Commit { text } => (2, 0, None, text.as_str()),
                    ImeEvent::FinishComposing => (3, 0, None, ""),
                };
                w.u8(op);
                w.i32(cursor);
                let (s, e) = target.unwrap_or((-1, -1));
                w.i32(s);
                w.i32(e);
                w.u32(text.len() as u32);
                w.0.extend_from_slice(text.as_bytes());
            }
            InputEvent::Focus { has_focus } => w.u8(*has_focus as u8),
        },
        Message::Finished {
            handled,
            consume_time_ns,
            ..
        } => {
            w.u8(*handled as u8);
            w.i64(*consume_time_ns);
        }
        Message::Surface(m) => encode_surface(&mut w, m),
    }
    let len = w.0.len() as u32;
    w.0[..4].copy_from_slice(&len.to_le_bytes());
    w.0
}

fn encode_surface(w: &mut W, m: &SurfaceMessage) {
    match *m {
        SurfaceMessage::Attach {
            surface,
            handle,
            width,
            height,
            z,
            translucent,
        } => {
            w.u64(surface);
            w.u64(handle);
            w.u32(width);
            w.u32(height);
            w.i32(z);
            w.u32(u32::from(translucent));
        }
        SurfaceMessage::Resize {
            surface,
            width,
            height,
        } => {
            w.u64(surface);
            w.u32(width);
            w.u32(height);
        }
        SurfaceMessage::Detach { surface } => w.u64(surface),
        SurfaceMessage::InputChannel { handle } => w.u64(handle),
        SurfaceMessage::Configuration(c) => {
            w.u32(c.changes);
            w.i32(c.width_px);
            w.i32(c.height_px);
            w.u32(c.density_dpi);
            w.i32(c.width_dp);
            w.i32(c.height_dp);
            w.i32(c.orientation);
            w.i64(c.vsync_period_ns);
        }
        SurfaceMessage::Presented {
            surface,
            width,
            height,
            bottom_up,
            scale_to_window,
        } => {
            w.u64(surface);
            w.u32(width);
            w.u32(height);
            w.u8(bottom_up as u8 | (scale_to_window as u8) << 1);
        }
        SurfaceMessage::OpenDisplayEvents { request } => w.u32(request),
        SurfaceMessage::DisplayEvents { request, handle } => {
            w.u32(request);
            w.u64(handle);
        }
        SurfaceMessage::CreateChild {
            request,
            parent,
            width,
            height,
            opaque,
        } => {
            w.u32(request);
            w.u64(parent);
            w.u32(width);
            w.u32(height);
            w.u8(opaque as u8);
        }
        SurfaceMessage::ChildCreated { request, surface } => {
            w.u32(request);
            w.u64(surface);
        }
        SurfaceMessage::ChildGeometry(g) => {
            w.u64(g.surface);
            w.i32(g.x);
            w.i32(g.y);
            w.f32(g.scale_x);
            w.f32(g.scale_y);
            w.i32(g.sub_z);
            w.u8(g.visible as u8);
            w.f32(g.alpha);
            let (cropped, (l, t, r, b)) = match g.crop {
                Some(c) => (1, c),
                None => (0, (0, 0, 0, 0)),
            };
            w.u8(cropped);
            w.i32(l);
            w.i32(t);
            w.i32(r);
            w.i32(b);
            w.u32(g.width);
            w.u32(g.height);
        }
        SurfaceMessage::RemoveChild { surface } => w.u64(surface),
        SurfaceMessage::AdoptChild { request, hwnd } => {
            w.u32(request);
            w.u64(hwnd);
        }
        SurfaceMessage::ChildAdopted { request, ok } => {
            w.u32(request);
            w.u8(ok as u8);
        }
        SurfaceMessage::Occluders {
            count,
            surfaces,
            rects,
            area,
            scale,
        } => {
            let n = (count as usize).min(MAX_OCCLUDERS);
            w.u8(n as u8);
            for (id, r) in surfaces[..n].iter().zip(&rects) {
                w.u64(*id);
                for v in r {
                    w.i32(*v);
                }
            }
            for v in area {
                w.i32(v);
            }
            w.f32(scale);
        }
    }
}

fn encode_motion(w: &mut W, m: &MotionEvent) {
    let np = m.pointers.len().min(MAX_POINTERS);
    let ns = m.samples.len().min(MAX_SAMPLES);
    w.i32(m.device_id);
    w.u32(m.source);
    w.i32(m.action);
    w.i32(m.action_button);
    w.i32(m.flags);
    w.i32(m.meta_state);
    w.i32(m.button_state);
    w.i32(m.classification);
    w.i64(m.down_time_ns);
    w.f32(m.raw_offset.0);
    w.f32(m.raw_offset.1);
    w.u16(np as u16);
    w.u16(ns as u16);
    for p in &m.pointers[..np] {
        w.i32(p.id);
        w.i32(p.tool_type);
    }
    // The newest samples are kept if there are too many.
    for s in &m.samples[m.samples.len() - ns..] {
        w.i64(s.event_time_ns);
        for i in 0..np {
            let axes = s.coords.get(i).map_or(&[][..], |c| c.axes());
            let axes: Vec<_> = axes.iter().filter(|a| a.0 < 64).collect();
            w.u8(axes.len() as u8);
            for (axis, v) in axes {
                w.u8(*axis as u8);
                w.f32(*v);
            }
        }
    }
}

/// The total length of the message at the start of `buf`, if its header
/// is complete.
pub fn peek_len(buf: &[u8]) -> Option<usize> {
    buf.get(..4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
}

/// Parses one message, which must be exactly `buf`.
pub fn decode(buf: &[u8]) -> Result<Message, DecodeError> {
    let mut r = R(buf);
    let len = r.u32()? as usize;
    if len != buf.len() || len < HEADER_LEN {
        return Err(DecodeError::BadLength);
    }
    let kind = r.u16()?;
    let version = r.u16()?;
    if version != VERSION {
        return Err(DecodeError::Version(version));
    }
    let seq = r.u32()?;
    let msg = match kind {
        KIND_MOTION => Message::Event {
            seq,
            event: InputEvent::Motion(decode_motion(&mut r)?),
        },
        KIND_KEY => Message::Event {
            seq,
            event: InputEvent::Key(KeyEvent {
                device_id: r.i32()?,
                source: r.u32()?,
                action: r.i32()?,
                flags: r.i32()?,
                key_code: r.i32()?,
                scan_code: r.i32()?,
                meta_state: r.i32()?,
                repeat_count: r.i32()?,
                down_time_ns: r.i64()?,
                event_time_ns: r.i64()?,
            }),
        },
        KIND_IME => {
            let op = r.u8()?;
            let cursor = r.i32()?;
            let (s, e) = (r.i32()?, r.i32()?);
            let n = r.u32()? as usize;
            let text = std::str::from_utf8(r.bytes(n)?)
                .map_err(|_| DecodeError::BadUtf8)?
                .to_owned();
            let ime = match op {
                1 => ImeEvent::Composing {
                    text,
                    cursor,
                    target: (s >= 0).then_some((s, e)),
                },
                2 => ImeEvent::Commit { text },
                3 => ImeEvent::FinishComposing,
                _ => return Err(DecodeError::BadValue),
            };
            Message::Event {
                seq,
                event: InputEvent::Ime(ime),
            }
        }
        KIND_FOCUS => Message::Event {
            seq,
            event: InputEvent::Focus {
                has_focus: r.u8()? != 0,
            },
        },
        KIND_FINISHED => Message::Finished {
            seq,
            handled: r.u8()? != 0,
            consume_time_ns: r.i64()?,
        },
        KIND_ATTACH => Message::Surface(SurfaceMessage::Attach {
            surface: r.u64()?,
            handle: r.u64()?,
            width: r.u32()?,
            height: r.u32()?,
            z: r.i32()?,
            translucent: r.u32()? != 0,
        }),
        KIND_RESIZE => Message::Surface(SurfaceMessage::Resize {
            surface: r.u64()?,
            width: r.u32()?,
            height: r.u32()?,
        }),
        KIND_DETACH => Message::Surface(SurfaceMessage::Detach { surface: r.u64()? }),
        KIND_INPUT_CHANNEL => Message::Surface(SurfaceMessage::InputChannel { handle: r.u64()? }),
        KIND_CONFIGURATION => Message::Surface(SurfaceMessage::Configuration(WireConfiguration {
            changes: r.u32()?,
            width_px: r.i32()?,
            height_px: r.i32()?,
            density_dpi: r.u32()?,
            width_dp: r.i32()?,
            height_dp: r.i32()?,
            orientation: r.i32()?,
            vsync_period_ns: r.i64()?,
        })),
        KIND_PRESENTED => {
            let (surface, width, height) = (r.u64()?, r.u32()?, r.u32()?);
            let flags = r.u8()?;
            if flags & !3 != 0 {
                return Err(DecodeError::BadValue);
            }
            Message::Surface(SurfaceMessage::Presented {
                surface,
                width,
                height,
                bottom_up: flags & 1 != 0,
                scale_to_window: flags & 2 != 0,
            })
        }
        KIND_OPEN_DISPLAY_EVENTS => {
            Message::Surface(SurfaceMessage::OpenDisplayEvents { request: r.u32()? })
        }
        KIND_DISPLAY_EVENTS => Message::Surface(SurfaceMessage::DisplayEvents {
            request: r.u32()?,
            handle: r.u64()?,
        }),
        KIND_CREATE_CHILD => Message::Surface(SurfaceMessage::CreateChild {
            request: r.u32()?,
            parent: r.u64()?,
            width: r.u32()?,
            height: r.u32()?,
            opaque: r.bool()?,
        }),
        KIND_CHILD_CREATED => Message::Surface(SurfaceMessage::ChildCreated {
            request: r.u32()?,
            surface: r.u64()?,
        }),
        KIND_CHILD_GEOMETRY => {
            let surface = r.u64()?;
            let (x, y) = (r.i32()?, r.i32()?);
            let (scale_x, scale_y) = (r.f32()?, r.f32()?);
            let sub_z = r.i32()?;
            let visible = r.bool()?;
            let alpha = r.f32()?;
            let cropped = r.bool()?;
            let c = (r.i32()?, r.i32()?, r.i32()?, r.i32()?);
            let (width, height) = (r.u32()?, r.u32()?);
            if !(scale_x.is_finite() && scale_y.is_finite() && alpha.is_finite()) {
                return Err(DecodeError::BadValue);
            }
            Message::Surface(SurfaceMessage::ChildGeometry(ChildGeometry {
                surface,
                x,
                y,
                scale_x,
                scale_y,
                sub_z,
                visible,
                alpha,
                crop: cropped.then_some(c),
                width,
                height,
            }))
        }
        KIND_REMOVE_CHILD => Message::Surface(SurfaceMessage::RemoveChild { surface: r.u64()? }),
        KIND_ADOPT_CHILD => Message::Surface(SurfaceMessage::AdoptChild {
            request: r.u32()?,
            hwnd: r.u64()?,
        }),
        KIND_OCCLUDERS => {
            let n = r.u8()? as usize;
            if n > MAX_OCCLUDERS {
                return Err(DecodeError::TooMany);
            }
            let mut surfaces = [0u64; MAX_OCCLUDERS];
            let mut rects = [[0i32; 4]; MAX_OCCLUDERS];
            for (id, rect) in surfaces.iter_mut().zip(&mut rects).take(n) {
                *id = r.u64()?;
                for v in rect.iter_mut() {
                    *v = r.i32()?;
                }
            }
            let area = [r.i32()?, r.i32()?, r.i32()?, r.i32()?];
            if area[2] < area[0] || area[3] < area[1] {
                return Err(DecodeError::BadValue);
            }
            let scale = r.f32()?;
            Message::Surface(SurfaceMessage::Occluders {
                count: n as u8,
                surfaces,
                rects,
                area,
                scale,
            })
        }
        KIND_CHILD_ADOPTED => Message::Surface(SurfaceMessage::ChildAdopted {
            request: r.u32()?,
            ok: match r.u8()? {
                0 => false,
                1 => true,
                _ => return Err(DecodeError::BadValue),
            },
        }),
        k => return Err(DecodeError::UnknownKind(k)),
    };
    if !r.0.is_empty() {
        return Err(DecodeError::BadLength);
    }
    Ok(msg)
}

fn decode_motion(r: &mut R) -> Result<MotionEvent, DecodeError> {
    let device_id = r.i32()?;
    let source = r.u32()?;
    let action = r.i32()?;
    let action_button = r.i32()?;
    let flags = r.i32()?;
    let meta_state = r.i32()?;
    let button_state = r.i32()?;
    let classification = r.i32()?;
    let down_time_ns = r.i64()?;
    let raw_offset = (r.f32()?, r.f32()?);
    let np = r.u16()? as usize;
    let ns = r.u16()? as usize;
    if np == 0 || np > MAX_POINTERS || ns == 0 || ns > MAX_SAMPLES {
        return Err(DecodeError::TooMany);
    }
    let mut pointers = Vec::with_capacity(np);
    for _ in 0..np {
        pointers.push(PointerProperties {
            id: r.i32()?,
            tool_type: r.i32()?,
        });
    }
    let mut samples = Vec::with_capacity(ns);
    for _ in 0..ns {
        let event_time_ns = r.i64()?;
        let mut coords = Vec::with_capacity(np);
        for _ in 0..np {
            let n = r.u8()? as usize;
            let mut axes = Vec::with_capacity(n);
            for _ in 0..n {
                let axis = r.u8()? as u32;
                if axis >= 64 {
                    return Err(DecodeError::BadValue);
                }
                axes.push((axis, r.f32()?));
            }
            coords.push(PointerCoords::from_axes(axes));
        }
        samples.push(MotionSample {
            event_time_ns,
            coords,
        });
    }
    Ok(MotionEvent {
        device_id,
        source,
        action,
        action_button,
        flags,
        meta_state,
        button_state,
        classification,
        down_time_ns,
        raw_offset,
        pointers,
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::android::motion::*;
    use crate::input::keys::system_back;

    fn motion() -> MotionEvent {
        MotionEvent {
            device_id: 3,
            source: 0x1002,
            action: with_index(ACTION_POINTER_DOWN, 1),
            action_button: 0,
            flags: 0,
            meta_state: 0x1000,
            button_state: 0,
            classification: 0,
            down_time_ns: 123_456_789,
            raw_offset: (100.0, 50.0),
            pointers: vec![
                PointerProperties {
                    id: 0,
                    tool_type: TOOL_TYPE_FINGER,
                },
                PointerProperties {
                    id: 1,
                    tool_type: TOOL_TYPE_FINGER,
                },
            ],
            samples: (0..3)
                .map(|i| MotionSample {
                    event_time_ns: 123_456_789 + i * 4_000_000,
                    coords: vec![
                        PointerCoords::xy(1.5, 2.5).with(AXIS_PRESSURE, 0.5),
                        PointerCoords::xy(10.0, 20.0).with(AXIS_TOUCH_MAJOR, 8.0),
                    ],
                })
                .collect(),
        }
    }

    #[test]
    fn round_trips() {
        let [back, _] = system_back(77);
        let msgs = vec![
            Message::Event {
                seq: 1,
                event: InputEvent::Motion(motion()),
            },
            Message::Event {
                seq: 2,
                event: InputEvent::Key(back),
            },
            Message::Event {
                seq: 3,
                event: InputEvent::Ime(ImeEvent::Composing {
                    text: "שלום".into(),
                    cursor: 4,
                    target: Some((0, 2)),
                }),
            },
            Message::Event {
                seq: 4,
                event: InputEvent::Ime(ImeEvent::Commit {
                    text: "日本語".into(),
                }),
            },
            Message::Event {
                seq: 5,
                event: InputEvent::Ime(ImeEvent::FinishComposing),
            },
            Message::Event {
                seq: 6,
                event: InputEvent::Focus { has_focus: true },
            },
            Message::Finished {
                seq: 1,
                handled: true,
                consume_time_ns: 99,
            },
            Message::Surface(SurfaceMessage::Attach {
                surface: 7,
                handle: 0x1234,
                width: 640,
                height: 480,
                z: -1,
                translucent: true,
            }),
            Message::Surface(SurfaceMessage::Resize {
                surface: 7,
                width: 400,
                height: 600,
            }),
            Message::Surface(SurfaceMessage::Detach { surface: 7 }),
            Message::Surface(SurfaceMessage::InputChannel { handle: 0x5678 }),
            Message::Surface(SurfaceMessage::Configuration(WireConfiguration {
                changes: 0x480,
                width_px: 400,
                height_px: 600,
                density_dpi: 240,
                width_dp: 266,
                height_dp: 400,
                orientation: 1,
                vsync_period_ns: 8_333_333,
            })),
            Message::Surface(SurfaceMessage::Presented {
                surface: 7,
                width: 400,
                height: 600,
                bottom_up: true,
                scale_to_window: false,
            }),
            Message::Surface(SurfaceMessage::Presented {
                surface: 7,
                width: 200,
                height: 300,
                bottom_up: false,
                scale_to_window: true,
            }),
            Message::Surface(SurfaceMessage::OpenDisplayEvents { request: 3 }),
            Message::Surface(SurfaceMessage::DisplayEvents {
                request: 3,
                handle: 0x9abc,
            }),
            Message::Surface(SurfaceMessage::CreateChild {
                request: 4,
                parent: 2,
                width: 320,
                height: 200,
                opaque: true,
            }),
            Message::Surface(SurfaceMessage::ChildCreated {
                request: 4,
                surface: 9,
            }),
            Message::Surface(SurfaceMessage::ChildGeometry(ChildGeometry {
                surface: 9,
                x: -5,
                y: 40,
                scale_x: 1.0,
                scale_y: 0.5,
                sub_z: -2,
                visible: true,
                alpha: 0.75,
                crop: Some((0, 0, 300, 100)),
                width: 320,
                height: 200,
            })),
            Message::Surface(SurfaceMessage::ChildGeometry(ChildGeometry {
                surface: 9,
                x: 0,
                y: 0,
                scale_x: 1.0,
                scale_y: 1.0,
                sub_z: 1,
                visible: false,
                alpha: 1.0,
                crop: None,
                width: 1,
                height: 1,
            })),
            Message::Surface(SurfaceMessage::RemoveChild { surface: 9 }),
            Message::Surface(SurfaceMessage::AdoptChild {
                request: 4,
                hwnd: 0x1234_5678,
            }),
            Message::Surface(SurfaceMessage::ChildAdopted {
                request: 4,
                ok: true,
            }),
            Message::Surface(SurfaceMessage::Occluders {
                count: 2,
                surfaces: [2, 9, 0, 0, 0, 0, 0, 0],
                rects: {
                    let mut r = [[0; 4]; MAX_OCCLUDERS];
                    r[0] = [1, 2, 3, 4];
                    r[1] = [-5, 6, 700, 800];
                    r
                },
                area: [0, 48, 618, 1300],
                scale: 1.5,
            }),
        ];
        for m in msgs {
            let b = encode(&m);
            assert_eq!(peek_len(&b), Some(b.len()));
            assert_eq!(decode(&b).unwrap(), m);
        }
    }

    #[test]
    fn motion_size_is_compact() {
        // 2 pointers, 3 samples: header 12 + fixed 52 + pointers 16 +
        // samples 3 * (8 + 2 * (1 + 3 * 5)) = 168.
        let b = encode(&Message::Event {
            seq: 1,
            event: InputEvent::Motion(motion()),
        });
        assert_eq!(b.len(), 12 + 52 + 16 + 3 * (8 + 2 * 16));
    }

    #[test]
    fn rejects_malformed_input() {
        let good = encode(&Message::Event {
            seq: 1,
            event: InputEvent::Motion(motion()),
        });
        // Every truncation is rejected, never a panic.
        for n in 0..good.len() {
            let mut b = good[..n].to_vec();
            if n >= 4 {
                b[..4].copy_from_slice(&(n as u32).to_le_bytes());
            }
            assert!(decode(&b).is_err(), "{n}");
        }
        let mut v = good.clone();
        v[6] = 9;
        assert_eq!(decode(&v), Err(DecodeError::Version(9)));
        let mut k = good.clone();
        k[4] = 0x55;
        assert_eq!(decode(&k), Err(DecodeError::UnknownKind(0x55)));
        let mut extra = good.clone();
        extra.push(0);
        assert_eq!(decode(&extra), Err(DecodeError::BadLength));
        // Bit flips anywhere: no panic.
        for i in 0..good.len() {
            let mut f = good.clone();
            f[i] ^= 0xA5;
            let _ = decode(&f);
        }
        let ime = encode(&Message::Event {
            seq: 1,
            event: InputEvent::Ime(ImeEvent::Commit { text: "a".into() }),
        });
        let mut bad = ime.clone();
        *bad.last_mut().unwrap() = 0xFF;
        assert_eq!(decode(&bad), Err(DecodeError::BadUtf8));
    }
}
