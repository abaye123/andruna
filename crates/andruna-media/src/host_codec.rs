//! The host functions of MediaExtractor, MediaCodec and MediaCodecList
//! (`aosp/guest/media/andruna_codec.h` declares them weak; andruna-linker
//! binds them from its host table). Same conventions as [`crate::host`]:
//! the guest's calling convention, panics caught, negative errno values.

use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use andruna_linker::host::guard;

use crate::codec::{Codec, Out};
use crate::codecs::{self, FLAG_ENCODER, FLAG_SOFTWARE_ONLY};
use crate::errno;
use crate::extractor::Extractor;
use crate::mformat::{self as mf, Format, copy_out};
use crate::pump::Event;
use crate::yuv::{self, Flip, Nv12, Rgb};

/// Returned by the extractor's calls when the guest is to read.
pub const MEDIA_READ: i32 = 1;

/// `struct andruna_media_io`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MediaIo {
    pub size: u32,
    pub length: u32,
    pub offset: u64,
}

/// `struct andruna_media_sample`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MediaSample {
    pub size: u32,
    pub track: i32,
    pub time_us: i64,
    pub flags: i32,
    pub reserved: u32,
    pub bytes: u64,
}

/// `struct andruna_codec_info`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CodecInfoC {
    pub size: u32,
    pub flags: u32,
    pub video: u32,
    pub profile_count: u32,
    pub name: [u8; 64],
    pub mime: [u8; 32],
    pub profiles: [[i32; 2]; 16],
}

/// `struct andruna_codec_buffer`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CodecBuffer {
    pub size: u32,
    pub flags: u32,
    pub time_us: i64,
    pub bytes: u32,
    pub reserved: u32,
}

/// `struct andruna_nv12`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Nv12C {
    pub size: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub slice_height: u32,
    pub flags: u32,
}

/// `struct andruna_rgb`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RgbC {
    pub size: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: u32,
    pub transform: u32,
}

const _: () = {
    assert!(size_of::<RgbC>() == 24);
    assert!(std::mem::offset_of!(RgbC, transform) == 20);
    assert!(size_of::<MediaIo>() == 16);
    assert!(std::mem::offset_of!(MediaIo, offset) == 8);
    assert!(size_of::<MediaSample>() == 32);
    assert!(std::mem::offset_of!(MediaSample, time_us) == 8);
    assert!(std::mem::offset_of!(MediaSample, bytes) == 24);
    assert!(size_of::<CodecInfoC>() == 16 + 64 + 32 + 128);
    assert!(std::mem::offset_of!(CodecInfoC, profiles) == 112);
    assert!(size_of::<CodecBuffer>() == 24);
    assert!(std::mem::offset_of!(CodecBuffer, time_us) == 8);
    assert!(size_of::<Nv12C>() == 24);
};

static NEXT: AtomicU64 = AtomicU64::new(1);
static EXTRACTORS: Mutex<Option<HashMap<u64, Arc<Extractor>>>> = Mutex::new(None);
static CODECS: Mutex<Option<HashMap<u64, Arc<Codec>>>> = Mutex::new(None);

fn extractor(h: u64) -> Option<Arc<Extractor>> {
    EXTRACTORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(&h)
        .cloned()
}

fn codec(h: u64) -> Option<Arc<Codec>> {
    CODECS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(&h)
        .cloned()
}

fn event(ev: Event, io: *mut MediaIo) -> i32 {
    match ev {
        Event::Done(r) => r,
        Event::Read { offset, len } => {
            if io.is_null() {
                return errno::EINVAL;
            }
            // SAFETY: the caller passes a valid io struct.
            unsafe {
                *io = MediaIo {
                    size: size_of::<MediaIo>() as u32,
                    length: len,
                    offset,
                };
            }
            MEDIA_READ
        }
    }
}

gfn! {
    /// `int32_t andruna_extractor_create(int64_t length, uint64_t* handle)`.
    ///
    /// # Safety
    ///
    /// `handle` is valid.
    pub unsafe fn extractor_create(length: i64, handle: *mut u64) -> i32 {
        guard(errno::EIO, || {
            if handle.is_null() || length <= 0 {
                return errno::EINVAL;
            }
            match Extractor::new(length as u64) {
                Ok(x) => {
                    let h = NEXT.fetch_add(1, Ordering::Relaxed);
                    EXTRACTORS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(h, Arc::new(x));
                    // SAFETY: valid out pointer.
                    unsafe { *handle = h };
                    0
                }
                Err(e) => e,
            }
        })
    }
}

gfn! {
    /// `int32_t andruna_extractor_call(uint64_t, uint32_t op, int64_t arg,
    /// struct andruna_media_io*)`: 0, `ANDRUNA_MEDIA_READ` (serve `io`),
    /// or a negative errno.
    ///
    /// # Safety
    ///
    /// `io` is valid.
    pub unsafe fn extractor_call(h: u64, op: u32, arg: i64, io: *mut MediaIo) -> i32 {
        guard(errno::EIO, || match extractor(h) {
            Some(x) => event(x.start(op, arg, 0), io),
            None => errno::EINVAL,
        })
    }
}

gfn! {
    /// `int32_t andruna_extractor_supply(uint64_t, const void* data, int64_t
    /// bytes, struct andruna_media_io*)`: the bytes of the read asked for
    /// (fewer at the end; `bytes` < 0 fails the read with that errno).
    ///
    /// # Safety
    ///
    /// `data` holds `bytes` bytes; `io` is valid.
    pub unsafe fn extractor_supply(h: u64, data: *const u8, bytes: i64, io: *mut MediaIo) -> i32 {
        guard(errno::EIO, || {
            let Some(x) = extractor(h) else {
                return errno::EINVAL;
            };
            let r = if bytes < 0 {
                Err(i32::try_from(bytes).unwrap_or(errno::EIO))
            } else if bytes == 0 || data.is_null() {
                Ok(Vec::new())
            } else {
                // SAFETY: the caller passes `bytes` readable bytes.
                Ok(unsafe { std::slice::from_raw_parts(data, bytes as usize) }.to_vec())
            };
            event(x.supply(r), io)
        })
    }
}

gfn! {
    /// `int32_t andruna_extractor_track_count(uint64_t)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn extractor_track_count(h: u64) -> i32 {
        guard(errno::EIO, || extractor(h).map_or(errno::EINVAL, |x| x.track_count() as i32))
    }
}

gfn! {
    /// `int32_t andruna_extractor_format(uint64_t, int32_t track, uint8_t*
    /// out, uint32_t cap)`: the track's format (-1: the file's, -2: what the
    /// file says of itself, -3: the size and time of the picture decoded),
    /// its length (copied when it fits).
    ///
    /// # Safety
    ///
    /// `out` has `cap` writable bytes.
    pub unsafe fn extractor_format(h: u64, track: i32, out: *mut u8, cap: u32) -> i32 {
        guard(errno::EIO, || {
            let Some(x) = extractor(h) else {
                return errno::EINVAL;
            };
            let f = match track {
                0.. => x.format(track as usize),
                -1 => Some(x.file_format()),
                -2 => Some(x.metadata()),
                -3 => x.with_picture(|p| {
                    let mut f = Format::new();
                    f.set_int(mf::WIDTH, p.width as i32);
                    f.set_int(mf::HEIGHT, p.height as i32);
                    f.set_long("time-us", p.time_us);
                    (!p.rgba.is_empty()).then(|| f.encode())
                }),
                _ => None,
            };
            match f {
                Some(f) => {
                    // SAFETY: `out` has `cap` writable bytes (this function's contract).
                    unsafe { copy_out(&f, out, cap) }
                }
                None => errno::EINVAL,
            }
        })
    }
}

gfn! {
    /// `int32_t andruna_extractor_sample(uint64_t, struct
    /// andruna_media_sample*)`: 0 and the current sample's facts, or 1 at
    /// the end.
    ///
    /// # Safety
    ///
    /// `out` is valid.
    pub unsafe fn extractor_sample(h: u64, out: *mut MediaSample) -> i32 {
        guard(errno::EIO, || {
            let Some(x) = extractor(h) else {
                return errno::EINVAL;
            };
            if out.is_null() {
                return errno::EINVAL;
            }
            x.with_sample(|s| {
                let v = match s {
                    Some(s) => MediaSample {
                        size: size_of::<MediaSample>() as u32,
                        track: s.track,
                        time_us: s.time_us,
                        flags: s.flags,
                        reserved: 0,
                        bytes: s.data.len() as u64,
                    },
                    None => MediaSample { size: size_of::<MediaSample>() as u32, track: -1, time_us: -1, ..Default::default() },
                };
                // SAFETY: valid out pointer.
                unsafe { *out = v };
                i32::from(s.is_none())
            })
        })
    }
}

gfn! {
    /// `int64_t andruna_extractor_sample_data(uint64_t, void* dst, uint64_t
    /// cap)`: copies the current sample; its length, `-ENOSPC` when it does
    /// not fit, `-ENODATA` at the end.
    ///
    /// # Safety
    ///
    /// `dst` has `cap` writable bytes.
    pub unsafe fn extractor_sample_data(h: u64, dst: *mut u8, cap: u64) -> i64 {
        guard(i64::from(errno::EIO), || {
            let Some(x) = extractor(h) else {
                return i64::from(errno::EINVAL);
            };
            x.with_sample(|s| match s {
                None => -61, // ENODATA
                Some(s) if s.data.len() as u64 > cap || (dst.is_null() && !s.data.is_empty()) => -28, // ENOSPC
                Some(s) => {
                    // SAFETY: `cap` writable bytes, checked above.
                    unsafe { std::ptr::copy_nonoverlapping(s.data.as_ptr(), dst, s.data.len()) };
                    s.data.len() as i64
                }
            })
        })
    }
}

gfn! {
    /// `int64_t andruna_extractor_picture(uint64_t, void* dst, uint64_t
    /// cap)`: copies the picture decoded last, rows of R, G, B, A; its
    /// length, `-ENOSPC` when it does not fit, `-ENODATA` without one. It
    /// can be copied once.
    ///
    /// # Safety
    ///
    /// `dst` has `cap` writable bytes.
    pub unsafe fn extractor_picture(h: u64, dst: *mut u8, cap: u64) -> i64 {
        guard(i64::from(errno::EIO), || {
            let Some(x) = extractor(h) else {
                return i64::from(errno::EINVAL);
            };
            let n = x.with_picture(|p| {
                if p.rgba.is_empty() {
                    return i64::from(errno::ENODATA);
                }
                if p.rgba.len() as u64 > cap || dst.is_null() {
                    return i64::from(errno::ENOSPC);
                }
                // SAFETY: `cap` writable bytes, checked above.
                unsafe { std::ptr::copy_nonoverlapping(p.rgba.as_ptr(), dst, p.rgba.len()) };
                p.rgba.len() as i64
            });
            if n > 0 {
                x.drop_picture();
            }
            n
        })
    }
}

gfn! {
    /// `int32_t andruna_extractor_close(uint64_t)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn extractor_close(h: u64) -> i32 {
        guard(errno::EIO, || {
            let x = EXTRACTORS.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(&h));
            if x.is_some() { 0 } else { errno::EINVAL }
        })
    }
}

fn put_str(dst: &mut [u8], s: &str) {
    let n = s.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&s.as_bytes()[..n]);
}

gfn! {
    /// `int32_t andruna_codec_count(void)`: the decoders this PC has.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn codec_count() -> i32 {
        guard(0, || codecs::list().len() as i32)
    }
}

gfn! {
    /// `int32_t andruna_codec_info(int32_t index, struct andruna_codec_info*)`.
    ///
    /// # Safety
    ///
    /// `out` is valid.
    pub unsafe fn codec_info(index: i32, out: *mut CodecInfoC) -> i32 {
        guard(errno::EIO, || {
            let Some(c) = usize::try_from(index).ok().and_then(|i| codecs::list().get(i)) else {
                return errno::EINVAL;
            };
            if out.is_null() {
                return errno::EINVAL;
            }
            let mut v = CodecInfoC {
                size: size_of::<CodecInfoC>() as u32,
                flags: (FLAG_SOFTWARE_ONLY | if c.encoder { FLAG_ENCODER } else { 0 }) as u32,
                video: u32::from(c.video),
                profile_count: c.profiles.len().min(16) as u32,
                name: [0; 64],
                mime: [0; 32],
                profiles: [[0; 2]; 16],
            };
            put_str(&mut v.name, &c.name);
            put_str(&mut v.mime, c.mime);
            for (k, (p, l)) in c.profiles.iter().take(16).enumerate() {
                v.profiles[k] = [*p, *l];
            }
            // SAFETY: valid out pointer.
            unsafe { *out = v };
            0
        })
    }
}

gfn! {
    /// `int32_t andruna_codec_caps(int32_t index, uint8_t* out, uint32_t
    /// cap)`: the capability details (string values) as a format.
    ///
    /// # Safety
    ///
    /// `out` has `cap` writable bytes.
    pub unsafe fn codec_caps(index: i32, out: *mut u8, cap: u32) -> i32 {
        guard(errno::EIO, || {
            let Some(c) = usize::try_from(index).ok().and_then(|i| codecs::list().get(i)) else {
                return errno::EINVAL;
            };
            let mut f = Format::new();
            for (k, v) in &c.caps {
                f.set_str(k, v);
            }
            // SAFETY: `out` has `cap` writable bytes (this function's contract).
            unsafe { copy_out(&f.encode(), out, cap) }
        })
    }
}

gfn! {
    /// `int32_t andruna_codec_create(const char* name_or_type, uint32_t
    /// flags, uint64_t* handle)`: `-ENOENT` when no codec has the name or
    /// decodes the type, `-EIO` when it cannot be made.
    ///
    /// # Safety
    ///
    /// `name` is a C string; `handle` is valid.
    pub unsafe fn codec_create(name: *const c_char, flags: u32, handle: *mut u64) -> i32 {
        guard(errno::EIO, || {
            if name.is_null() || handle.is_null() {
                return errno::EINVAL;
            }
            // SAFETY: a C string from the caller.
            let n = unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned();
            match Codec::create(&n, flags & 1 != 0, flags & 2 != 0) {
                Ok(c) => {
                    let h = NEXT.fetch_add(1, Ordering::Relaxed);
                    CODECS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(h, Arc::new(c));
                    // SAFETY: valid out pointer.
                    unsafe { *handle = h };
                    0
                }
                Err(e) => e,
            }
        })
    }
}

gfn! {
    /// `int32_t andruna_codec_name(uint64_t, char* out, uint32_t cap)`.
    ///
    /// # Safety
    ///
    /// `out` has `cap` writable bytes.
    pub unsafe fn codec_name(h: u64, out: *mut u8, cap: u32) -> i32 {
        guard(errno::EIO, || match codec(h) {
            Some(c) => {
                let mut v = c.info.name.as_bytes().to_vec();
                v.push(0);
                // SAFETY: `out` has `cap` writable bytes (this function's contract).
                unsafe { copy_out(&v, out, cap) }
            }
            None => errno::EINVAL,
        })
    }
}

gfn! {
    /// `int32_t andruna_codec_configure(uint64_t, const uint8_t* format,
    /// uint32_t bytes)`.
    ///
    /// # Safety
    ///
    /// `format` holds `bytes` bytes.
    pub unsafe fn codec_configure(h: u64, fmt: *const u8, bytes: u32) -> i32 {
        guard(errno::EIO, || {
            let Some(c) = codec(h) else {
                return errno::EINVAL;
            };
            let b = if fmt.is_null() {
                &[][..]
            } else {
                // SAFETY: the caller passes `bytes` readable bytes.
                unsafe { std::slice::from_raw_parts(fmt, bytes as usize) }
            };
            let Some(f) = Format::decode(b) else {
                return errno::EINVAL;
            };
            match c.configure(f) {
                Ok(_) => 0,
                Err(e) => e,
            }
        })
    }
}

gfn! {
    /// `int32_t andruna_codec_format(uint64_t, int32_t input, uint8_t* out,
    /// uint32_t cap)`: the input or output format's length (copied when it
    /// fits).
    ///
    /// # Safety
    ///
    /// `out` has `cap` writable bytes.
    pub unsafe fn codec_format(h: u64, input: i32, out: *mut u8, cap: u32) -> i32 {
        guard(errno::EIO, || match codec(h) {
            Some(c) => {
                let f = if input != 0 { c.input_format() } else { c.output_format() };
                // SAFETY: `out` has `cap` writable bytes (this function's contract).
                unsafe { copy_out(&f.encode(), out, cap) }
            }
            None => errno::EINVAL,
        })
    }
}

gfn! {
    /// `int32_t andruna_codec_queue(uint64_t, const void* data, uint32_t
    /// bytes, int64_t time_us, uint32_t flags)`: the inputs not yet decoded.
    ///
    /// # Safety
    ///
    /// `data` holds `bytes` bytes.
    pub unsafe fn codec_queue(h: u64, data: *const u8, bytes: u32, time_us: i64, flags: u32) -> i32 {
        guard(errno::EIO, || {
            let Some(c) = codec(h) else {
                return errno::EINVAL;
            };
            let v = if data.is_null() || bytes == 0 {
                Vec::new()
            } else {
                // SAFETY: the caller passes `bytes` readable bytes.
                unsafe { std::slice::from_raw_parts(data, bytes as usize) }.to_vec()
            };
            match c.queue(v, time_us, flags as i32) {
                Ok(n) => n.min(i32::MAX as usize) as i32,
                Err(e) => e,
            }
        })
    }
}

gfn! {
    /// `int32_t andruna_codec_dequeue(uint64_t, void* dst, uint32_t cap,
    /// int64_t timeout_us, struct andruna_codec_buffer*)`: 1 a buffer
    /// (copied to `dst`), 2 the output format changed, 0 nothing yet,
    /// `-ENOSPC` when the buffer does not fit (`b->bytes` says how much it
    /// needs; it stays first), another negative errno on a codec error.
    ///
    /// # Safety
    ///
    /// `dst` has `cap` writable bytes; `b` is valid.
    pub unsafe fn codec_dequeue(h: u64, dst: *mut u8, cap: u32, timeout_us: i64, b: *mut CodecBuffer) -> i32 {
        guard(errno::EIO, || {
            let Some(c) = codec(h) else {
                return errno::EINVAL;
            };
            if b.is_null() {
                return errno::EINVAL;
            }
            let t = Duration::from_micros(timeout_us.max(0) as u64);
            match c.dequeue(t) {
                Ok(None) => 0,
                Ok(Some(Out::FormatChanged(_))) => 2,
                Ok(Some(Out::Frame { data, time_us, flags })) => {
                    let v = CodecBuffer {
                        size: size_of::<CodecBuffer>() as u32,
                        flags: flags as u32,
                        time_us,
                        bytes: data.len() as u32,
                        reserved: 0,
                    };
                    // SAFETY: valid out pointer.
                    unsafe { *b = v };
                    if data.len() > cap as usize || (dst.is_null() && !data.is_empty()) {
                        c.unget(Out::Frame { data, time_us, flags });
                        return -28; // ENOSPC
                    }
                    // SAFETY: `cap` writable bytes, checked above.
                    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
                    1
                }
                Err(e) => e,
            }
        })
    }
}

gfn! {
    /// `int32_t andruna_codec_status(uint64_t, uint32_t* pending, uint32_t*
    /// ready)`: inputs not yet decoded, outputs waiting.
    ///
    /// # Safety
    ///
    /// The pointers are valid or null.
    pub unsafe fn codec_status(h: u64, pending: *mut u32, ready: *mut u32) -> i32 {
        guard(errno::EIO, || {
            let Some(c) = codec(h) else {
                return errno::EINVAL;
            };
            // SAFETY: valid or null out pointers.
            unsafe {
                if !pending.is_null() {
                    *pending = c.pending() as u32;
                }
                if !ready.is_null() {
                    *ready = c.ready() as u32;
                }
            }
            0
        })
    }
}

gfn! {
    /// `int32_t andruna_codec_parameters(uint64_t, const uint8_t* format,
    /// uint32_t bytes)`: MediaCodec.setParameters.
    ///
    /// # Safety
    ///
    /// `format` holds `bytes` bytes.
    pub unsafe fn codec_parameters(h: u64, format: *const u8, bytes: u32) -> i32 {
        guard(errno::EIO, || {
            let Some(c) = codec(h) else {
                return errno::EINVAL;
            };
            if format.is_null() {
                return errno::EINVAL;
            }
            // SAFETY: the caller passes `bytes` readable bytes.
            let b = unsafe { std::slice::from_raw_parts(format, bytes as usize) };
            match Format::decode(b) {
                Some(f) => {
                    c.set_parameters(f);
                    0
                }
                None => errno::EINVAL,
            }
        })
    }
}

gfn! {
    /// `int32_t andruna_codec_flush(uint64_t)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn codec_flush(h: u64) -> i32 {
        guard(errno::EIO, || match codec(h) {
            Some(c) => {
                c.flush();
                0
            }
            None => errno::EINVAL,
        })
    }
}

gfn! {
    /// `int32_t andruna_codec_close(uint64_t)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn codec_close(h: u64) -> i32 {
        guard(errno::EIO, || {
            let c = CODECS.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(&h));
            if c.is_some() { 0 } else { errno::EINVAL }
        })
    }
}

gfn! {
    /// `int32_t andruna_media_nv12_to_rgba(const void* src, uint64_t bytes,
    /// const struct andruna_nv12*, uint32_t x, uint32_t y, uint32_t w,
    /// uint32_t h, void* dst, uint32_t dst_stride)`: the rectangle as RGBA
    /// rows of `dst_stride` pixels.
    ///
    /// # Safety
    ///
    /// `src` holds `bytes` bytes; `dst` has room for `h` rows.
    pub unsafe fn media_nv12_to_rgba(src: *const u8, bytes: u64, l: *const Nv12C, x: u32, y: u32, w: u32, h: u32, dst: *mut u8, dst_stride: u32) -> i32 {
        guard(errno::EIO, || {
            if src.is_null() || l.is_null() || dst.is_null() || w == 0 || h == 0 {
                return errno::EINVAL;
            }
            // SAFETY: the caller's struct and buffers, of the sizes given.
            let (lay, s, d) = unsafe {
                let lay = *l;
                let s = std::slice::from_raw_parts(src, bytes as usize);
                let d = std::slice::from_raw_parts_mut(dst, (dst_stride as usize * (h as usize - 1) + w as usize) * 4);
                (lay, s, d)
            };
            let n = Nv12 {
                width: lay.width,
                height: lay.height,
                stride: lay.stride,
                slice_height: lay.slice_height,
                bt709: lay.flags & 1 != 0,
                full_range: lay.flags & 2 != 0,
            };
            if yuv::nv12_to_rgba(s, &n, (x, y, w, h), d, dst_stride) { 0 } else { errno::EINVAL }
        })
    }
}

gfn! {
    /// `int32_t andruna_media_rgb_to_nv12(const void* src, const struct
    /// andruna_rgb*, void* dst, uint64_t bytes, const struct
    /// andruna_nv12*)`: a graphic buffer's picture as an encoder's input;
    /// `-EOPNOTSUPP` for a format not read here.
    ///
    /// # Safety
    ///
    /// `src` holds the picture's rows, `dst` has `bytes` writable bytes.
    pub unsafe fn media_rgb_to_nv12(src: *const u8, i: *const RgbC, dst: *mut u8, bytes: u64, o: *const Nv12C) -> i32 {
        guard(errno::EIO, || {
            if src.is_null() || i.is_null() || dst.is_null() || o.is_null() {
                return errno::EINVAL;
            }
            // SAFETY: the caller's structs.
            let (i, o) = unsafe { (*i, *o) };
            // HAL_PIXEL_FORMAT_*.
            let (format, pixel) = match i.format {
                1 | 2 => (Rgb::Rgba, 4),
                4 => (Rgb::Rgb565, 2),
                5 => (Rgb::Bgra, 4),
                _ => return errno::EOPNOTSUPP,
            };
            let (w, h, stride) = (i.width as usize, i.height as usize, i.stride as usize);
            if w == 0 || h == 0 || stride < w * pixel {
                return errno::EINVAL;
            }
            // SAFETY: the picture's rows, the last without its padding, and
            // the caller's buffer.
            let (s, d) = unsafe {
                let s = std::slice::from_raw_parts(src, stride * (h - 1) + w * pixel);
                (s, std::slice::from_raw_parts_mut(dst, bytes as usize))
            };
            let flip = Flip {
                horizontal: i.transform & 1 != 0,
                vertical: i.transform & 2 != 0,
                rotate: i.transform & 4 != 0,
            };
            let l = Nv12 {
                width: o.width,
                height: o.height,
                stride: o.stride,
                slice_height: o.slice_height,
                bt709: o.flags & 1 != 0,
                full_range: o.flags & 2 != 0,
            };
            if yuv::rgb_to_nv12(s, (w, h, stride), format, flip, d, &l) { 0 } else { errno::EINVAL }
        })
    }
}

/// The host symbols of this module.
pub fn symbols() -> Vec<(&'static str, u64)> {
    vec![
        ("andruna_extractor_create", extractor_create as usize as u64),
        ("andruna_extractor_call", extractor_call as usize as u64),
        ("andruna_extractor_supply", extractor_supply as usize as u64),
        (
            "andruna_extractor_track_count",
            extractor_track_count as usize as u64,
        ),
        ("andruna_extractor_format", extractor_format as usize as u64),
        ("andruna_extractor_sample", extractor_sample as usize as u64),
        (
            "andruna_extractor_sample_data",
            extractor_sample_data as usize as u64,
        ),
        (
            "andruna_extractor_picture",
            extractor_picture as usize as u64,
        ),
        ("andruna_extractor_close", extractor_close as usize as u64),
        ("andruna_codec_count", codec_count as usize as u64),
        ("andruna_codec_info", codec_info as usize as u64),
        ("andruna_codec_caps", codec_caps as usize as u64),
        ("andruna_codec_create", codec_create as usize as u64),
        ("andruna_codec_name", codec_name as usize as u64),
        ("andruna_codec_configure", codec_configure as usize as u64),
        ("andruna_codec_format", codec_format as usize as u64),
        ("andruna_codec_queue", codec_queue as usize as u64),
        ("andruna_codec_dequeue", codec_dequeue as usize as u64),
        ("andruna_codec_status", codec_status as usize as u64),
        ("andruna_codec_flush", codec_flush as usize as u64),
        ("andruna_codec_parameters", codec_parameters as usize as u64),
        ("andruna_codec_close", codec_close as usize as u64),
        (
            "andruna_media_nv12_to_rgba",
            media_nv12_to_rgba as usize as u64,
        ),
        (
            "andruna_media_rgb_to_nv12",
            media_rgb_to_nv12 as usize as u64,
        ),
    ]
}
