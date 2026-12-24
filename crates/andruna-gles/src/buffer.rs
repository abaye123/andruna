//! Graphic buffers on Direct3D 11 textures (ADR 0062, ADR 0072): the host
//! side of the guest's gralloc back end.
//!
//! libui's `GraphicBufferAllocator` and `GraphicBufferMapper` (under
//! `ANDRUNA`, `aosp/guest/graphics/gralloc`) call these functions through
//! `libandruna_gralloc.so`. Every buffer is a texture on ANGLE's Direct3D 11
//! device of the default display, so EGL images, pbuffers and Skia see the
//! same texture with no copy. A buffer is named by an id in this table;
//! the guest's `native_handle_t` carries the id and the description (no
//! file descriptor, see `aosp/guest/graphics/include/andruna/gralloc.h`).
//!
//! References: an allocation holds one, every import (a handle cloned or
//! received) adds one, every `freeBuffer` drops one; the texture is
//! released with the last.
//!
//! CPU access goes through a staging texture and a system memory copy with
//! the allocation's stride: `lock` copies the locked rectangle out of the
//! texture for read usages, `unlock` writes it back for write usages.
//!
//! Formats Direct3D has no texture for (YCbCr planes, JPEG and other bytes,
//! gray, raw) are plain memory, for the CPU only (ADR 0278).

use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_RESOURCE_MISC_FLAG,
    D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Device, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B5G6R5_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

use crate::angle::angle_fn;
use crate::egl;

const EINVAL: c_int = 22;
const ENOMEM: c_int = 12;
const ENODEV: c_int = 19;
const EBUSY: c_int = 16;

/// The most bytes a buffer in memory has.
const MAX_BYTES: u64 = 1 << 30;

/// `ANDRUNA_GRALLOC_MAGIC` ('ANDB'), the first int of a buffer handle.
pub const HANDLE_MAGIC: i32 = 0x414E_4442;
/// Ints of a buffer handle (`ANDRUNA_GRALLOC_HANDLE_INTS`).
pub const HANDLE_INTS: i32 = 11;

// android.hardware.graphics.common.PixelFormat values.
pub const RGBA_8888: i32 = 1;
pub const RGBX_8888: i32 = 2;
pub const RGB_565: i32 = 4;
pub const BGRA_8888: i32 = 5;
pub const RGBA_FP16: i32 = 0x16;
pub const RGBA_1010102: i32 = 0x2B;
pub const R_8: i32 = 0x38;
/// The allocator chooses: here [`RGBA_8888`].
pub const IMPLEMENTATION_DEFINED: i32 = 0x22;
// Those kept in memory.
pub const RGB_888: i32 = 3;
pub const YCRCB_420_SP: i32 = 0x11;
pub const RAW16: i32 = 0x20;
pub const BLOB: i32 = 0x21;
pub const YCBCR_420_888: i32 = 0x23;
pub const RAW10: i32 = 0x25;
pub const RAW12: i32 = 0x26;
pub const YCBCR_P010: i32 = 0x36;
pub const Y8: i32 = 0x2020_3859;
pub const Y16: i32 = 0x2036_3159;
pub const YV12: i32 = 0x3231_5659;

// android.hardware.graphics.common.BufferUsage bits.
pub const CPU_READ_MASK: u64 = 0xF;
pub const CPU_WRITE_MASK: u64 = 0xF0;
pub const GPU_TEXTURE: u64 = 0x100;
pub const GPU_RENDER_TARGET: u64 = 0x200;
pub const COMPOSER_OVERLAY: u64 = 0x800;
pub const PROTECTED: u64 = 0x4000;
pub const GPU_DATA_BUFFER: u64 = 1 << 24;
/// `ANDRUNA_GRALLOC_USAGE_TOP_DOWN`, one of the private bits: the consumer
/// of a queue shows its buffers with the first row on top, whatever
/// transform they are queued with ([`crate::queue`]).
pub const TOP_DOWN: u64 = 1 << 28;
const GPU_MASK: u64 = GPU_TEXTURE | GPU_RENDER_TARGET | COMPOSER_OVERLAY | GPU_DATA_BUFFER;

/// The description of a buffer, as the guest's back end reads it
/// (`struct andruna_gralloc_info`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    /// Row length in pixels (Android's stride), [`RAW10`]'s and [`RAW12`]'s in
    /// bytes.
    pub stride: u32,
    pub format: i32,
    pub usage: u64,
    pub layers: u32,
    /// The size of its pixels with the padding.
    pub bytes: u32,
}

const _: () = {
    assert!(size_of::<Info>() == 40);
    assert!(std::mem::offset_of!(Info, width) == 8);
    assert!(std::mem::offset_of!(Info, stride) == 16);
    assert!(std::mem::offset_of!(Info, format) == 20);
    assert!(std::mem::offset_of!(Info, usage) == 24);
    assert!(std::mem::offset_of!(Info, layers) == 32);
    assert!(std::mem::offset_of!(Info, bytes) == 36);
};

/// The Direct3D format and bytes per pixel of an Android pixel format.
pub fn dxgi_format(format: i32) -> Option<(DXGI_FORMAT, u32)> {
    Some(match format {
        RGBA_8888 | RGBX_8888 | IMPLEMENTATION_DEFINED => (DXGI_FORMAT_R8G8B8A8_UNORM, 4),
        BGRA_8888 => (DXGI_FORMAT_B8G8R8A8_UNORM, 4),
        // Both pack red in the top five bits of a 16-bit word.
        RGB_565 => (DXGI_FORMAT_B5G6R5_UNORM, 2),
        RGBA_FP16 => (DXGI_FORMAT_R16G16B16A16_FLOAT, 8),
        RGBA_1010102 => (DXGI_FORMAT_R10G10B10A2_UNORM, 4),
        R_8 => (DXGI_FORMAT_R8_UNORM, 1),
        _ => return None,
    })
}

/// Rows are padded to 64 bytes, as gralloc implementations commonly do.
pub fn stride_for(width: u32, bpp: u32) -> u32 {
    let row = (width * bpp).div_ceil(64) * 64;
    row / bpp
}

/// Whether a buffer can be allocated and used in every way `usage` asks for:
/// 0 or a negative errno. [`check`] lets the CPU have a buffer in memory whose
/// usage names the GPU as well; what the GPU then does with it fails.
pub fn supported(width: u32, height: u32, format: i32, usage: u64, layers: u32) -> c_int {
    if dxgi_format(format).is_none() && usage & GPU_MASK != 0 {
        return -EINVAL;
    }
    check(width, height, format, usage, layers)
}

/// The stride in pixels ([`RAW10`] and [`RAW12`]: in bytes) and the size of
/// a buffer kept in memory; `None` for other formats and for what is too
/// large.
///
/// The planes follow each other: Y, then for the YCbCr formats CbCr pairs
/// (CrCb for [`YCRCB_420_SP`]) in rows of the same length for every other
/// row, or for [`YV12`] all of Cr and then all of Cb.
fn memory_layout(width: u32, height: u32, format: i32) -> Option<(u32, u32)> {
    let (w, h) = (u64::from(width), u64::from(height));
    if w * h > MAX_BYTES {
        return None;
    }
    let half = h.div_ceil(2);
    // Android's gralloc pads rows of these to a multiple of 16 pixels.
    let padded = w.next_multiple_of(16);
    let (stride, bytes) = match format {
        BLOB if height == 1 => (w, w),
        YCBCR_420_888 | YCRCB_420_SP => {
            let stride = w.next_multiple_of(2);
            (stride, stride * (h + half))
        }
        YCBCR_P010 => {
            let stride = w.next_multiple_of(2);
            (stride, 2 * stride * (h + half))
        }
        YV12 => {
            let chroma = (padded / 2).next_multiple_of(16);
            (padded, padded * h + 2 * chroma * half)
        }
        Y8 => (padded, padded * h),
        Y16 | RAW16 => (padded, 2 * padded * h),
        RGB_888 => (padded, 3 * padded * h),
        RAW10 => (padded * 10 / 8, padded * 10 / 8 * h),
        RAW12 => (padded * 12 / 8, padded * 12 / 8 * h),
        _ => return None,
    };
    (bytes <= MAX_BYTES).then_some((stride as u32, bytes as u32))
}

/// Where the pixels of a buffer are.
enum Store {
    Texture(Texture),
    /// The buffer itself; formats without a texture.
    Memory(Vec<u8>),
}

struct Texture {
    bpp: u32,
    texture: ID3D11Texture2D,
    device: ID3D11Device,
    staging: Option<ID3D11Texture2D>,
    /// The CPU copy (stride x height x bpp), made at the first lock.
    shadow: Vec<u8>,
}

struct Buffer {
    info: Info,
    store: Store,
    refs: usize,
    /// The current locks that only read, and the rectangle of the one that
    /// writes, which is alone.
    readers: usize,
    writer: Option<[u32; 4]>,
}

// SAFETY: the COM objects are used under the table's mutex; ANGLE's device
// has multithread protection on (`device`).
unsafe impl Send for Buffer {}

static TABLE: Mutex<Option<HashMap<u64, Buffer>>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn table() -> MutexGuard<'static, Option<HashMap<u64, Buffer>>> {
    TABLE.lock().unwrap_or_else(|e| e.into_inner())
}

/// ANGLE's device of the default display, initializing the display if the
/// guest has not yet (EGL initialization is idempotent).
fn device() -> Option<ID3D11Device> {
    let dpy = egl::default_display();
    if dpy == 0 {
        return None;
    }
    let init = angle_fn!("eglInitialize", fn(usize, usize, usize) -> u32)?;
    // SAFETY: ANGLE's eglInitialize; null version pointers are allowed.
    if unsafe { init(dpy, 0, 0) } != egl::EGL_TRUE {
        return None;
    }
    let d = egl::d3d11_device(dpy)?;
    if let Ok(mt) = d.cast::<ID3D11Multithread>() {
        // SAFETY: a COM call; this module uses the immediate context
        // outside ANGLE's locks.
        unsafe {
            let _ = mt.SetMultithreadProtected(true);
        }
    }
    Some(d)
}

/// Whether a buffer with this description can be allocated (0) or why not
/// (a negative errno). A format kept in memory is for the CPU: the GPU's use
/// may be asked for with it (what then fails is the EGL image), not alone.
pub fn check(width: u32, height: u32, format: i32, usage: u64, layers: u32) -> c_int {
    if width == 0 || height == 0 || layers != 1 || usage & PROTECTED != 0 {
        return -EINVAL;
    }
    let cpu = usage & (CPU_READ_MASK | CPU_WRITE_MASK) != 0;
    let fits = if dxgi_format(format).is_some() {
        width <= 16384 && height <= 16384
    } else {
        memory_layout(width, height, format).is_some() && (cpu || usage & GPU_MASK == 0)
    };
    if fits { 0 } else { -EINVAL }
}

/// Allocates a buffer; its id and stride are in the result.
pub fn allocate(
    width: u32,
    height: u32,
    format: i32,
    usage: u64,
    layers: u32,
) -> Result<Info, c_int> {
    let c = check(width, height, format, usage, layers);
    if c != 0 {
        return Err(c);
    }
    let info = |stride, bytes| Info {
        // As libui's ids: a handle from another process, which has a table of
        // its own, names no buffer here.
        id: u64::from(std::process::id()) << 32 | NEXT_ID.fetch_add(1, Ordering::Relaxed),
        width,
        height,
        stride,
        format,
        usage,
        layers,
        bytes,
    };
    if let Some((stride, bytes)) = memory_layout(width, height, format) {
        let memory = Store::Memory(zeroed(bytes as usize)?);
        return Ok(insert(info(stride, bytes), memory));
    }
    let (fmt, bpp) = dxgi_format(format).ok_or(-EINVAL)?;
    let device = device().ok_or(-ENODEV)?;
    let mut misc = D3D11_RESOURCE_MISC_FLAG(0);
    if usage & COMPOSER_OVERLAY != 0 {
        // Shown by the compositor in another process (ADR 0062): the texture
        // can be shared with an NT handle.
        misc = D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE;
    }
    let mut desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        // Every buffer can be sampled and rendered to: EGL images of
        // hardware bitmaps are written by the GPU too.
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: misc.0 as u32,
    };
    let mut tex = None;
    // SAFETY: COM call with a valid description.
    let mut r = unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) };
    if r.is_err() && usage & (GPU_RENDER_TARGET | COMPOSER_OVERLAY) == 0 {
        // Formats some devices cannot render to are still fine to sample.
        desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        tex = None;
        // SAFETY: as above.
        r = unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) };
    }
    if let Err(e) = r {
        crate::log(format_args!(
            "gralloc: {width}x{height} format {format:#x} usage {usage:#x}: {e}"
        ));
        return Err(-ENOMEM);
    }
    let texture = tex.ok_or(-ENOMEM)?;
    let stride = stride_for(width, bpp);
    let store = Store::Texture(Texture {
        bpp,
        texture,
        device,
        staging: None,
        shadow: Vec::new(),
    });
    Ok(insert(info(stride, stride * bpp * height), store))
}

/// Memory for pixels. An app chooses the size, up to [`MAX_BYTES`]: what the
/// PC cannot give is an error of its call, not the end of the process.
fn zeroed(bytes: usize) -> Result<Vec<u8>, c_int> {
    let mut v = Vec::new();
    v.try_reserve_exact(bytes).map_err(|_| -ENOMEM)?;
    v.resize(bytes, 0);
    Ok(v)
}

/// Puts a new buffer into the table, with one reference.
fn insert(info: Info, store: Store) -> Info {
    if crate::tracing() {
        crate::log(format_args!(
            "gralloc: buffer {} {}x{} format {:#x} usage {:#x}{}",
            info.id,
            info.width,
            info.height,
            info.format,
            info.usage,
            match store {
                Store::Texture(_) => "",
                Store::Memory(_) => " in memory",
            }
        ));
    }
    table().get_or_insert_with(HashMap::new).insert(
        info.id,
        Buffer {
            info,
            store,
            refs: 1,
            readers: 0,
            writer: None,
        },
    );
    info
}

/// Adds a reference (an imported or cloned handle).
pub fn retain(id: u64) -> c_int {
    match table().as_mut().and_then(|t| t.get_mut(&id)) {
        Some(b) => {
            b.refs += 1;
            0
        }
        None => -EINVAL,
    }
}

/// Drops a reference; the last one frees the texture.
pub fn release(id: u64) {
    let mut g = table();
    let Some(t) = g.as_mut() else { return };
    let last = match t.get_mut(&id) {
        Some(b) => {
            b.refs -= 1;
            b.refs == 0
        }
        None => return,
    };
    if last {
        t.remove(&id);
        if crate::tracing() {
            crate::log(format_args!("gralloc: buffer {id} freed"));
        }
    }
}

/// The description of a live buffer.
pub fn info(id: u64) -> Option<Info> {
    table().as_ref()?.get(&id).map(|b| b.info)
}

/// The texture of a live buffer (one more COM reference); `None` for one in
/// memory.
pub fn texture(id: u64) -> Option<ID3D11Texture2D> {
    match &table().as_ref()?.get(&id)?.store {
        Store::Texture(t) => Some(t.texture.clone()),
        Store::Memory(_) => None,
    }
}

/// Number of live buffers.
pub fn live() -> usize {
    table().as_ref().map_or(0, |t| t.len())
}

/// Locks a rectangle for CPU access; returns the address of the buffer's
/// first pixel (rows of `stride` pixels). Several may read at a time, but
/// nobody else does while one writes.
pub fn lock(id: u64, usage: u64, rect: [i32; 4]) -> Result<*mut u8, c_int> {
    let mut g = table();
    let b = g.as_mut().and_then(|t| t.get_mut(&id)).ok_or(-EINVAL)?;
    if usage & (CPU_READ_MASK | CPU_WRITE_MASK) == 0 {
        return Err(-EINVAL);
    }
    let writes = usage & CPU_WRITE_MASK != 0;
    if b.writer.is_some() || (writes && b.readers != 0) {
        return Err(-EBUSY);
    }
    let [l, t, w, h] = rect;
    // An empty rectangle means the whole buffer.
    let (l, t, w, h) = if w <= 0 || h <= 0 {
        (0, 0, b.info.width, b.info.height)
    } else {
        let l = l.max(0) as u32;
        let t = t.max(0) as u32;
        (
            l.min(b.info.width),
            t.min(b.info.height),
            (w as u32).min(b.info.width.saturating_sub(l)),
            (h as u32).min(b.info.height.saturating_sub(t)),
        )
    };
    let data = match &mut b.store {
        Store::Memory(m) => m.as_mut_ptr(),
        Store::Texture(x) => {
            if x.shadow.is_empty() {
                x.shadow = zeroed(b.info.bytes as usize)?;
            }
            if usage & CPU_READ_MASK != 0 && w > 0 && h > 0 {
                read_back(x, b.info.stride, l, t, w, h)?;
            }
            x.shadow.as_mut_ptr()
        }
    };
    if writes {
        b.writer = Some([l, t, w, h]);
    } else {
        b.readers += 1;
    }
    Ok(data)
}

/// Copies a rectangle of the texture into the CPU copy.
fn read_back(b: &mut Texture, stride: u32, l: u32, t: u32, w: u32, h: u32) -> Result<(), c_int> {
    // SAFETY: COM calls on live objects of the same device.
    unsafe {
        let ctx = b.device.GetImmediateContext().map_err(|_| -ENODEV)?;
        if b.staging.is_none() {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            b.texture.GetDesc(&mut d);
            d.Usage = D3D11_USAGE_STAGING;
            d.BindFlags = D3D11_BIND_FLAG(0).0 as u32;
            d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            d.MiscFlags = 0;
            let mut s = None;
            b.device
                .CreateTexture2D(&d, None, Some(&mut s))
                .map_err(|_| -ENOMEM)?;
            b.staging = s;
        }
        let staging = b.staging.as_ref().ok_or(-ENOMEM)?;
        let bx = D3D11_BOX {
            left: l,
            top: t,
            front: 0,
            right: l + w,
            bottom: t + h,
            back: 1,
        };
        ctx.CopySubresourceRegion(staging, 0, l, t, 0, &b.texture, 0, Some(&bx));
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
            .map_err(|_| -ENOMEM)?;
        let row = (stride * b.bpp) as usize;
        let n = (w * b.bpp) as usize;
        for y in t..t + h {
            let src =
                (m.pData as *const u8).add(y as usize * m.RowPitch as usize + (l * b.bpp) as usize);
            let dst = b
                .shadow
                .as_mut_ptr()
                .add(y as usize * row + (l * b.bpp) as usize);
            std::ptr::copy_nonoverlapping(src, dst, n);
        }
        ctx.Unmap(staging, 0);
    }
    Ok(())
}

/// Ends a lock; written pixels go to the texture.
pub fn unlock(id: u64) -> c_int {
    let mut g = table();
    let Some(b) = g.as_mut().and_then(|t| t.get_mut(&id)) else {
        return -EINVAL;
    };
    let Some([l, t, w, h]) = b.writer.take() else {
        if b.readers == 0 {
            return -EINVAL;
        }
        b.readers -= 1;
        return 0;
    };
    let stride = b.info.stride;
    let b = match &b.store {
        Store::Texture(x) if w != 0 && h != 0 => x,
        _ => return 0,
    };
    let row = (stride * b.bpp) as usize;
    let bx = D3D11_BOX {
        left: l,
        top: t,
        front: 0,
        right: l + w,
        bottom: t + h,
        back: 1,
    };
    // SAFETY: COM calls; the source points at the rectangle's first pixel
    // inside the CPU copy, rows `row` bytes apart.
    unsafe {
        let Ok(ctx) = b.device.GetImmediateContext() else {
            return -ENODEV;
        };
        let src = b
            .shadow
            .as_ptr()
            .add(t as usize * row + (l * b.bpp) as usize);
        ctx.UpdateSubresource(
            &b.texture,
            0,
            Some(&bx),
            src as *const c_void,
            row as u32,
            0,
        );
    }
    0
}

// ---------------------------------------------------------------------------
// The guest's ANativeWindowBuffer (an AHardwareBuffer / GraphicBuffer).

/// `ANDROID_NATIVE_MAKE_CONSTANT('_','b','f','r')`.
pub const ANDROID_NATIVE_BUFFER_MAGIC: i32 =
    ((b'_' as i32) << 24) | ((b'b' as i32) << 16) | ((b'f' as i32) << 8) | (b'r' as i32);

/// `struct ANativeWindowBuffer` (nativebase/nativebase.h, LP64), the
/// fields read here.
#[repr(C)]
pub struct NativeWindowBuffer {
    pub common: crate::native_window::NativeBase,
    pub width: c_int,
    pub height: c_int,
    pub stride: c_int,
    pub format: c_int,
    pub usage_deprecated: c_int,
    pub layer_count: usize,
    pub reserved: [usize; 1],
    pub handle: usize,
    pub usage: u64,
    pub reserved_proc: [usize; 7],
}

const _: () = {
    assert!(std::mem::offset_of!(NativeWindowBuffer, width) == 56);
    assert!(std::mem::offset_of!(NativeWindowBuffer, format) == 68);
    assert!(std::mem::offset_of!(NativeWindowBuffer, layer_count) == 80);
    assert!(std::mem::offset_of!(NativeWindowBuffer, handle) == 96);
    assert!(std::mem::offset_of!(NativeWindowBuffer, usage) == 104);
    assert!(size_of::<NativeWindowBuffer>() == 168);
};

/// The buffer id in a guest `native_handle_t*` made by Andruna's back end.
///
/// # Safety
///
/// `handle` is null or points at a readable `native_handle_t`.
pub unsafe fn id_of_handle(handle: usize) -> Option<u64> {
    if handle == 0 {
        return None;
    }
    let h = handle as *const i32;
    // SAFETY: native_handle_t { version, numFds, numInts, data[] } (contract).
    unsafe {
        let (num_fds, num_ints) = (h.add(1).read(), h.add(2).read());
        if num_fds != 0 || num_ints < HANDLE_INTS || h.add(3).read() != HANDLE_MAGIC {
            return None;
        }
        let lo = h.add(4).read() as u32 as u64;
        let hi = h.add(5).read() as u32 as u64;
        Some(lo | (hi << 32))
    }
}

/// The buffer id of a guest `ANativeWindowBuffer*`.
///
/// # Safety
///
/// `p` is null or points at a readable `ANativeWindowBuffer`.
pub unsafe fn id_of_native_buffer(p: usize) -> Option<u64> {
    if p == 0 {
        return None;
    }
    // SAFETY: the caller's buffer (contract).
    let b = unsafe { &*(p as *const NativeWindowBuffer) };
    if b.common.magic != ANDROID_NATIVE_BUFFER_MAGIC {
        return None;
    }
    // SAFETY: the buffer's handle (contract).
    unsafe { id_of_handle(b.handle) }
}

/// The width and height of a guest `ANativeWindowBuffer*`.
///
/// # Safety
///
/// `p` is null or points at a readable `ANativeWindowBuffer`.
pub unsafe fn size_of_native_buffer(p: usize) -> Option<(c_int, c_int)> {
    if p == 0 {
        return None;
    }
    // SAFETY: the caller's buffer (contract).
    let b = unsafe { &*(p as *const NativeWindowBuffer) };
    (b.common.magic == ANDROID_NATIVE_BUFFER_MAGIC).then_some((b.width, b.height))
}

/// The `ANativeWindowBuffer` inside a guest `AHardwareBuffer*`.
///
/// An `AHardwareBuffer` is a libui `GraphicBuffer`, which derives from
/// `ANativeObjectBase<ANativeWindowBuffer, GraphicBuffer, RefBase>`;
/// `AHardwareBuffer_to_ANativeWindowBuffer` is a `static_cast` to the
/// `ANativeWindowBuffer` base. With the Itanium C++ ABI the polymorphic
/// `RefBase` is the primary base, so the buffer struct follows it (at 16
/// bytes on LP64). The base is found by its magic and version (the size of
/// `ANativeWindowBuffer`) among the first words, so a buffer passed as an
/// `ANativeWindowBuffer*` itself is accepted too.
///
/// # Safety
///
/// `p` is null or points at a guest `GraphicBuffer` or `ANativeWindowBuffer`
/// (at least 64 readable bytes).
pub unsafe fn native_buffer_of_hardware_buffer(p: usize) -> Option<usize> {
    if p == 0 || !p.is_multiple_of(8) {
        return None;
    }
    for off in (0..=48).step_by(8) {
        // SAFETY: inside the object (contract); `common` is 8-aligned.
        let (magic, version) = unsafe {
            let w = (p + off) as *const c_int;
            (w.read(), w.add(1).read())
        };
        if magic == ANDROID_NATIVE_BUFFER_MAGIC
            && version == size_of::<NativeWindowBuffer>() as c_int
        {
            return Some(p + off);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// The guest API (libandruna_gralloc.so).

gfn! {
    /// `int andruna_gralloc_allocate(uint32_t w, uint32_t h, int32_t format,
    /// uint64_t usage, uint32_t layers, struct andruna_gralloc_info* out)`
    unsafe fn g_allocate(w: u32, h: u32, format: i32, usage: u64, layers: u32, out: *mut Info) -> c_int {
        crate::guard(-ENOMEM, || {
            if out.is_null() {
                return -EINVAL;
            }
            match allocate(w, h, format, usage, layers) {
                Ok(i) => {
                    // SAFETY: the guest's out parameter (contract).
                    unsafe { out.write(i) };
                    0
                }
                Err(e) => e,
            }
        })
    }
}

gfn! {
    /// `int andruna_gralloc_check(w, h, format, usage, layers)`
    unsafe fn g_check(w: u32, h: u32, format: i32, usage: u64, layers: u32) -> c_int {
        crate::guard(-EINVAL, || supported(w, h, format, usage, layers))
    }
}

gfn! {
    /// `int andruna_gralloc_retain(uint64_t id)`
    unsafe fn g_retain(id: u64) -> c_int {
        crate::guard(-EINVAL, || retain(id))
    }
}

gfn! {
    /// `void andruna_gralloc_release(uint64_t id)`
    unsafe fn g_release(id: u64) -> () {
        crate::guard((), || release(id))
    }
}

gfn! {
    /// `int andruna_gralloc_lock(uint64_t id, uint64_t usage, int32_t left,
    /// int32_t top, int32_t width, int32_t height, void** data)`
    unsafe fn g_lock(id: u64, usage: u64, l: i32, t: i32, w: i32, h: i32, data: *mut *mut c_void) -> c_int {
        crate::guard(-EINVAL, || {
            if data.is_null() {
                return -EINVAL;
            }
            match lock(id, usage, [l, t, w, h]) {
                Ok(p) => {
                    // SAFETY: the guest's out parameter (contract).
                    unsafe { data.write(p.cast()) };
                    0
                }
                Err(e) => e,
            }
        })
    }
}

gfn! {
    /// `int andruna_gralloc_unlock(uint64_t id)`
    unsafe fn g_unlock(id: u64) -> c_int {
        crate::guard(-EINVAL, || unlock(id))
    }
}

/// The guest functions of `libandruna_gralloc.so`.
pub fn symbols() -> Vec<(&'static str, usize)> {
    vec![
        ("andruna_gralloc_allocate", g_allocate as usize),
        ("andruna_gralloc_check", g_check as usize),
        ("andruna_gralloc_retain", g_retain as usize),
        ("andruna_gralloc_release", g_release as usize),
        ("andruna_gralloc_lock", g_lock as usize),
        ("andruna_gralloc_unlock", g_unlock as usize),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_strides() {
        assert_eq!(
            dxgi_format(RGBA_8888),
            Some((DXGI_FORMAT_R8G8B8A8_UNORM, 4))
        );
        assert_eq!(dxgi_format(RGB_565).map(|f| f.1), Some(2));
        assert!(dxgi_format(YCBCR_420_888).is_none());
        assert_eq!(stride_for(100, 4), 112);
        assert_eq!(stride_for(16, 4), 16);
        assert_eq!(stride_for(33, 2), 64);
        assert_eq!(check(0, 1, RGBA_8888, 0, 1), -EINVAL);
        assert_eq!(check(1, 1, RGBA_8888, PROTECTED, 1), -EINVAL);
        assert_eq!(check(1, 1, RGBA_8888, GPU_TEXTURE, 2), -EINVAL);
        assert_eq!(check(64, 64, RGBA_8888, GPU_TEXTURE, 1), 0);
        assert_eq!(check(16385, 1, RGBA_8888, GPU_TEXTURE, 1), -EINVAL);
    }

    #[test]
    fn layouts_in_memory() {
        let at = |w, h, f| memory_layout(w, h, f);
        assert_eq!(at(6, 4, YCBCR_420_888), Some((6, 36)));
        assert_eq!(at(5, 3, YCRCB_420_SP), Some((6, 30)));
        assert_eq!(at(6, 4, YCBCR_P010), Some((6, 72)));
        assert_eq!(at(33, 4, YV12), Some((48, 48 * 4 + 2 * 32 * 2)));
        assert_eq!(at(17, 2, Y8), Some((32, 64)));
        assert_eq!(at(16, 2, Y16), Some((16, 64)));
        assert_eq!(at(16, 2, RAW16), Some((16, 64)));
        assert_eq!(at(16, 2, RGB_888), Some((16, 96)));
        assert_eq!(at(16, 2, RAW10), Some((20, 40)), "a stride in bytes");
        assert_eq!(at(16, 2, RAW12), Some((24, 48)));
        // A picture's bytes: one row, longer than a texture can be.
        assert_eq!(at(3_000_001, 1, BLOB), Some((3_000_001, 3_000_001)));
        assert_eq!(at(16, 2, BLOB), None);
        assert_eq!(at(u32::MAX, 1, BLOB), None);
        assert_eq!(at(u32::MAX, u32::MAX, YCBCR_420_888), None);
        assert_eq!(at(16, 16, RGBA_8888), None);
        // The GPU cannot use it, so not for the GPU alone.
        let check = |usage| check(16, 16, YCBCR_420_888, usage, 1);
        assert_eq!(check(0x3), 0);
        assert_eq!(check(0), 0);
        assert_eq!(check(0x3 | GPU_TEXTURE), 0);
        assert_eq!(check(GPU_TEXTURE), -EINVAL);
    }

    #[test]
    fn a_buffer_in_memory_is_not_supported_for_the_gpu() {
        let yuv = |usage| supported(16, 16, YCBCR_420_888, usage, 1);
        assert_eq!(yuv(0x3), 0);
        assert_eq!(yuv(0x3 | GPU_TEXTURE), -EINVAL);
        assert_eq!(supported(64, 1, BLOB, 0x3 | GPU_DATA_BUFFER, 1), -EINVAL);
        assert_eq!(supported(16, 16, RGBA_8888, 0x3 | GPU_TEXTURE, 1), 0);
        assert_eq!(supported(16, 16, RGBA_8888, PROTECTED, 1), -EINVAL);
    }

    #[test]
    fn memory_there_is_not_is_an_error() {
        // More than an allocation can ever have, so nothing is allocated.
        assert_eq!(zeroed(isize::MAX as usize + 1), Err(-ENOMEM));
        assert_eq!(zeroed(3), Ok(vec![0; 3]));
    }

    #[test]
    fn a_buffer_in_memory_is_locked_by_readers_or_a_writer() {
        let i = allocate(4, 2, YCBCR_420_888, 0x33, 1).unwrap();
        assert_eq!((i.stride, i.bytes), (4, 12));
        let whole = [0; 4];
        let p = lock(i.id, 0x30, whole).unwrap();
        // SAFETY: the buffer's 12 bytes, locked for writing.
        unsafe { std::slice::from_raw_parts_mut(p, 12) }.copy_from_slice(b"YYYYyyyyUVuv");
        assert_eq!(lock(i.id, 0x3, whole), Err(-EBUSY));
        assert_eq!(unlock(i.id), 0);
        let (a, b) = (lock(i.id, 0x3, whole), lock(i.id, 0x3, whole));
        assert_eq!((a, b), (Ok(p), Ok(p)));
        // SAFETY: as above, for reading.
        let read = unsafe { std::slice::from_raw_parts(p, 12) };
        assert_eq!(read, b"YYYYyyyyUVuv");
        assert_eq!(lock(i.id, 0x33, whole), Err(-EBUSY));
        assert_eq!((unlock(i.id), unlock(i.id), unlock(i.id)), (0, 0, -EINVAL));
        assert!(texture(i.id).is_none());
        release(i.id);
        assert!(info(i.id).is_none());
    }

    #[test]
    fn handles() {
        // native_handle_t with numFds 0 and Andruna's ints.
        let id: u64 = 0x1_0000_0007;
        let h: [i32; 14] = [
            12,
            0,
            HANDLE_INTS,
            HANDLE_MAGIC,
            (id & 0xffff_ffff) as i32,
            (id >> 32) as i32,
            64,
            32,
            RGBA_8888,
            0x300,
            0,
            64,
            1,
            64 * 32 * 4,
        ];
        // SAFETY: a local handle.
        assert_eq!(unsafe { id_of_handle(h.as_ptr() as usize) }, Some(id));
        let mut bad = h;
        bad[1] = 1;
        // SAFETY: as above.
        assert_eq!(unsafe { id_of_handle(bad.as_ptr() as usize) }, None);
        // SAFETY: null.
        assert_eq!(unsafe { id_of_handle(0) }, None);
    }
}
