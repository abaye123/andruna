//! EGL window surfaces on buffer-queue windows (ADR 0072).
//!
//! An `ANativeWindow` that is not one of andruna-gles' own windows (a libgui
//! `Surface` over a `BufferQueue`, for example the producer of an
//! `ImageReader`, a `SurfaceTexture` or HWUI's offscreen tests) is driven
//! the way Android's EGL drives it: connect as `NATIVE_WINDOW_API_EGL`,
//! dequeue a buffer, render, queue it at `eglSwapBuffers`, dequeue the next.
//! Every buffer is a texture of Andruna's gralloc back end ([`crate::buffer`])
//! on ANGLE's device, rendered through an ANGLE pbuffer on that texture
//! (cached per buffer). The guest's `EGLSurface` handle keeps its value; the
//! pbuffer behind it changes with every swap, and the calling thread's
//! current surfaces follow.
//!
//! ANGLE renders in OpenGL's row order (the first row of the texture is
//! the bottom of the image), while Android's EGL fills buffers top-down, so
//! every buffer is queued with the `NATIVE_WINDOW_TRANSFORM_FLIP_V`
//! transform, which consumers (SurfaceFlinger's composition, `GLConsumer`'s
//! transform matrix, `CpuConsumer`'s `transform`) apply. An app's own buffer
//! transform on such a surface is replaced.
//!
//! Fences: buffers carry no fence (ADR 0062); producer and consumer of an
//! in-process queue use the same Direct3D device and immediate context, so
//! a `glFlush` before `queueBuffer` orders the GPU work.

use std::collections::HashMap;
use std::ffi::c_int;

use crate::egl::{self, EglError};

// perform() operations (system/window.h).
const NATIVE_WINDOW_SET_BUFFERS_TRANSFORM: c_int = 6;
const NATIVE_WINDOW_SET_BUFFERS_FORMAT: c_int = 9;
const NATIVE_WINDOW_API_CONNECT: c_int = 13;
const NATIVE_WINDOW_API_DISCONNECT: c_int = 14;
const NATIVE_WINDOW_SET_USAGE64: c_int = 30;
const NATIVE_WINDOW_API_EGL: usize = 1;
const NATIVE_WINDOW_TRANSFORM_FLIP_V: usize = 2;

/// `GRALLOC_USAGE_HW_TEXTURE | GRALLOC_USAGE_HW_RENDER`: what an EGL
/// producer's buffers need.
const EGL_USAGE: u64 = crate::buffer::GPU_TEXTURE | crate::buffer::GPU_RENDER_TARGET;

type Query = gty!(fn(usize, c_int, *mut c_int) -> c_int);
type Perform = gty!(fn(usize, c_int, usize) -> c_int);
type Dequeue = gty!(fn(usize, *mut usize, *mut c_int) -> c_int);
type Queue = gty!(fn(usize, usize, c_int) -> c_int);
type SetInterval = gty!(fn(usize, c_int) -> c_int);
type Ref = gty!(fn(usize));

/// A guest `ANativeWindow` (layout in [`crate::native_window::ANativeWindow`]).
struct Window(usize);

impl Window {
    fn anw(&self) -> &crate::native_window::ANativeWindow {
        // SAFETY: checked to be an ANativeWindow at creation; the reference
        // this surface holds keeps it alive.
        unsafe { &*(self.0 as *const crate::native_window::ANativeWindow) }
    }

    fn perform(&self, op: c_int, arg: usize) -> c_int {
        // SAFETY: the window's own function, called on a guest thread (the
        // caller of the EGL function). perform is variadic; integer
        // arguments arrive in the same registers as named ones.
        unsafe { std::mem::transmute::<usize, Perform>(self.anw().perform)(self.0, op, arg) }
    }

    fn query(&self, what: c_int) -> Option<c_int> {
        let mut v = 0;
        // SAFETY: as above.
        let r =
            unsafe { std::mem::transmute::<usize, Query>(self.anw().query)(self.0, what, &mut v) };
        (r == 0).then_some(v)
    }

    fn dequeue(&self) -> Result<usize, c_int> {
        let mut b = 0usize;
        let mut fence: c_int = -1;
        // SAFETY: as above, with valid out parameters.
        let r = unsafe {
            std::mem::transmute::<usize, Dequeue>(self.anw().dequeue_buffer)(
                self.0, &mut b, &mut fence,
            )
        };
        if r != 0 || b == 0 {
            return Err(if r != 0 { r } else { -22 });
        }
        if fence >= 0 && crate::tracing() {
            // Andruna's buffers never carry fences (ADR 0062); one from
            // elsewhere cannot be waited on here.
            crate::log(format_args!(
                "queue surface: dequeued buffer with fence {fence}"
            ));
        }
        Ok(b)
    }

    fn queue(&self, b: usize) -> c_int {
        // SAFETY: as above; the buffer was dequeued from this window.
        unsafe { std::mem::transmute::<usize, Queue>(self.anw().queue_buffer)(self.0, b, -1) }
    }

    fn cancel(&self, b: usize) -> c_int {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, Queue>(self.anw().cancel_buffer)(self.0, b, -1) }
    }

    fn set_interval(&self, i: c_int) -> c_int {
        // SAFETY: as above.
        unsafe {
            std::mem::transmute::<usize, SetInterval>(self.anw().set_swap_interval)(self.0, i)
        }
    }

    fn inc_ref(&self) {
        // SAFETY: the window's reference counting functions.
        unsafe { std::mem::transmute::<usize, Ref>(self.anw().common.inc_ref)(self.0) }
    }

    fn dec_ref(&self) {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, Ref>(self.anw().common.dec_ref)(self.0) }
    }
}

/// Whether `p` looks like an `ANativeWindow` (its magic).
///
/// # Safety
///
/// `p` is null or points at readable memory of at least the window size.
pub unsafe fn is_native_window(p: usize) -> bool {
    if p == 0 || !p.is_multiple_of(8) {
        return false;
    }
    // SAFETY: the caller's pointer (contract).
    let magic = unsafe { (p as *const c_int).read() };
    magic == crate::native_window::ANDROID_NATIVE_WINDOW_MAGIC
}

/// An EGL surface on a buffer-queue window.
pub struct QueueSurface {
    dpy: usize,
    config: usize,
    window: Window,
    /// The dequeued buffer the guest renders to (an `ANativeWindowBuffer*`).
    buffer: usize,
    /// ANGLE pbuffers by buffer id.
    pbuffers: HashMap<u64, usize>,
    /// The pbuffer of `buffer`, readable without the surface's lock.
    pub shared_pbuffer: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    attribs: Vec<i32>,
    pub frames: u64,
}

// SAFETY: the window and buffers are guest objects used from whichever
// thread calls EGL with this surface, as on Android.
unsafe impl Send for QueueSurface {}

impl QueueSurface {
    /// Connects to the window and dequeues the first buffer.
    pub fn create(
        dpy: usize,
        config: usize,
        win: usize,
        hal_format: c_int,
        attribs: Vec<i32>,
    ) -> Result<QueueSurface, EglError> {
        let window = Window(win);
        let r = window.perform(NATIVE_WINDOW_API_CONNECT, NATIVE_WINDOW_API_EGL);
        if r != 0 {
            if crate::tracing() {
                crate::log(format_args!("queue surface: connect: {r}"));
            }
            return Err(EglError::BadAlloc);
        }
        window.inc_ref();
        if hal_format != 0 {
            window.perform(NATIVE_WINDOW_SET_BUFFERS_FORMAT, hal_format as usize);
        }
        window.perform(NATIVE_WINDOW_SET_USAGE64, EGL_USAGE as usize);
        let mut s = QueueSurface {
            dpy,
            config,
            window,
            buffer: 0,
            pbuffers: HashMap::new(),
            shared_pbuffer: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            attribs,
            frames: 0,
        };
        s.next()?;
        if crate::tracing() {
            crate::log(format_args!(
                "queue surface on window {win:#x} ({}x{})",
                s.window.query(0).unwrap_or(-1),
                s.window.query(1).unwrap_or(-1)
            ));
        }
        Ok(s)
    }

    /// The ANGLE pbuffer for a dequeued buffer.
    fn pbuffer_for(&mut self, b: usize) -> Result<usize, EglError> {
        // SAFETY: a buffer the window just handed out.
        let id =
            unsafe { crate::buffer::id_of_native_buffer(b) }.ok_or(EglError::BadNativeWindow)?;
        // Buffers freed since (reallocated by the queue) drop their pbuffers.
        let dead: Vec<u64> = self
            .pbuffers
            .keys()
            .copied()
            .filter(|i| crate::buffer::info(*i).is_none())
            .collect();
        for i in dead {
            if let Some(p) = self.pbuffers.remove(&i) {
                egl::destroy_surface_raw(self.dpy, p);
            }
        }
        if let Some(&p) = self.pbuffers.get(&id) {
            return Ok(p);
        }
        let tex = crate::buffer::texture(id).ok_or(EglError::BadNativeWindow)?;
        use windows::core::Interface;
        let p =
            egl::pbuffer_from_texture(self.dpy, self.config, tex.as_raw() as usize, &self.attribs)?;
        self.pbuffers.insert(id, p);
        Ok(p)
    }

    /// Dequeues the next buffer and points the surface at its pbuffer.
    fn next(&mut self) -> Result<(), EglError> {
        let b = self.window.dequeue().map_err(|e| {
            if crate::tracing() {
                crate::log(format_args!("queue surface: dequeueBuffer: {e}"));
            }
            EglError::BadSurface
        })?;
        let p = match self.pbuffer_for(b) {
            Ok(p) => p,
            Err(e) => {
                self.window.cancel(b);
                return Err(e);
            }
        };
        let old = self
            .shared_pbuffer
            .swap(p, std::sync::atomic::Ordering::AcqRel);
        self.buffer = b;
        if old != 0 && old != p {
            // The calling thread's current surfaces follow the new buffer.
            let cur = egl::Current::get();
            if cur.ctx != 0 && (cur.draw == old || cur.read == old) {
                let draw = if cur.draw == old { p } else { cur.draw };
                let read = if cur.read == old { p } else { cur.read };
                egl::make_current_raw(cur.dpy, draw, read, cur.ctx);
            }
        }
        Ok(())
    }

    /// `eglSwapBuffers`: queues the buffer and dequeues the next.
    pub fn swap(&mut self) -> Result<(), EglError> {
        if self.buffer == 0 {
            self.next()?;
        }
        egl::flush();
        self.window.perform(
            NATIVE_WINDOW_SET_BUFFERS_TRANSFORM,
            NATIVE_WINDOW_TRANSFORM_FLIP_V,
        );
        let b = std::mem::replace(&mut self.buffer, 0);
        let r = self.window.queue(b);
        if r != 0 {
            if crate::tracing() {
                crate::log(format_args!("queue surface: queueBuffer: {r}"));
            }
            return Err(EglError::BadSurface);
        }
        self.frames += 1;
        self.next()
    }

    /// `eglPresentationTimeANDROID`: the time of the buffers queued next.
    pub fn set_time(&self, ns: i64) {
        self.window.perform(
            crate::native_window::NATIVE_WINDOW_SET_BUFFERS_TIMESTAMP,
            ns as usize,
        );
    }

    pub fn set_interval(&self, interval: i32) {
        self.window.set_interval(interval);
    }
}

impl Drop for QueueSurface {
    fn drop(&mut self) {
        if self.buffer != 0 {
            self.window.cancel(self.buffer);
        }
        let cur = egl::Current::get();
        for (_, p) in self.pbuffers.drain() {
            if cur.ctx != 0 && (cur.draw == p || cur.read == p) {
                egl::make_current_raw(cur.dpy, 0, 0, cur.ctx);
            }
            egl::destroy_surface_raw(self.dpy, p);
        }
        self.window
            .perform(NATIVE_WINDOW_API_DISCONNECT, NATIVE_WINDOW_API_EGL);
        self.window.dec_ref();
    }
}
