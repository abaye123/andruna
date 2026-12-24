//! `VK_KHR_surface`, `VK_KHR_android_surface` and `VK_KHR_swapchain`, with
//! the answers of Android's libvulkan (its swapchain.cpp):
//!
//! - the current extent is the window's; a swapchain of another extent is
//!   stretched to the window, and a resize alone gives neither
//!   `VK_SUBOPTIMAL_KHR` nor `VK_ERROR_OUT_OF_DATE_KHR`;
//! - the window turns with its content, so the transform is always the
//!   identity;
//! - present modes are MAILBOX and FIFO, composite alpha is INHERIT;
//! - a window takes one producer: a second surface, or a second swapchain
//!   without `oldSwapchain`, is `VK_ERROR_NATIVE_WINDOW_IN_USE_KHR`;
//! - a replaced swapchain answers `VK_ERROR_OUT_OF_DATE_KHR`, a closed
//!   window `VK_ERROR_SURFACE_LOST_KHR`.
//!
//! The driver never sees this crate's surface and swapchain handles.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use andruna_gles::native_window;
use andruna_gles::window::WindowTarget;

use crate::chain::{self, Keep};
use crate::instance::{self, Device, lock, with_queue};
use crate::present::{self, Chain, Gpu, Images, new};
use crate::thunk::{Alloc, host};
use crate::vk::*;
use crate::{guard, result, write_list};

const MODE_MAILBOX: i32 = 1;
const MODE_FIFO: i32 = 2;
const IDENTITY: u32 = 1;
const ALPHA_INHERIT: u32 = 8;
/// Android's numbers: one undequeued buffer and two more, and the size of
/// a buffer queue.
const MIN_IMAGES: u32 = 3;
const MAX_IMAGES: u32 = 64;

/// A `VkSurfaceKHR`.
struct Surface {
    /// The guest's `ANativeWindow*`, one reference held.
    window: usize,
    target: Arc<dyn WindowTarget>,
    state: Mutex<OnWindow>,
}

#[derive(Default)]
struct OnWindow {
    /// The swapchain that may present (0: none).
    swapchain: u64,
    chain: Option<Arc<Chain>>,
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(c) = lock(&self.state).chain.take() {
            c.end();
        }
        if let Some(w) = native_window::lookup(self.window) {
            w.disconnect_vulkan();
        }
        native_window::release(self.window);
    }
}

/// A `VkSwapchainKHR`.
struct Swapchain {
    id: u64,
    device: Arc<Device>,
    surface: Arc<Surface>,
    extent: (u32, u32),
    images: Images,
}

impl Drop for Swapchain {
    fn drop(&mut self) {
        let mut st = lock(&self.surface.state);
        if st.swapchain == self.id {
            // The window keeps the last frame until the surface goes.
            st.swapchain = 0;
        }
        drop(st);
        self.images.destroy();
    }
}

type Table<T> = Mutex<Option<HashMap<u64, Arc<T>>>>;
static SURFACES: Table<Surface> = Mutex::new(None);
static SWAPCHAINS: Table<Swapchain> = Mutex::new(None);
/// The app's private data on swapchains, which the driver does not know.
static PRIVATE: Mutex<Option<HashMap<(u64, u64), u64>>> = Mutex::new(None);

fn add<T>(t: &Table<T>, id: u64, v: Arc<T>) {
    lock(t).get_or_insert_default().insert(id, v);
}

fn get<T>(t: &Table<T>, id: u64) -> Option<Arc<T>> {
    lock(t).as_ref()?.get(&id).cloned()
}

fn new_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0xA0D0_0001);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Ends the swapchains an app left on its device.
pub fn device_ends(d: &Arc<Device>) {
    let left: Vec<Arc<Swapchain>> = lock(&SWAPCHAINS).as_mut().map_or(vec![], |m| {
        let ids: Vec<u64> = m
            .iter()
            .filter(|(_, s)| Arc::ptr_eq(&s.device, d))
            .map(|(k, _)| *k)
            .collect();
        ids.iter().filter_map(|k| m.remove(k)).collect()
    });
    drop(left);
    let gpu = lock(&d.gpu).take();
    drop(gpu);
}

// ---------------------------------------------------------------------------
// Surfaces.

gfn! {
    unsafe fn create_surface(_inst: u64, info: *const VkAndroidSurfaceCreateInfoKHR, _a: usize, out: *mut u64) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            // SAFETY: the guest's structure (API contract).
            let window = unsafe { (*info).window } as usize;
            let Some(w) = native_window::lookup(window) else {
                return result::SURFACE_LOST;
            };
            if !w.connect_vulkan() {
                return result::NATIVE_WINDOW_IN_USE;
            }
            native_window::acquire(window);
            let id = new_id();
            add(&SURFACES, id, Arc::new(Surface {
                window,
                target: w.target.clone(),
                state: Mutex::default(),
            }));
            // SAFETY: the guest's pointer (API contract).
            unsafe { out.write(id) };
            result::SUCCESS
        })
    }
}

gfn! {
    unsafe fn destroy_surface(_inst: u64, s: u64, _a: usize) -> () {
        guard((), || {
            let gone = lock(&SURFACES).as_mut().and_then(|m| m.remove(&s));
            drop(gone);
        })
    }
}

gfn! {
    unsafe fn surface_support(pd: u64, family: u32, _s: u64, out: *mut u32) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            // Graphics, compute and transfer queues can release an image.
            let can = instance::families(pd)
                .get(family as usize)
                .is_some_and(|f| f.queue_flags & 7 != 0);
            // SAFETY: the guest's pointer (API contract).
            unsafe { out.write(u32::from(can)) };
            result::SUCCESS
        })
    }
}

fn capabilities(pd: u64, s: &Surface) -> VkSurfaceCapabilitiesKHR {
    let (width, height) = s.target.size();
    VkSurfaceCapabilitiesKHR {
        min_image_count: MIN_IMAGES,
        max_image_count: MAX_IMAGES,
        current_extent: VkExtent2D { width, height },
        min_image_extent: VkExtent2D {
            width: 1,
            height: 1,
        },
        max_image_extent: VkExtent2D {
            width: width.max(4096),
            height: height.max(4096),
        },
        max_image_array_layers: 1,
        supported_transforms: IDENTITY as _,
        current_transform: IDENTITY as _,
        supported_composite_alpha: ALPHA_INHERIT as _,
        supported_usage_flags: present::usage(pd) as _,
    }
}

gfn! {
    unsafe fn surface_capabilities(pd: u64, s: u64, out: *mut VkSurfaceCapabilitiesKHR) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || match get(&SURFACES, s) {
            Some(s) => {
                // SAFETY: the guest's pointer (API contract).
                unsafe { out.write(capabilities(pd, &s)) };
                result::SUCCESS
            }
            None => result::SURFACE_LOST,
        })
    }
}

gfn! {
    unsafe fn surface_capabilities2(pd: u64, info: *const VkPhysicalDeviceSurfaceInfo2KHR, out: *mut VkSurfaceCapabilities2KHR) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            // SAFETY: the guest's structures (API contract).
            let Some(s) = get(&SURFACES, unsafe { (*info).surface }) else {
                return result::SURFACE_LOST;
            };
            // SAFETY: as above; the chain is the guest's to be filled.
            unsafe {
                (*out).surface_capabilities = capabilities(pd, &s);
                let mut n = (*out).p_next.cast::<c_void>();
                while !n.is_null() {
                    if let Some(p) = chain::cast_mut::<VkSurfaceProtectedCapabilitiesKHR>(n) {
                        p.supports_protected = 0;
                    }
                    n = (*n.cast::<VkBaseInStructure>()).p_next.cast_mut().cast();
                }
            }
            result::SUCCESS
        })
    }
}

/// The formats of a surface, all in the sRGB color space; Android's first
/// one first.
fn formats(pd: u64) -> Vec<VkSurfaceFormatKHR> {
    [
        present::FORMAT_RGBA8,
        present::FORMAT_RGBA8_SRGB,
        present::FORMAT_RGB10A2,
    ]
    .into_iter()
    .filter(|&f| present::importable(pd, f, present::USAGE_ALL & !8, 0))
    .map(|format| VkSurfaceFormatKHR {
        format,
        color_space: 0,
    })
    .collect()
}

gfn! {
    unsafe fn surface_formats(pd: u64, s: u64, n: *mut u32, out: *mut VkSurfaceFormatKHR) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            if get(&SURFACES, s).is_none() {
                return result::SURFACE_LOST;
            }
            // SAFETY: the guest's count and array (API contract).
            unsafe { write_list(&formats(pd), n, out) }
        })
    }
}

gfn! {
    unsafe fn surface_formats2(pd: u64, info: *const VkPhysicalDeviceSurfaceInfo2KHR, n: *mut u32, out: *mut VkSurfaceFormat2KHR) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            // SAFETY: the guest's structures (API contract).
            unsafe {
                if get(&SURFACES, (*info).surface).is_none() {
                    return result::SURFACE_LOST;
                }
                let v = formats(pd);
                if out.is_null() {
                    n.write(v.len() as u32);
                    return result::SUCCESS;
                }
                let k = v.len().min(n.read() as usize);
                for (i, f) in v.iter().take(k).enumerate() {
                    (*out.add(i)).surface_format = *f;
                }
                n.write(k as u32);
                if k < v.len() { result::INCOMPLETE } else { result::SUCCESS }
            }
        })
    }
}

gfn! {
    unsafe fn surface_modes(_pd: u64, s: u64, n: *mut u32, out: *mut i32) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            if get(&SURFACES, s).is_none() {
                return result::SURFACE_LOST;
            }
            // SAFETY: the guest's count and array (API contract).
            unsafe { write_list(&[MODE_MAILBOX, MODE_FIFO], n, out) }
        })
    }
}

gfn! {
    unsafe fn group_capabilities(_dev: u64, out: *mut VkDeviceGroupPresentCapabilitiesKHR) -> i32 {
        // SAFETY: the guest's structure (API contract).
        unsafe {
            (*out).present_mask = [0; 32];
            (*out).present_mask[0] = 1;
            (*out).modes = 1; // VK_DEVICE_GROUP_PRESENT_MODE_LOCAL_BIT_KHR
        }
        result::SUCCESS
    }
}

gfn! {
    unsafe fn group_modes(_dev: u64, _s: u64, out: *mut u32) -> i32 {
        // SAFETY: the guest's pointer (API contract).
        unsafe { out.write(1) };
        result::SUCCESS
    }
}

gfn! {
    unsafe fn present_rectangles(_pd: u64, s: u64, n: *mut u32, out: *mut VkRect2D) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            let Some(s) = get(&SURFACES, s) else { return result::SURFACE_LOST };
            let (width, height) = s.target.size();
            let r = VkRect2D {
                offset: VkOffset2D { x: 0, y: 0 },
                extent: VkExtent2D { width, height },
            };
            // SAFETY: the guest's count and array (API contract).
            unsafe { write_list(&[r], n, out) }
        })
    }
}

// ---------------------------------------------------------------------------
// Swapchains.

unsafe fn make_swapchain(dev: u64, info: &VkSwapchainCreateInfoKHR) -> Result<u64, i32> {
    let device = instance::device(dev).ok_or(result::DEVICE_LOST)?;
    let surface = get(&SURFACES, info.surface).ok_or(result::SURFACE_LOST)?;
    let extent = (info.image_extent.width, info.image_extent.height);
    let flags = present::image_flags(info.flags);
    // SAFETY: the guest's chain (API contract).
    let list = unsafe { chain::find::<VkImageFormatListCreateInfo>(info.p_next) };
    let list = list.filter(|l| flags != 0 && l.view_format_count > 0);
    let fifo = match info.present_mode {
        MODE_FIFO => true,
        MODE_MAILBOX => false,
        _ => return Err(result::INITIALIZATION_FAILED),
    };
    if extent.0 == 0
        || extent.1 == 0
        || info.image_array_layers != 1
        || info.image_color_space != 0
        || (flags != 0 && list.is_none())
        || !present::importable(device.physical, info.image_format, info.image_usage, flags)
    {
        return Err(result::INITIALIZATION_FAILED);
    }
    let mut st = lock(&surface.state);
    if st.swapchain != info.old_swapchain {
        return Err(result::NATIVE_WINDOW_IN_USE);
    }
    // The old one is retired whether or not this succeeds.
    st.swapchain = 0;
    if !surface.target.is_open() {
        return Err(result::SURFACE_LOST);
    }
    let count = info.min_image_count.clamp(MIN_IMAGES, MAX_IMAGES);
    let gpu = Gpu::of(&device)?;
    let images = Images::new(&device, &gpu, info, list, count, fifo)?;
    let id = new_id();
    let sc = Arc::new(Swapchain {
        id,
        device,
        surface: surface.clone(),
        extent,
        images,
    });
    let old = st.chain.take();
    match Chain::configure(
        old,
        &gpu,
        surface.target.as_ref(),
        extent,
        info.image_format,
        count,
    ) {
        Ok(c) => st.chain = Some(c),
        Err(e) => {
            // The swapchain's end takes the surface's lock.
            drop(st);
            return Err(e);
        }
    }
    st.swapchain = id;
    drop(st);
    if crate::tracing() {
        crate::log(format_args!(
            "swapchain {id:#x}: {}x{} format {} mode {} images {count}",
            extent.0, extent.1, info.image_format, info.present_mode
        ));
    }
    add(&SWAPCHAINS, id, sc);
    Ok(id)
}

gfn! {
    unsafe fn create_swapchain(dev: u64, info: *const VkSwapchainCreateInfoKHR, _a: usize, out: *mut u64) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            // SAFETY: the guest's structures and pointer (API contract).
            unsafe {
                match make_swapchain(dev, &*info) {
                    Ok(id) => {
                        out.write(id);
                        result::SUCCESS
                    }
                    Err(e) => {
                        out.write(0);
                        e
                    }
                }
            }
        })
    }
}

gfn! {
    unsafe fn destroy_swapchain(_dev: u64, s: u64, _a: usize) -> () {
        guard((), || {
            let gone = lock(&SWAPCHAINS).as_mut().and_then(|m| m.remove(&s));
            if gone.is_some()
                && let Some(p) = lock(&PRIVATE).as_mut()
            {
                p.retain(|k, _| k.0 != s);
            }
            drop(gone);
        })
    }
}

gfn! {
    unsafe fn swapchain_images(_dev: u64, s: u64, n: *mut u32, out: *mut u64) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            let Some(s) = get(&SWAPCHAINS, s) else { return result::OUT_OF_DATE };
            let v: Vec<u64> = s.images.images.iter().map(|i| i.image).collect();
            // SAFETY: the guest's count and array (API contract).
            unsafe { write_list(&v, n, out) }
        })
    }
}

fn acquire(s: u64, timeout: u64, semaphore: u64, fence: u64) -> Result<u32, i32> {
    let s = get(&SWAPCHAINS, s).ok_or(result::OUT_OF_DATE)?;
    let chain = {
        let st = lock(&s.surface.state);
        if st.swapchain != s.id {
            return Err(result::OUT_OF_DATE);
        }
        st.chain.clone().ok_or(result::OUT_OF_DATE)?
    };
    if !s.surface.target.is_open() {
        return Err(result::SURFACE_LOST);
    }
    s.images.acquire(&chain, timeout, semaphore, fence)
}

gfn! {
    unsafe fn acquire_image(_dev: u64, s: u64, timeout: u64, semaphore: u64, fence: u64, out: *mut u32) -> i32 {
        guard(result::DEVICE_LOST, || match acquire(s, timeout, semaphore, fence) {
            Ok(i) => {
                // SAFETY: the guest's pointer (API contract).
                unsafe { out.write(i) };
                result::SUCCESS
            }
            Err(e) => e,
        })
    }
}

gfn! {
    unsafe fn acquire_image2(_dev: u64, info: *const VkAcquireNextImageInfoKHR, out: *mut u32) -> i32 {
        guard(result::DEVICE_LOST, || {
            // SAFETY: the guest's structure and pointer (API contract).
            unsafe {
                let i = &*info;
                match acquire(i.swapchain, i.timeout, i.semaphore, i.fence) {
                    Ok(n) => {
                        out.write(n);
                        result::SUCCESS
                    }
                    Err(e) => e,
                }
            }
        })
    }
}

/// The result of a present to several swapchains (Android's order).
fn worst(a: i32, b: i32) -> i32 {
    [
        result::DEVICE_LOST,
        result::SURFACE_LOST,
        result::OUT_OF_DATE,
        result::OUT_OF_DEVICE_MEMORY,
        result::OUT_OF_HOST_MEMORY,
        result::SUBOPTIMAL,
    ]
    .into_iter()
    .find(|r| a == *r || b == *r)
    .unwrap_or(if a != result::SUCCESS { a } else { b })
}

fn show(s: &Swapchain, index: u32) -> i32 {
    let st = lock(&s.surface.state);
    if st.swapchain != s.id {
        let _ = s.images.show(index, None);
        return result::OUT_OF_DATE;
    }
    if !s.surface.target.is_open() {
        let _ = s.images.show(index, None);
        return result::SURFACE_LOST;
    }
    match s.images.show(index, st.chain.as_deref()) {
        Ok(()) => {
            drop(st);
            let (w, h) = s.extent;
            s.surface.target.presented_top_down(w, h, true);
            result::SUCCESS
        }
        Err(e) => e,
    }
}

unsafe fn present(q: u64, info: &VkPresentInfoKHR) -> i32 {
    let Some(queue) = instance::queue(q) else {
        return result::DEVICE_LOST;
    };
    let n = info.swapchain_count as usize;
    // SAFETY: the guest's arrays of `n` items (API contract).
    let items: Vec<(Option<Arc<Swapchain>>, u32)> = (0..n)
        .map(|i| unsafe {
            (
                get(&SWAPCHAINS, *info.p_swapchains.add(i)),
                *info.p_image_indices.add(i),
            )
        })
        .collect();
    let (mut buffers, mut semaphores, mut values) = (vec![], vec![], vec![]);
    let mut results = vec![result::SUCCESS; n];
    for ((s, index), r) in items.iter().zip(&mut results) {
        let released = match s {
            Some(s) => s.images.release(*index, queue.family).map(|x| (s, x)),
            None => Err(result::OUT_OF_DATE),
        };
        match released {
            Ok((s, (cb, value))) => {
                buffers.push(cb);
                semaphores.push(s.images.images[*index as usize].semaphore);
                values.push(value);
            }
            Err(e) => *r = e,
        }
    }
    let waits = info.wait_semaphore_count as usize;
    let (stages, zeros) = (vec![present::STAGE_ALL_COMMANDS; waits], vec![0u64; waits]);
    let mut fences: VkD3D12FenceSubmitInfoKHR = new();
    fences.wait_semaphore_values_count = waits as u32;
    fences.p_wait_semaphore_values = zeros.as_ptr();
    fences.signal_semaphore_values_count = values.len() as u32;
    fences.p_signal_semaphore_values = values.as_ptr();
    let mut submit: VkSubmitInfo = new();
    submit.p_next = (&raw const fences).cast();
    submit.wait_semaphore_count = waits as u32;
    submit.p_wait_semaphores = info.p_wait_semaphores;
    submit.p_wait_dst_stage_mask = stages.as_ptr();
    submit.command_buffer_count = buffers.len() as u32;
    submit.p_command_buffers = buffers.as_ptr();
    submit.signal_semaphore_count = semaphores.len() as u32;
    submit.p_signal_semaphores = semaphores.as_ptr();
    let lose = present::loses_device();
    if lose {
        // As when the device is lost after it took the submission.
        submit.signal_semaphore_count = 0;
        submit.p_next = std::ptr::null();
    }
    // SAFETY: the loader's function with valid arrays, on the guest's
    // queue, which the guest does not use meanwhile (API contract).
    let submitted = with_queue(q, || unsafe {
        host!(vkQueueSubmit(u64, u32, *const VkSubmitInfo, u64) -> i32)(q, 1, &submit, 0)
    });
    if lose {
        queue.device.lose();
    }
    // An image is shown, which makes Direct3D wait for its `rendered`,
    // only when the submission that signals it was accepted.
    let r = queue.device.note(submitted);
    for ((s, index), one) in items.iter().zip(&mut results) {
        if *one == result::SUCCESS {
            *one = match (r, s) {
                (result::SUCCESS, Some(s)) => show(s, *index),
                _ => r,
            };
        }
    }
    if !info.p_results.is_null() {
        // SAFETY: the guest's array of `n` items (API contract).
        unsafe { std::ptr::copy_nonoverlapping(results.as_ptr(), info.p_results, n) };
    }
    results.into_iter().fold(r, worst)
}

gfn! {
    unsafe fn queue_present(q: u64, info: *const VkPresentInfoKHR) -> i32 {
        // SAFETY: the guest's structure (API contract).
        guard(result::DEVICE_LOST, || unsafe { present(q, &*info) })
    }
}

// ---------------------------------------------------------------------------
// Images of the app's own on swapchain memory, and other uses of handles
// the driver does not know.

gfn! {
    unsafe fn create_image(dev: u64, info: *const VkImageCreateInfo, a: usize, out: *mut u64) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            let a = Alloc(if a == 0 { 0 } else { crate::callbacks::allocator(a) });
            // SAFETY: the guest's structures (API contract), and the
            // loader's function with them or a copy.
            unsafe {
                let f = host!(vkCreateImage(u64, *const VkImageCreateInfo, Alloc, *mut u64) -> i32);
                let on = chain::find::<VkImageSwapchainCreateInfoKHR>((*info).p_next);
                let Some(on) = on else { return crate::etc2::create_image(dev, &*info, a, out) };
                let copy = chain::copy((*info).p_next, |n| {
                    if chain::cast::<VkImageSwapchainCreateInfoKHR>(n).is_some() {
                        Keep::No
                    } else {
                        Keep::Yes
                    }
                });
                let mut external = present::external_image();
                external.p_next = copy.head();
                let mut i = *info;
                i.p_next = if on.swapchain == 0 {
                    copy.head()
                } else {
                    (&raw const external).cast()
                };
                f(dev, &i, a, out)
            }
        })
    }
}

/// `vkBindImageMemory2` with bindings to a swapchain's image made bindings
/// to its memory.
unsafe fn bind_images(dev: u64, n: u32, infos: *const VkBindImageMemoryInfo) -> i32 {
    let mut chains = Vec::new();
    // SAFETY: the guest's array and chains (API contract), and the
    // loader's function with a copy.
    unsafe {
        let mut v = std::slice::from_raw_parts(infos, n as usize).to_vec();
        for i in &mut v {
            let Some(on) = chain::find::<VkBindImageMemorySwapchainInfoKHR>(i.p_next) else {
                continue;
            };
            let Some(s) = get(&SWAPCHAINS, on.swapchain) else {
                return result::OUT_OF_DEVICE_MEMORY;
            };
            let Some(im) = s.images.images.get(on.image_index as usize) else {
                return result::OUT_OF_DEVICE_MEMORY;
            };
            i.memory = im.memory;
            i.memory_offset = 0;
            let c = chain::copy(i.p_next, |n| {
                if chain::cast::<VkBindImageMemorySwapchainInfoKHR>(n).is_some() {
                    Keep::No
                } else {
                    Keep::Yes
                }
            });
            i.p_next = c.head();
            chains.push(c);
        }
        host!(vkBindImageMemory2(u64, u32, *const VkBindImageMemoryInfo) -> i32)(dev, n, v.as_ptr())
    }
}

gfn! {
    unsafe fn bind_image_memory2(dev: u64, n: u32, infos: *const VkBindImageMemoryInfo) -> i32 {
        // SAFETY: the guest's arguments (API contract).
        guard(result::OUT_OF_HOST_MEMORY, || unsafe { bind_images(dev, n, infos) })
    }
}

/// `VK_OBJECT_TYPE_SURFACE_KHR` and `VK_OBJECT_TYPE_SWAPCHAIN_KHR`.
const OBJECT_TYPES: [i32; 2] = [1000000000, 1000001000];
/// The same of `VkDebugReportObjectTypeEXT`.
const REPORT_TYPES: [i32; 2] = [26, 27];

macro_rules! names {
    ($($name:ident = $vk:ident($t:ty, $types:ident);)*) => {
        $(gfn! {
            unsafe fn $name(dev: u64, info: *const $t) -> i32 {
                // SAFETY: the guest's structure (API contract), and the
                // loader's function with it.
                unsafe {
                    if $types.contains(&(*info).object_type) {
                        return result::SUCCESS;
                    }
                    host!($vk(u64, *const $t) -> i32)(dev, info)
                }
            }
        })*
        fn name_intercepts() -> Vec<(&'static str, usize)> {
            vec![$((stringify!($vk), $name as usize)),*]
        }
    };
}

names! {
    object_name = vkSetDebugUtilsObjectNameEXT(VkDebugUtilsObjectNameInfoEXT, OBJECT_TYPES);
    object_tag = vkSetDebugUtilsObjectTagEXT(VkDebugUtilsObjectTagInfoEXT, OBJECT_TYPES);
    marker_name = vkDebugMarkerSetObjectNameEXT(VkDebugMarkerObjectNameInfoEXT, REPORT_TYPES);
    marker_tag = vkDebugMarkerSetObjectTagEXT(VkDebugMarkerObjectTagInfoEXT, REPORT_TYPES);
}

macro_rules! private_data {
    ($($set:ident $get:ident = $vk_set:ident $vk_get:ident;)*) => {
        $(gfn! {
            unsafe fn $set(dev: u64, ty: i32, object: u64, slot: u64, data: u64) -> i32 {
                if OBJECT_TYPES.contains(&ty) {
                    lock(&PRIVATE).get_or_insert_default().insert((object, slot), data);
                    return result::SUCCESS;
                }
                // SAFETY: the loader's function with the guest's arguments.
                unsafe { host!($vk_set(u64, i32, u64, u64, u64) -> i32)(dev, ty, object, slot, data) }
            }
        }
        gfn! {
            unsafe fn $get(dev: u64, ty: i32, object: u64, slot: u64, out: *mut u64) -> () {
                // SAFETY: the guest's pointer, and the loader's function
                // with the guest's arguments.
                unsafe {
                    if OBJECT_TYPES.contains(&ty) {
                        let v = lock(&PRIVATE).as_ref().and_then(|m| m.get(&(object, slot)).copied());
                        out.write(v.unwrap_or(0));
                        return;
                    }
                    host!($vk_get(u64, i32, u64, u64, *mut u64))(dev, ty, object, slot, out)
                }
            }
        })*
        fn private_intercepts() -> Vec<(&'static str, usize)> {
            vec![$((stringify!($vk_set), $set as usize), (stringify!($vk_get), $get as usize)),*]
        }
    };
}

private_data! {
    set_private get_private = vkSetPrivateData vkGetPrivateData;
    set_private_ext get_private_ext = vkSetPrivateDataEXT vkGetPrivateDataEXT;
}

/// The functions implemented here, by name.
pub fn intercepts() -> Vec<(&'static str, usize)> {
    let mut v = name_intercepts();
    v.extend(private_intercepts());
    v.extend([
        ("vkCreateAndroidSurfaceKHR", create_surface as usize),
        ("vkDestroySurfaceKHR", destroy_surface as usize),
        (
            "vkGetPhysicalDeviceSurfaceSupportKHR",
            surface_support as usize,
        ),
        (
            "vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
            surface_capabilities as usize,
        ),
        (
            "vkGetPhysicalDeviceSurfaceCapabilities2KHR",
            surface_capabilities2 as usize,
        ),
        (
            "vkGetPhysicalDeviceSurfaceFormatsKHR",
            surface_formats as usize,
        ),
        (
            "vkGetPhysicalDeviceSurfaceFormats2KHR",
            surface_formats2 as usize,
        ),
        (
            "vkGetPhysicalDeviceSurfacePresentModesKHR",
            surface_modes as usize,
        ),
        (
            "vkGetDeviceGroupPresentCapabilitiesKHR",
            group_capabilities as usize,
        ),
        (
            "vkGetDeviceGroupSurfacePresentModesKHR",
            group_modes as usize,
        ),
        (
            "vkGetPhysicalDevicePresentRectanglesKHR",
            present_rectangles as usize,
        ),
        ("vkCreateSwapchainKHR", create_swapchain as usize),
        ("vkDestroySwapchainKHR", destroy_swapchain as usize),
        ("vkGetSwapchainImagesKHR", swapchain_images as usize),
        ("vkAcquireNextImageKHR", acquire_image as usize),
        ("vkAcquireNextImage2KHR", acquire_image2 as usize),
        ("vkQueuePresentKHR", queue_present as usize),
        ("vkCreateImage", create_image as usize),
        ("vkBindImageMemory2", bind_image_memory2 as usize),
        ("vkBindImageMemory2KHR", bind_image_memory2 as usize),
    ]);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worst_result_wins() {
        assert_eq!(worst(0, 0), 0);
        assert_eq!(worst(0, result::OUT_OF_DATE), result::OUT_OF_DATE);
        assert_eq!(
            worst(result::SURFACE_LOST, result::OUT_OF_DATE),
            result::SURFACE_LOST
        );
        assert_eq!(worst(result::SUBOPTIMAL, 0), result::SUBOPTIMAL);
        assert_eq!(worst(0, -3), -3);
    }
}
