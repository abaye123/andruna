//! The Direct3D 11 side of a swapchain (ADR 0265).
//!
//! A swapchain image is a Direct3D 11 texture that Vulkan imports. The app
//! renders into it; a present copies it into the back buffer of a
//! composition swap chain on the window's surface handle:
//!
//! ```text
//! app's queue    ... render | release barrier, signal `rendered` = n
//! Direct3D                    wait `rendered` = n | copy | signal `copied` | Present
//! next acquire                CPU waits for `copied`, then our queue signals
//!                             the app's semaphore and fence
//! ```
//!
//! Both fences are Direct3D's. Each image has its own `rendered`, imported
//! as a semaphore, so its values only grow whichever queues present;
//! `copied` is signalled by Direct3D alone. Nothing is exported from
//! Vulkan.
//!
//! A device that is lost after it took a present never signals `rendered`.
//! Direct3D ends the wait itself when its own device is lost with it (then
//! every fence reads `u64::MAX`); when only Vulkan's is, nothing promises
//! that, so an acquire that waits long asks both devices, and
//! [`Images::unblock`] ends the wait.
//!
//! Every Vulkan device has its own Direct3D device on the same adapter:
//! waiting for a game's frame in the context the app's user interface is
//! drawn with would hold that up.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use andruna_gles::window::WindowTarget;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, LUID, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FENCE_FLAG_NONE, D3D11_FENCE_FLAG_SHARED,
    D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device5,
    ID3D11DeviceContext4, ID3D11Fence, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter1, IDXGIFactory4, IDXGIFactoryMedia,
    IDXGIResource1, IDXGISwapChain1, IDXGISwapChain2,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, PCWSTR};

use crate::instance::{Device, describe, lock};
use crate::result;
use crate::thunk::{Alloc, host};
use crate::vk::*;

pub const FORMAT_RGBA8: i32 = 37;
pub const FORMAT_RGBA8_SRGB: i32 = 43;
pub const FORMAT_RGB10A2: i32 = 64;

const USAGE_STORAGE: u32 = 0x8;
/// What Android's swapchains offer: transfer both ways, sampled, storage,
/// color attachment and input attachment.
pub const USAGE_ALL: u32 = 0x1 | 0x2 | 0x4 | USAGE_STORAGE | 0x10 | 0x80;
const MUTABLE_FORMAT: u32 = 0x8;
const EXTENDED_USAGE: u32 = 0x100;
const SWAPCHAIN_MUTABLE_FORMAT: u32 = 0x4;
const D3D11_TEXTURE: u32 = 0x8;
const D3D12_FENCE: u32 = 0x8;
const LAYOUT_PRESENT_SRC: i32 = 1000001002;
const FAMILY_EXTERNAL: u32 = !1;
const STAGE_BOTTOM: u32 = 0x2000;
pub const STAGE_ALL_COMMANDS: u32 = 0x10000;
const ACCESS_MEMORY_WRITE: u32 = 0x10000;

/// How long a wait for Direct3D may take before this crate goes on without
/// it (a window that is not composed), as the EGL side does.
const PATIENCE: Duration = Duration::from_secs(1);

/// `ANDRUNA_VULKAN_LOSE=<n>` (tests): the device of the process's `n`th
/// present never carries out its submission, and says that it is lost only
/// [`FOUND_AFTER`] later, as while Windows still waits for a hung adapter.
pub fn loses_device() -> bool {
    static AT: OnceLock<u32> = OnceLock::new();
    static PRESENTS: AtomicU32 = AtomicU32::new(0);
    let at = *AT.get_or_init(|| {
        std::env::var("ANDRUNA_VULKAN_LOSE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    });
    at != 0 && PRESENTS.fetch_add(1, Ordering::Relaxed) + 1 == at
}

pub const FOUND_AFTER: Duration = Duration::from_millis(1500);

/// A structure of the API with its type set and the rest zero.
pub fn new<T: Chained>() -> T {
    // SAFETY: the API's structures are numbers and pointers, for which
    // zero is valid, and start with their type.
    unsafe {
        let mut t: T = std::mem::zeroed();
        (&raw mut t).cast::<i32>().write(T::TYPE);
        t
    }
}

fn check(r: i32) -> Result<(), i32> {
    if r == result::SUCCESS { Ok(()) } else { Err(r) }
}

fn failed(what: &str) -> impl Fn(windows::core::Error) -> i32 + '_ {
    move |e| {
        crate::log(format_args!("{what}: {e}"));
        result::OUT_OF_DEVICE_MEMORY
    }
}

/// The composition and texture format of a surface format.
fn dxgi(format: i32) -> Option<(DXGI_FORMAT, DXGI_FORMAT)> {
    Some(match format {
        FORMAT_RGBA8 => (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM),
        FORMAT_RGBA8_SRGB => (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),
        FORMAT_RGB10A2 => (DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM),
        _ => return None,
    })
}

/// Whether the driver imports a Direct3D 11 texture as an image like this.
pub fn importable(pd: u64, format: i32, usage: u32, flags: u32) -> bool {
    if dxgi(format).is_none() {
        return false;
    }
    let mut ext: VkPhysicalDeviceExternalImageFormatInfo = new();
    ext.handle_type = D3D11_TEXTURE as _;
    let mut info: VkPhysicalDeviceImageFormatInfo2 = new();
    info.p_next = (&raw const ext).cast();
    info.format = format;
    info.ty = 1; // VK_IMAGE_TYPE_2D
    info.usage = usage;
    info.flags = flags;
    let mut ep: VkExternalImageFormatProperties = new();
    let mut out: VkImageFormatProperties2 = new();
    out.p_next = (&raw mut ep).cast();
    // SAFETY: the loader's function with valid chains.
    let r = unsafe {
        host!(
            vkGetPhysicalDeviceImageFormatProperties2(
                u64,
                *const VkPhysicalDeviceImageFormatInfo2,
                *mut VkImageFormatProperties2,
            ) -> i32
        )(pd, &info, &mut out)
    };
    // VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT
    r == result::SUCCESS && ep.external_memory_properties.external_memory_features & 4 != 0
}

/// Whether the driver imports what the swapchains share.
pub fn shares(pd: u64) -> bool {
    let mut info: VkPhysicalDeviceExternalSemaphoreInfo = new();
    info.handle_type = D3D12_FENCE as _;
    let mut out: VkExternalSemaphoreProperties = new();
    // SAFETY: the loader's function with valid structures.
    unsafe {
        host!(
            vkGetPhysicalDeviceExternalSemaphoreProperties(
                u64,
                *const VkPhysicalDeviceExternalSemaphoreInfo,
                *mut VkExternalSemaphoreProperties,
            )
        )(pd, &info, &mut out);
    }
    // VK_EXTERNAL_SEMAPHORE_FEATURE_IMPORTABLE_BIT
    out.external_semaphore_features & 2 != 0
        && importable(pd, FORMAT_RGBA8, USAGE_ALL & !USAGE_STORAGE, 0)
}

/// The usage flags a surface offers on `pd`.
pub fn usage(pd: u64) -> u32 {
    if importable(pd, FORMAT_RGBA8, USAGE_ALL, 0) {
        USAGE_ALL
    } else {
        USAGE_ALL & !USAGE_STORAGE
    }
}

// ---------------------------------------------------------------------------

/// The Direct3D device of a Vulkan device.
pub struct Gpu {
    device: ID3D11Device5,
    context: Mutex<ID3D11DeviceContext4>,
    factory: IDXGIFactoryMedia,
}

// SAFETY: a Direct3D 11 device is free-threaded; its immediate context is
// used under its lock; the factory is thread-safe.
unsafe impl Send for Gpu {}
// SAFETY: as above.
unsafe impl Sync for Gpu {}

impl Gpu {
    /// The Direct3D device of `d`, made on first use.
    pub fn of(d: &Device) -> Result<Arc<Gpu>, i32> {
        let mut g = lock(&d.gpu);
        if let Some(g) = &*g {
            if g.removed() {
                return Err(d.note(result::DEVICE_LOST));
            }
            return Ok(g.clone());
        }
        let n = Gpu::new(d)?;
        *g = Some(n.clone());
        Ok(n)
    }

    fn new(d: &Device) -> Result<Arc<Gpu>, i32> {
        let luid = describe(d.physical).1.device_luid;
        let luid = LUID {
            LowPart: u32::from_ne_bytes([luid[0], luid[1], luid[2], luid[3]]),
            HighPart: i32::from_ne_bytes([luid[4], luid[5], luid[6], luid[7]]),
        };
        // SAFETY: COM calls with valid arguments.
        unsafe {
            (|| {
                let f: IDXGIFactory4 = CreateDXGIFactory1()?;
                let a: IDXGIAdapter1 = f.EnumAdapterByLuid(luid)?;
                let (mut dev, mut ctx) = (None, None);
                D3D11CreateDevice(
                    &a,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                )?;
                let none = || windows::core::Error::from_hresult(windows::core::HRESULT(-1));
                windows::core::Result::Ok(Arc::new(Gpu {
                    device: dev.ok_or_else(none)?.cast()?,
                    context: Mutex::new(ctx.ok_or_else(none)?.cast()?),
                    factory: f.cast()?,
                }))
            })()
        }
        .map_err(failed("Direct3D device"))
    }

    /// Whether Windows took the Direct3D device away (a reset adapter, an
    /// updated driver).
    fn removed(&self) -> bool {
        // SAFETY: a COM call on a live device.
        unsafe { self.device.GetDeviceRemovedReason() }.is_err()
    }

    /// Signals `fence` of another device with `value`.
    fn signal(&self, fence: &ID3D11Fence, value: u64) -> windows::core::Result<()> {
        let mut opened: Option<ID3D11Fence> = None;
        // SAFETY: COM calls with valid arguments; the handle is a new one
        // that this function owns; the context is used under its lock.
        unsafe {
            let h = fence.CreateSharedHandle(None, 0x1000_0000, PCWSTR::null())?;
            let h = OwnedHandle::from_raw_handle(h.0);
            self.device
                .OpenSharedFence(HANDLE(h.as_raw_handle()), &mut opened)?;
            let c = lock(&self.context);
            if let Some(f) = &opened {
                c.Signal(f, value)?;
            }
            c.Flush();
        }
        Ok(())
    }

    /// Lets go of what the context still holds of released objects.
    fn flush(&self) {
        let c = lock(&self.context);
        // SAFETY: COM calls on a live context, under its lock.
        unsafe {
            c.ClearState();
            c.Flush();
        }
    }

    fn fence(&self, shared: bool) -> Result<ID3D11Fence, i32> {
        let mut f: Option<ID3D11Fence> = None;
        let flags = if shared {
            D3D11_FENCE_FLAG_SHARED
        } else {
            D3D11_FENCE_FLAG_NONE
        };
        // SAFETY: a COM call with a valid out pointer.
        unsafe { self.device.CreateFence(0, flags, &mut f) }.map_err(failed("fence"))?;
        f.ok_or(result::OUT_OF_DEVICE_MEMORY)
    }
}

/// Waits on the CPU until `fence` reaches `value`; false on a timeout.
fn reach(fence: &ID3D11Fence, value: u64, timeout: Duration) -> bool {
    // SAFETY: COM and Win32 calls on a live fence and an event of our own.
    unsafe {
        if fence.GetCompletedValue() >= value {
            return true;
        }
        if timeout.is_zero() {
            return false;
        }
        let Ok(e) = CreateEventW(None, false, false, None) else {
            return false;
        };
        let ok = fence.SetEventOnCompletion(value, e).is_ok()
            && WaitForSingleObject(e, millis(timeout)) == WAIT_OBJECT_0;
        let _ = CloseHandle(e);
        ok
    }
}

/// Milliseconds, rounded up, never the "infinite" value.
fn millis(d: Duration) -> u32 {
    d.as_nanos().div_ceil(1_000_000).min(u32::MAX as u128 - 1) as u32
}

// ---------------------------------------------------------------------------

/// The composition swap chain of a window. It belongs to the surface and
/// serves one swapchain after another, so the window keeps its last frame
/// while the app replaces its swapchain.
pub struct Chain {
    gpu: Arc<Gpu>,
    swap: IDXGISwapChain1,
    waitable: OwnedHandle,
    /// Frames that may wait for the display.
    latency: u32,
    /// Waits on `waitable` that succeeded and that no present used yet.
    tokens: Mutex<u32>,
}

// SAFETY: DXGI swap chains may be used from any thread; presents and
// resizes are under the surface's lock.
unsafe impl Send for Chain {}
// SAFETY: as above.
unsafe impl Sync for Chain {}

const CHAIN_FLAGS: windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG =
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;

impl Chain {
    /// The chain for buffers of this size, format and number of swapchain
    /// images: `old` resized if it fits, else a new one.
    pub fn configure(
        old: Option<Arc<Chain>>,
        gpu: &Arc<Gpu>,
        target: &dyn WindowTarget,
        (width, height): (u32, u32),
        format: i32,
        images: u32,
    ) -> Result<Arc<Chain>, i32> {
        let (format, _) = dxgi(format).ok_or(result::INITIALIZATION_FAILED)?;
        // Android's queue holds all buffers but the one being drawn.
        let latency = images.saturating_sub(1).clamp(1, 3);
        if let Some(c) = old {
            if Arc::ptr_eq(&c.gpu, gpu) && c.latency == latency {
                gpu.flush();
                // SAFETY: a COM call; no reference to a buffer is kept
                // between presents.
                let r = unsafe { c.swap.ResizeBuffers(0, width, height, format, CHAIN_FLAGS) };
                if r.is_ok() {
                    return Ok(c);
                }
            }
            c.end();
        }
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: latency + 1,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: if target.translucent() {
                DXGI_ALPHA_MODE_PREMULTIPLIED
            } else {
                DXGI_ALPHA_MODE_IGNORE
            },
            Flags: CHAIN_FLAGS.0 as u32,
            ..Default::default()
        };
        // SAFETY: COM calls with a valid description; the target owns the
        // surface handle and outlives the chain; the waitable object is a
        // new handle that its caller owns.
        unsafe {
            let swap = gpu
                .factory
                .CreateSwapChainForCompositionSurfaceHandle(
                    &gpu.device,
                    Some(target.surface_handle()),
                    &desc,
                    None,
                )
                .map_err(|e| {
                    crate::log(format_args!("composition swap chain: {e}"));
                    result::NATIVE_WINDOW_IN_USE
                })?;
            let s2: IDXGISwapChain2 = swap.cast().map_err(failed("swap chain"))?;
            s2.SetMaximumFrameLatency(latency)
                .map_err(failed("frame latency"))?;
            let w = s2.GetFrameLatencyWaitableObject();
            if w.is_invalid() {
                return Err(result::OUT_OF_DEVICE_MEMORY);
            }
            Ok(Arc::new(Chain {
                gpu: gpu.clone(),
                swap,
                waitable: OwnedHandle::from_raw_handle(w.0),
                latency,
                tokens: Mutex::new(0),
            }))
        }
    }

    /// Drops the chain and lets Direct3D release the surface handle.
    pub fn end(self: Arc<Self>) {
        let gpu = self.gpu.clone();
        drop(self);
        gpu.flush();
    }

    /// Waits until the display takes another frame, for the app's image
    /// number `acquired` (counted from 0) at once; false on a timeout.
    fn pace(&self, acquired: u32, timeout: Duration) -> bool {
        let mut t = lock(&self.tokens);
        if *t > acquired || *t >= self.latency {
            return true;
        }
        let h = HANDLE(self.waitable.as_raw_handle());
        // SAFETY: waits on the chain's own object.
        if unsafe { WaitForSingleObject(h, millis(timeout.min(PATIENCE))) } == WAIT_OBJECT_0 {
            *t += 1;
            return true;
        }
        // Not composed (minimized): go on at this pace.
        timeout >= PATIENCE
    }

    /// Copies `image` into the back buffer when `rendered` reaches `n`,
    /// signals `copied` with `m` and presents.
    fn show(
        &self,
        image: &ID3D11Texture2D,
        (rendered, n): (&ID3D11Fence, u64),
        (copied, m): (&ID3D11Fence, u64),
        vsync: bool,
    ) -> Result<(), i32> {
        if vsync {
            let mut t = lock(&self.tokens);
            if *t > 0 {
                *t -= 1;
            } else {
                let h = HANDLE(self.waitable.as_raw_handle());
                // SAFETY: waits on the chain's own object.
                unsafe { WaitForSingleObject(h, millis(PATIENCE)) };
            }
        }
        let c = lock(&self.gpu.context);
        // SAFETY: COM calls on live objects of one device, the context
        // under its lock. The texture and the buffer have the same size
        // and formats of one family (`configure`).
        let r = unsafe {
            (|| {
                let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
                c.Wait(rendered, n)?;
                c.CopyResource(&back, image);
                c.Signal(copied, m)?;
                drop(back);
                self.swap.Present(u32::from(vsync), DXGI_PRESENT(0)).ok()
            })()
        };
        r.map_err(|e| {
            crate::log(format_args!("present: {e}"));
            if self.gpu.removed() {
                result::DEVICE_LOST
            } else {
                result::SURFACE_LOST
            }
        })
    }
}

// ---------------------------------------------------------------------------

/// A swapchain image.
pub struct Image {
    pub image: u64,
    pub memory: u64,
    texture: ID3D11Texture2D,
    rendered: ID3D11Fence,
    /// `rendered` as a semaphore of the device.
    pub semaphore: u64,
}

struct State {
    /// The value of each image's `rendered` that its last present signals.
    values: Vec<u64>,
    /// Images the app has.
    acquired: Vec<bool>,
    /// Images the app may have next, oldest first, and the value of
    /// `copied` from which on each is free.
    free: std::collections::VecDeque<(u32, u64)>,
    copies: u64,
    /// Since when acquires wait in vain, or when one last asked whether
    /// the device is lost.
    waiting: Option<Instant>,
    /// Release barriers by queue family: the pool and one per image.
    barriers: Vec<(u32, u64, Vec<u64>)>,
}

/// The images of a swapchain and their way to the window.
pub struct Images {
    device: Arc<Device>,
    pub images: Vec<Image>,
    copied: ID3D11Fence,
    state: Mutex<State>,
    fifo: bool,
}

// SAFETY: the COM objects are free-threaded or used under the context's
// lock; the rest is plain or has a lock.
unsafe impl Send for Images {}
// SAFETY: as above.
unsafe impl Sync for Images {}

/// The image create flags of a swapchain's flags.
pub fn image_flags(swapchain: u32) -> u32 {
    if swapchain & SWAPCHAIN_MUTABLE_FORMAT != 0 {
        MUTABLE_FORMAT | EXTENDED_USAGE
    } else {
        0
    }
}

/// The external memory part of a swapchain image's create info.
pub fn external_image() -> VkExternalMemoryImageCreateInfo {
    let mut e: VkExternalMemoryImageCreateInfo = new();
    e.handle_types = D3D11_TEXTURE as _;
    e
}

impl Images {
    /// Makes `count` images for `info`. `formats` are the view formats of
    /// a mutable swapchain.
    pub fn new(
        device: &Arc<Device>,
        gpu: &Gpu,
        info: &VkSwapchainCreateInfoKHR,
        formats: Option<&VkImageFormatListCreateInfo>,
        count: u32,
        fifo: bool,
    ) -> Result<Images, i32> {
        let mut s = Images {
            device: device.clone(),
            images: Vec::new(),
            copied: gpu.fence(false)?,
            state: Mutex::new(State {
                values: vec![0; count as usize],
                acquired: vec![false; count as usize],
                free: (0..count).map(|i| (i, 0)).collect(),
                copies: 0,
                waiting: None,
                barriers: Vec::new(),
            }),
            fifo,
        };
        for _ in 0..count {
            match image(device.handle, gpu, info, formats) {
                Ok(i) => s.images.push(i),
                Err(e) => {
                    s.destroy();
                    return Err(e);
                }
            }
        }
        Ok(s)
    }

    /// `vkAcquireNextImageKHR` without the surface's part: the index of an
    /// image whose semaphore and fence are on their way.
    pub fn acquire(
        &self,
        chain: &Chain,
        timeout: u64,
        semaphore: u64,
        fence: u64,
    ) -> Result<u32, i32> {
        let start = Instant::now();
        let late = if timeout == 0 {
            result::NOT_READY
        } else {
            result::TIMEOUT
        };
        let left = || Duration::from_nanos(timeout).saturating_sub(start.elapsed());
        let mut st = lock(&self.state);
        let Some(&(index, ready)) = st.free.front() else {
            // The app has them all, and only itself can present one.
            return Err(late);
        };
        let held = st.acquired.iter().filter(|a| **a).count() as u32;
        if self.fifo && !chain.pace(held, left()) {
            self.still_there(&mut st, chain, start)?;
            return Err(late);
        }
        while !reach(&self.copied, ready, left().min(PATIENCE)) {
            self.still_there(&mut st, chain, start)?;
            if left().is_zero() {
                return Err(late);
            }
        }
        st.waiting = None;
        let mut info: VkSubmitInfo = new();
        if semaphore != 0 {
            info.signal_semaphore_count = 1;
            info.p_signal_semaphores = &semaphore;
        }
        check(self.device.signal(&info, fence))?;
        st.free.pop_front();
        st.acquired[index as usize] = true;
        Ok(index)
    }

    /// After a wait of an acquire that began at `start` was in vain: an
    /// error if the device is lost. The devices are asked once per
    /// [`PATIENCE`], also when an app polls with short timeouts.
    fn still_there(&self, st: &mut State, chain: &Chain, start: Instant) -> Result<(), i32> {
        if st.waiting.get_or_insert(start).elapsed() < PATIENCE {
            return Ok(());
        }
        st.waiting = Some(Instant::now());
        if chain.gpu.removed() {
            self.device.note(result::DEVICE_LOST);
        }
        if !self.device.is_lost() {
            return Ok(());
        }
        crate::log(format_args!("the device is lost"));
        self.unblock(&st.values);
        Err(result::DEVICE_LOST)
    }

    /// Gives every `rendered` the value its lost device owes, so that
    /// Direct3D's context goes on and lets go of the window's surface.
    fn unblock(&self, values: &[u64]) {
        let owed: Vec<_> = self
            .images
            .iter()
            .zip(values)
            .filter(|(im, v)| !reach(&im.rendered, **v, Duration::ZERO))
            .collect();
        if owed.is_empty() {
            return;
        }
        // A device of its own: the context that waits cannot signal.
        let Ok(gpu) = Gpu::new(&self.device) else {
            return;
        };
        for (im, v) in owed {
            if let Err(e) = gpu.signal(&im.rendered, *v) {
                crate::log(format_args!("ending a wait for a lost device: {e}"));
            }
        }
    }

    /// The command buffer that ends the app's use of image `index` on a
    /// queue of `family`, and the value its submission gives `rendered`;
    /// an error for an image the app does not have.
    pub fn release(&self, index: u32, family: u32) -> Result<(u64, u64), i32> {
        let mut st = lock(&self.state);
        let i = index as usize;
        if !st.acquired.get(i).copied().unwrap_or(false) {
            return Err(result::INITIALIZATION_FAILED);
        }
        let known = st.barriers.iter().position(|b| b.0 == family);
        let at = match known {
            Some(p) => p,
            None => {
                let (pool, v) = self.record(family)?;
                st.barriers.push((family, pool, v));
                st.barriers.len() - 1
            }
        };
        Ok((st.barriers[at].2[i], st.values[i] + 1))
    }

    /// After the submission of [`Images::release`]: shows the image, or
    /// only takes it back (`chain` is `None`: the swapchain is replaced).
    pub fn show(&self, index: u32, chain: Option<&Chain>) -> Result<(), i32> {
        let mut st = lock(&self.state);
        let i = index as usize;
        st.values[i] += 1;
        st.acquired[i] = false;
        let Some(chain) = chain else { return Ok(()) };
        let im = &self.images[i];
        st.copies += 1;
        let m = st.copies;
        let r = chain.show(
            &im.texture,
            (&im.rendered, st.values[i]),
            (&self.copied, m),
            self.fifo,
        );
        if r.is_ok() {
            st.free.push_back((index, m));
        }
        r
    }

    /// Records, for each image, its release from `family` to Direct3D. The
    /// layout stays that of a presented image, so the app may read back
    /// what it drew after it acquires the image again.
    fn record(&self, family: u32) -> Result<(u64, Vec<u64>), i32> {
        let dev = self.device.handle;
        let mut pi: VkCommandPoolCreateInfo = new();
        pi.queue_family_index = family;
        let mut pool = 0u64;
        // SAFETY: the loader's functions with valid structures on a live
        // device; the command buffers are used by this thread only.
        unsafe {
            check(host!(
                vkCreateCommandPool(u64, *const VkCommandPoolCreateInfo, Alloc, *mut u64) -> i32
            )(dev, &pi, Alloc(0), &mut pool))?;
            let r = (|| {
                let mut ai: VkCommandBufferAllocateInfo = new();
                ai.command_pool = pool;
                ai.command_buffer_count = self.images.len() as u32;
                let mut v = vec![0u64; self.images.len()];
                check(host!(
                    vkAllocateCommandBuffers(
                        u64,
                        *const VkCommandBufferAllocateInfo,
                        *mut u64,
                    ) -> i32
                )(dev, &ai, v.as_mut_ptr()))?;
                for (&cb, im) in v.iter().zip(&self.images) {
                    let bi: VkCommandBufferBeginInfo = new();
                    check(host!(
                        vkBeginCommandBuffer(u64, *const VkCommandBufferBeginInfo) -> i32
                    )(cb, &bi))?;
                    let mut b: VkImageMemoryBarrier = new();
                    b.src_access_mask = ACCESS_MEMORY_WRITE;
                    b.old_layout = LAYOUT_PRESENT_SRC;
                    b.new_layout = LAYOUT_PRESENT_SRC;
                    b.src_queue_family_index = family;
                    b.dst_queue_family_index = FAMILY_EXTERNAL;
                    b.image = im.image;
                    b.subresource_range.aspect_mask = 1;
                    b.subresource_range.level_count = 1;
                    b.subresource_range.layer_count = 1;
                    host!(
                        vkCmdPipelineBarrier(
                            u64,
                            u32,
                            u32,
                            u32,
                            u32,
                            usize,
                            u32,
                            usize,
                            u32,
                            *const VkImageMemoryBarrier,
                        )
                    )(
                        cb, STAGE_ALL_COMMANDS, STAGE_BOTTOM, 0, 0, 0, 0, 0, 1, &b
                    );
                    check(host!(vkEndCommandBuffer(u64) -> i32)(cb))?;
                }
                Ok(v)
            })();
            match r {
                Ok(v) => Ok((pool, v)),
                Err(e) => {
                    host!(vkDestroyCommandPool(u64, u64, Alloc))(dev, pool, Alloc(0));
                    Err(e)
                }
            }
        }
    }

    /// Destroys the images once nothing uses them any more.
    pub fn destroy(&mut self) {
        let st = std::mem::replace(
            &mut *lock(&self.state),
            State {
                values: Vec::new(),
                acquired: Vec::new(),
                free: Default::default(),
                copies: 0,
                waiting: None,
                barriers: Vec::new(),
            },
        );
        if self.device.known_lost() {
            self.unblock(&st.values);
        }
        for (im, v) in self.images.iter().zip(&st.values) {
            if !reach(&im.rendered, *v, PATIENCE) && self.device.is_lost() {
                self.unblock(&st.values);
            }
        }
        reach(&self.copied, st.copies, PATIENCE);
        let dev = self.device.handle;
        // SAFETY: objects of this swapchain on a live device, idle: the
        // waits above, and the app's own use ended (API contract).
        unsafe {
            for (_, pool, _) in st.barriers {
                host!(vkDestroyCommandPool(u64, u64, Alloc))(dev, pool, Alloc(0));
            }
            for im in self.images.drain(..) {
                discard(dev, im.image, im.memory, im.semaphore);
            }
        }
    }
}

/// Destroys what exists of an image's Vulkan objects.
unsafe fn discard(dev: u64, image: u64, memory: u64, semaphore: u64) {
    // SAFETY: the caller's objects; the API ignores null handles.
    unsafe {
        host!(vkDestroyImage(u64, u64, Alloc))(dev, image, Alloc(0));
        host!(vkFreeMemory(u64, u64, Alloc))(dev, memory, Alloc(0));
        host!(vkDestroySemaphore(u64, u64, Alloc))(dev, semaphore, Alloc(0));
    }
}

fn image(
    dev: u64,
    gpu: &Gpu,
    info: &VkSwapchainCreateInfoKHR,
    formats: Option<&VkImageFormatListCreateInfo>,
) -> Result<Image, i32> {
    let (_, format) = dxgi(info.image_format).ok_or(result::INITIALIZATION_FAILED)?;
    let mut bind = D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0;
    if info.image_usage & USAGE_STORAGE != 0 && info.image_format != FORMAT_RGBA8_SRGB {
        bind |= D3D11_BIND_UNORDERED_ACCESS.0;
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: info.image_extent.width,
        Height: info.image_extent.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
    };
    let rendered = gpu.fence(true)?;
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: COM calls with valid arguments; the handles are new ones that
    // this function owns (Vulkan's imports of both types take no
    // ownership).
    let (texture, shared, fence) = unsafe {
        (|| {
            gpu.device
                .CreateTexture2D(&desc, None, Some(&mut texture))?;
            let t = texture
                .take()
                .ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))?;
            let r: IDXGIResource1 = t.cast()?;
            // DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE
            let h = r.CreateSharedHandle(None, 0x8000_0001, PCWSTR::null())?;
            let h = OwnedHandle::from_raw_handle(h.0);
            // GENERIC_ALL
            let f = rendered.CreateSharedHandle(None, 0x1000_0000, PCWSTR::null())?;
            windows::core::Result::Ok((t, h, OwnedHandle::from_raw_handle(f.0)))
        })()
    }
    .map_err(failed("shared texture"))?;

    let mut external = external_image();
    let mut list;
    if let Some(f) = formats {
        list = *f;
        list.p_next = std::ptr::null();
        external.p_next = (&raw const list).cast();
    }
    let mut ci: VkImageCreateInfo = new();
    ci.p_next = (&raw const external).cast();
    ci.flags = image_flags(info.flags);
    ci.image_type = 1; // VK_IMAGE_TYPE_2D
    ci.format = info.image_format;
    ci.extent.width = info.image_extent.width;
    ci.extent.height = info.image_extent.height;
    ci.extent.depth = 1;
    ci.mip_levels = 1;
    ci.array_layers = 1;
    ci.samples = 1;
    ci.usage = info.image_usage;
    ci.sharing_mode = info.image_sharing_mode;
    ci.queue_family_index_count = info.queue_family_index_count;
    ci.p_queue_family_indices = info.p_queue_family_indices;
    let (mut image, mut memory, mut semaphore) = (0u64, 0u64, 0u64);
    let mut make = || {
        // SAFETY: the loader's functions with valid structures on a live
        // device.
        unsafe {
            check(host!(
                vkCreateImage(u64, *const VkImageCreateInfo, Alloc, *mut u64) -> i32
            )(dev, &ci, Alloc(0), &mut image))?;
            let mut need: VkMemoryRequirements = std::mem::zeroed();
            host!(vkGetImageMemoryRequirements(u64, u64, *mut VkMemoryRequirements))(
                dev, image, &mut need,
            );
            let mut hp: VkMemoryWin32HandlePropertiesKHR = new();
            check(host!(
                vkGetMemoryWin32HandlePropertiesKHR(
                    u64,
                    i32,
                    usize,
                    *mut VkMemoryWin32HandlePropertiesKHR,
                ) -> i32
            )(
                dev,
                D3D11_TEXTURE as i32,
                shared.as_raw_handle() as usize,
                &mut hp,
            ))?;
            let types = need.memory_type_bits & hp.memory_type_bits;
            if types == 0 {
                return Err(result::OUT_OF_DEVICE_MEMORY);
            }
            let mut dedicated: VkMemoryDedicatedAllocateInfo = new();
            dedicated.image = image;
            let mut import: VkImportMemoryWin32HandleInfoKHR = new();
            import.p_next = (&raw const dedicated).cast();
            import.handle_type = D3D11_TEXTURE as _;
            import.handle = shared.as_raw_handle() as usize;
            let mut ai: VkMemoryAllocateInfo = new();
            ai.p_next = (&raw const import).cast();
            ai.allocation_size = need.size;
            ai.memory_type_index = types.trailing_zeros();
            check(host!(
                vkAllocateMemory(u64, *const VkMemoryAllocateInfo, Alloc, *mut u64) -> i32
            )(dev, &ai, Alloc(0), &mut memory))?;
            check(host!(vkBindImageMemory(u64, u64, u64, u64) -> i32)(
                dev, image, memory, 0,
            ))?;
            let si: VkSemaphoreCreateInfo = new();
            check(host!(
                vkCreateSemaphore(u64, *const VkSemaphoreCreateInfo, Alloc, *mut u64) -> i32
            )(dev, &si, Alloc(0), &mut semaphore))?;
            let mut im: VkImportSemaphoreWin32HandleInfoKHR = new();
            im.semaphore = semaphore;
            im.handle_type = D3D12_FENCE as _;
            im.handle = fence.as_raw_handle() as usize;
            check(host!(
                vkImportSemaphoreWin32HandleKHR(
                    u64,
                    *const VkImportSemaphoreWin32HandleInfoKHR,
                ) -> i32
            )(dev, &im))
        }
    };
    if let Err(e) = make() {
        crate::log(format_args!("swapchain image: error {e}"));
        // SAFETY: the objects made above, never used.
        unsafe { discard(dev, image, memory, semaphore) };
        return Err(e);
    }
    Ok(Image {
        image,
        memory,
        texture,
        rendered,
        semaphore,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_round_up_and_are_never_infinite() {
        assert_eq!(millis(Duration::ZERO), 0);
        assert_eq!(millis(Duration::from_nanos(1)), 1);
        assert_eq!(millis(Duration::from_millis(16)), 16);
        assert_eq!(millis(Duration::from_nanos(u64::MAX)), u32::MAX - 1);
    }
}
