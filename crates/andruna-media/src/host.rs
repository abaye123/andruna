//! The host functions guest code calls (`aosp/guest/media/andruna_audio.h`
//! declares them weak; andruna-linker binds them from its host table).
//!
//! Every function uses the guest convention, catches panics, and reports
//! errors as negative errno values. Streams are named by handles (never
//! 0); a closed handle fails with `-EINVAL`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use andruna_linker::host::guard;

use crate::errno;
use crate::format::Encoding;
use crate::remote::RemoteStream;
use crate::stream::{Config, Direction, Info, Status, Stream};

/// A stream of guest code: output in this process, capture through sysd
/// ([`crate::remote`]).
pub enum AnyStream {
    Local(Stream),
    Remote(RemoteStream),
}

impl AnyStream {
    pub fn info(&self) -> Info {
        match self {
            Self::Local(s) => s.info(),
            Self::Remote(s) => s.info(),
        }
    }
    pub fn frame_bytes(&self) -> usize {
        match self {
            Self::Local(s) => s.frame_bytes(),
            Self::Remote(s) => s.frame_bytes(),
        }
    }
    pub fn start(&self) -> i32 {
        match self {
            Self::Local(s) => s.start(),
            Self::Remote(s) => s.start(),
        }
    }
    pub fn pause(&self) {
        match self {
            Self::Local(s) => s.pause(),
            Self::Remote(s) => s.stop(),
        }
    }
    pub fn stop(&self) {
        match self {
            Self::Local(s) => s.stop(),
            Self::Remote(s) => s.stop(),
        }
    }
    pub fn stop_now(&self) {
        match self {
            Self::Local(s) => s.stop_now(),
            Self::Remote(s) => s.stop(),
        }
    }
    pub fn flush(&self) -> i32 {
        match self {
            Self::Local(s) => s.flush(),
            Self::Remote(s) => s.flush(),
        }
    }
    pub fn set_gain(&self, left: f32, right: f32) {
        if let Self::Local(s) = self {
            s.set_gain(left, right);
        }
    }
    pub fn set_rate(&self, speed: f32, pitch: f32) -> i32 {
        match self {
            Self::Local(s) => s.set_rate(speed, pitch),
            Self::Remote(_) => errno::EINVAL,
        }
    }
    pub fn set_threshold(&self, frames: u32) -> u32 {
        match self {
            Self::Local(s) => s.set_threshold(frames),
            Self::Remote(s) => s.set_threshold(frames),
        }
    }
    pub fn status(&self) -> Status {
        match self {
            Self::Local(s) => s.status(),
            Self::Remote(s) => s.status(),
        }
    }
    pub fn write(&self, src: &[u8], timeout: Option<Duration>) -> Result<usize, i32> {
        match self {
            Self::Local(s) => s.write(src, timeout),
            Self::Remote(_) => Err(errno::EINVAL),
        }
    }
    pub fn read(&self, dst: &mut [u8], timeout: Option<Duration>) -> Result<usize, i32> {
        match self {
            Self::Local(s) => s.read(dst, timeout),
            Self::Remote(s) => s.read(dst, timeout),
        }
    }
    pub fn wait(&self, frames: u32, timeout: Duration) -> Result<u32, i32> {
        match self {
            Self::Local(s) => s.wait(frames, timeout),
            Self::Remote(s) => s.wait(frames, timeout),
        }
    }
    pub fn shutdown(&self) {
        match self {
            Self::Local(s) => s.shutdown(),
            Self::Remote(s) => s.shutdown(),
        }
    }
}

/// `struct andruna_audio_config`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AudioConfig {
    pub size: u32,
    pub direction: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub encoding: u32,
    pub capacity_frames: u32,
    pub flags: u32,
}

/// `config.flags`: the engine's smallest period.
pub const FLAG_LOW_LATENCY: u32 = 1;
/// `config.flags`: disconnect when the endpoint changes.
pub const FLAG_DISCONNECT: u32 = 2;

/// `struct andruna_audio_info`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AudioInfo {
    pub size: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub capacity_frames: u32,
    pub burst_frames: u32,
    pub device_rate: u32,
    pub latency_frames: u32,
    pub device_id: u32,
    pub flags: u32,
}

/// `struct andruna_audio_status`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AudioStatus {
    pub size: u32,
    pub state: i32,
    pub written: u64,
    pub read: u64,
    pub position: u64,
    pub position_ns: i64,
    pub underruns: u32,
    pub device_id: u32,
    pub disconnected: u32,
    pub buffer_frames: u32,
    pub queued_frames: u32,
    pub reserved: u32,
}

/// `struct andruna_audio_device`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AudioDevice {
    pub size: u32,
    pub id: u32,
    pub input: u32,
    pub kind: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub is_default: u32,
    pub name: [u8; 128],
}

/// `struct andruna_audio_pcm`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AudioPcm {
    pub size: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub reserved: u32,
    pub frames: u64,
    pub data: *const i16,
    pub token: u64,
}

const _: () = {
    assert!(size_of::<AudioPcm>() == 40);
    assert!(std::mem::offset_of!(AudioPcm, data) == 24);
    assert!(size_of::<AudioConfig>() == 28);
    assert!(size_of::<AudioInfo>() == 36);
    assert!(size_of::<AudioStatus>() == 64);
    assert!(std::mem::offset_of!(AudioStatus, written) == 8);
    assert!(std::mem::offset_of!(AudioStatus, position_ns) == 32);
    assert!(std::mem::offset_of!(AudioStatus, underruns) == 40);
    assert!(size_of::<AudioDevice>() == 156);
    assert!(std::mem::offset_of!(AudioDevice, name) == 28);
};

static NEXT: AtomicU64 = AtomicU64::new(1);
static STREAMS: Mutex<Option<HashMap<u64, Arc<AnyStream>>>> = Mutex::new(None);

fn get(h: u64) -> Option<Arc<AnyStream>> {
    STREAMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(&h)
        .cloned()
}

fn timeout(ns: i64) -> Option<Duration> {
    (ns >= 0).then(|| Duration::from_nanos(ns as u64))
}

/// Opens a stream (the host side of `andruna_audio_open`).
pub fn open(c: &AudioConfig) -> Result<(u64, AudioInfo), i32> {
    let direction = match c.direction {
        0 => Direction::Output,
        // Capture runs in sysd, after the RECORD_AUDIO check (ADR 0134):
        // the container does not keep a process from capturing (ADR 0114).
        1 => Direction::Input,
        // Loopback (what other programs play) is never given.
        2 => return Err(errno::EACCES),
        _ => return Err(errno::EINVAL),
    };
    let encoding = Encoding::from_u32(c.encoding).ok_or(errno::EINVAL)?;
    let cfg = Config {
        direction,
        rate: c.sample_rate,
        channels: c.channels,
        encoding,
        capacity_frames: c.capacity_frames,
        low_latency: c.flags & FLAG_LOW_LATENCY != 0,
        disconnect_on_change: c.flags & FLAG_DISCONNECT != 0,
    };
    let s = match direction {
        Direction::Input => AnyStream::Remote(RemoteStream::open(&cfg)?),
        _ => AnyStream::Local(Stream::open(cfg)?),
    };
    let i = s.info();
    let info = AudioInfo {
        size: size_of::<AudioInfo>() as u32,
        sample_rate: i.rate,
        channels: i.channels,
        capacity_frames: i.capacity_frames,
        burst_frames: i.burst_frames,
        device_rate: i.device_rate,
        latency_frames: i.latency_frames,
        device_id: i.device_id,
        flags: u32::from(i.low_latency),
    };
    let h = NEXT.fetch_add(1, Ordering::Relaxed);
    STREAMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(h, Arc::new(s));
    Ok((h, info))
}

gfn! {
    /// `int32_t andruna_audio_open(const struct andruna_audio_config*,
    /// struct andruna_audio_info*, uint64_t* handle)`.
    ///
    /// # Safety
    ///
    /// The pointers are valid for their structs (`info` may be null).
    pub unsafe fn audio_open(cfg: *const AudioConfig, info: *mut AudioInfo, handle: *mut u64) -> i32 {
        guard(errno::EIO, || {
            if cfg.is_null() || handle.is_null() {
                return errno::EINVAL;
            }
            // SAFETY: the caller passes a valid config.
            let c = unsafe { *cfg };
            match open(&c) {
                Ok((h, i)) => {
                    // SAFETY: the caller passes valid out pointers.
                    unsafe {
                        if !info.is_null() {
                            *info = i;
                        }
                        *handle = h;
                    }
                    0
                }
                Err(e) => e,
            }
        })
    }
}

gfn! {
    /// `int32_t andruna_audio_close(uint64_t handle)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn audio_close(h: u64) -> i32 {
        guard(errno::EIO, || {
            let s = STREAMS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
                .and_then(|m| m.remove(&h));
            match s {
                Some(s) => {
                    s.shutdown();
                    0
                }
                None => errno::EINVAL,
            }
        })
    }
}

macro_rules! command {
    ($(#[$m:meta])* $name:ident, $s:ident => $body:expr) => {
        gfn! {
            $(#[$m])*
            ///
            /// # Safety
            ///
            /// None beyond the guest convention.
            pub unsafe fn $name(h: u64) -> i32 {
                guard(errno::EIO, || match get(h) {
                    Some($s) => $body,
                    None => errno::EINVAL,
                })
            }
        }
    };
}

command!(
    /// `int32_t andruna_audio_start(uint64_t)`.
    audio_start, s => s.start()
);
command!(
    /// `int32_t andruna_audio_pause(uint64_t)`.
    audio_pause, s => { s.pause(); 0 }
);
command!(
    /// `int32_t andruna_audio_stop(uint64_t)`: output plays what is queued.
    audio_stop, s => { s.stop(); 0 }
);
command!(
    /// `int32_t andruna_audio_stop_now(uint64_t)`.
    audio_stop_now, s => { s.stop_now(); 0 }
);
command!(
    /// `int32_t andruna_audio_flush(uint64_t)`.
    audio_flush, s => s.flush()
);

gfn! {
    /// `int64_t andruna_audio_write(uint64_t, const void*, uint32_t frames,
    /// int64_t timeout_ns)`: frames queued (timeout < 0: wait for all).
    ///
    /// # Safety
    ///
    /// `data` holds `frames` frames of the stream's format.
    pub unsafe fn audio_write(h: u64, data: *const c_void, frames: u32, timeout_ns: i64) -> i64 {
        guard(i64::from(errno::EIO), || {
            let Some(s) = get(h) else {
                return i64::from(errno::EINVAL);
            };
            if frames == 0 {
                return 0;
            }
            if data.is_null() {
                return i64::from(errno::EINVAL);
            }
            // SAFETY: the caller passes `frames` frames.
            let src = unsafe { std::slice::from_raw_parts(data as *const u8, frames as usize * s.frame_bytes()) };
            match s.write(src, timeout(timeout_ns)) {
                Ok(n) => n as i64,
                Err(e) => i64::from(e),
            }
        })
    }
}

gfn! {
    /// `int64_t andruna_audio_read(uint64_t, void*, uint32_t frames,
    /// int64_t timeout_ns)`: frames read.
    ///
    /// # Safety
    ///
    /// `data` has room for `frames` frames of the stream's format.
    pub unsafe fn audio_read(h: u64, data: *mut c_void, frames: u32, timeout_ns: i64) -> i64 {
        guard(i64::from(errno::EIO), || {
            let Some(s) = get(h) else {
                return i64::from(errno::EINVAL);
            };
            if frames == 0 {
                return 0;
            }
            if data.is_null() {
                return i64::from(errno::EINVAL);
            }
            // SAFETY: the caller passes room for `frames` frames.
            let dst = unsafe { std::slice::from_raw_parts_mut(data as *mut u8, frames as usize * s.frame_bytes()) };
            match s.read(dst, timeout(timeout_ns)) {
                Ok(n) => n as i64,
                Err(e) => i64::from(e),
            }
        })
    }
}

gfn! {
    /// `int64_t andruna_audio_wait(uint64_t, uint32_t frames, int64_t
    /// timeout_ns)`: frames that can be written (output) or read (input).
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn audio_wait(h: u64, frames: u32, timeout_ns: i64) -> i64 {
        guard(i64::from(errno::EIO), || {
            let Some(s) = get(h) else {
                return i64::from(errno::EINVAL);
            };
            let t = timeout(timeout_ns).unwrap_or(Duration::from_secs(3600));
            match s.wait(frames, t) {
                Ok(n) => i64::from(n),
                Err(e) => i64::from(e),
            }
        })
    }
}

gfn! {
    /// `int32_t andruna_audio_status(uint64_t, struct andruna_audio_status*)`.
    ///
    /// # Safety
    ///
    /// `out` is valid for the struct.
    pub unsafe fn audio_status(h: u64, out: *mut AudioStatus) -> i32 {
        guard(errno::EIO, || {
            let Some(s) = get(h) else {
                return errno::EINVAL;
            };
            if out.is_null() {
                return errno::EINVAL;
            }
            let st = s.status();
            let v = AudioStatus {
                size: size_of::<AudioStatus>() as u32,
                state: st.state,
                written: st.written,
                read: st.read,
                position: st.position,
                position_ns: st.position_ns,
                underruns: st.underruns,
                device_id: st.device_id,
                disconnected: u32::from(st.disconnected),
                buffer_frames: st.buffer_frames,
                queued_frames: st.queued_frames,
                reserved: 0,
            };
            // SAFETY: the caller passes a valid out pointer.
            unsafe { *out = v };
            0
        })
    }
}

gfn! {
    /// `int32_t andruna_audio_set_volume(uint64_t, float left, float right)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn audio_set_volume(h: u64, left: f32, right: f32) -> i32 {
        guard(errno::EIO, || match get(h) {
            Some(s) => {
                s.set_gain(left, right);
                0
            }
            None => errno::EINVAL,
        })
    }
}

gfn! {
    /// `int32_t andruna_audio_set_rate(uint64_t, float speed, float pitch)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn audio_set_rate(h: u64, speed: f32, pitch: f32) -> i32 {
        guard(errno::EIO, || {
            get(h).map_or(errno::EINVAL, |s| s.set_rate(speed, pitch))
        })
    }
}

gfn! {
    /// `int32_t andruna_audio_set_buffer(uint64_t, uint32_t frames)`: the
    /// frames the writer may queue; returns the value set.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn audio_set_buffer(h: u64, frames: u32) -> i32 {
        guard(errno::EIO, || match get(h) {
            Some(s) => s.set_threshold(frames) as i32,
            None => errno::EINVAL,
        })
    }
}

gfn! {
    /// `int32_t andruna_audio_devices(struct andruna_audio_device*, uint32_t
    /// max)`: the active endpoints (outputs first); returns how many there
    /// are (more than `max` when they do not all fit).
    ///
    /// # Safety
    ///
    /// `out` has room for `max` structs (or is null with `max` 0).
    pub unsafe fn audio_devices(out: *mut AudioDevice, max: u32) -> i32 {
        guard(errno::EIO, || {
            let l = crate::devices::list();
            for (k, d) in l.iter().enumerate().take(max as usize) {
                let mut name = [0u8; 128];
                let b = truncate_utf8(&d.name, 127);
                name[..b.len()].copy_from_slice(b);
                let v = AudioDevice {
                    size: size_of::<AudioDevice>() as u32,
                    id: d.id,
                    input: u32::from(d.input),
                    kind: d.kind as u32,
                    sample_rate: d.rate,
                    channels: u32::from(d.channels),
                    is_default: u32::from(d.is_default),
                    name,
                };
                // SAFETY: k < max, within the caller's array.
                unsafe { *out.add(k) = v };
            }
            l.len() as i32
        })
    }
}

fn truncate_utf8(s: &str, max: usize) -> &[u8] {
    let mut n = s.len().min(max);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s.as_bytes()[..n]
}

gfn! {
    /// `uint32_t andruna_audio_generation(void)`: changes when an endpoint
    /// is added, removed, or the default changes.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn audio_generation() -> u32 {
        guard(0, crate::devices::generation)
    }
}

gfn! {
    /// `int32_t andruna_audio_volume(int32_t which, int32_t set_permille,
    /// int32_t set_mute, int32_t* permille, int32_t* mute)`: `which` 0 is
    /// the default output's master volume, 1 this app's session (its entry
    /// in the volume mixer); `set_*` < 0 leaves a value as it is.
    ///
    /// # Safety
    ///
    /// The out pointers are valid or null.
    pub unsafe fn audio_volume(which: i32, set_permille: i32, set_mute: i32, permille: *mut i32, mute: *mut i32) -> i32 {
        guard(errno::EIO, || {
            let level = (set_permille >= 0).then(|| set_permille.min(1000) as f32 / 1000.0);
            let m = (set_mute >= 0).then_some(set_mute != 0);
            let r = match which {
                0 => crate::devices::master(level, m),
                1 => {
                    let set = if level.is_some() || m.is_some() {
                        let (l0, m0) = crate::devices::session(None).unwrap_or((1.0, false));
                        Some((level.unwrap_or(l0), m.unwrap_or(m0)))
                    } else {
                        None
                    };
                    crate::devices::session(set)
                }
                _ => return errno::EINVAL,
            };
            let Some((l, mu)) = r else {
                return errno::ENODEV;
            };
            // SAFETY: the caller passes valid or null out pointers.
            unsafe {
                if !permille.is_null() {
                    *permille = (l * 1000.0).round() as i32;
                }
                if !mute.is_null() {
                    *mute = i32::from(mu);
                }
            }
            0
        })
    }
}

static PCM: Mutex<Option<HashMap<u64, Vec<i16>>>> = Mutex::new(None);

gfn! {
    /// `int32_t andruna_audio_decode(const void* data, uint64_t bytes,
    /// uint64_t max_frames, struct andruna_audio_pcm* out)`: decodes a whole
    /// sound file to interleaved 16-bit PCM. `out->data` stays valid until
    /// `andruna_audio_pcm_free(out->token)`.
    ///
    /// # Safety
    ///
    /// `data` holds `bytes` bytes; `out` is valid for the struct.
    pub unsafe fn audio_decode(data: *const u8, bytes: u64, max_frames: u64, out: *mut AudioPcm) -> i32 {
        guard(errno::EIO, || {
            if data.is_null() || out.is_null() || bytes == 0 {
                return errno::EINVAL;
            }
            // SAFETY: the caller passes `bytes` readable bytes.
            let src = unsafe { std::slice::from_raw_parts(data, bytes as usize) }.to_vec();
            match crate::decode::decode(src, max_frames) {
                Ok(p) => {
                    let token = NEXT.fetch_add(1, Ordering::Relaxed);
                    let v = AudioPcm {
                        size: size_of::<AudioPcm>() as u32,
                        sample_rate: p.rate,
                        channels: p.channels,
                        reserved: 0,
                        frames: (p.samples.len() / p.channels as usize) as u64,
                        data: p.samples.as_ptr(),
                        token,
                    };
                    // The Vec's buffer does not move when the Vec does.
                    PCM.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_or_insert_with(HashMap::new)
                        .insert(token, p.samples);
                    // SAFETY: the caller passes a valid out pointer.
                    unsafe { *out = v };
                    0
                }
                Err(e) => e,
            }
        })
    }
}

gfn! {
    /// `void andruna_audio_pcm_free(uint64_t token)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn audio_pcm_free(token: u64) {
        guard((), || {
            if let Some(m) = PCM.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                m.remove(&token);
            }
        })
    }
}

gfn! {
    /// `uint32_t andruna_audio_volume_wait(uint32_t seen, int64_t
    /// timeout_ns)`: waits until the default output's volume or mute
    /// changes after generation `seen` (Windows' endpoint volume
    /// notification), up to the time-out; returns the current generation
    /// (`seen` 0 returns it at once).
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn audio_volume_wait(seen: u32, timeout_ns: i64) -> u32 {
        guard(0, || {
            let t = if seen == 0 {
                Duration::ZERO
            } else {
                Duration::from_nanos(timeout_ns.max(0) as u64)
            };
            crate::devices::wait_volume(seen, t)
        })
    }
}

/// The host symbols this crate gives guest code.
pub fn symbols() -> Vec<(&'static str, u64)> {
    vec![
        ("andruna_audio_open", audio_open as usize as u64),
        ("andruna_audio_close", audio_close as usize as u64),
        ("andruna_audio_start", audio_start as usize as u64),
        ("andruna_audio_pause", audio_pause as usize as u64),
        ("andruna_audio_stop", audio_stop as usize as u64),
        ("andruna_audio_stop_now", audio_stop_now as usize as u64),
        ("andruna_audio_flush", audio_flush as usize as u64),
        ("andruna_audio_write", audio_write as usize as u64),
        ("andruna_audio_read", audio_read as usize as u64),
        ("andruna_audio_wait", audio_wait as usize as u64),
        ("andruna_audio_status", audio_status as usize as u64),
        ("andruna_audio_set_volume", audio_set_volume as usize as u64),
        ("andruna_audio_set_rate", audio_set_rate as usize as u64),
        ("andruna_audio_set_buffer", audio_set_buffer as usize as u64),
        ("andruna_audio_devices", audio_devices as usize as u64),
        ("andruna_audio_generation", audio_generation as usize as u64),
        ("andruna_audio_volume", audio_volume as usize as u64),
        (
            "andruna_audio_volume_wait",
            audio_volume_wait as usize as u64,
        ),
        ("andruna_audio_decode", audio_decode as usize as u64),
        ("andruna_audio_pcm_free", audio_pcm_free as usize as u64),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    /// Without sysd's capture channel input is refused, and loopback
    /// always is.
    fn guest_capture_without_the_channel_is_refused() {
        for d in [1, 2] {
            let c = AudioConfig {
                size: size_of::<AudioConfig>() as u32,
                direction: d,
                sample_rate: 48_000,
                channels: 1,
                encoding: 1,
                capacity_frames: 0,
                flags: 0,
            };
            assert_eq!(open(&c).err(), Some(errno::EACCES));
        }
    }
}
