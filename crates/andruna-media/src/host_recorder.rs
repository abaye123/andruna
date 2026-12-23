//! MediaRecorder's host functions (`aosp/guest/media/andruna_recorder.h`
//! declares them weak; andruna-linker binds them from its host table).
//! See [`crate::recorder`]. Every function uses the guest convention,
//! catches panics, and reports errors as negative errno values; recorders
//! are named by handles (never 0).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use andruna_linker::host::guard;

use crate::errno;
use crate::mformat::Format;
use crate::movie::VideoConfig;
use crate::recorder::{Recorder, RecorderConfig};

/// `struct andruna_recorder_config`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RecorderConfigC {
    pub size: u32,
    pub output_format: u32,
    pub audio_encoder: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub bit_rate: u32,
    pub max_duration_ms: i64,
    pub max_file_bytes: i64,
    pub video: u32,
    pub silent: u32,
    pub rotation: i32,
    pub has_location: u32,
    pub latitude: i32,
    pub longitude: i32,
}

/// `struct andruna_recorder_info`: what the file gets.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RecorderInfoC {
    pub size: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub bit_rate: u32,
}

const _: () = {
    assert!(size_of::<RecorderConfigC>() == 64);
    assert!(std::mem::offset_of!(RecorderConfigC, video) == 40);
    assert!(std::mem::offset_of!(RecorderConfigC, longitude) == 60);
    assert!(std::mem::offset_of!(RecorderConfigC, bit_rate) == 20);
    assert!(std::mem::offset_of!(RecorderConfigC, max_duration_ms) == 24);
    assert!(std::mem::offset_of!(RecorderConfigC, max_file_bytes) == 32);
    assert!(size_of::<RecorderInfoC>() == 16);
};

static NEXT: AtomicU64 = AtomicU64::new(1);
static RECORDERS: Mutex<Option<HashMap<u64, Arc<Recorder>>>> = Mutex::new(None);

fn get(h: u64) -> Option<Arc<Recorder>> {
    RECORDERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(&h)
        .cloned()
}

/// Prepares a recorder (the host side of `andruna_recorder_prepare`).
pub fn prepare(c: &RecorderConfigC) -> Result<(u64, RecorderInfoC), i32> {
    let r = Recorder::prepare(&RecorderConfig {
        output_format: c.output_format,
        audio_encoder: c.audio_encoder,
        sample_rate: c.sample_rate,
        channels: c.channels,
        bit_rate: c.bit_rate,
        max_duration_ms: c.max_duration_ms,
        max_file_bytes: c.max_file_bytes,
        video: (c.video != 0).then_some(VideoConfig {
            rotation: c.rotation,
            location: (c.has_location != 0).then_some((c.latitude, c.longitude)),
        }),
        silent: c.silent != 0,
    })?;
    let p = r.params();
    let info = RecorderInfoC {
        size: size_of::<RecorderInfoC>() as u32,
        sample_rate: p.rate,
        channels: p.channels,
        bit_rate: p.bit_rate,
    };
    let h = NEXT.fetch_add(1, Ordering::Relaxed);
    RECORDERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(h, Arc::new(r));
    Ok((h, info))
}

gfn! {
    /// `int32_t andruna_recorder_prepare(const struct
    /// andruna_recorder_config*, struct andruna_recorder_info*, uint64_t*
    /// handle)`: `-EACCES` without RECORD_AUDIO or with Windows'
    /// microphone setting off, `-ENODEV` without a microphone,
    /// `-EOPNOTSUPP` for a format without an encoder.
    ///
    /// # Safety
    ///
    /// The pointers are valid for their structs (`info` may be null).
    pub unsafe fn recorder_prepare(cfg: *const RecorderConfigC, info: *mut RecorderInfoC, handle: *mut u64) -> i32 {
        guard(errno::EIO, || {
            if cfg.is_null() || handle.is_null() {
                return errno::EINVAL;
            }
            // SAFETY: the caller passes a valid config.
            let c = unsafe { *cfg };
            match prepare(&c) {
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
    /// `int32_t andruna_recorder_start(uint64_t)`: starts or resumes.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn recorder_start(h: u64) -> i32 {
        guard(errno::EIO, || get(h).map_or(errno::EINVAL, |r| r.start()))
    }
}

gfn! {
    /// `int32_t andruna_recorder_pause(uint64_t)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn recorder_pause(h: u64) -> i32 {
        guard(errno::EIO, || get(h).map_or(errno::EINVAL, |r| r.pause()))
    }
}

gfn! {
    /// `int32_t andruna_recorder_stop(uint64_t, uint64_t* bytes)`: ends the
    /// file, whose last writes are then there to take; `-ENODATA` when
    /// nothing was recorded.
    ///
    /// # Safety
    ///
    /// `bytes` is valid or null.
    pub unsafe fn recorder_stop(h: u64, bytes: *mut u64) -> i32 {
        guard(errno::EIO, || {
            let Some(r) = get(h) else {
                return errno::EINVAL;
            };
            match r.stop() {
                Ok(n) => {
                    if !bytes.is_null() {
                        // SAFETY: the caller passes a valid out pointer.
                        unsafe { *bytes = n };
                    }
                    0
                }
                Err(e) => e,
            }
        })
    }
}

gfn! {
    /// `int64_t andruna_recorder_take(uint64_t, uint64_t* offset, void*,
    /// uint32_t len)`: the next bytes for the app's file and where they
    /// go; 0 when there are none now.
    ///
    /// # Safety
    ///
    /// `data` has room for `len` bytes; `offset` is valid.
    pub unsafe fn recorder_take(h: u64, offset: *mut u64, data: *mut c_void, len: u32) -> i64 {
        guard(i64::from(errno::EIO), || {
            let Some(r) = get(h) else {
                return i64::from(errno::EINVAL);
            };
            if len == 0 {
                return 0;
            }
            if data.is_null() || offset.is_null() {
                return i64::from(errno::EINVAL);
            }
            // SAFETY: the caller passes room for `len` bytes.
            let dst = unsafe { std::slice::from_raw_parts_mut(data as *mut u8, len as usize) };
            let (n, at) = r.take(dst);
            // SAFETY: the caller passes a valid out pointer.
            unsafe { *offset = at };
            n as i64
        })
    }
}

gfn! {
    /// `int32_t andruna_recorder_video_format(uint64_t, const uint8_t*
    /// format, uint32_t bytes)`: the video encoder's output format, before
    /// its first picture.
    ///
    /// # Safety
    ///
    /// `format` holds `bytes` bytes.
    pub unsafe fn recorder_video_format(h: u64, format: *const u8, bytes: u32) -> i32 {
        guard(errno::EIO, || {
            let Some(r) = get(h) else {
                return errno::EINVAL;
            };
            if format.is_null() {
                return errno::EINVAL;
            }
            // SAFETY: this function's contract.
            let b = unsafe { std::slice::from_raw_parts(format, bytes as usize) };
            let Some(f) = Format::decode(b) else {
                return errno::EINVAL;
            };
            r.video_format(f).err().unwrap_or(0)
        })
    }
}

gfn! {
    /// `int32_t andruna_recorder_video(uint64_t, const void* data, uint32_t
    /// bytes, int64_t time_us, uint32_t flags)`: an encoded picture.
    ///
    /// # Safety
    ///
    /// `data` holds `bytes` bytes.
    pub unsafe fn recorder_video(h: u64, data: *const u8, bytes: u32, time_us: i64, flags: u32) -> i32 {
        guard(errno::EIO, || {
            let Some(r) = get(h) else {
                return errno::EINVAL;
            };
            if data.is_null() || bytes == 0 {
                return 0;
            }
            // SAFETY: this function's contract.
            let b = unsafe { std::slice::from_raw_parts(data, bytes as usize) };
            r.video(b, time_us, flags as i32).err().unwrap_or(0)
        })
    }
}

gfn! {
    /// `int32_t andruna_recorder_max_amplitude(uint64_t)`: the largest
    /// sample magnitude since the last call.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn recorder_max_amplitude(h: u64) -> i32 {
        guard(errno::EIO, || get(h).map_or(errno::EINVAL, |r| r.max_amplitude()))
    }
}

gfn! {
    /// `int32_t andruna_recorder_event(uint64_t, int64_t timeout_ns)`: the
    /// next event (800 max duration, 801 max file size, a negative errno
    /// when the capture failed), 0 after the time-out or once the recorder
    /// is closed.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn recorder_event(h: u64, timeout_ns: i64) -> i32 {
        guard(errno::EIO, || {
            let Some(r) = get(h) else {
                return errno::EINVAL;
            };
            r.next_event(Duration::from_nanos(timeout_ns.max(0) as u64))
        })
    }
}

gfn! {
    /// `int32_t andruna_recorder_close(uint64_t)`: releases the recorder
    /// (a recording not stopped is dropped).
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn recorder_close(h: u64) -> i32 {
        guard(errno::EIO, || {
            let r = RECORDERS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
                .and_then(|m| m.remove(&h));
            match r {
                Some(r) => {
                    r.close();
                    0
                }
                None => errno::EINVAL,
            }
        })
    }
}

/// The host symbols of MediaRecorder.
pub fn symbols() -> Vec<(&'static str, u64)> {
    vec![
        ("andruna_recorder_prepare", recorder_prepare as usize as u64),
        ("andruna_recorder_start", recorder_start as usize as u64),
        ("andruna_recorder_pause", recorder_pause as usize as u64),
        ("andruna_recorder_stop", recorder_stop as usize as u64),
        ("andruna_recorder_take", recorder_take as usize as u64),
        (
            "andruna_recorder_max_amplitude",
            recorder_max_amplitude as usize as u64,
        ),
        (
            "andruna_recorder_video_format",
            recorder_video_format as usize as u64,
        ),
        ("andruna_recorder_video", recorder_video as usize as u64),
        ("andruna_recorder_event", recorder_event as usize as u64),
        ("andruna_recorder_close", recorder_close as usize as u64),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without sysd's capture channel MediaRecorder's prepare is refused,
    /// as without RECORD_AUDIO; a format without an encoder is refused
    /// first.
    #[test]
    fn prepare_is_refused_without_the_channel_and_for_unknown_formats() {
        let mut c = RecorderConfigC {
            size: size_of::<RecorderConfigC>() as u32,
            output_format: crate::recorder::output_format::MPEG_4,
            audio_encoder: crate::recorder::audio_encoder::AAC,
            ..Default::default()
        };
        assert_eq!(prepare(&c).err(), Some(errno::EACCES));
        c.audio_encoder = crate::recorder::audio_encoder::OPUS;
        assert_eq!(prepare(&c).err(), Some(errno::EOPNOTSUPP));
    }
}
