//! The host functions of MediaMuxer (`aosp/guest/media/andruna_muxer.h`
//! declares them weak; andruna-linker binds them from its host table), on
//! [`crate::mux`]. Same conventions as [`crate::host_codec`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use andruna_linker::host::guard;

use crate::errno;
use crate::mformat::Format;
use crate::mux::Muxer;

/// A muxer and the bytes of its writes the guest did not take yet.
struct Entry {
    muxer: Muxer,
    pending: Vec<crate::recfile::FileWrite>,
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static MUXERS: Mutex<Option<HashMap<u64, Arc<Mutex<Entry>>>>> = Mutex::new(None);

fn all() -> MutexGuard<'static, Option<HashMap<u64, Arc<Mutex<Entry>>>>> {
    MUXERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` on a muxer, without the table's lock.
fn with(h: u64, f: impl FnOnce(&mut Entry) -> Result<i32, i32>) -> i32 {
    let Some(m) = all().as_ref().and_then(|t| t.get(&h).cloned()) else {
        return errno::EINVAL;
    };
    let mut m = m.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut m).unwrap_or_else(|e| e)
}

/// # Safety
///
/// `data` is null or holds `bytes` bytes for `'a`.
unsafe fn slice<'a>(data: *const u8, bytes: u32) -> &'a [u8] {
    if data.is_null() || bytes == 0 {
        &[]
    } else {
        // SAFETY: this function's contract.
        unsafe { std::slice::from_raw_parts(data, bytes as usize) }
    }
}

gfn! {
    /// `int32_t andruna_muxer_create(uint32_t output_format, uint64_t*
    /// handle)`: `-EOPNOTSUPP` for a container that is not written here.
    ///
    /// # Safety
    ///
    /// `handle` is valid.
    pub unsafe fn muxer_create(output_format: u32, handle: *mut u64) -> i32 {
        guard(errno::EIO, || {
            if handle.is_null() {
                return errno::EINVAL;
            }
            match Muxer::new(output_format) {
                Ok(muxer) => {
                    let h = NEXT.fetch_add(1, Ordering::Relaxed);
                    let e = Entry { muxer, pending: Vec::new() };
                    all().get_or_insert_with(HashMap::new).insert(h, Arc::new(Mutex::new(e)));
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
    /// `int32_t andruna_muxer_add_track(uint64_t, const uint8_t* format,
    /// uint32_t bytes)`: the track's index.
    ///
    /// # Safety
    ///
    /// `format` holds `bytes` bytes.
    pub unsafe fn muxer_add_track(h: u64, format: *const u8, bytes: u32) -> i32 {
        guard(errno::EIO, || {
            // SAFETY: this function's contract.
            let f = Format::decode(unsafe { slice(format, bytes) });
            with(h, |m| Ok(m.muxer.add_track(f.ok_or(errno::EINVAL)?)? as i32))
        })
    }
}

gfn! {
    /// `int32_t andruna_muxer_set_rotation(uint64_t, int32_t degrees)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn muxer_set_rotation(h: u64, degrees: i32) -> i32 {
        guard(errno::EIO, || with(h, |m| m.muxer.set_rotation(degrees).map(|()| 0)))
    }
}

gfn! {
    /// `int32_t andruna_muxer_set_location(uint64_t, int32_t latitude,
    /// int32_t longitude)`, in degrees * 10000.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn muxer_set_location(h: u64, latitude: i32, longitude: i32) -> i32 {
        guard(errno::EIO, || with(h, |m| m.muxer.set_location(latitude, longitude).map(|()| 0)))
    }
}

gfn! {
    /// `int32_t andruna_muxer_start(uint64_t)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn muxer_start(h: u64) -> i32 {
        guard(errno::EIO, || with(h, |m| m.muxer.start().map(|()| 0)))
    }
}

gfn! {
    /// `int32_t andruna_muxer_write(uint64_t, uint32_t track, const void*
    /// data, uint32_t bytes, int64_t time_us, uint32_t flags)`.
    ///
    /// # Safety
    ///
    /// `data` holds `bytes` bytes.
    pub unsafe fn muxer_write(
        h: u64, track: u32, data: *const u8, bytes: u32, time_us: i64, flags: u32,
    ) -> i32 {
        guard(errno::EIO, || {
            // SAFETY: this function's contract.
            let data = unsafe { slice(data, bytes) };
            with(h, |m| m.muxer.write(track as usize, data, time_us, flags as i32).map(|()| 0))
        })
    }
}

gfn! {
    /// `int32_t andruna_muxer_stop(uint64_t)`; the last writes are taken
    /// after it, also when it fails.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn muxer_stop(h: u64) -> i32 {
        guard(errno::EIO, || with(h, |m| m.muxer.stop().map(|()| 0)))
    }
}

gfn! {
    /// `int32_t andruna_muxer_take(uint64_t, uint64_t* offset, void* dst,
    /// uint32_t cap)`: the bytes of the next write (at most `cap`), which
    /// go to `*offset` in the file, or 0 when there is none.
    ///
    /// # Safety
    ///
    /// `offset` is valid; `dst` has `cap` writable bytes.
    pub unsafe fn muxer_take(h: u64, offset: *mut u64, dst: *mut u8, cap: u32) -> i32 {
        guard(errno::EIO, || {
            if offset.is_null() || dst.is_null() || cap == 0 {
                return errno::EINVAL;
            }
            with(h, |m| {
                let more = m.muxer.take();
                m.pending.extend(more);
                let Some(w) = m.pending.first_mut() else {
                    return Ok(0);
                };
                let n = w.data.len().min(cap as usize).min(i32::MAX as usize);
                // SAFETY: valid out pointers, `cap` writable bytes.
                unsafe {
                    *offset = w.offset;
                    std::ptr::copy_nonoverlapping(w.data.as_ptr(), dst, n);
                }
                w.offset += n as u64;
                w.data.drain(..n);
                if w.data.is_empty() {
                    m.pending.remove(0);
                }
                Ok(n as i32)
            })
        })
    }
}

gfn! {
    /// `int32_t andruna_muxer_close(uint64_t)`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn muxer_close(h: u64) -> i32 {
        guard(errno::EIO, || {
            let m = all().as_mut().and_then(|t| t.remove(&h));
            if m.is_some() { 0 } else { errno::EINVAL }
        })
    }
}

/// (name, address) for the linker's host table.
pub fn symbols() -> Vec<(&'static str, u64)> {
    vec![
        ("andruna_muxer_create", muxer_create as usize as u64),
        ("andruna_muxer_add_track", muxer_add_track as usize as u64),
        (
            "andruna_muxer_set_rotation",
            muxer_set_rotation as usize as u64,
        ),
        (
            "andruna_muxer_set_location",
            muxer_set_location as usize as u64,
        ),
        ("andruna_muxer_start", muxer_start as usize as u64),
        ("andruna_muxer_write", muxer_write as usize as u64),
        ("andruna_muxer_stop", muxer_stop as usize as u64),
        ("andruna_muxer_take", muxer_take as usize as u64),
        ("andruna_muxer_close", muxer_close as usize as u64),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guest_takes_the_file_in_pieces() {
        let mut f = Format::new();
        f.set_str("mime", "audio/mp4a-latm");
        f.set_int("sample-rate", 48_000);
        f.set_int("channel-count", 2);
        f.set_bytes("csd-0", vec![0x11, 0x90]);
        let f = f.encode();
        let sample = [7u8; 300];
        let (mut h, mut file) = (0u64, Vec::new());
        // SAFETY: the pointers are to locals of the sizes given.
        unsafe {
            assert_eq!(muxer_create(9, &mut h), errno::EOPNOTSUPP);
            assert_eq!(muxer_create(0, &mut h), 0);
            assert_eq!(muxer_add_track(h, f.as_ptr(), f.len() as u32), 0);
            assert_eq!(muxer_start(h), 0);
            for n in 0..10 {
                let r = muxer_write(h, 0, sample.as_ptr(), 300, n * 21_333, 1);
                assert_eq!(r, 0);
            }
            assert_eq!(muxer_stop(h), 0);
            let (mut at, mut buf) = (0u64, [0u8; 128]);
            loop {
                let n = muxer_take(h, &mut at, buf.as_mut_ptr(), 128);
                assert!((0..=128).contains(&n));
                if n == 0 {
                    break;
                }
                let (at, n) = (at as usize, n as usize);
                file.resize(file.len().max(at + n), 0);
                file[at..at + n].copy_from_slice(&buf[..n]);
            }
            assert_eq!(muxer_close(h), 0);
            assert_eq!(muxer_close(h), errno::EINVAL);
            assert_eq!(muxer_start(h), errno::EINVAL);
        }
        let mdat = file.windows(4).position(|w| w == b"mdat").unwrap();
        assert_eq!(&file[mdat - 4..mdat], [0, 0, 0, 1]);
        assert!(file[mdat + 12..][..3000].iter().all(|b| *b == 7));
        assert_eq!(&file[mdat + 12 + 3000 + 4..][..4], b"moov");
    }
}
