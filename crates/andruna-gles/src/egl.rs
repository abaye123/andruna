//! The EGL functions andruna-gles implements on top of ANGLE.
//!
//! Everything else goes straight to ANGLE (through [`crate::thunk`]). The
//! host versions here cover what differs between Android and ANGLE on
//! Windows:
//!
//! - the default display is ANGLE's Direct3D 11 display
//!   (`ANDRUNA_GLES_DEVICE=warp` selects WARP, the software rasterizer);
//!   `EGL_PLATFORM_ANDROID_KHR` maps to it;
//! - window surfaces are made for Andruna's `ANativeWindow`s
//!   ([`crate::window::WindowSurface`]); their `EGLSurface` handles are
//!   this module's, translated to the ANGLE pbuffer in every function that
//!   takes or returns a surface;
//! - `EGL_NATIVE_VISUAL_ID` is the Android pixel format of the config, and
//!   `EGL_RECORDABLE_ANDROID` (configs of 8 bits a channel, ADR 0258) and
//!   `EGL_FRAMEBUFFER_TARGET_ANDROID` (none) are answered;
//! - `eglGetProcAddress` returns guest-callable addresses;
//! - `eglGetError` also reports errors raised here.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::core::Interface;

use crate::angle::angle_fn;
use crate::queue::QueueSurface;
use crate::window::WindowSurface;

pub const EGL_FALSE: u32 = 0;
pub const EGL_TRUE: u32 = 1;
pub const EGL_NONE: i32 = 0x3038;
const EGL_CONTEXT_CLIENT_VERSION: i32 = 0x3098;
pub const EGL_SUCCESS: i32 = 0x3000;
pub const EGL_ALPHA_SIZE: i32 = 0x3021;
pub const EGL_BLUE_SIZE: i32 = 0x3022;
pub const EGL_GREEN_SIZE: i32 = 0x3023;
pub const EGL_RED_SIZE: i32 = 0x3024;
pub const EGL_NATIVE_VISUAL_ID: i32 = 0x302E;
pub const EGL_HEIGHT: i32 = 0x3056;
pub const EGL_WIDTH: i32 = 0x3057;
pub const EGL_DRAW: i32 = 0x3059;
pub const EGL_READ: i32 = 0x305A;
pub const EGL_RENDER_BUFFER: i32 = 0x3086;
pub const EGL_BACK_BUFFER: i32 = 0x3084;
pub const EGL_GL_COLORSPACE_KHR: i32 = 0x309D;
pub const EGL_GL_COLORSPACE_LINEAR_KHR: i32 = 0x308A;
pub const EGL_PLATFORM_ANDROID_KHR: u32 = 0x3141;
pub const EGL_RECORDABLE_ANDROID: i32 = 0x3142;
pub const EGL_FRAMEBUFFER_TARGET_ANDROID: i32 = 0x3147;
pub const EGL_PLATFORM_ANGLE_ANGLE: u32 = 0x3202;
pub const EGL_PLATFORM_ANGLE_TYPE_ANGLE: isize = 0x3203;
pub const EGL_PLATFORM_ANGLE_TYPE_D3D11_ANGLE: isize = 0x3208;
pub const EGL_PLATFORM_ANGLE_DEVICE_TYPE_ANGLE: isize = 0x3209;
pub const EGL_PLATFORM_ANGLE_DEVICE_TYPE_HARDWARE_ANGLE: isize = 0x320A;
pub const EGL_PLATFORM_ANGLE_DEVICE_TYPE_D3D_WARP_ANGLE: isize = 0x320B;
pub const EGL_D3D_TEXTURE_ANGLE: u32 = 0x33A3;
pub const EGL_D3D11_DEVICE_ANGLE: i32 = 0x33A1;
pub const EGL_DEVICE_EXT: i32 = 0x322C;
pub const EGL_EXTENSIONS: i32 = 0x3055;
pub const EGL_NATIVE_BUFFER_ANDROID: u32 = 0x3140;
pub const EGL_D3D11_TEXTURE_ANGLE: u32 = 0x3484;
pub const EGL_IMAGE_PRESERVED_KHR: i64 = 0x30D2;
pub const EGL_PROTECTED_CONTENT_EXT: i64 = 0x32C0;

/// HAL pixel formats for `EGL_NATIVE_VISUAL_ID`.
const HAL_RGBA_8888: i32 = 1;
const HAL_RGBX_8888: i32 = 2;
const HAL_RGB_565: i32 = 4;

/// An EGL error raised by andruna-gles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EglError {
    BadAlloc,
    BadAttribute,
    BadConfig,
    BadContext,
    BadDisplay,
    BadMatch,
    BadNativeWindow,
    BadParameter,
    BadSurface,
    /// An error ANGLE reported (its code).
    Angle(i32),
}

impl EglError {
    pub fn code(self) -> i32 {
        match self {
            EglError::BadAlloc => 0x3003,
            EglError::BadAttribute => 0x3004,
            EglError::BadConfig => 0x3005,
            EglError::BadContext => 0x3006,
            EglError::BadDisplay => 0x3008,
            EglError::BadMatch => 0x3009,
            EglError::BadNativeWindow => 0x300B,
            EglError::BadParameter => 0x300C,
            EglError::BadSurface => 0x300D,
            EglError::Angle(c) => c,
        }
    }
}

thread_local! {
    /// An error raised here, reported by the next `eglGetError`.
    static PENDING: Cell<i32> = const { Cell::new(0) };
}

fn set_error(e: EglError) {
    PENDING.with(|p| p.set(e.code()));
}

/// Raises an EGL error for the next `eglGetError` (other modules).
pub(crate) fn raise(e: EglError) {
    set_error(e);
}

/// Marks the calling thread as a guest thread and clears this module's
/// pending error, as every EGL function here does on entry.
pub(crate) fn enter() {
    entered();
}

fn clear_error() {
    PENDING.with(|p| p.set(0));
}

/// ANGLE's current error, consumed (`eglGetError`).
fn angle_error() -> i32 {
    match angle_fn!("eglGetError", fn() -> i32) {
        // SAFETY: ANGLE's eglGetError.
        Some(f) => unsafe { f() },
        None => 0x3001,
    }
}

// ---------------------------------------------------------------------------
// Window surface handles.

type Shared = Arc<Mutex<WindowSurface>>;

/// The two kinds of window surfaces.
#[derive(Clone)]
enum Kind {
    /// On one of andruna-gles' windows: a composition swap chain.
    Window(Shared),
    /// On a buffer-queue window (a libgui `Surface`, ADR 0072).
    Queue(Arc<Mutex<QueueSurface>>),
}

/// A registered window surface and its current ANGLE pbuffer.
struct Entry {
    surface: Kind,
    pbuffer: Arc<std::sync::atomic::AtomicUsize>,
}

static SURFACES: Mutex<Option<HashMap<usize, Entry>>> = Mutex::new(None);

fn surfaces() -> std::sync::MutexGuard<'static, Option<HashMap<usize, Entry>>> {
    SURFACES.lock().unwrap_or_else(|e| e.into_inner())
}

fn ours(s: usize) -> Option<Kind> {
    surfaces().as_ref()?.get(&s).map(|e| e.surface.clone())
}

/// The ANGLE surface for a guest handle.
fn map(s: usize) -> usize {
    surfaces()
        .as_ref()
        .and_then(|m| m.get(&s))
        .map_or(s, |e| e.pbuffer.load(std::sync::atomic::Ordering::Acquire))
}

/// The guest handle for an ANGLE surface.
fn unmap(p: usize) -> usize {
    if p == 0 {
        return 0;
    }
    let g = surfaces();
    if let Some(m) = g.as_ref() {
        for (h, e) in m {
            if e.pbuffer.load(std::sync::atomic::Ordering::Acquire) == p {
                return *h;
            }
        }
    }
    p
}

/// The frame statistics of a guest window surface handle.
pub fn surface_stats(s: usize) -> Option<Arc<Mutex<crate::window::FrameStats>>> {
    match ours(s)? {
        Kind::Window(w) => Some(w.lock().unwrap_or_else(|e| e.into_inner()).stats()),
        Kind::Queue(_) => None,
    }
}

// ---------------------------------------------------------------------------
// Helpers on ANGLE, used by the window surfaces.

/// ANGLE's Direct3D 11 device of a display.
pub fn d3d11_device(dpy: usize) -> Option<ID3D11Device> {
    let qd = angle_fn!("eglQueryDisplayAttribEXT", fn(usize, i32, usize) -> u32)?;
    let qv = angle_fn!("eglQueryDeviceAttribEXT", fn(usize, i32, usize) -> u32)?;
    let mut dev: isize = 0;
    let mut d3d: isize = 0;
    // SAFETY: ANGLE writes one EGLAttrib into each local.
    unsafe {
        if qd(dpy, EGL_DEVICE_EXT, &mut dev as *mut isize as usize) != EGL_TRUE
            || qv(
                dev as usize,
                EGL_D3D11_DEVICE_ANGLE,
                &mut d3d as *mut isize as usize,
            ) != EGL_TRUE
        {
            return None;
        }
    }
    let raw = d3d as *mut core::ffi::c_void;
    // SAFETY: ANGLE's live ID3D11Device; `cloned` adds a reference.
    unsafe { ID3D11Device::from_raw_borrowed(&raw) }.cloned()
}

/// A pbuffer on a Direct3D 11 texture (`EGL_ANGLE_d3d_texture_client_buffer`).
pub fn pbuffer_from_texture(
    dpy: usize,
    config: usize,
    texture: usize,
    extra: &[i32],
) -> Result<usize, EglError> {
    let f = angle_fn!(
        "eglCreatePbufferFromClientBuffer",
        fn(usize, u32, usize, usize, usize) -> usize
    )
    .ok_or(EglError::BadDisplay)?;
    let mut attrs: Vec<i32> = extra.to_vec();
    attrs.push(EGL_NONE);
    // SAFETY: ANGLE's function with a live texture and a terminated list.
    let s = unsafe {
        f(
            dpy,
            EGL_D3D_TEXTURE_ANGLE,
            texture,
            config,
            attrs.as_ptr() as usize,
        )
    };
    if s == 0 {
        let e = angle_error();
        if crate::tracing() {
            crate::log(format_args!("pbuffer on the back buffer: EGL error {e:#x}"));
        }
        return Err(EglError::Angle(e));
    }
    Ok(s)
}

/// An ANGLE pbuffer of its own memory.
pub fn pbuffer(
    dpy: usize,
    config: usize,
    (width, height): (i32, i32),
    extra: &[i32],
) -> Result<usize, EglError> {
    let f = angle_fn!(
        "eglCreatePbufferSurface",
        fn(usize, usize, *const i32) -> usize
    )
    .ok_or(EglError::BadDisplay)?;
    let mut attrs = vec![EGL_WIDTH, width, EGL_HEIGHT, height];
    attrs.extend(extra);
    attrs.push(EGL_NONE);
    // SAFETY: ANGLE's function with a terminated list.
    let s = unsafe { f(dpy, config, attrs.as_ptr()) };
    if s == 0 {
        return Err(EglError::Angle(angle_error()));
    }
    Ok(s)
}

/// The context that [`copy_flipped`] draws in and its display.
static COPIES: Mutex<Option<(usize, usize)>> = Mutex::new(None);

/// The context for copies on `dpy`, made at the first use: OpenGL ES 3, the
/// first with `glBlitFramebuffer`.
fn copy_context(held: &mut Option<(usize, usize)>, dpy: usize) -> Option<usize> {
    if held.is_none_or(|(d, _)| d != dpy) {
        *held = create_context(dpy, 3).map(|ctx| (dpy, ctx));
    }
    held.map(|(_, ctx)| ctx)
}

/// Whether [`copy_flipped`] works on `dpy`.
pub fn can_copy_flipped(dpy: usize) -> bool {
    let mut held = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    copy_context(&mut held, dpy).is_some()
}

/// Copies the pixels of a surface to another one, both with their sizes, the
/// first row last, and leaves the calling thread's current context and
/// surfaces as they were.
pub fn copy_flipped(dpy: usize, from: (usize, (i32, i32)), to: (usize, (i32, i32))) -> bool {
    const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
    const GL_NEAREST: u32 = 0x2600;
    let blit = angle_fn!(
        "glBlitFramebuffer",
        fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32)
    );
    let error = angle_fn!("glGetError", fn() -> u32);
    let (Some(blit), Some(error)) = (blit, error) else {
        return false;
    };
    let mut held = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ctx) = copy_context(&mut held, dpy) else {
        return false;
    };
    let before = Current::get();
    // What the guest drew comes first: ANGLE draws in the order its contexts
    // are current in.
    let copied = make_current_raw(dpy, to.0, from.0, ctx) && {
        let ((w, h), (tw, th)) = (from.1, to.1);
        // SAFETY: ANGLE's functions; the context is current on this thread
        // and on no other (the lock).
        let e = unsafe {
            blit(0, 0, w, h, 0, th, tw, 0, GL_COLOR_BUFFER_BIT, GL_NEAREST);
            error()
        };
        flush();
        if e != 0 && crate::tracing() {
            crate::log(format_args!("copy to a buffer: GL error {e:#x}"));
        }
        e == 0
    };
    let back = if before.ctx == 0 { dpy } else { before.dpy };
    make_current_raw(back, before.draw, before.read, before.ctx) && copied
}

/// `glFlush` on the current context.
pub fn flush() {
    if let Some(f) = angle_fn!("glFlush", fn()) {
        // SAFETY: ANGLE's glFlush (no effect without a current context).
        unsafe { f() }
    }
}

/// The calling thread's current EGL state, in ANGLE's handles.
pub struct Current {
    pub dpy: usize,
    pub draw: usize,
    pub read: usize,
    pub ctx: usize,
}

impl Current {
    pub fn get() -> Current {
        let d = angle_fn!("eglGetCurrentDisplay", fn() -> usize);
        let s = angle_fn!("eglGetCurrentSurface", fn(i32) -> usize);
        let c = angle_fn!("eglGetCurrentContext", fn() -> usize);
        // SAFETY: ANGLE's query functions.
        unsafe {
            Current {
                dpy: d.map_or(0, |f| f()),
                draw: s.map_or(0, |f| f(EGL_DRAW)),
                read: s.map_or(0, |f| f(EGL_READ)),
                ctx: c.map_or(0, |f| f()),
            }
        }
    }
}

pub fn make_current_raw(dpy: usize, draw: usize, read: usize, ctx: usize) -> bool {
    match angle_fn!("eglMakeCurrent", fn(usize, usize, usize, usize) -> u32) {
        // SAFETY: ANGLE's eglMakeCurrent with handles it gave out.
        Some(f) => unsafe { f(dpy, draw, read, ctx) == EGL_TRUE },
        None => false,
    }
}

pub fn destroy_surface_raw(dpy: usize, s: usize) {
    if let Some(f) = angle_fn!("eglDestroySurface", fn(usize, usize) -> u32) {
        // SAFETY: ANGLE's eglDestroySurface on its own handle.
        unsafe {
            f(dpy, s);
        }
    }
}

// ---------------------------------------------------------------------------
// Displays.

fn device_type() -> isize {
    match std::env::var("ANDRUNA_GLES_DEVICE").as_deref() {
        Ok("warp") => EGL_PLATFORM_ANGLE_DEVICE_TYPE_D3D_WARP_ANGLE,
        _ => EGL_PLATFORM_ANGLE_DEVICE_TYPE_HARDWARE_ANGLE,
    }
}

/// The default display: ANGLE on Direct3D 11, on the process's device
/// ([`crate::device`]) when ANGLE takes it.
pub fn default_display() -> usize {
    if let Some(d) = crate::device::display() {
        return d;
    }
    let Some(f) = angle_fn!("eglGetPlatformDisplay", fn(u32, usize, usize) -> usize) else {
        return 0;
    };
    let attrs: [isize; 5] = [
        EGL_PLATFORM_ANGLE_TYPE_ANGLE,
        EGL_PLATFORM_ANGLE_TYPE_D3D11_ANGLE,
        EGL_PLATFORM_ANGLE_DEVICE_TYPE_ANGLE,
        device_type(),
        EGL_NONE as isize,
    ];
    // SAFETY: ANGLE's function with a terminated attribute list.
    unsafe { f(EGL_PLATFORM_ANGLE_ANGLE, 0, attrs.as_ptr() as usize) }
}

/// Marks the calling thread as a guest thread (callbacks into guest code
/// are only made on such threads).
fn entered() {
    crate::callbacks::mark_guest_thread();
    clear_error();
}

gfn! {
    unsafe fn get_display(native: usize) -> usize {
        crate::guard(0, || {
            entered();
            // Android accepts only EGL_DEFAULT_DISPLAY.
            if native != 0 {
                return 0;
            }
            default_display()
        })
    }
}

gfn! {
    unsafe fn get_platform_display(platform: u32, native: usize, attribs: usize) -> usize {
        crate::guard(0, || {
            entered();
            if platform == EGL_PLATFORM_ANDROID_KHR {
                return if native == 0 { default_display() } else { 0 };
            }
            match angle_fn!("eglGetPlatformDisplay", fn(u32, usize, usize) -> usize) {
                // SAFETY: forwarded; the list is the caller's.
                Some(f) => unsafe { f(platform, native, attribs) },
                None => 0,
            }
        })
    }
}

gfn! {
    unsafe fn get_platform_display_ext(platform: u32, native: usize, attribs: usize) -> usize {
        crate::guard(0, || {
            entered();
            if platform == EGL_PLATFORM_ANDROID_KHR {
                return if native == 0 { default_display() } else { 0 };
            }
            match angle_fn!("eglGetPlatformDisplayEXT", fn(u32, usize, usize) -> usize) {
                // SAFETY: forwarded; the list is the caller's.
                Some(f) => unsafe { f(platform, native, attribs) },
                None => 0,
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Configs.

/// Reads an `EGL_NONE`-terminated list of `T` pairs.
///
/// # Safety
///
/// `p` is null or a terminated attribute list.
unsafe fn read_list<T: Copy + Into<i64>>(p: usize) -> Vec<(i64, i64)> {
    let mut v = Vec::new();
    if p == 0 {
        return v;
    }
    let p = p as *const T;
    let mut i = 0;
    loop {
        // SAFETY: inside the caller's terminated list (contract).
        let k: i64 = unsafe { p.add(i).read_unaligned() }.into();
        if k == i64::from(EGL_NONE) || i > 512 {
            break;
        }
        // SAFETY: as above.
        let val: i64 = unsafe { p.add(i + 1).read_unaligned() }.into();
        v.push((k, val));
        i += 2;
    }
    v
}

fn config_attrib(dpy: usize, config: usize, attr: i32) -> Option<i32> {
    let f = angle_fn!("eglGetConfigAttrib", fn(usize, usize, i32, usize) -> u32)?;
    let mut v = 0i32;
    // SAFETY: ANGLE writes one EGLint.
    (unsafe { f(dpy, config, attr, &mut v as *mut i32 as usize) } == EGL_TRUE).then_some(v)
}

gfn! {
    unsafe fn choose_config(dpy: usize, attribs: usize, configs: usize, size: i32, num: usize) -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            // SAFETY: the guest's terminated list (EGL contract).
            let list = unsafe { read_list::<i32>(attribs) };
            let mut out: Vec<i32> = Vec::with_capacity(list.len() * 2 + 1);
            let mut recorded = false;
            for (k, v) in list {
                let k = k as i32;
                if k == EGL_RECORDABLE_ANDROID {
                    recorded = v == i64::from(EGL_TRUE);
                    continue;
                }
                if k == EGL_FRAMEBUFFER_TARGET_ANDROID {
                    if v == i64::from(EGL_TRUE) {
                        // No config is a compositor target.
                        if num != 0 {
                            // SAFETY: the guest's EGLint* (EGL contract).
                            unsafe { (num as *mut i32).write_unaligned(0) };
                        }
                        return EGL_TRUE;
                    }
                    continue;
                }
                out.extend([k, v as i32]);
            }
            out.push(EGL_NONE);
            if recorded {
                // SAFETY: the guest's arrays (EGL contract).
                return unsafe { choose_recordable(dpy, &out, configs, size, num) };
            }
            match angle_fn!("eglChooseConfig", fn(usize, usize, usize, i32, usize) -> u32) {
                // SAFETY: forwarded with a terminated copy of the list.
                Some(f) => unsafe { f(dpy, out.as_ptr() as usize, configs, size, num) },
                None => EGL_FALSE,
            }
        })
    }
}

/// Whether a video encoder's input surface takes the config's pictures.
fn recordable(dpy: usize, config: usize) -> bool {
    let bits = |a| config_attrib(dpy, config, a);
    [EGL_RED_SIZE, EGL_GREEN_SIZE, EGL_BLUE_SIZE]
        .into_iter()
        .all(|a| bits(a) == Some(8))
        && matches!(bits(EGL_ALPHA_SIZE), Some(0 | 8))
}

/// `eglChooseConfig` for `attribs` (terminated) and recordable configs.
///
/// # Safety
///
/// `configs` is null or has room for `size` handles, `num` is null or an
/// `EGLint*`.
unsafe fn choose_recordable(
    dpy: usize,
    attribs: &[i32],
    configs: usize,
    size: i32,
    num: usize,
) -> u32 {
    let Some(f) = angle_fn!(
        "eglChooseConfig",
        fn(usize, usize, usize, i32, usize) -> u32
    ) else {
        return EGL_FALSE;
    };
    if num == 0 {
        set_error(EglError::BadParameter);
        return EGL_FALSE;
    }
    let mut all = [0usize; 512];
    let mut n = 0i32;
    // SAFETY: a terminated list and out pointers of the sizes given.
    let r = unsafe {
        f(
            dpy,
            attribs.as_ptr() as usize,
            all.as_mut_ptr() as usize,
            all.len() as i32,
            &mut n as *mut i32 as usize,
        )
    };
    if r != EGL_TRUE {
        return r;
    }
    let mut found = 0;
    for c in &all[..(n.max(0) as usize).min(all.len())] {
        if !recordable(dpy, *c) {
            continue;
        }
        if configs != 0 {
            if found >= size.max(0) {
                break;
            }
            // SAFETY: below `size` (this function's contract).
            unsafe {
                (configs as *mut usize)
                    .add(found as usize)
                    .write_unaligned(*c)
            };
        }
        found += 1;
    }
    // SAFETY: the guest's EGLint* (this function's contract).
    unsafe { (num as *mut i32).write_unaligned(found) };
    EGL_TRUE
}

/// `eglGetConfigAttrib` with Android's attributes, for host callers.
fn get_config_attrib_raw(dpy: usize, config: usize, attr: i32, value: &mut i32) -> u32 {
    // SAFETY: the host function with a valid out pointer.
    unsafe { get_config_attrib(dpy, config, attr, value as *mut i32 as usize) }
}

gfn! {
    unsafe fn get_config_attrib(dpy: usize, config: usize, attr: i32, value: usize) -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            let v = match attr {
                EGL_NATIVE_VISUAL_ID => {
                    let sizes = [EGL_RED_SIZE, EGL_GREEN_SIZE, EGL_BLUE_SIZE, EGL_ALPHA_SIZE]
                        .map(|a| config_attrib(dpy, config, a));
                    match sizes {
                        [Some(8), Some(8), Some(8), Some(8)] => HAL_RGBA_8888,
                        [Some(8), Some(8), Some(8), Some(0)] => HAL_RGBX_8888,
                        [Some(5), Some(6), Some(5), Some(0)] => HAL_RGB_565,
                        [Some(_), ..] => 0,
                        _ => return EGL_FALSE,
                    }
                }
                EGL_RECORDABLE_ANDROID | EGL_FRAMEBUFFER_TARGET_ANDROID => {
                    if config_attrib(dpy, config, EGL_RED_SIZE).is_none() {
                        return EGL_FALSE;
                    }
                    i32::from(attr == EGL_RECORDABLE_ANDROID && recordable(dpy, config))
                }
                _ => {
                    return match angle_fn!("eglGetConfigAttrib", fn(usize, usize, i32, usize) -> u32) {
                        // SAFETY: forwarded.
                        Some(f) => unsafe { f(dpy, config, attr, value) },
                        None => EGL_FALSE,
                    };
                }
            };
            if value == 0 {
                set_error(EglError::BadParameter);
                return EGL_FALSE;
            }
            // SAFETY: the guest's EGLint* (EGL contract).
            unsafe { (value as *mut i32).write_unaligned(v) };
            EGL_TRUE
        })
    }
}

// ---------------------------------------------------------------------------
// Window surfaces.

fn create_window_surface(dpy: usize, config: usize, win: usize, list: Vec<(i64, i64)>) -> usize {
    entered();
    let mut extra = Vec::new();
    for (k, v) in list {
        match k as i32 {
            // Linear is the default; sRGB goes to ANGLE.
            EGL_GL_COLORSPACE_KHR if v as i32 == EGL_GL_COLORSPACE_LINEAR_KHR => {}
            EGL_GL_COLORSPACE_KHR => extra.extend([k as i32, v as i32]),
            EGL_RENDER_BUFFER if v as i32 == EGL_BACK_BUFFER => {}
            _ => {
                set_error(EglError::BadAttribute);
                return 0;
            }
        }
    }
    if crate::native_window::lookup(win).is_none() {
        // SAFETY: a guest pointer passed as EGLNativeWindowType; only its
        // first word is read before the magic is known.
        if !unsafe { crate::queue::is_native_window(win) } {
            set_error(EglError::BadNativeWindow);
            return 0;
        }
        let mut format = 0;
        if get_config_attrib_raw(dpy, config, EGL_NATIVE_VISUAL_ID, &mut format) != EGL_TRUE {
            set_error(EglError::BadConfig);
            return 0;
        }
        return match QueueSurface::create(dpy, config, win, format, extra) {
            Ok(s) => {
                let pbuffer = s.shared_pbuffer.clone();
                let s = Arc::new(Mutex::new(s));
                let h = Arc::as_ptr(&s) as usize;
                surfaces().get_or_insert_with(HashMap::new).insert(
                    h,
                    Entry {
                        surface: Kind::Queue(s),
                        pbuffer,
                    },
                );
                h
            }
            Err(e) => {
                set_error(e);
                0
            }
        };
    }
    match WindowSurface::create(dpy, config, win, extra) {
        Ok(s) => {
            let pbuffer = s.shared_pbuffer.clone();
            let s = Arc::new(Mutex::new(s));
            let h = Arc::as_ptr(&s) as usize;
            surfaces().get_or_insert_with(HashMap::new).insert(
                h,
                Entry {
                    surface: Kind::Window(s),
                    pbuffer,
                },
            );
            h
        }
        Err(e) => {
            set_error(e);
            0
        }
    }
}

gfn! {
    unsafe fn create_window_surf(dpy: usize, config: usize, win: usize, attribs: usize) -> usize {
        crate::guard(0, || {
            // SAFETY: the guest's EGLint list (EGL contract).
            let l = unsafe { read_list::<i32>(attribs) };
            create_window_surface(dpy, config, win, l)
        })
    }
}

gfn! {
    unsafe fn create_platform_window_surf(dpy: usize, config: usize, win: usize, attribs: usize) -> usize {
        crate::guard(0, || {
            // SAFETY: the guest's EGLAttrib list (EGL 1.5 contract).
            let l = unsafe { read_list::<i64>(attribs) };
            create_window_surface(dpy, config, win, l)
        })
    }
}

gfn! {
    unsafe fn destroy_surface(dpy: usize, s: usize) -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            let w = surfaces().as_mut().and_then(|m| m.remove(&s));
            if w.is_some() {
                // Dropped here: ANGLE destroys the pbuffer once it is no
                // longer current.
                return EGL_TRUE;
            }
            match angle_fn!("eglDestroySurface", fn(usize, usize) -> u32) {
                // SAFETY: forwarded.
                Some(f) => unsafe { f(dpy, s) },
                None => EGL_FALSE,
            }
        })
    }
}

/// The context a thread switches through when it ends to have one, and the
/// display it belongs to.
///
/// ANGLE keeps one Direct3D 11 state per display. When a thread makes a
/// context current, the next call of every other context sets its own state
/// again. A context that is freed is made current for that as well, but a
/// thread that has no current context afterwards leaves no trace of it:
/// the context that drew last takes the state for its own and faults.
/// With this context current at the end of the call that frees (all under
/// ANGLE's lock), the switch is seen.
static SWITCH: Mutex<Option<(usize, usize)>> = Mutex::new(None);

/// A context of ANGLE's own for the client version `version`.
fn create_context(dpy: usize, version: i32) -> Option<usize> {
    let create = angle_fn!(
        "eglCreateContext",
        fn(usize, usize, usize, *const i32) -> usize
    )?;
    let attribs = [EGL_CONTEXT_CLIENT_VERSION, version, EGL_NONE];
    // SAFETY: ANGLE's eglCreateContext without a configuration
    // (EGL_KHR_no_config_context) and a terminated list.
    let ctx = unsafe { create(dpy, 0, 0, attribs.as_ptr()) };
    (ctx != 0).then_some(ctx)
}

/// Runs `free`, which frees a context of `dpy` unless it is current on
/// another thread, with the switch context current, and leaves the calling
/// thread without a context. The thread's context before is freed too when
/// it was destroyed.
fn through_switch_context<R>(dpy: usize, free: impl FnOnce() -> R) -> R {
    let mut g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none_or(|(d, _)| d != dpy) {
        *g = create_context(dpy, 2).map(|ctx| (dpy, ctx));
    }
    let current = match *g {
        Some((_, ctx)) => make_current_raw(dpy, 0, 0, ctx),
        None => false,
    };
    if !current {
        // A lost device, or a display that was terminated meanwhile: the
        // next call makes a new one. Its errors are not the caller's.
        *g = None;
        angle_error();
    }
    let r = free();
    if current {
        make_current_raw(dpy, 0, 0, 0);
    }
    r
}

gfn! {
    unsafe fn make_current(dpy: usize, draw: usize, read: usize, ctx: usize) -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            let (draw, read) = (map(draw), map(read));
            if ctx == 0 && draw == 0 && read == 0 && Current::get().ctx != 0 {
                return u32::from(through_switch_context(dpy, || {
                    make_current_raw(dpy, 0, 0, 0)
                }));
            }
            u32::from(make_current_raw(dpy, draw, read, ctx))
        })
    }
}

gfn! {
    unsafe fn destroy_context(dpy: usize, ctx: usize) -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            let Some(destroy) = angle_fn!("eglDestroyContext", fn(usize, usize) -> u32) else {
                return EGL_FALSE;
            };
            // SAFETY: ANGLE's eglDestroyContext with the guest's handles,
            // which ANGLE checks.
            let destroy = || unsafe { destroy(dpy, ctx) };
            if Current::get().ctx != 0 || init_count(dpy) == 0 {
                // The thread's own context is current at the end.
                return destroy();
            }
            let (ok, error) = through_switch_context(dpy, || {
                let ok = destroy();
                (ok, if ok == EGL_TRUE { EGL_SUCCESS } else { angle_error() })
            });
            if ok != EGL_TRUE {
                // Switching back reset ANGLE's error.
                PENDING.with(|p| p.set(error));
            }
            ok
        })
    }
}

gfn! {
    unsafe fn release_thread() -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            let current = Current::get();
            if current.ctx != 0 {
                through_switch_context(current.dpy, || ());
            }
            match angle_fn!("eglReleaseThread", fn() -> u32) {
                // SAFETY: ANGLE's eglReleaseThread.
                Some(f) => unsafe { f() },
                None => EGL_FALSE,
            }
        })
    }
}

fn swap_ours(s: usize) -> Option<u32> {
    let r = match ours(s)? {
        Kind::Window(w) => w.lock().unwrap_or_else(|e| e.into_inner()).swap(),
        Kind::Queue(q) => q.lock().unwrap_or_else(|e| e.into_inner()).swap(),
    };
    Some(match r {
        Ok(()) => EGL_TRUE,
        Err(e) => {
            set_error(e);
            EGL_FALSE
        }
    })
}

gfn! {
    unsafe fn swap_buffers(dpy: usize, s: usize) -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            if let Some(r) = swap_ours(s) {
                return r;
            }
            match angle_fn!("eglSwapBuffers", fn(usize, usize) -> u32) {
                // SAFETY: forwarded.
                Some(f) => unsafe { f(dpy, s) },
                None => EGL_FALSE,
            }
        })
    }
}

gfn! {
    /// Damage is a hint: the whole buffer is presented.
    unsafe fn swap_buffers_with_damage(dpy: usize, s: usize, rects: usize, n: i32) -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            if let Some(r) = swap_ours(s) {
                return r;
            }
            match angle_fn!("eglSwapBuffersWithDamageKHR", fn(usize, usize, usize, i32) -> u32) {
                // SAFETY: forwarded.
                Some(f) => unsafe { f(dpy, s, rects, n) },
                None => EGL_FALSE,
            }
        })
    }
}

gfn! {
    unsafe fn get_current_surface(which: i32) -> usize {
        crate::guard(0, || {
            entered();
            match angle_fn!("eglGetCurrentSurface", fn(i32) -> usize) {
                // SAFETY: forwarded.
                Some(f) => unmap(unsafe { f(which) }),
                None => 0,
            }
        })
    }
}

gfn! {
    unsafe fn swap_interval(dpy: usize, interval: i32) -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            let cur = Current::get();
            let h = unmap(cur.draw);
            match ours(h) {
                Some(Kind::Window(w)) => {
                    w.lock().unwrap_or_else(|e| e.into_inner()).interval = interval.clamp(0, 4) as u32;
                    return EGL_TRUE;
                }
                Some(Kind::Queue(q)) => {
                    q.lock().unwrap_or_else(|e| e.into_inner()).set_interval(interval.clamp(0, 4));
                    return EGL_TRUE;
                }
                None => {}
            }
            match angle_fn!("eglSwapInterval", fn(usize, i32) -> u32) {
                // SAFETY: forwarded.
                Some(f) => unsafe { f(dpy, interval) },
                None => EGL_FALSE,
            }
        })
    }
}

gfn! {
    unsafe fn get_proc_address(name: *const c_char) -> usize {
        crate::guard(0, || {
            entered();
            if name.is_null() {
                return 0;
            }
            // SAFETY: a NUL-terminated name (EGL contract).
            let n = unsafe { CStr::from_ptr(name) }.to_string_lossy();
            crate::resolve(&n).unwrap_or(0)
        })
    }
}

/// How many times each display was initialized and not terminated yet.
/// Android's libEGL counts `eglInitialize` and `eglTerminate` per display
/// (`egl_display_t`): a library that terminates the display it shares with
/// others (GLSurfaceView's EglHelper on pause, with HWUI drawing the same
/// process's windows) only drops its count. ANGLE terminates at once, so
/// the count is kept here and ANGLE's display is terminated with the last.
static INIT_COUNTS: Mutex<Option<HashMap<usize, u32>>> = Mutex::new(None);

gfn! {
    unsafe fn initialize(dpy: usize, major: usize, minor: usize) -> u32 {
        crate::guard(EGL_FALSE, || {
            let Some(init) = angle_fn!("eglInitialize", fn(usize, usize, usize) -> u32) else {
                return EGL_FALSE;
            };
            // SAFETY: ANGLE's eglInitialize with the guest's arguments (its
            // version pointers may be null).
            let ok = unsafe { init(dpy, major, minor) };
            if ok == EGL_TRUE {
                *INIT_COUNTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_or_insert_with(HashMap::new)
                    .entry(dpy)
                    .or_insert(0) += 1;
            }
            ok
        })
    }
}

gfn! {
    unsafe fn terminate(dpy: usize) -> u32 {
        crate::guard(EGL_FALSE, || {
            {
                let mut g = INIT_COUNTS.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(n) = g.as_mut().and_then(|m| m.get_mut(&dpy))
                    && *n > 1
                {
                    *n -= 1;
                    return EGL_TRUE;
                }
                if let Some(m) = g.as_mut() {
                    m.remove(&dpy);
                }
            }
            let Some(term) = angle_fn!("eglTerminate", fn(usize) -> u32) else {
                return EGL_FALSE;
            };
            // The switch context ends with its display.
            let mut switch = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
            if switch.is_some_and(|(d, _)| d == dpy) {
                *switch = None;
            }
            // SAFETY: ANGLE's eglTerminate on the guest's display.
            unsafe { term(dpy) }
        })
    }
}

/// The display's count of initializations not terminated yet.
pub fn init_count(dpy: usize) -> u32 {
    INIT_COUNTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&dpy).copied())
        .unwrap_or(0)
}

gfn! {
    unsafe fn get_error() -> i32 {
        crate::guard(EGL_SUCCESS, || {
            let p = PENDING.with(|p| p.replace(0));
            let a = angle_error();
            if p != 0 { p } else { a }
        })
    }
}

/// Functions that take a surface after the display: the handle is mapped
/// and the call forwarded.
macro_rules! surface_fns {
    ($($f:ident = $angle:literal ($($a:ident: $t:ty),*);)*) => {
        $(
            gfn! {
                unsafe fn $f(dpy: usize, s: usize, $($a: $t),*) -> u32 {
                    crate::guard(EGL_FALSE, || {
                        entered();
                        match angle_fn!($angle, fn(usize, usize, $($t),*) -> u32) {
                            // SAFETY: forwarded with ANGLE's surface handle.
                            Some(f) => unsafe { f(dpy, map(s), $($a),*) },
                            None => EGL_FALSE,
                        }
                    })
                }
            }
        )*
        fn surface_fn_table() -> Vec<(&'static str, usize)> {
            vec![$(($angle, $f as usize)),*]
        }
    };
}

/// `EGL_BUFFER_AGE_EXT` (EGL_EXT_buffer_age, EGL_KHR_partial_update).
const EGL_BUFFER_AGE_EXT: i32 = 0x313D;
const EGL_SWAP_BEHAVIOR: i32 = 0x3093;
const EGL_BUFFER_PRESERVED: i32 = 0x3094;
const EGL_BUFFER_DESTROYED: i32 = 0x3095;

// A window surface's back buffer is one of the swap chain's buffers behind
// a pbuffer: after a present the next back buffer holds an older frame, or
// nothing yet. Window surfaces report EGL_BUFFER_DESTROYED, refuse
// EGL_BUFFER_PRESERVED and give the back buffer's real age
// (EGL_EXT_buffer_age, WindowSurface::buffer_age): a renderer that
// repaints only damaged regions (HWUI) repaints what changed in the frames
// the buffer missed, and everything when its content is undefined (age 0).
// Other surfaces report age 0.

gfn! {
    unsafe fn query_surface(dpy: usize, s: usize, attr: i32, value: usize) -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            if attr == EGL_BUFFER_AGE_EXT && value != 0 {
                let age = match ours(s) {
                    Some(Kind::Window(w)) => w.lock().unwrap_or_else(|e| e.into_inner()).buffer_age(),
                    _ => 0,
                };
                // SAFETY: the guest passed a pointer to an EGLint.
                unsafe { *(value as *mut i32) = age };
                return EGL_TRUE;
            }
            if value != 0 && ours(s).is_some() {
                let answer = match attr {
                    EGL_SWAP_BEHAVIOR => Some(EGL_BUFFER_DESTROYED),
                    _ => None,
                };
                if let Some(v) = answer {
                    // SAFETY: the guest passed a pointer to an EGLint.
                    unsafe { *(value as *mut i32) = v };
                    return EGL_TRUE;
                }
            }
            match angle_fn!("eglQuerySurface", fn(usize, usize, i32, usize) -> u32) {
                // SAFETY: forwarded with ANGLE's surface handle.
                Some(f) => unsafe { f(dpy, map(s), attr, value) },
                None => EGL_FALSE,
            }
        })
    }
}

gfn! {
    unsafe fn surface_attrib(dpy: usize, s: usize, attr: i32, value: i32) -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            if attr == EGL_SWAP_BEHAVIOR && ours(s).is_some() {
                if value == EGL_BUFFER_PRESERVED {
                    set_error(EglError::BadMatch);
                    return EGL_FALSE;
                }
                return EGL_TRUE;
            }
            match angle_fn!("eglSurfaceAttrib", fn(usize, usize, i32, i32) -> u32) {
                // SAFETY: forwarded with ANGLE's surface handle.
                Some(f) => unsafe { f(dpy, map(s), attr, value) },
                None => EGL_FALSE,
            }
        })
    }
}

gfn! {
    /// The time goes with the buffers of a queue (an encoder's input
    /// surface); a window shows its pictures at once.
    unsafe fn presentation_time(_dpy: usize, s: usize, time: i64) -> u32 {
        crate::guard(EGL_FALSE, || {
            entered();
            match ours(s) {
                Some(Kind::Queue(q)) => q.lock().unwrap_or_else(|e| e.into_inner()).set_time(time),
                Some(Kind::Window(_)) => {}
                None => {
                    set_error(EglError::BadSurface);
                    return EGL_FALSE;
                }
            }
            EGL_TRUE
        })
    }
}

surface_fns! {
    bind_tex_image = "eglBindTexImage"(buffer: i32);
    release_tex_image = "eglReleaseTexImage"(buffer: i32);
    copy_buffers = "eglCopyBuffers"(target: usize);
    set_damage_region = "eglSetDamageRegionKHR"(rects: usize, n: i32);
    query_surface64 = "eglQuerySurface64KHR"(attr: i32, value: usize);
    post_sub_buffer = "eglPostSubBufferNV"(x: i32, y: i32, w: i32, h: i32);
    query_surface_pointer = "eglQuerySurfacePointerANGLE"(attr: i32, value: usize);
    lock_surface = "eglLockSurfaceKHR"(attribs: usize);
    unlock_surface = "eglUnlockSurfaceKHR"();
    next_frame_id = "eglGetNextFrameIdANDROID"(id: usize);
    frame_timestamps = "eglGetFrameTimestampsANDROID"(frame: u64, n: i32, names: usize, values: usize);
    compositor_timing = "eglGetCompositorTimingANDROID"(n: i32, names: usize, values: usize);
    frame_timestamp_supported = "eglGetFrameTimestampSupportedANDROID"(name: i32);
    compositor_timing_supported = "eglGetCompositorTimingSupportedANDROID"(name: i32);
    msc_rate = "eglGetMscRateANGLE"(num: usize, den: usize);
    prepare_swap = "eglPrepareSwapBuffersANGLE"();
}

// ---------------------------------------------------------------------------
// Android native buffers (ADR 0072): AHardwareBuffers of Andruna's gralloc
// back end are Direct3D 11 textures on ANGLE's device; their EGL images are
// ANGLE's EGL_D3D11_TEXTURE_ANGLE images of those textures.

/// Extensions andruna-gles adds to the display's extension string:
/// Android's native buffers (below) and `EGL_KHR_swap_buffers_with_damage`,
/// whose function andruna-gles implements for every surface (the damage is
/// a hint; the whole buffer is presented) and which HWUI requires.
const ANDROID_EXTENSIONS: &[&str] = &[
    "EGL_ANDROID_get_native_client_buffer",
    "EGL_ANDROID_image_native_buffer",
    // An encoder's input surface (ADR 0258).
    "EGL_ANDROID_presentation_time",
    "EGL_ANDROID_recordable",
    "EGL_KHR_swap_buffers_with_damage",
    // The window surfaces' back buffer age (query_surface).
    "EGL_EXT_buffer_age",
    // On Direct3D 11 event queries (sync.rs).
    "EGL_KHR_fence_sync",
    "EGL_KHR_wait_sync",
];

/// Extension strings with Android's additions, by display (they live as
/// long as the process, as EGL's own strings do).
type ExtensionStrings = HashMap<usize, (usize, std::ffi::CString)>;
static EXTENSIONS: Mutex<Option<ExtensionStrings>> = Mutex::new(None);

gfn! {
    unsafe fn query_string(dpy: usize, name: i32) -> usize {
        crate::guard(0, || {
            entered();
            let Some(f) = angle_fn!("eglQueryString", fn(usize, i32) -> usize) else {
                return 0;
            };
            // SAFETY: forwarded.
            let s = unsafe { f(dpy, name) };
            if name != EGL_EXTENSIONS || dpy == 0 || s == 0 {
                return s;
            }
            let mut g = EXTENSIONS.lock().unwrap_or_else(|e| e.into_inner());
            let m = g.get_or_insert_with(HashMap::new);
            if let Some((orig, ext)) = m.get(&dpy)
                && *orig == s
            {
                return ext.as_ptr() as usize;
            }
            // SAFETY: ANGLE's NUL-terminated string.
            let base = unsafe { CStr::from_ptr(s as *const c_char) }.to_string_lossy();
            let have: Vec<&str> = base.split_whitespace().collect();
            let mut joined = base.trim_end().to_string();
            for e in ANDROID_EXTENSIONS {
                if !have.contains(e) {
                    joined.push(' ');
                    joined.push_str(e);
                }
            }
            let c = std::ffi::CString::new(joined).unwrap_or_default();
            let ptr = c.as_ptr() as usize;
            // An older string of this display stays valid: leaked, not freed.
            if let Some((_, old)) = m.insert(dpy, (s, c)) {
                std::mem::forget(old);
            }
            ptr
        })
    }
}

gfn! {
    /// `EGLClientBuffer eglGetNativeClientBufferANDROID(const AHardwareBuffer*)`:
    /// the buffer's `ANativeWindowBuffer`, as on Android.
    unsafe fn get_native_client_buffer(buffer: usize) -> usize {
        crate::guard(0, || {
            entered();
            // SAFETY: the guest's AHardwareBuffer* (EGL contract).
            let anwb = unsafe { crate::buffer::native_buffer_of_hardware_buffer(buffer) };
            // SAFETY: an ANativeWindowBuffer found above.
            match anwb.filter(|b| unsafe { crate::buffer::id_of_native_buffer(*b) }.is_some()) {
                Some(b) => b,
                None => {
                    set_error(EglError::BadParameter);
                    0
                }
            }
        })
    }
}

/// `eglCreateImage[KHR]` for `EGL_NATIVE_BUFFER_ANDROID`.
fn native_buffer_image(dpy: usize, ctx: usize, buffer: usize, list: Vec<(i64, i64)>) -> usize {
    if ctx != 0 {
        set_error(EglError::BadContext);
        return 0;
    }
    // SAFETY: the guest's EGLClientBuffer, an ANativeWindowBuffer (EGL contract).
    let Some(tex) =
        unsafe { crate::buffer::id_of_native_buffer(buffer) }.and_then(crate::buffer::texture)
    else {
        set_error(EglError::BadParameter);
        return 0;
    };
    let mut attrs: Vec<i32> = Vec::new();
    for (k, v) in list {
        match k {
            EGL_IMAGE_PRESERVED_KHR => attrs.extend([k as i32, v as i32]),
            // No buffer of Andruna's is protected (allocation refuses it).
            EGL_PROTECTED_CONTENT_EXT if v == 0 => {}
            _ => {
                set_error(EglError::BadParameter);
                return 0;
            }
        }
    }
    attrs.push(EGL_NONE);
    let Some(f) = angle_fn!(
        "eglCreateImageKHR",
        fn(usize, usize, u32, usize, usize) -> usize
    ) else {
        set_error(EglError::BadDisplay);
        return 0;
    };
    // SAFETY: ANGLE's function with a live texture of its own device and a
    // terminated list; ANGLE keeps a reference to the texture.
    let img = unsafe {
        f(
            dpy,
            0,
            EGL_D3D11_TEXTURE_ANGLE,
            tex.as_raw() as usize,
            attrs.as_ptr() as usize,
        )
    };
    if img == 0 && crate::tracing() {
        crate::log(format_args!(
            "EGL image of a native buffer: EGL error {:#x}",
            angle_error()
        ));
    }
    img
}

gfn! {
    unsafe fn create_image_khr(dpy: usize, ctx: usize, target: u32, buffer: usize, attribs: usize) -> usize {
        crate::guard(0, || {
            entered();
            if target == EGL_NATIVE_BUFFER_ANDROID {
                // SAFETY: the guest's EGLint list (EGL contract).
                let l = unsafe { read_list::<i32>(attribs) };
                return native_buffer_image(dpy, ctx, buffer, l);
            }
            match angle_fn!("eglCreateImageKHR", fn(usize, usize, u32, usize, usize) -> usize) {
                // SAFETY: forwarded.
                Some(f) => unsafe { f(dpy, ctx, target, buffer, attribs) },
                None => 0,
            }
        })
    }
}

gfn! {
    unsafe fn create_image(dpy: usize, ctx: usize, target: u32, buffer: usize, attribs: usize) -> usize {
        crate::guard(0, || {
            entered();
            if target == EGL_NATIVE_BUFFER_ANDROID {
                // SAFETY: the guest's EGLAttrib list (EGL 1.5 contract).
                let l = unsafe { read_list::<i64>(attribs) };
                return native_buffer_image(dpy, ctx, buffer, l);
            }
            match angle_fn!("eglCreateImage", fn(usize, usize, u32, usize, usize) -> usize) {
                // SAFETY: forwarded.
                Some(f) => unsafe { f(dpy, ctx, target, buffer, attribs) },
                None => 0,
            }
        })
    }
}

gfn! {
    /// `void eglBeginFrame(EGLDisplay, EGLSurface)`: Android's libEGL passes
    /// the start of a frame to drivers that want it; ANGLE has no such
    /// entry, so there is nothing to tell (as on a device whose driver has
    /// none).
    unsafe fn begin_frame(_dpy: usize, _s: usize) -> () {}
}

/// The EGL functions implemented here, by name.
pub fn intercepts() -> Vec<(&'static str, usize)> {
    let mut v = vec![
        ("eglGetDisplay", get_display as usize),
        ("eglGetPlatformDisplay", get_platform_display as usize),
        (
            "eglGetPlatformDisplayEXT",
            get_platform_display_ext as usize,
        ),
        ("eglChooseConfig", choose_config as usize),
        ("eglGetConfigAttrib", get_config_attrib as usize),
        ("eglCreateWindowSurface", create_window_surf as usize),
        (
            "eglCreatePlatformWindowSurface",
            create_platform_window_surf as usize,
        ),
        // The EXT variant takes an EGLint list, like eglCreateWindowSurface.
        (
            "eglCreatePlatformWindowSurfaceEXT",
            create_window_surf as usize,
        ),
        ("eglDestroySurface", destroy_surface as usize),
        ("eglMakeCurrent", make_current as usize),
        ("eglDestroyContext", destroy_context as usize),
        ("eglReleaseThread", release_thread as usize),
        ("eglSwapBuffers", swap_buffers as usize),
        (
            "eglSwapBuffersWithDamageKHR",
            swap_buffers_with_damage as usize,
        ),
        (
            "eglSwapBuffersWithDamageEXT",
            swap_buffers_with_damage as usize,
        ),
        ("eglGetCurrentSurface", get_current_surface as usize),
        ("eglSwapInterval", swap_interval as usize),
        ("eglGetProcAddress", get_proc_address as usize),
        ("eglGetError", get_error as usize),
        ("eglInitialize", initialize as usize),
        ("eglTerminate", terminate as usize),
        ("eglQueryString", query_string as usize),
        // Platform-only, C++ linkage in Android's libEGL (eglApi.cpp).
        ("_Z13eglBeginFramePvS_", begin_frame as usize),
        (
            "eglGetNativeClientBufferANDROID",
            get_native_client_buffer as usize,
        ),
        ("eglCreateImageKHR", create_image_khr as usize),
        ("eglCreateImage", create_image as usize),
        ("eglQuerySurface", query_surface as usize),
        ("eglSurfaceAttrib", surface_attrib as usize),
        ("eglPresentationTimeANDROID", presentation_time as usize),
    ];
    v.extend(surface_fn_table());
    v
}
