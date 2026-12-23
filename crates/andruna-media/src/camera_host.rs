//! The camera host functions guest code calls
//! (`aosp/guest/media/andruna_camera.h` declares them weak; andruna-linker
//! binds them from its host table). Cameras are captured by sysd
//! ([`crate::camera_remote`], ADR 0151); JPEG is encoded here.
//!
//! Every function uses the guest convention, catches panics and reports
//! errors as negative errno values. Open cameras are named by handles
//! (never 0).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use andruna_linker::host::guard;

use crate::camera::Mode;
use crate::camera_remote::{self, RemoteCamera};
use crate::errno;

/// `struct andruna_camera_info`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CameraInfo {
    pub size: u32,
    pub id: u32,
    pub facing: u32,
    pub device: u32,
    pub modes: u32,
    pub autofocus: u32,
    pub name: [u8; 128],
}

/// `struct andruna_camera_mode`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CameraMode {
    pub width: u32,
    pub height: u32,
    pub max_fps: u32,
    pub min_fps: u32,
}

/// `struct andruna_camera_frame`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CameraFrame {
    pub size: u32,
    pub width: u32,
    pub height: u32,
    pub focus: u32,
    pub sequence: u64,
    pub time_ns: i64,
}

const _: () = {
    assert!(size_of::<CameraInfo>() == 152);
    assert!(size_of::<CameraMode>() == 16);
    assert!(size_of::<CameraFrame>() == 32);
    assert!(std::mem::offset_of!(CameraInfo, name) == 24);
    assert!(std::mem::offset_of!(CameraFrame, sequence) == 16);
    assert!(std::mem::offset_of!(CameraFrame, time_ns) == 24);
};

struct Open {
    camera: RemoteCamera,
    /// The sequence of the last frame handed out.
    last: AtomicU64,
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static OPEN: Mutex<Option<HashMap<u64, Arc<Open>>>> = Mutex::new(None);

fn get(h: u64) -> Option<Arc<Open>> {
    OPEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(&h)
        .cloned()
}

fn from_mode(m: &Mode) -> CameraMode {
    CameraMode {
        width: m.width,
        height: m.height,
        max_fps: m.max_fps,
        min_fps: m.min_fps,
    }
}

gfn! {
    /// `int32_t andruna_camera_list(struct andruna_camera_info* out,
    /// uint32_t max)`: the cameras apps see; returns how many there are.
    ///
    /// # Safety
    ///
    /// `out` has room for `max` structs (or is null with `max` 0).
    pub unsafe fn camera_list(out: *mut CameraInfo, max: u32) -> i32 {
        guard(errno::EIO, || {
            let l = camera_remote::cameras();
            for (k, c) in l.iter().enumerate().take(max as usize) {
                let mut name = [0u8; 128];
                let mut n = c.name.len().min(127);
                while !c.name.is_char_boundary(n) {
                    n -= 1;
                }
                name[..n].copy_from_slice(&c.name.as_bytes()[..n]);
                let v = CameraInfo {
                    size: size_of::<CameraInfo>() as u32,
                    id: c.id,
                    facing: c.facing as u32,
                    device: c.device,
                    modes: c.modes.len() as u32,
                    autofocus: c.autofocus.into(),
                    name,
                };
                // SAFETY: k < max, within the caller's array.
                unsafe { *out.add(k) = v };
            }
            l.len() as i32
        })
    }
}

gfn! {
    /// `int32_t andruna_camera_modes(uint32_t id, struct
    /// andruna_camera_mode* out, uint32_t max)`: the camera's sizes, largest
    /// first; returns how many there are (`-ENODEV`: no such camera).
    ///
    /// # Safety
    ///
    /// `out` has room for `max` structs (or is null with `max` 0).
    pub unsafe fn camera_modes(id: u32, out: *mut CameraMode, max: u32) -> i32 {
        guard(errno::EIO, || {
            let l = camera_remote::cameras();
            let Some(c) = l.iter().find(|c| c.id == id) else {
                return errno::ENODEV;
            };
            for (k, m) in c.modes.iter().enumerate().take(max as usize) {
                // SAFETY: k < max, within the caller's array.
                unsafe { *out.add(k) = from_mode(m) };
            }
            c.modes.len() as i32
        })
    }
}

gfn! {
    /// `int32_t andruna_camera_open(uint32_t id, const struct
    /// andruna_camera_mode* want, struct andruna_camera_mode* got,
    /// uint64_t* handle)`: opens a camera through sysd (it may ask the user
    /// for the permission first). `-EACCES`: not allowed; `-ENODEV`: no
    /// such camera; `-EINVAL`: no such size; `-EBUSY`: in use.
    ///
    /// # Safety
    ///
    /// `want` is readable, `got` (or null) and `handle` writable.
    pub unsafe fn camera_open(
        id: u32,
        want: *const CameraMode,
        got: *mut CameraMode,
        handle: *mut u64,
    ) -> i32 {
        guard(errno::EIO, || {
            if want.is_null() || handle.is_null() {
                return errno::EINVAL;
            }
            // SAFETY: the caller's readable struct.
            let w = unsafe { *want };
            let c = match RemoteCamera::open(
                id,
                Mode {
                    width: w.width,
                    height: w.height,
                    max_fps: w.max_fps,
                    min_fps: w.min_fps,
                },
            ) {
                Ok(c) => c,
                Err(e) => return e,
            };
            if !got.is_null() {
                // SAFETY: the caller's writable struct.
                unsafe { *got = from_mode(&c.mode) };
            }
            let h = NEXT.fetch_add(1, Ordering::Relaxed);
            OPEN.lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_with(HashMap::new)
                .insert(
                    h,
                    Arc::new(Open {
                        camera: c,
                        last: AtomicU64::new(0),
                    }),
                );
            // SAFETY: the caller's writable handle.
            unsafe { *handle = h };
            0
        })
    }
}

gfn! {
    /// `int32_t andruna_camera_start(uint64_t handle)`: frames start to
    /// arrive.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn camera_start(h: u64) -> i32 {
        guard(errno::EIO, || match get(h) {
            Some(o) => o.camera.start(),
            None => errno::EINVAL,
        })
    }
}

gfn! {
    /// `int32_t andruna_camera_picture(uint64_t handle)`: the next start
    /// takes a picture (ADR 0175: with an image in place of the camera,
    /// a picture after the first asks for the image again).
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn camera_picture(h: u64) -> i32 {
        guard(errno::EIO, || match get(h) {
            Some(o) => o.camera.picture(),
            None => errno::EINVAL,
        })
    }
}

gfn! {
    /// `int32_t andruna_camera_focus(uint64_t handle, uint32_t op, uint32_t
    /// number)`: asks the camera to focus (ADR 0253); the frames that follow
    /// say how request `number` (1 to 255) stands. `-EOPNOTSUPP`: it has
    /// fixed focus.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn camera_focus(h: u64, op: u32, number: u32) -> i32 {
        guard(errno::EIO, || match get(h) {
            Some(o) => o.camera.focus(op, number as u8),
            None => errno::EINVAL,
        })
    }
}

gfn! {
    /// `int32_t andruna_camera_stop(uint64_t handle)`: no more frames (the
    /// device stays open).
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn camera_stop(h: u64) -> i32 {
        guard(errno::EIO, || match get(h) {
            Some(o) => o.camera.stop(),
            None => errno::EINVAL,
        })
    }
}

gfn! {
    /// `int32_t andruna_camera_close(uint64_t handle)`: closes the camera;
    /// waiting readers return `-EINVAL`.
    ///
    /// # Safety
    ///
    /// None beyond the guest convention.
    pub unsafe fn camera_close(h: u64) -> i32 {
        guard(errno::EIO, || {
            let o = OPEN
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
                .and_then(|m| m.remove(&h));
            match o {
                Some(o) => {
                    o.camera.close();
                    0
                }
                None => errno::EINVAL,
            }
        })
    }
}

gfn! {
    /// `int64_t andruna_camera_frame(uint64_t handle, void* nv12, uint64_t
    /// capacity, int64_t timeout_ns, struct andruna_camera_frame* info)`:
    /// copies the next frame (NV12, `width` bytes per row) newer than the
    /// last one this handle gave; returns its bytes. `-ETIMEDOUT`,
    /// `-ENODEV` (the camera went away), `-EINVAL` (stopped or closed),
    /// `-ENOSPC` (too small: `info` has the size).
    ///
    /// # Safety
    ///
    /// `nv12` has `capacity` writable bytes; `info` is writable or null.
    pub unsafe fn camera_frame(
        h: u64,
        nv12: *mut c_void,
        capacity: u64,
        timeout_ns: i64,
        info: *mut CameraFrame,
    ) -> i64 {
        guard(i64::from(errno::EIO), || {
            let Some(o) = get(h) else {
                return i64::from(errno::EINVAL);
            };
            if nv12.is_null() {
                return i64::from(errno::EINVAL);
            }
            // SAFETY: the caller's buffer of `capacity` bytes.
            let dst = unsafe { std::slice::from_raw_parts_mut(nv12 as *mut u8, capacity as usize) };
            let t = Duration::from_nanos(timeout_ns.max(0) as u64);
            match o.camera.frame(o.last.load(Ordering::SeqCst), dst, t) {
                Ok(f) => {
                    o.last.store(f.sequence, Ordering::SeqCst);
                    if !info.is_null() {
                        // SAFETY: the caller's writable struct.
                        unsafe {
                            *info = CameraFrame {
                                size: size_of::<CameraFrame>() as u32,
                                width: f.width,
                                height: f.height,
                                focus: f.focus.into(),
                                sequence: f.sequence,
                                time_ns: f.time_ns,
                            }
                        };
                    }
                    crate::camera::nv12_bytes(f.width, f.height) as i64
                }
                Err(e) => {
                    if e == errno::ENOSPC && !info.is_null() {
                        let m = o.camera.mode;
                        // SAFETY: the caller's writable struct.
                        unsafe {
                            *info = CameraFrame {
                                size: size_of::<CameraFrame>() as u32,
                                width: m.width,
                                height: m.height,
                                ..CameraFrame::default()
                            }
                        };
                    }
                    i64::from(e)
                }
            }
        })
    }
}

gfn! {
    /// `int64_t andruna_camera_jpeg(const void* nv12, uint32_t width,
    /// uint32_t height, uint32_t quality, void* out, uint64_t capacity)`:
    /// encodes an NV12 frame as JPEG; returns its bytes (`-ENOSPC` when it
    /// does not fit, `-EINVAL` for a bad size).
    ///
    /// # Safety
    ///
    /// `nv12` holds the frame; `out` has `capacity` writable bytes.
    pub unsafe fn camera_jpeg(
        nv12: *const c_void,
        width: u32,
        height: u32,
        quality: u32,
        out: *mut c_void,
        capacity: u64,
    ) -> i64 {
        guard(i64::from(errno::EIO), || {
            if nv12.is_null() || out.is_null() || width == 0 || height == 0 || width > 16384 || height > 16384 {
                return i64::from(errno::EINVAL);
            }
            let n = crate::camera::nv12_bytes(width, height);
            // SAFETY: the caller's frame of `n` bytes.
            let src = unsafe { std::slice::from_raw_parts(nv12 as *const u8, n) };
            match crate::camera::jpeg(src, width, height, quality) {
                Ok(j) => {
                    if j.len() as u64 > capacity {
                        return i64::from(errno::ENOSPC);
                    }
                    // SAFETY: `capacity` bytes are writable and j fits.
                    unsafe { std::ptr::copy_nonoverlapping(j.as_ptr(), out as *mut u8, j.len()) };
                    j.len() as i64
                }
                Err(e) => i64::from(e),
            }
        })
    }
}

/// The table entries.
pub fn symbols() -> Vec<(&'static str, u64)> {
    vec![
        ("andruna_camera_list", camera_list as usize as u64),
        ("andruna_camera_modes", camera_modes as usize as u64),
        ("andruna_camera_open", camera_open as usize as u64),
        ("andruna_camera_start", camera_start as usize as u64),
        ("andruna_camera_stop", camera_stop as usize as u64),
        ("andruna_camera_picture", camera_picture as usize as u64),
        ("andruna_camera_focus", camera_focus as usize as u64),
        ("andruna_camera_close", camera_close as usize as u64),
        ("andruna_camera_frame", camera_frame as usize as u64),
        ("andruna_camera_jpeg", camera_jpeg as usize as u64),
    ]
}
