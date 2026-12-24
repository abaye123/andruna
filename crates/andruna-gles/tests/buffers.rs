//! Tests of the gralloc host API, native buffer EGL images and EGL window
//! surfaces on buffer-queue windows (ADR 0072), against ANGLE on WARP,
//! through the addresses guest code gets (`andruna_gles::resolve`, guest
//! convention).
//!
//! They need ANGLE in `out/angle/<arch>/bin` (or `ANDRUNA_ANGLE_DIR`) and
//! skip without it, unless `ANDRUNA_REQUIRE_GLES=1`.

use std::collections::VecDeque;
use std::ffi::{c_int, c_void};
use std::path::PathBuf;
use std::sync::Mutex;

use andruna_gles::buffer::{self, Info, NativeWindowBuffer};
use andruna_gles::native_window::{ANDROID_NATIVE_WINDOW_MAGIC, ANativeWindow, NativeBase};

#[cfg(target_arch = "x86_64")]
macro_rules! g {
    (fn($($t:ty),*) $(-> $r:ty)?) => { unsafe extern "sysv64" fn($($t),*) $(-> $r)? };
}
#[cfg(not(target_arch = "x86_64"))]
macro_rules! g {
    (fn($($t:ty),*) $(-> $r:ty)?) => { unsafe extern "C" fn($($t),*) $(-> $r)? };
}

/// A host function with the guest convention (the test plays guest code).
#[cfg(target_arch = "x86_64")]
macro_rules! gfn {
    (fn $name:ident($($a:ident : $t:ty),*) -> $r:ty $body:block) => {
        unsafe extern "sysv64" fn $name($($a: $t),*) -> $r $body
    };
}
#[cfg(not(target_arch = "x86_64"))]
macro_rules! gfn {
    (fn $name:ident($($a:ident : $t:ty),*) -> $r:ty $body:block) => {
        unsafe extern "C" fn $name($($a: $t),*) -> $r $body
    };
}

macro_rules! f {
    ($name:literal, $($ty:tt)*) => {{
        let a = andruna_gles::resolve($name).unwrap_or_else(|| panic!("{} unresolved", $name));
        // SAFETY: `resolve` returns a function with the guest convention
        // and the prototype the caller spells.
        unsafe { core::mem::transmute::<usize, g!($($ty)*)>(a) }
    }};
}

const EGL_NONE: i32 = 0x3038;
const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_SCISSOR_TEST: u32 = 0x0C11;
const USAGE: u64 = 0x3 | 0x30 | buffer::GPU_TEXTURE | buffer::GPU_RENDER_TARGET;

fn setup() -> bool {
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    };
    let d = std::env::var_os("ANDRUNA_ANGLE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../out/angle")
                .join(arch)
                .join("bin")
        });
    if !d.join("libGLESv2.dll").is_file() {
        assert!(
            std::env::var_os("ANDRUNA_REQUIRE_GLES").is_none(),
            "ANGLE not built and ANDRUNA_REQUIRE_GLES is set"
        );
        eprintln!("skipped: ANGLE not built");
        return false;
    }
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        // SAFETY: set once, before any thread reads them.
        unsafe {
            std::env::set_var("ANDRUNA_ANGLE_DIR", &d);
            std::env::set_var("ANDRUNA_GLES_DEVICE", "warp");
        }
    });
    andruna_gles::angle::load().expect("ANGLE loads");
    true
}

/// The tests share ANGLE's default display; one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

struct Egl {
    dpy: usize,
    cfg: usize,
    ctx: usize,
}

fn egl() -> Egl {
    let get_display = f!("eglGetDisplay", fn(usize) -> usize);
    let initialize = f!("eglInitialize", fn(usize, *mut i32, *mut i32) -> u32);
    let choose = f!(
        "eglChooseConfig",
        fn(usize, *const i32, *mut usize, i32, *mut i32) -> u32
    );
    let create = f!(
        "eglCreateContext",
        fn(usize, usize, usize, *const i32) -> usize
    );
    // SAFETY: EGL calls with valid arguments.
    unsafe {
        let dpy = get_display(0);
        let (mut a, mut b) = (0, 0);
        assert_eq!(initialize(dpy, &mut a, &mut b), 1);
        // HWUI's choice: RGBA8, window surfaces, ES 2.
        let want = [
            0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3021, 8, 0x3033, 0x0004, 0x3040, 0x0004, EGL_NONE,
        ];
        let (mut cfg, mut n) = (0usize, 0);
        assert_eq!(choose(dpy, want.as_ptr(), &mut cfg, 1, &mut n), 1);
        assert_eq!(n, 1);
        let attrs = [0x3098, 2, EGL_NONE];
        let ctx = create(dpy, cfg, 0, attrs.as_ptr());
        assert_ne!(ctx, 0);
        Egl { dpy, cfg, ctx }
    }
}

/// A guest buffer: the native handle and the ANativeWindowBuffer the guest's
/// libui would make for an allocation.
struct GuestBuffer {
    info: Info,
    _handle: Box<[i32; 14]>,
    anwb: Box<NativeWindowBuffer>,
}

gfn! {
    fn no_ref(_p: usize) -> () {}
}

fn guest_buffer(w: u32, h: u32) -> GuestBuffer {
    let alloc = f!(
        "andruna_gralloc_allocate",
        fn(u32, u32, i32, u64, u32, *mut Info) -> c_int
    );
    let mut info = Info::default();
    // SAFETY: the host function with a valid out parameter.
    let r = unsafe { alloc(w, h, buffer::RGBA_8888, USAGE, 1, &mut info) };
    assert_eq!(r, 0);
    let handle = Box::new([
        12,
        0,
        buffer::HANDLE_INTS,
        buffer::HANDLE_MAGIC,
        (info.id & 0xffff_ffff) as i32,
        (info.id >> 32) as i32,
        w as i32,
        h as i32,
        buffer::RGBA_8888,
        USAGE as i32,
        0,
        info.stride as i32,
        1,
        info.bytes as i32,
    ]);
    let anwb = Box::new(NativeWindowBuffer {
        common: NativeBase {
            magic: buffer::ANDROID_NATIVE_BUFFER_MAGIC,
            version: size_of::<NativeWindowBuffer>() as c_int,
            reserved: [0; 4],
            inc_ref: no_ref as usize,
            dec_ref: no_ref as usize,
        },
        width: w as c_int,
        height: h as c_int,
        stride: info.stride as c_int,
        format: buffer::RGBA_8888,
        usage_deprecated: USAGE as c_int,
        layer_count: 1,
        reserved: [0],
        handle: handle.as_ptr() as usize,
        usage: USAGE,
        reserved_proc: [0; 7],
    });
    GuestBuffer {
        info,
        _handle: handle,
        anwb,
    }
}

/// Locks a buffer for reading and returns its rows (top row first in
/// memory order), RGBA.
fn read_buffer(b: &GuestBuffer) -> Vec<[u8; 4]> {
    let lock = f!(
        "andruna_gralloc_lock",
        fn(u64, u64, i32, i32, i32, i32, *mut *mut c_void) -> c_int
    );
    let unlock = f!("andruna_gralloc_unlock", fn(u64) -> c_int);
    let mut p: *mut c_void = std::ptr::null_mut();
    // SAFETY: host functions; the lock returns stride x height pixels.
    unsafe {
        assert_eq!(lock(b.info.id, 0x3, 0, 0, 0, 0, &mut p), 0);
        let px = p as *const [u8; 4];
        let mut out = Vec::new();
        for y in 0..b.info.height {
            for x in 0..b.info.width {
                out.push(px.add((y * b.info.stride + x) as usize).read());
            }
        }
        assert_eq!(unlock(b.info.id), 0);
        out
    }
}

fn release(b: &GuestBuffer) {
    let rel = f!("andruna_gralloc_release", fn(u64) -> ());
    // SAFETY: the host function.
    unsafe { rel(b.info.id) };
}

/// CPU writes reach the texture, an EGL image of the buffer samples them,
/// GPU rendering into the image reaches the CPU, and references count.
#[test]
fn buffer_lock_and_native_buffer_image() {
    if !setup() {
        return;
    }
    let _s = SERIAL.lock().unwrap();
    let e = egl();
    let b = guest_buffer(16, 8);
    assert_eq!(b.info.stride, 16);
    let lock = f!(
        "andruna_gralloc_lock",
        fn(u64, u64, i32, i32, i32, i32, *mut *mut c_void) -> c_int
    );
    let unlock = f!("andruna_gralloc_unlock", fn(u64) -> c_int);
    // Write: the left half green, the right half blue.
    let mut p: *mut c_void = std::ptr::null_mut();
    // SAFETY: host functions; 16 x 8 pixels of RGBA.
    unsafe {
        assert_eq!(lock(b.info.id, 0x30, 0, 0, 0, 0, &mut p), 0);
        let px = p as *mut [u8; 4];
        for y in 0..8 {
            for x in 0..16 {
                let v = if x < 8 {
                    [0, 255, 0, 255]
                } else {
                    [0, 0, 255, 255]
                };
                px.add(y * 16 + x).write(v);
            }
        }
        assert_eq!(
            lock(b.info.id, 0x30, 0, 0, 0, 0, &mut p),
            -16,
            "one lock at a time"
        );
        assert_eq!(unlock(b.info.id), 0);
    }
    assert_eq!(read_buffer(&b)[0], [0, 255, 0, 255]);
    assert_eq!(read_buffer(&b)[15], [0, 0, 255, 255]);

    let get_client = f!("eglGetNativeClientBufferANDROID", fn(usize) -> usize);
    let create_image = f!(
        "eglCreateImageKHR",
        fn(usize, usize, u32, usize, *const i32) -> usize
    );
    let destroy_image = f!("eglDestroyImageKHR", fn(usize, usize) -> u32);
    let query = f!("eglQueryString", fn(usize, i32) -> *const std::ffi::c_char);
    let make_current = f!("eglMakeCurrent", fn(usize, usize, usize, usize) -> u32);
    let gen_tex = f!("glGenTextures", fn(i32, *mut u32));
    let bind_tex = f!("glBindTexture", fn(u32, u32));
    let target = f!("glEGLImageTargetTexture2DOES", fn(u32, usize));
    let gen_fb = f!("glGenFramebuffers", fn(i32, *mut u32));
    let bind_fb = f!("glBindFramebuffer", fn(u32, u32));
    let attach = f!("glFramebufferTexture2D", fn(u32, u32, u32, u32, i32));
    let status = f!("glCheckFramebufferStatus", fn(u32) -> u32);
    let read = f!(
        "glReadPixels",
        fn(i32, i32, i32, i32, u32, u32, *mut c_void)
    );
    let clear_color = f!("glClearColor", fn(f32, f32, f32, f32));
    let clear = f!("glClear", fn(u32));
    let enable = f!("glEnable", fn(u32));
    let disable = f!("glDisable", fn(u32));
    let scissor = f!("glScissor", fn(i32, i32, i32, i32));
    let finish = f!("glFinish", fn());
    // SAFETY: EGL and GL calls with valid arguments on the test's context.
    unsafe {
        let ext = std::ffi::CStr::from_ptr(query(e.dpy, 0x3055)).to_string_lossy();
        assert!(
            ext.contains("EGL_ANDROID_get_native_client_buffer"),
            "{ext}"
        );
        assert!(ext.contains("EGL_ANDROID_image_native_buffer"));
        assert_eq!(make_current(e.dpy, 0, 0, e.ctx), 1, "surfaceless");
        let cb = get_client(&*b.anwb as *const NativeWindowBuffer as usize);
        assert_eq!(cb, &*b.anwb as *const NativeWindowBuffer as usize);
        let zero = [0u8; size_of::<NativeWindowBuffer>()];
        assert_eq!(get_client(zero.as_ptr() as usize), 0, "not a buffer");
        let attrs = [0x30D2, 1, EGL_NONE];
        let img = create_image(e.dpy, 0, 0x3140, cb, attrs.as_ptr());
        assert_ne!(img, 0, "EGL image of a native buffer");
        let (mut tex, mut fb) = (0u32, 0u32);
        gen_tex(1, &mut tex);
        bind_tex(GL_TEXTURE_2D, tex);
        target(GL_TEXTURE_2D, img);
        gen_fb(1, &mut fb);
        bind_fb(GL_FRAMEBUFFER, fb);
        attach(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
        assert_eq!(status(GL_FRAMEBUFFER), GL_FRAMEBUFFER_COMPLETE);
        // The CPU's pixels, sampled through GL (texture row 0 is memory row 0).
        let mut px = [0u8; 4];
        read(
            1,
            0,
            1,
            1,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            px.as_mut_ptr().cast(),
        );
        assert_eq!(px, [0, 255, 0, 255]);
        read(
            14,
            0,
            1,
            1,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            px.as_mut_ptr().cast(),
        );
        assert_eq!(px, [0, 0, 255, 255]);
        // GPU rendering into the image: the first four rows red.
        enable(GL_SCISSOR_TEST);
        scissor(0, 0, 16, 4);
        clear_color(1.0, 0.0, 0.0, 1.0);
        clear(GL_COLOR_BUFFER_BIT);
        disable(GL_SCISSOR_TEST);
        finish();
        bind_fb(GL_FRAMEBUFFER, 0);
        assert_eq!(destroy_image(e.dpy, img), 1);
        make_current(e.dpy, 0, 0, 0);
    }
    let rows = read_buffer(&b);
    assert_eq!(rows[0], [255, 0, 0, 255], "GPU writes reach the CPU");
    assert_eq!(rows[7 * 16], [0, 255, 0, 255]);
    let retain = f!("andruna_gralloc_retain", fn(u64) -> c_int);
    let live = buffer::live();
    // SAFETY: host function.
    assert_eq!(unsafe { retain(b.info.id) }, 0);
    release(&b);
    assert_eq!(buffer::live(), live, "one reference left");
    release(&b);
    assert_eq!(buffer::live(), live - 1, "freed with the last reference");
    // SAFETY: host function.
    assert_eq!(unsafe { retain(b.info.id) }, -22);
}

// --- a buffer-queue window, as libgui's Surface is one -----------------------

#[repr(C)]
struct QueueWindow {
    anw: ANativeWindow,
    state: Mutex<QueueState>,
}

#[derive(Default)]
struct QueueState {
    free: VecDeque<usize>,
    queued: Vec<(usize, u32)>,
    transform: u32,
    connected: bool,
    usage: u64,
    format: i32,
    refs: i32,
    /// `NATIVE_WINDOW_CONSUMER_USAGE_BITS`.
    consumer: u64,
    /// `NATIVE_WINDOW_DEFAULT_WIDTH` and `_HEIGHT`.
    size: [c_int; 2],
}

fn state(w: usize) -> std::sync::MutexGuard<'static, QueueState> {
    // SAFETY: the test's own window, alive for the test.
    unsafe { &*(w as *const QueueWindow) }.state.lock().unwrap()
}

gfn! {
    fn q_inc(w: usize) -> () { state(w).refs += 1; }
}
gfn! {
    fn q_dec(w: usize) -> () { state(w).refs -= 1; }
}
gfn! {
    fn q_interval(_w: usize, _i: c_int) -> c_int { 0 }
}
gfn! {
    fn q_query(w: usize, what: c_int, v: *mut c_int) -> c_int {
        let (consumer, size) = {
            let s = state(w);
            (s.consumer as c_int, s.size)
        };
        let r = match what {
            0 => 32,
            1 => 16,
            6 | 7 => size[what as usize - 6],
            10 => consumer,
            _ => 0,
        };
        // SAFETY: the caller's out parameter.
        unsafe { v.write(r) };
        0
    }
}
gfn! {
    fn q_perform(w: usize, op: c_int, a: usize) -> c_int {
        let mut s = state(w);
        match op {
            13 => s.connected = a == 1,
            14 => s.connected = false,
            6 => s.transform = a as u32,
            9 => s.format = a as i32,
            30 => s.usage = a as u64,
            _ => return -22,
        }
        0
    }
}
gfn! {
    fn q_dequeue(w: usize, out: *mut usize, fence: *mut c_int) -> c_int {
        let Some(b) = state(w).free.pop_front() else { return -11 };
        // SAFETY: the caller's out parameters.
        unsafe {
            out.write(b);
            fence.write(-1);
        }
        0
    }
}
gfn! {
    fn q_queue(w: usize, b: usize, _fence: c_int) -> c_int {
        let mut s = state(w);
        let t = s.transform;
        s.queued.push((b, t));
        s.free.push_back(b);
        0
    }
}
gfn! {
    fn q_cancel(w: usize, b: usize, _fence: c_int) -> c_int {
        state(w).free.push_front(b);
        0
    }
}
gfn! {
    fn q_unused(_w: usize) -> c_int { -38 }
}

/// A window whose queue has these buffers and a consumer with this usage.
fn queue_window(bufs: &[GuestBuffer], consumer: u64) -> Box<QueueWindow> {
    Box::new(QueueWindow {
        anw: ANativeWindow {
            common: NativeBase {
                magic: ANDROID_NATIVE_WINDOW_MAGIC,
                version: size_of::<ANativeWindow>() as c_int,
                reserved: [0; 4],
                inc_ref: q_inc as usize,
                dec_ref: q_dec as usize,
            },
            flags: 0,
            min_swap_interval: 0,
            max_swap_interval: 1,
            xdpi: 96.0,
            ydpi: 96.0,
            oem: [0; 4],
            set_swap_interval: q_interval as usize,
            dequeue_buffer_deprecated: q_unused as usize,
            lock_buffer_deprecated: q_unused as usize,
            queue_buffer_deprecated: q_unused as usize,
            query: q_query as usize,
            perform: q_perform as usize,
            cancel_buffer_deprecated: q_unused as usize,
            dequeue_buffer: q_dequeue as usize,
            queue_buffer: q_queue as usize,
            cancel_buffer: q_cancel as usize,
        },
        state: Mutex::new(QueueState {
            free: bufs
                .iter()
                .map(|b| &*b.anwb as *const NativeWindowBuffer as usize)
                .collect(),
            consumer,
            ..QueueState::default()
        }),
    })
}

/// HWUI's offscreen path: an EGL window surface on a buffer queue renders
/// into the dequeued buffers, which are queued with the vertical flip, and
/// the guest's surface handle follows each new buffer.
#[test]
fn window_surface_on_a_buffer_queue() {
    if !setup() {
        return;
    }
    let _s = SERIAL.lock().unwrap();
    let e = egl();
    let bufs = [guest_buffer(32, 16), guest_buffer(32, 16)];
    let win = queue_window(&bufs, 0);
    let w = &*win as *const QueueWindow as usize;

    let create = f!(
        "eglCreateWindowSurface",
        fn(usize, usize, usize, *const i32) -> usize
    );
    let destroy = f!("eglDestroySurface", fn(usize, usize) -> u32);
    let make_current = f!("eglMakeCurrent", fn(usize, usize, usize, usize) -> u32);
    let swap = f!("eglSwapBuffers", fn(usize, usize) -> u32);
    let current = f!("eglGetCurrentSurface", fn(i32) -> usize);
    let query_surface = f!("eglQuerySurface", fn(usize, usize, i32, *mut i32) -> u32);
    let clear_color = f!("glClearColor", fn(f32, f32, f32, f32));
    let clear = f!("glClear", fn(u32));
    let enable = f!("glEnable", fn(u32));
    let disable = f!("glDisable", fn(u32));
    let scissor = f!("glScissor", fn(i32, i32, i32, i32));
    let colors = [(1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0)];
    // SAFETY: EGL and GL calls with valid arguments; the window outlives
    // the surface.
    unsafe {
        let s = create(e.dpy, e.cfg, w, [EGL_NONE].as_ptr());
        assert_ne!(s, 0, "window surface on a buffer queue");
        {
            let st = state(w);
            assert!(st.connected, "connected as NATIVE_WINDOW_API_EGL");
            assert_eq!(st.format, buffer::RGBA_8888);
            assert_eq!(st.usage, buffer::GPU_TEXTURE | buffer::GPU_RENDER_TARGET);
            assert_eq!(st.refs, 1, "the surface holds a reference");
        }
        assert_eq!(make_current(e.dpy, s, s, e.ctx), 1);
        let mut v = 0;
        assert_eq!(query_surface(e.dpy, s, 0x3057, &mut v), 1);
        assert_eq!(v, 32, "the buffer's width");
        for (r, g, b) in colors {
            clear_color(r, g, b, 1.0);
            clear(GL_COLOR_BUFFER_BIT);
            // OpenGL's top rows (y up) white.
            enable(GL_SCISSOR_TEST);
            scissor(0, 12, 32, 4);
            clear_color(1.0, 1.0, 1.0, 1.0);
            clear(GL_COLOR_BUFFER_BIT);
            disable(GL_SCISSOR_TEST);
            assert_eq!(swap(e.dpy, s), 1);
            assert_eq!(current(0x3059), s, "the guest's handle stays current");
        }
        assert_eq!(make_current(e.dpy, 0, 0, 0), 1);
        assert_eq!(destroy(e.dpy, s), 1);
    }
    let st = state(w);
    assert!(!st.connected, "disconnected at destruction");
    assert_eq!(st.refs, 0);
    assert_eq!(st.queued.len(), 3);
    assert!(
        st.queued.iter().all(|(_, t)| *t == 2),
        "FLIP_V on every buffer"
    );
    let ids: Vec<usize> = st.queued.iter().map(|(b, _)| *b).collect();
    assert_ne!(ids[0], ids[1], "buffers alternate");
    assert_eq!(ids[0], ids[2]);
    drop(st);
    // The last frame (blue) is in the first buffer: memory row 0 is GL's
    // bottom row, the white rows are at the end.
    let rows = read_buffer(&bufs[0]);
    assert_eq!(rows[0], [0, 0, 255, 255]);
    assert_eq!(rows[15 * 32], [255, 255, 255, 255]);
    let rows = read_buffer(&bufs[1]);
    assert_eq!(rows[0], [0, 255, 0, 255]);
    for b in &bufs {
        release(b);
    }
}

/// An `ImageReader`'s queue (ADR 0278): the first row of every buffer is the
/// top of the image, there is no transform to apply, and what the guest sees
/// of its surface is as with any other, also when the buffers change size. A
/// buffer is taken from the queue for the swap only.
#[test]
fn a_consumer_that_ignores_the_transform_has_the_top_row_first() {
    if !setup() {
        return;
    }
    let _s = SERIAL.lock().unwrap();
    let e = egl();
    let bufs = [guest_buffer(32, 16), guest_buffer(20, 24)];
    let win = queue_window(&bufs, 0x3 | buffer::TOP_DOWN);
    let w = &*win as *const QueueWindow as usize;
    let create = f!(
        "eglCreateWindowSurface",
        fn(usize, usize, usize, *const i32) -> usize
    );
    let destroy = f!("eglDestroySurface", fn(usize, usize) -> u32);
    let make_current = f!("eglMakeCurrent", fn(usize, usize, usize, usize) -> u32);
    let swap = f!("eglSwapBuffers", fn(usize, usize) -> u32);
    let current = f!("eglGetCurrentSurface", fn(i32) -> usize);
    let current_context = f!("eglGetCurrentContext", fn() -> usize);
    let query_surface = f!("eglQuerySurface", fn(usize, usize, i32, *mut i32) -> u32);
    let error = f!("glGetError", fn() -> u32);
    let clear_color = f!("glClearColor", fn(f32, f32, f32, f32));
    let clear = f!("glClear", fn(u32));
    let enable = f!("glEnable", fn(u32));
    let scissor = f!("glScissor", fn(i32, i32, i32, i32));
    let read = f!(
        "glReadPixels",
        fn(i32, i32, i32, i32, u32, u32, *mut c_void)
    );
    // SAFETY: EGL and GL calls with valid arguments; the window outlives
    // the surface.
    unsafe {
        let s = create(e.dpy, e.cfg, w, [EGL_NONE].as_ptr());
        assert_ne!(s, 0);
        assert_eq!(make_current(e.dpy, s, s, e.ctx), 1);
        // The state of the guest's context stays on over the swaps.
        enable(GL_SCISSOR_TEST);
        for (width, height, blue, next) in [
            (32, 16, 0.0, [20, 24]),
            (20, 24, 1.0, [32, 16]),
            (32, 16, 1.0, [32, 16]),
        ] {
            assert_eq!(state(w).free.len(), 2, "none is dequeued");
            let mut v = [0; 2];
            assert_eq!(query_surface(e.dpy, s, 0x3057, &mut v[0]), 1);
            assert_eq!(query_surface(e.dpy, s, 0x3056, &mut v[1]), 1);
            assert_eq!(v, [width, height], "the size of the buffer");
            // Red or magenta, and OpenGL's top four rows (y up) white, but
            // green at the left.
            scissor(0, 0, width, height);
            clear_color(1.0, 0.0, blue, 1.0);
            clear(GL_COLOR_BUFFER_BIT);
            scissor(0, height - 4, width, 4);
            clear_color(1.0, 1.0, 1.0, 1.0);
            clear(GL_COLOR_BUFFER_BIT);
            scissor(0, height - 4, 5, 4);
            clear_color(0.0, 1.0, 0.0, 1.0);
            clear(GL_COLOR_BUFFER_BIT);
            let mut px = [0u8; 4];
            let p = px.as_mut_ptr().cast();
            read(0, height - 1, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, p);
            assert_eq!(px, [0, 255, 0, 255], "the guest reads y up");
            // From the next frame on.
            state(w).size = next;
            assert_eq!(swap(e.dpy, s), 1);
            assert_eq!((current(0x3059), current(0x305A)), (s, s));
            assert_eq!(current_context(), e.ctx);
            assert_eq!(error(), 0);
        }
        assert_eq!(make_current(e.dpy, 0, 0, 0), 1);
        assert_eq!(destroy(e.dpy, s), 1);
    }
    let st = state(w);
    assert_eq!(st.refs, 0);
    let queued: Vec<u32> = st.queued.iter().map(|(_, t)| *t).collect();
    assert_eq!(queued, [0; 3], "no transform");
    drop(st);
    for (b, blue) in [(&bufs[0], 255), (&bufs[1], 255)] {
        let (width, height) = (b.info.width as usize, b.info.height as usize);
        let rows = read_buffer(b);
        for (y, row) in rows.chunks(width).enumerate() {
            let left = if y < 4 {
                [0, 255, 0, 255]
            } else {
                [255, 0, blue, 255]
            };
            let right = if y < 4 { [255; 4] } else { [255, 0, blue, 255] };
            assert_eq!(row[..5], [left; 5], "{width}x{height} row {y}");
            assert_eq!(row[5..], vec![right; width - 5], "{width}x{height} row {y}");
        }
        release(b);
    }
}

/// A buffer in memory has no texture, so no EGL image either.
#[test]
fn a_buffer_in_memory_is_no_image() {
    if !setup() {
        return;
    }
    let _s = SERIAL.lock().unwrap();
    let e = egl();
    let mut b = guest_buffer(16, 8);
    let i = buffer::allocate(16, 8, buffer::YCBCR_420_888, 0x33, 1).unwrap();
    let texture = std::mem::replace(&mut b.info, i);
    (b._handle[4], b._handle[5]) = (i.id as i32, (i.id >> 32) as i32);
    let create_image = f!(
        "eglCreateImageKHR",
        fn(usize, usize, u32, usize, *const i32) -> usize
    );
    let error = f!("eglGetError", fn() -> i32);
    let buffer = &*b.anwb as *const NativeWindowBuffer as usize;
    // SAFETY: EGL calls with valid arguments.
    unsafe {
        assert_eq!(
            create_image(e.dpy, 0, 0x3140, buffer, [EGL_NONE].as_ptr()),
            0
        );
        assert_eq!(error(), 0x300C, "EGL_BAD_PARAMETER");
    }
    buffer::release(i.id);
    buffer::release(texture.id);
}
