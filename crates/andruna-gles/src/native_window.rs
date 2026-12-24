//! `ANativeWindow` objects for guest code, backed by a [`WindowTarget`].
//!
//! The layout is Android's (`system/window.h`, `nativebase/nativebase.h`,
//! LP64), checked at compile time below. Guest code passes the pointer to
//! `eglCreateWindowSurface`, and libnativewindow-style callers can use
//! `query`/`perform` and the reference count. Rendering goes through EGL
//! or through the window's CPU buffer (`perform` `LOCK` and
//! `UNLOCK_AND_POST`, what `ANativeWindow_lock` calls; [`crate::cpu`]). The
//! buffer size follows the window unless the producer set one
//! (`ANativeWindow_setBuffersGeometry`); with a scaling mode other than
//! freeze the compositor stretches it to the window, as SurfaceFlinger
//! does. The buffer queue functions (`dequeueBuffer`, `queueBuffer`)
//! report `-ENOSYS`.
//!
//! The function pointers are host functions with the guest convention.

use std::collections::HashSet;
use std::ffi::{c_int, c_void};
use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::window::{FrameStats, WindowTarget};

/// `ANDROID_NATIVE_MAKE_CONSTANT('_','w','n','d')`.
pub const ANDROID_NATIVE_WINDOW_MAGIC: i32 =
    ((b'_' as i32) << 24) | ((b'w' as i32) << 16) | ((b'n' as i32) << 8) | (b'd' as i32);

const EINVAL: c_int = 22;
const ENOSYS: c_int = 38;

// query() keys (system/window.h).
const NATIVE_WINDOW_WIDTH: c_int = 0;
const NATIVE_WINDOW_HEIGHT: c_int = 1;
const NATIVE_WINDOW_FORMAT: c_int = 2;
const NATIVE_WINDOW_MIN_UNDEQUEUED_BUFFERS: c_int = 3;
const NATIVE_WINDOW_QUEUES_TO_WINDOW_COMPOSER: c_int = 4;
const NATIVE_WINDOW_CONCRETE_TYPE: c_int = 5;
const NATIVE_WINDOW_DEFAULT_WIDTH: c_int = 6;
const NATIVE_WINDOW_DEFAULT_HEIGHT: c_int = 7;
const NATIVE_WINDOW_TRANSFORM_HINT: c_int = 8;
const NATIVE_WINDOW_CONSUMER_RUNNING_BEHIND: c_int = 9;
const NATIVE_WINDOW_IS_VALID: c_int = 17;
const NATIVE_WINDOW_SURFACE: c_int = 1;

// perform() operations (system/window.h) that need no buffer queue.
const NATIVE_WINDOW_SET_USAGE: c_int = 0;
const NATIVE_WINDOW_CONNECT: c_int = 1;
const NATIVE_WINDOW_DISCONNECT: c_int = 2;
const NATIVE_WINDOW_SET_CROP: c_int = 3;
const NATIVE_WINDOW_SET_BUFFER_COUNT: c_int = 4;
const NATIVE_WINDOW_SET_BUFFERS_TRANSFORM: c_int = 6;
pub(crate) const NATIVE_WINDOW_SET_BUFFERS_TIMESTAMP: c_int = 7;
const NATIVE_WINDOW_SET_BUFFERS_DIMENSIONS: c_int = 8;
const NATIVE_WINDOW_LOCK: c_int = 11;
const NATIVE_WINDOW_UNLOCK_AND_POST: c_int = 12;
const NATIVE_WINDOW_SET_BUFFERS_USER_DIMENSIONS: c_int = 15;
const NATIVE_WINDOW_SET_AUTO_PREROTATION: c_int = 35;
const NATIVE_WINDOW_SET_FRAME_RATE: c_int = 40;
const NATIVE_WINDOW_GET_LAST_QUEUED_BUFFER: c_int = 46;
const NATIVE_WINDOW_SET_FRAME_TIMELINE_INFO: c_int = 48;
const NATIVE_WINDOW_GET_LAST_QUEUED_BUFFER2: c_int = 49;
const NATIVE_WINDOW_SET_BUFFERS_FORMAT: c_int = 9;
const NATIVE_WINDOW_SET_SCALING_MODE: c_int = 10;
const NATIVE_WINDOW_API_CONNECT: c_int = 13;
const NATIVE_WINDOW_API_DISCONNECT: c_int = 14;
const NATIVE_WINDOW_SET_BUFFERS_DATASPACE: c_int = 19;
const NATIVE_WINDOW_SET_SURFACE_DAMAGE: c_int = 20;
const NATIVE_WINDOW_SET_USAGE64: c_int = 30;
const NATIVE_WINDOW_GET_LAST_DEQUEUE_START: c_int = 36;
const NATIVE_WINDOW_SET_DEQUEUE_TIMEOUT: c_int = 37;
const NATIVE_WINDOW_GET_LAST_DEQUEUE_DURATION: c_int = 38;
const NATIVE_WINDOW_GET_LAST_QUEUE_DURATION: c_int = 39;
const NATIVE_WINDOW_SET_CANCEL_INTERCEPTOR: c_int = 41;
const NATIVE_WINDOW_SET_DEQUEUE_INTERCEPTOR: c_int = 42;
const NATIVE_WINDOW_SET_PERFORM_INTERCEPTOR: c_int = 43;
const NATIVE_WINDOW_SET_QUEUE_INTERCEPTOR: c_int = 44;
const NATIVE_WINDOW_ALLOCATE_BUFFERS: c_int = 45;
const NATIVE_WINDOW_SET_QUERY_INTERCEPTOR: c_int = 47;

/// `HAL_PIXEL_FORMAT_RGBA_8888`.
pub const HAL_PIXEL_FORMAT_RGBA_8888: c_int = 1;
/// `HAL_PIXEL_FORMAT_RGBX_8888`.
pub const HAL_PIXEL_FORMAT_RGBX_8888: c_int = 2;
/// `HAL_PIXEL_FORMAT_RGB_565`.
pub const HAL_PIXEL_FORMAT_RGB_565: c_int = 4;

/// `struct android_native_base_t`.
#[repr(C)]
pub struct NativeBase {
    pub magic: c_int,
    pub version: c_int,
    pub reserved: [usize; 4],
    pub inc_ref: usize,
    pub dec_ref: usize,
}

/// `struct ANativeWindow`.
#[repr(C)]
pub struct ANativeWindow {
    pub common: NativeBase,
    pub flags: u32,
    pub min_swap_interval: c_int,
    pub max_swap_interval: c_int,
    pub xdpi: f32,
    pub ydpi: f32,
    pub oem: [isize; 4],
    pub set_swap_interval: usize,
    pub dequeue_buffer_deprecated: usize,
    pub lock_buffer_deprecated: usize,
    pub queue_buffer_deprecated: usize,
    pub query: usize,
    pub perform: usize,
    pub cancel_buffer_deprecated: usize,
    pub dequeue_buffer: usize,
    pub queue_buffer: usize,
    pub cancel_buffer: usize,
}

// Android's LP64 layout (x86_64 and arm64).
const _: () = {
    assert!(size_of::<NativeBase>() == 56);
    assert!(offset_of!(NativeBase, inc_ref) == 40);
    assert!(offset_of!(NativeBase, dec_ref) == 48);
    assert!(offset_of!(ANativeWindow, flags) == 56);
    assert!(offset_of!(ANativeWindow, min_swap_interval) == 60);
    assert!(offset_of!(ANativeWindow, max_swap_interval) == 64);
    assert!(offset_of!(ANativeWindow, xdpi) == 68);
    assert!(offset_of!(ANativeWindow, ydpi) == 72);
    assert!(offset_of!(ANativeWindow, oem) == 80);
    assert!(offset_of!(ANativeWindow, set_swap_interval) == 112);
    assert!(offset_of!(ANativeWindow, query) == 144);
    assert!(offset_of!(ANativeWindow, perform) == 152);
    assert!(offset_of!(ANativeWindow, dequeue_buffer) == 168);
    assert!(offset_of!(ANativeWindow, cancel_buffer) == 184);
    assert!(size_of::<ANativeWindow>() == 192);
};

/// The object behind a guest `ANativeWindow*` (the window is its first
/// field, so the two pointers are equal).
#[repr(C)]
pub struct NativeWindow {
    pub anw: ANativeWindow,
    refs: AtomicUsize,
    /// `setSwapInterval` value: the default of surfaces made from it.
    pub swap_interval: AtomicI32,
    pub target: Arc<dyn WindowTarget>,
    pub stats: Arc<Mutex<FrameStats>>,
    /// The buffer size the producer asked for (0: the window's).
    user_size: Mutex<(u32, u32)>,
    /// The buffer format the producer asked for (0: RGBA_8888).
    pub format: AtomicI32,
    /// A scaling mode other than freeze: the compositor stretches the
    /// buffer to the window.
    pub scale_to_window: AtomicBool,
    /// EGL surfaces on the window.
    pub(crate) egl: AtomicUsize,
    /// A Vulkan surface is on the window.
    pub(crate) vulkan: AtomicBool,
}

impl NativeWindow {
    /// Connects a Vulkan surface; false when EGL or another Vulkan surface
    /// has the window, as a buffer queue takes one producer.
    pub fn connect_vulkan(&self) -> bool {
        self.egl.load(Ordering::Acquire) == 0 && !self.vulkan.swap(true, Ordering::AcqRel)
    }

    /// The Vulkan surface is gone.
    pub fn disconnect_vulkan(&self) {
        self.vulkan.store(false, Ordering::Release);
    }

    /// The size of the buffers the producer renders: the one it set, else
    /// the window's.
    pub fn buffer_size(&self) -> (u32, u32) {
        let u = *self.user_size.lock().unwrap_or_else(|e| e.into_inner());
        if u.0 > 0 && u.1 > 0 {
            u
        } else {
            self.target.size()
        }
    }

    /// The format of the buffers: RGBA_8888 unless the producer set
    /// RGBX_8888 or RGB_565 (CPU rendering converts; EGL renders RGBA).
    pub fn buffer_format(&self) -> c_int {
        match self.format.load(Ordering::Relaxed) {
            HAL_PIXEL_FORMAT_RGBX_8888 => HAL_PIXEL_FORMAT_RGBX_8888,
            HAL_PIXEL_FORMAT_RGB_565 => HAL_PIXEL_FORMAT_RGB_565,
            _ => HAL_PIXEL_FORMAT_RGBA_8888,
        }
    }
}

/// Live windows (addresses), so pointers from guest code are checked
/// before use.
static LIVE: Mutex<Option<HashSet<usize>>> = Mutex::new(None);

fn live() -> std::sync::MutexGuard<'static, Option<HashSet<usize>>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Creates a window for `target` with one reference, owned by the caller
/// (release it with [`release`]).
pub fn create(target: Arc<dyn WindowTarget>) -> *mut ANativeWindow {
    let w = Box::new(NativeWindow {
        anw: ANativeWindow {
            common: NativeBase {
                magic: ANDROID_NATIVE_WINDOW_MAGIC,
                version: size_of::<ANativeWindow>() as c_int,
                reserved: [0; 4],
                inc_ref: inc_ref as usize,
                dec_ref: dec_ref as usize,
            },
            flags: 0,
            min_swap_interval: 0,
            max_swap_interval: 1,
            xdpi: 96.0,
            ydpi: 96.0,
            oem: [0; 4],
            set_swap_interval: set_swap_interval as usize,
            dequeue_buffer_deprecated: no_buffer_queue as usize,
            lock_buffer_deprecated: no_buffer_queue as usize,
            queue_buffer_deprecated: no_buffer_queue as usize,
            query: query as usize,
            perform: perform as usize,
            cancel_buffer_deprecated: no_buffer_queue as usize,
            dequeue_buffer: no_buffer_queue as usize,
            queue_buffer: no_buffer_queue as usize,
            cancel_buffer: no_buffer_queue as usize,
        },
        refs: AtomicUsize::new(1),
        swap_interval: AtomicI32::new(1),
        target,
        stats: Arc::new(Mutex::new(FrameStats::default())),
        user_size: Mutex::new((0, 0)),
        format: AtomicI32::new(0),
        scale_to_window: AtomicBool::new(false),
        egl: AtomicUsize::new(0),
        vulkan: AtomicBool::new(false),
    });
    let p = Box::into_raw(w);
    live().get_or_insert_with(HashSet::new).insert(p as usize);
    p.cast()
}

/// The window object of a guest pointer, if it is one of ours and alive.
/// The returned reference stays valid while the caller holds a reference.
pub fn lookup(p: usize) -> Option<&'static NativeWindow> {
    if live().as_ref().is_some_and(|s| s.contains(&p)) {
        // SAFETY: `p` is a live window made by `create`.
        Some(unsafe { &*(p as *const NativeWindow) })
    } else {
        None
    }
}

/// Adds a reference.
pub fn acquire(p: usize) -> bool {
    match lookup(p) {
        Some(w) => {
            w.refs.fetch_add(1, Ordering::AcqRel);
            true
        }
        None => false,
    }
}

/// Drops a reference; the last one frees the window.
pub fn release(p: usize) {
    let mut g = live();
    let Some(set) = g.as_mut() else { return };
    if !set.contains(&p) {
        return;
    }
    // SAFETY: a live window (checked under the lock).
    let w = unsafe { &*(p as *const NativeWindow) };
    if w.refs.fetch_sub(1, Ordering::AcqRel) == 1 {
        set.remove(&p);
        drop(g);
        crate::cpu::forget(p);
        if crate::tracing() {
            crate::log(format_args!("native window {p:#x} ends"));
        }
        // SAFETY: the last reference of a window made by `create`.
        drop(unsafe { Box::from_raw(p as *mut NativeWindow) });
    }
}

gfn! {
    unsafe fn inc_ref(base: *mut c_void) -> () {
        crate::guard((), || {
            acquire(base as usize);
        })
    }
}

gfn! {
    unsafe fn dec_ref(base: *mut c_void) -> () {
        crate::guard((), || release(base as usize))
    }
}

gfn! {
    unsafe fn set_swap_interval(win: *mut c_void, interval: c_int) -> c_int {
        crate::guard(-EINVAL, || match lookup(win as usize) {
            Some(w) => {
                w.swap_interval.store(interval.clamp(0, 1), Ordering::Relaxed);
                0
            }
            None => -EINVAL,
        })
    }
}

gfn! {
    unsafe fn query(win: *const c_void, what: c_int, value: *mut c_int) -> c_int {
        crate::guard(-EINVAL, || {
            let Some(w) = lookup(win as usize) else { return -EINVAL };
            if value.is_null() {
                return -EINVAL;
            }
            let (width, height) = w.buffer_size();
            let (dw, dh) = w.target.size();
            let v = match what {
                NATIVE_WINDOW_WIDTH => width as c_int,
                NATIVE_WINDOW_HEIGHT => height as c_int,
                NATIVE_WINDOW_DEFAULT_WIDTH => dw as c_int,
                NATIVE_WINDOW_DEFAULT_HEIGHT => dh as c_int,
                NATIVE_WINDOW_FORMAT => w.buffer_format(),
                NATIVE_WINDOW_MIN_UNDEQUEUED_BUFFERS => 1,
                NATIVE_WINDOW_QUEUES_TO_WINDOW_COMPOSER => 1,
                NATIVE_WINDOW_CONCRETE_TYPE => NATIVE_WINDOW_SURFACE,
                NATIVE_WINDOW_TRANSFORM_HINT | NATIVE_WINDOW_CONSUMER_RUNNING_BEHIND => 0,
                NATIVE_WINDOW_IS_VALID => c_int::from(w.target.is_open()),
                _ => return -EINVAL,
            };
            // SAFETY: the caller passes a writable int (contract).
            unsafe { value.write(v) };
            0
        })
    }
}

gfn! {
    /// `perform(window, operation, ...)`. Variadic in C; the integer
    /// arguments arrive in the same registers as named ones on both
    /// architectures (System V and Android's AAPCS64).
    unsafe fn perform(win: *mut c_void, op: c_int, _a: usize, _b: usize, _c: usize) -> c_int {
        crate::guard(-EINVAL, || {
            let Some(w) = lookup(win as usize) else {
                return -EINVAL;
            };
            match op {
                // The producer's buffer size (ANativeWindow_setBuffersGeometry;
                // 0 x 0: the window's) and scaling mode.
                NATIVE_WINDOW_SET_BUFFERS_USER_DIMENSIONS | NATIVE_WINDOW_SET_BUFFERS_DIMENSIONS => {
                    let (bw, bh) = (_a as c_int, _b as c_int);
                    if bw < 0 || bh < 0 || (bw == 0) != (bh == 0) {
                        return -EINVAL;
                    }
                    *w.user_size.lock().unwrap_or_else(|e| e.into_inner()) =
                        (bw as u32, bh as u32);
                    0
                }
                NATIVE_WINDOW_SET_SCALING_MODE => {
                    w.scale_to_window.store(_a as c_int != 0, Ordering::Relaxed);
                    0
                }
                NATIVE_WINDOW_SET_BUFFERS_FORMAT => match _a as c_int {
                    0 | HAL_PIXEL_FORMAT_RGBA_8888 | HAL_PIXEL_FORMAT_RGBX_8888
                    | HAL_PIXEL_FORMAT_RGB_565 => {
                        w.format.store(_a as c_int, Ordering::Relaxed);
                        0
                    }
                    _ => -EINVAL,
                },
                // CPU rendering (ANativeWindow_lock, ANativeWindow_unlockAndPost).
                NATIVE_WINDOW_LOCK => crate::cpu::guest_lock(win as usize, _a, _b),
                NATIVE_WINDOW_UNLOCK_AND_POST => match crate::cpu::unlock_and_post(win as usize) {
                    Ok(()) => 0,
                    Err(e) => e,
                },
                // Hints without an effect here: the frame rate (the display
                // keeps its mode), the buffers' transform, timestamp, crop and
                // frame timeline.
                NATIVE_WINDOW_SET_FRAME_RATE
                | NATIVE_WINDOW_SET_BUFFERS_TRANSFORM
                | NATIVE_WINDOW_SET_BUFFERS_TIMESTAMP
                | NATIVE_WINDOW_SET_CROP
                | NATIVE_WINDOW_SET_FRAME_TIMELINE_INFO
                | NATIVE_WINDOW_SET_AUTO_PREROTATION => 0,
                // Accepted and without effect here: the swap chain's usage,
                // format and connection are fixed by the EGL surface, and
                // damage is a hint.
                NATIVE_WINDOW_SET_USAGE
                | NATIVE_WINDOW_SET_USAGE64
                | NATIVE_WINDOW_CONNECT
                | NATIVE_WINDOW_DISCONNECT
                | NATIVE_WINDOW_API_CONNECT
                | NATIVE_WINDOW_API_DISCONNECT
                | NATIVE_WINDOW_SET_SURFACE_DAMAGE => 0,
                // The swap chain has its own buffers and scaling; nothing is
                // allocated ahead and nothing waits on a dequeue timeout.
                NATIVE_WINDOW_SET_BUFFER_COUNT
                | NATIVE_WINDOW_SET_DEQUEUE_TIMEOUT
                | NATIVE_WINDOW_ALLOCATE_BUFFERS => 0,
                // Interceptors (HWUI's ReliableSurface) wrap the buffer queue
                // functions, which only EGL uses on these windows and which
                // it does not reach through the window: registering one has
                // nothing to intercept.
                NATIVE_WINDOW_SET_CANCEL_INTERCEPTOR
                | NATIVE_WINDOW_SET_DEQUEUE_INTERCEPTOR
                | NATIVE_WINDOW_SET_PERFORM_INTERCEPTOR
                | NATIVE_WINDOW_SET_QUEUE_INTERCEPTOR
                | NATIVE_WINDOW_SET_QUERY_INTERCEPTOR => 0,
                NATIVE_WINDOW_GET_LAST_DEQUEUE_START
                | NATIVE_WINDOW_GET_LAST_DEQUEUE_DURATION
                | NATIVE_WINDOW_GET_LAST_QUEUE_DURATION => {
                    if _a == 0 {
                        return -EINVAL;
                    }
                    let s = w.stats.lock().unwrap_or_else(|e| e.into_inner());
                    let v = match op {
                        NATIVE_WINDOW_GET_LAST_DEQUEUE_START => s.last_dequeue_start_ns,
                        NATIVE_WINDOW_GET_LAST_DEQUEUE_DURATION => s.last_dequeue_ns,
                        _ => s.last_queue_ns,
                    };
                    // SAFETY: the caller passes an int64_t* (system/window.h).
                    unsafe { (_a as *mut i64).write_unaligned(v) };
                    0
                }
                // PixelCopy of the window: the swap chain gives out no
                // buffers, so there is none to read and no fence to wait
                // for. Both are said so: HWUI closes the fence it finds
                // here whatever the answer is (issue 81).
                NATIVE_WINDOW_GET_LAST_QUEUED_BUFFER | NATIVE_WINDOW_GET_LAST_QUEUED_BUFFER2 => {
                    if _a == 0 || _b == 0 {
                        return -EINVAL;
                    }
                    // SAFETY: the caller passes an AHardwareBuffer** and an
                    // int* (system/window.h).
                    unsafe {
                        (_a as *mut usize).write_unaligned(0);
                        (_b as *mut c_int).write_unaligned(-1);
                    }
                    0
                }
                // The swap chain shows sRGB; other data spaces are taken as
                // that.
                NATIVE_WINDOW_SET_BUFFERS_DATASPACE => 0,
                _ => -EINVAL,
            }
        })
    }
}

gfn! {
    /// The buffer queue (CPU rendering, media producers) is not available.
    unsafe fn no_buffer_queue() -> c_int {
        -ENOSYS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HANDLE;

    struct Fixed;
    impl WindowTarget for Fixed {
        fn size(&self) -> (u32, u32) {
            (320, 200)
        }
        fn surface_handle(&self) -> HANDLE {
            HANDLE::default()
        }
        fn presented(&self, _: u32, _: u32) {}
        fn presented_top_down(&self, _: u32, _: u32, _: bool) {}
    }

    #[test]
    fn query_perform_and_references() {
        let p = create(Arc::new(Fixed)) as usize;
        let w = lookup(p).expect("live");
        assert_eq!(w.anw.common.magic, ANDROID_NATIVE_WINDOW_MAGIC);
        assert_eq!(w.anw.common.version, 192);
        let mut v = 0;
        // SAFETY: host functions called directly with valid arguments.
        unsafe {
            assert_eq!(query(p as *const c_void, NATIVE_WINDOW_WIDTH, &mut v), 0);
            assert_eq!(v, 320);
            assert_eq!(query(p as *const c_void, NATIVE_WINDOW_HEIGHT, &mut v), 0);
            assert_eq!(v, 200);
            assert_eq!(query(p as *const c_void, 9999, &mut v), -EINVAL);
            assert_eq!(
                perform(p as *mut c_void, NATIVE_WINDOW_API_CONNECT, 1, 0, 0),
                0
            );
            // A buffer size and format of the producer's own.
            assert_eq!(perform(p as *mut c_void, 15, 160, 100, 0), 0);
            assert_eq!(perform(p as *mut c_void, 9, 4, 0, 0), 0);
            assert_eq!(perform(p as *mut c_void, 10, 1, 0, 0), 0);
            assert_eq!(query(p as *const c_void, NATIVE_WINDOW_WIDTH, &mut v), 0);
            assert_eq!(v, 160);
            assert_eq!(query(p as *const c_void, 6, &mut v), 0);
            assert_eq!(v, 320, "the default width stays the window's");
            assert_eq!(query(p as *const c_void, 2, &mut v), 0);
            assert_eq!(v, HAL_PIXEL_FORMAT_RGB_565);
            assert!(w.scale_to_window.load(Ordering::Relaxed));
            assert_eq!(perform(p as *mut c_void, 15, 160, 0, 0), -EINVAL);
            assert_eq!(perform(p as *mut c_void, 15, 0, 0, 0), 0);
            assert_eq!(w.buffer_size(), (320, 200));
            assert_eq!(perform(p as *mut c_void, 40, 0, 0, 0), 0, "frame rate");
            assert_eq!(perform(p as *mut c_void, 9, 0x22, 0, 0), -EINVAL);
            assert_eq!(perform(p as *mut c_void, 9999, 0, 0, 0), -EINVAL);
            // No frame to copy, and no fence: nothing the caller would
            // close or wait for.
            for op in [46, 49] {
                let (mut buffer, mut fence) = (1usize, 0 as c_int);
                let (b, f) = (&raw mut buffer as usize, &raw mut fence as usize);
                assert_eq!(perform(p as *mut c_void, op, b, f, 0), 0);
                assert_eq!((buffer, fence), (0, -1), "{op}");
                assert_eq!(perform(p as *mut c_void, op, b, 0, 0), -EINVAL);
            }
            assert_eq!(no_buffer_queue(), -ENOSYS);
            // Not a window.
            let other = 0i32;
            assert_eq!(
                query(&other as *const i32 as *const c_void, 0, &mut v),
                -EINVAL
            );
            inc_ref(p as *mut c_void);
        }
        release(p);
        assert!(lookup(p).is_some(), "one reference left");
        release(p);
        assert!(lookup(p).is_none(), "freed with the last reference");
    }
}
