//! CPU drawing into a window: what `Surface.lockCanvas` and
//! `unlockCanvasAndPost` (and `ANativeWindow_lock`) do on Android, for the
//! compositor's surfaces (ADR 0120).
//!
//! On Android a CPU producer dequeues a buffer of the window's queue,
//! draws into its mapped memory and queues it. Here the window keeps one
//! RGBA buffer in system memory between frames (so the pixels outside the
//! dirty rectangle keep the last frame, as Android copies them back), and
//! a flip-model composition swap chain on its own Direct3D 11 device for
//! the window's composition surface handle. Posting copies the buffer into
//! the swap chain's back buffer, bottom row first (the compositor shows
//! window content bottom-up, as OpenGL renders it, [`WindowTarget::presented`]),
//! and presents it.
//!
//! Guest functions (resolved through `__andruna_gles_resolve`):
//!
//! ```c
//! int andruna_window_lock(ANativeWindow *w, ANativeWindow_Buffer *out, ARect *in_out_dirty);
//! int andruna_window_unlock_and_post(ANativeWindow *w);
//! void andruna_window_disconnect_cpu(ANativeWindow *w);
//! ```
//!
//! A window drawn through EGL has its own swap chain on the same handle;
//! locking it fails (`-EINVAL`), as Android refuses a CPU connection to a
//! queue EGL is connected to. The other way around as well: a window drawn
//! by the CPU gets no EGL surface until `andruna_window_disconnect_cpu`,
//! which is called when its buffer queue ends. On Android every window has a
//! queue of its own and the CPU's connection ends with it; here the windows
//! of an app's activities take turns on the task window's one surface.
//!
//! A window that is not one of andruna-gles'
//! (a libgui Surface on a buffer queue) fails with `-ENODEV`: its caller
//! locks it through the queue.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2,
    IDXGIFactoryMedia, IDXGISwapChain1,
};
use windows::core::Interface;

use crate::window::WindowTarget;

const EINVAL: i32 = 22;
const EBUSY: i32 = 16;
const ENODEV: i32 = 19;

/// `ANativeWindow_Buffer` of the guest.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GuestBuffer {
    pub width: i32,
    pub height: i32,
    /// In pixels.
    pub stride: i32,
    pub format: i32,
    pub bits: usize,
    pub reserved: [u32; 6],
}

const _: () = assert!(size_of::<GuestBuffer>() == 48);
const _: () = assert!(std::mem::offset_of!(GuestBuffer, bits) == 16);

/// `ARect` of the guest.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GuestRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

const _: () = assert!(size_of::<GuestRect>() == 16);

/// A window's CPU buffer and the swap chain it is posted to.
struct CpuBuffer {
    target: Arc<dyn WindowTarget>,
    context: ID3D11DeviceContext,
    swap: IDXGISwapChain1,
    width: u32,
    height: u32,
    translucent: bool,
    /// The producer's format (RGBA_8888, RGBX_8888 or RGB_565).
    format: i32,
    /// Rows top-down, `width * bytes per pixel` bytes each.
    pixels: Vec<u8>,
    /// The rows bottom-up, for the upload.
    upload: Vec<u8>,
    locked: bool,
    /// Its queue ended while it was locked: it goes when it is unlocked.
    ended: bool,
}

// SAFETY: the device is created without the single-threaded flag, so it
// and its immediate context may be used from any thread; every use is
// under `BUFFERS`' mutex.
unsafe impl Send for CpuBuffer {}

static BUFFERS: Mutex<Option<HashMap<usize, CpuBuffer>>> = Mutex::new(None);

fn device() -> Result<(ID3D11Device, ID3D11DeviceContext), i32> {
    let warp_only = std::env::var("ANDRUNA_GLES_DEVICE").as_deref() == Ok("warp");
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        if warp_only && driver == D3D_DRIVER_TYPE_HARDWARE {
            continue;
        }
        let (mut d, mut c) = (None, None);
        // SAFETY: valid out pointers; no adapter or software module.
        let r = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d),
                None,
                Some(&mut c),
            )
        };
        if let (Ok(()), Some(d), Some(c)) = (r, d, c) {
            return Ok((d, c));
        }
    }
    Err(-EINVAL)
}

fn new_chain(
    device: &ID3D11Device,
    target: &dyn WindowTarget,
    width: u32,
    height: u32,
) -> Result<IDXGISwapChain1, i32> {
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: if target.translucent() {
            DXGI_ALPHA_MODE_PREMULTIPLIED
        } else {
            DXGI_ALPHA_MODE_IGNORE
        },
        Flags: DXGI_SWAP_CHAIN_FLAG(0).0 as u32,
    };
    // SAFETY: COM calls with valid arguments; the handle belongs to the
    // target, which the buffer keeps alive.
    unsafe {
        let adapter = device
            .cast::<IDXGIDevice>()
            .and_then(|d| d.GetAdapter())
            .map_err(|_| -EINVAL)?;
        let factory: IDXGIFactoryMedia = adapter
            .GetParent::<IDXGIFactory2>()
            .and_then(|f| f.cast())
            .map_err(|_| -EINVAL)?;
        factory
            .CreateSwapChainForCompositionSurfaceHandle(
                device,
                Some(target.surface_handle()),
                &desc,
                None,
            )
            .map_err(|e| {
                // A swap chain of EGL on the same surface (or none possible).
                crate::log(format_args!("CPU buffer swap chain: {e}"));
                -EBUSY
            })
    }
}

fn clamp((w, h): (u32, u32)) -> (u32, u32) {
    (w.clamp(1, 16384), h.clamp(1, 16384))
}

fn bytes_per_pixel(format: i32) -> u32 {
    if format == crate::native_window::HAL_PIXEL_FORMAT_RGB_565 {
        2
    } else {
        4
    }
}

/// Locks window `win`'s CPU buffer: its address, size and stride. The
/// buffer is (re)made at the producer's buffer size and format (the
/// window's size unless set, RGBA_8888, RGBX_8888 or RGB_565).
pub fn lock(win: usize) -> Result<GuestBuffer, i32> {
    lock_buffer(win).map(|(b, _)| b)
}

/// [`lock`], and whether the buffer is new: it has no last frame then.
fn lock_buffer(win: usize) -> Result<(GuestBuffer, bool), i32> {
    let w = crate::native_window::lookup(win).ok_or(-ENODEV)?;
    if !w.target.is_open() {
        return Err(-EINVAL);
    }
    let (width, height) = clamp(w.buffer_size());
    let format = w.buffer_format();
    let translucent = w.target.translucent();
    let mut g = BUFFERS.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    let stale = map.get(&win).is_none_or(|b| {
        (b.width, b.height, b.translucent, b.format) != (width, height, translucent, format)
            || !Arc::ptr_eq(&b.target, &w.target)
    });
    if stale {
        if map.get(&win).is_some_and(|b| b.locked) {
            return Err(-EINVAL);
        }
        // The old swap chain goes before the new one binds the handle.
        map.remove(&win);
        let (device, context) = device()?;
        let swap = new_chain(&device, w.target.as_ref(), width, height)?;
        let n = (width * height) as usize;
        map.insert(
            win,
            CpuBuffer {
                target: w.target.clone(),
                context,
                swap,
                width,
                height,
                translucent,
                format,
                pixels: vec![0; n * bytes_per_pixel(format) as usize],
                upload: vec![0; n * 4],
                locked: false,
                ended: false,
            },
        );
    }
    let b = map.get_mut(&win).ok_or(-EINVAL)?;
    if b.locked {
        return Err(-EINVAL);
    }
    b.locked = true;
    let buffer = GuestBuffer {
        width: b.width as i32,
        height: b.height as i32,
        stride: b.width as i32,
        format: b.format,
        bits: b.pixels.as_mut_ptr() as usize,
        reserved: [0; 6],
    };
    Ok((buffer, stale))
}

/// Posts window `win`'s locked CPU buffer: copies it into the swap
/// chain's back buffer and presents it.
pub fn unlock_and_post(win: usize) -> Result<(), i32> {
    let mut g = BUFFERS.lock().unwrap_or_else(|e| e.into_inner());
    let b = g.as_mut().and_then(|m| m.get_mut(&win)).ok_or(-EINVAL)?;
    if !b.locked {
        return Err(-EINVAL);
    }
    b.locked = false;
    if b.ended {
        // As a post to an abandoned queue.
        g.as_mut().and_then(|m| m.remove(&win));
        return Err(-ENODEV);
    }
    let row = (b.width * 4) as usize;
    let src_row = (b.width * bytes_per_pixel(b.format)) as usize;
    for (dst, src) in b
        .upload
        .chunks_exact_mut(row)
        .zip(b.pixels.chunks_exact(src_row).rev())
    {
        convert_row(b.format, src, dst);
    }
    // SAFETY: COM calls on the buffer's own swap chain and context; the
    // upload holds `height` rows of `row` bytes, the texture's size.
    unsafe {
        let tex: ID3D11Texture2D = b.swap.GetBuffer(0).map_err(|_| -EINVAL)?;
        b.context
            .UpdateSubresource(&tex, 0, None, b.upload.as_ptr().cast(), row as u32, 0);
        b.swap
            .Present(1, DXGI_PRESENT(0))
            .ok()
            .map_err(|_| -EINVAL)?;
    }
    let scale = crate::native_window::lookup(win)
        .is_some_and(|w| w.scale_to_window.load(std::sync::atomic::Ordering::Relaxed));
    b.target.presented_scaled(b.width, b.height, scale);
    Ok(())
}

/// One row of the producer's pixels as RGBA: RGBX gets an opaque alpha,
/// RGB_565 (little endian, red in the high bits) is expanded.
fn convert_row(format: i32, src: &[u8], dst: &mut [u8]) {
    use crate::native_window::{HAL_PIXEL_FORMAT_RGB_565, HAL_PIXEL_FORMAT_RGBX_8888};
    match format {
        HAL_PIXEL_FORMAT_RGB_565 => {
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(2)) {
                let p = u16::from_le_bytes([s[0], s[1]]);
                let (r, g, b) = ((p >> 11) & 0x1F, (p >> 5) & 0x3F, p & 0x1F);
                d[0] = ((r << 3) | (r >> 2)) as u8;
                d[1] = ((g << 2) | (g >> 4)) as u8;
                d[2] = ((b << 3) | (b >> 2)) as u8;
                d[3] = 0xFF;
            }
        }
        HAL_PIXEL_FORMAT_RGBX_8888 => {
            dst.copy_from_slice(src);
            for d in dst.chunks_exact_mut(4) {
                d[3] = 0xFF;
            }
        }
        _ => dst.copy_from_slice(src),
    }
}

/// `perform(LOCK)` and `andruna_window_lock`: locks the buffer into the
/// guest's `ANativeWindow_Buffer` at `out`, clamping the dirty rectangle
/// at `dirty` (may be 0) to the buffer. 0 or a negative errno.
pub fn guest_lock(win: usize, out: usize, dirty: usize) -> i32 {
    if out == 0 {
        return -EINVAL;
    }
    match lock_buffer(win) {
        Ok((b, new)) => {
            // SAFETY: the guest's ANativeWindow_Buffer (API contract).
            unsafe { (out as *mut GuestBuffer).write_unaligned(b) };
            if dirty != 0 {
                // The whole buffer keeps its last frame: the dirty
                // rectangle stays what was asked, inside the buffer. A new
                // buffer has none, so all of it is to be drawn (as
                // Surface::lock says when it has no buffer to copy).
                // SAFETY: the guest's ARect (API contract).
                let r = unsafe { (dirty as *const GuestRect).read_unaligned() };
                let c = if new {
                    GuestRect {
                        left: 0,
                        top: 0,
                        right: b.width,
                        bottom: b.height,
                    }
                } else {
                    GuestRect {
                        left: r.left.clamp(0, b.width),
                        top: r.top.clamp(0, b.height),
                        right: r.right.clamp(0, b.width),
                        bottom: r.bottom.clamp(0, b.height),
                    }
                };
                // SAFETY: as above.
                unsafe { (dirty as *mut GuestRect).write_unaligned(c) };
            }
            0
        }
        Err(e) => e,
    }
}

/// The CPU producer of window `win` is done: its buffer and swap chain go,
/// so that another producer (EGL, Vulkan) can have the window. A buffer that
/// is locked is still being drawn into and goes when it is unlocked.
pub fn disconnect(win: usize) {
    let mut g = BUFFERS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(map) = g.as_mut() else { return };
    match map.get_mut(&win) {
        Some(b) if b.locked => b.ended = true,
        _ => {
            map.remove(&win);
        }
    }
}

/// Forgets a window's CPU buffer (the window is gone).
pub fn forget(win: usize) {
    let removed = BUFFERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|m| m.remove(&win));
    drop(removed);
}

gfn! {
    unsafe fn window_lock(win: usize, out: usize, dirty: usize) -> i32 {
        crate::guard(-EINVAL, || guest_lock(win, out, dirty))
    }
}

gfn! {
    unsafe fn window_unlock_and_post(win: usize) -> i32 {
        crate::guard(-EINVAL, || match unlock_and_post(win) {
            Ok(()) => 0,
            Err(e) => e,
        })
    }
}

gfn! {
    unsafe fn window_disconnect_cpu(win: usize) -> () {
        crate::guard((), || disconnect(win))
    }
}

/// The guest functions, by name.
pub fn symbols() -> Vec<(&'static str, usize)> {
    vec![
        ("andruna_window_lock", window_lock as usize),
        (
            "andruna_window_unlock_and_post",
            window_unlock_and_post as usize,
        ),
        (
            "andruna_window_disconnect_cpu",
            window_disconnect_cpu as usize,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::HarnessWindow;

    #[test]
    fn a_locked_buffer_outlives_its_queue_until_it_is_unlocked() {
        let win = crate::native_window::create(HarnessWindow::headless(16, 16).unwrap()) as usize;
        let b = lock(win).expect("lock");
        disconnect(win);
        // SAFETY: the locked buffer: 16 x 16 RGBA pixels, still there.
        unsafe { std::slice::from_raw_parts_mut(b.bits as *mut u8, 16 * 16 * 4) }.fill(1);
        assert_eq!(lock(win), Err(-EINVAL), "still locked");
        assert_eq!(unlock_and_post(win), Err(-ENODEV));
        lock(win).expect("a new buffer");
        unlock_and_post(win).expect("post");
        crate::native_window::release(win);
    }

    #[test]
    fn a_new_buffer_is_to_be_drawn_whole() {
        let h = HarnessWindow::headless(16, 8).unwrap();
        let win = crate::native_window::create(h) as usize;
        let ask = |left: i32| {
            // SAFETY: plain numbers.
            let mut out: GuestBuffer = unsafe { std::mem::zeroed() };
            let mut r = GuestRect {
                left,
                top: 2,
                right: 40,
                bottom: 4,
            };
            let at = (&raw mut out as usize, &raw mut r as usize);
            assert_eq!(guest_lock(win, at.0, at.1), 0);
            unlock_and_post(win).expect("post");
            (r.left, r.top, r.right, r.bottom)
        };
        assert_eq!(ask(3), (0, 0, 16, 8), "nothing was drawn before");
        assert_eq!(ask(3), (3, 2, 16, 4), "the last frame is there");
        // Another queue on the same window starts without a frame.
        disconnect(win);
        assert_eq!(ask(-1), (0, 0, 16, 8));
        crate::native_window::release(win);
    }

    #[test]
    fn locks_draws_and_posts_a_headless_window() {
        let h = HarnessWindow::headless(64, 32).unwrap();
        let win = crate::native_window::create(h.clone()) as usize;
        let b = lock(win).expect("lock");
        assert_eq!((b.width, b.height, b.stride, b.format), (64, 32, 64, 1));
        assert_eq!(lock(win), Err(-EINVAL), "locked twice");
        // SAFETY: the locked buffer: 64 x 32 RGBA pixels.
        let px = unsafe { std::slice::from_raw_parts_mut(b.bits as *mut u8, 64 * 32 * 4) };
        px[0] = 0xFF;
        unlock_and_post(win).expect("post");
        assert_eq!(unlock_and_post(win), Err(-EINVAL), "not locked");
        // The next lock keeps the last frame.
        let b2 = lock(win).expect("lock again");
        // SAFETY: as above.
        let px = unsafe { std::slice::from_raw_parts(b2.bits as *const u8, 64 * 32 * 4) };
        assert_eq!(px[0], 0xFF);
        unlock_and_post(win).expect("post again");
        // A new size makes a new buffer.
        h.resize(32, 16);
        let b3 = lock(win).expect("lock at the new size");
        assert_eq!((b3.width, b3.height), (32, 16));
        unlock_and_post(win).unwrap();
        crate::native_window::release(win);
        assert!(
            BUFFERS
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .get(&win)
                .is_none()
        );
    }
}
