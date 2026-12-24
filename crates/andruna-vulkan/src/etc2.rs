//! ETC2 and EAC textures on a driver without them (ADR 0265).
//!
//! Every Android device with Vulkan has `textureCompressionETC2`
//! (hardware level 0), and apps load such textures without asking. NVIDIA's
//! and AMD's desktop drivers do not have it. There an image of such a
//! format is an uncompressed one of the driver, and a copy of blocks from
//! a buffer is a compute shader that decodes them (`shaders/etc2.comp`):
//!
//! - RGB, RGB with 1 bit alpha and RGBA: 8 bits a channel, exact;
//! - R11 and RG11: 16 bits a channel.
//!
//! What this needs beside: buffers that are copied from are storage
//! buffers too; the compute state a copy disturbs in a command buffer is
//! recorded and set again; a queue family that can only transfer cannot
//! decode, so the app sees it without capabilities. Copies from such an
//! image to a buffer would have to encode: they are left out, with a line
//! in the log.
//!
//! On other drivers each function here only checks [`active`].

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use crate::chain::{self, Chain, Keep};
use crate::instance::{Device, lock};
use crate::present::new;
use crate::thunk::{Alloc, host};
use crate::vk::*;
use crate::{guard, result};

mod spv {
    include!("etc2.spv.rs");
}

/// The extension the decoder's descriptors come with.
pub const PUSH_DESCRIPTOR: &str = "VK_KHR_push_descriptor";

/// Indices in `VkPhysicalDeviceFeatures`.
const TEXTURE_COMPRESSION_ETC2: usize = 20;
const STORAGE_IMAGE_EXTENDED_FORMATS: usize = 29;
const FEATURES: usize = 55;

const FORMAT_NOT_SUPPORTED: i32 = -11;
const USAGE_SAMPLED: u32 = 0x4;
const USAGE_TRANSFER: u32 = 0x3;
const USAGE_STORAGE: u32 = 0x8;
const USAGE_INPUT: u32 = 0x80;
const BUFFER_TRANSFER_SRC: u32 = 0x1;
const BUFFER_STORAGE: u32 = 0x20;
const IMAGE_MUTABLE: u32 = 0x8;
const IMAGE_BLOCK_VIEWS: u32 = 0x80;
const IMAGE_EXTENDED_USAGE: u32 = 0x100;
const IMAGE_SPARSE: u32 = 0x7;
/// Sampled, blit source, linear filter, transfer both ways, min and max
/// filter: what the formats have on a device with them.
const FORMAT_FEATURES: u32 = 0x1 | 0x400 | 0x1000 | 0x4000 | 0x8000 | 0x10000;

const BIND_COMPUTE: i32 = 1;
const STAGE_COMPUTE_SHADER: u32 = 0x800;
const STAGE_TRANSFER: u32 = 0x1000;
const SHADER_COMPUTE: u32 = 0x20;
const ACCESS_SHADER_READ: u32 = 0x20;
const ACCESS_SHADER_WRITE: u32 = 0x40;
const ACCESS_TRANSFER_READ: u32 = 0x800;
const ACCESS_TRANSFER_WRITE: u32 = 0x1000;
const LAYOUT_GENERAL: i32 = 1;

/// Whether some physical device here is decoded for.
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn driver_features(pd: u64) -> [u32; FEATURES] {
    let mut f = [0u32; FEATURES];
    // SAFETY: the loader's function with room for the 55 VkBool32 of the
    // structure.
    unsafe { host!(vkGetPhysicalDeviceFeatures(u64, *mut u32))(pd, f.as_mut_ptr()) };
    f
}

/// Whether the ETC2 formats of `pd` are this module's.
/// `ANDRUNA_VULKAN_ETC2=decode` makes them so on every driver (tests).
pub fn decoded(pd: u64) -> bool {
    static KNOWN: RwLock<Option<HashMap<u64, bool>>> = RwLock::new(None);
    static FORCED: OnceLock<bool> = OnceLock::new();
    let forced = *FORCED
        .get_or_init(|| std::env::var_os("ANDRUNA_VULKAN_ETC2").is_some_and(|v| v == "decode"));
    if forced {
        ACTIVE.store(true, Ordering::Relaxed);
        return true;
    }
    if let Some(k) = KNOWN
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&pd).copied())
    {
        return k;
    }
    let d = driver_features(pd)[TEXTURE_COMPRESSION_ETC2] == 0;
    if d {
        ACTIVE.store(true, Ordering::Relaxed);
    }
    KNOWN
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default()
        .insert(pd, d);
    d
}

/// Whether the driver has what decoding needs, besides the extension.
pub fn can_decode(pd: u64) -> bool {
    driver_features(pd)[STORAGE_IMAGE_EXTENDED_FORMATS] != 0
}

// ---------------------------------------------------------------------------
// Formats.

/// How the blocks of a format are decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Codec {
    /// The driver's format of the image.
    image: i32,
    /// The format the shader writes, of the same class.
    storage: i32,
    /// The shader: an index in [`SHADERS`].
    shader: usize,
    alpha_bits: u32,
    /// 32-bit words of a block.
    words: u32,
}

const SHADERS: [&[u32]; 5] = [spv::RGBA, spv::R, spv::R_SIGNED, spv::RG, spv::RG_SIGNED];

fn codec(format: i32) -> Option<Codec> {
    let c = |image, storage, shader, alpha_bits, words| {
        Some(Codec {
            image,
            storage,
            shader,
            alpha_bits,
            words,
        })
    };
    // From VK_FORMAT_ETC2_R8G8B8_UNORM_BLOCK; UNORM and SRGB alternate.
    match format {
        147 => c(37, 37, 0, 0, 2),
        148 => c(43, 37, 0, 0, 2),
        149 => c(37, 37, 0, 1, 2),
        150 => c(43, 37, 0, 1, 2),
        151 => c(37, 37, 0, 8, 4),
        152 => c(43, 37, 0, 8, 4),
        153 => c(70, 70, 1, 0, 2),
        154 => c(71, 71, 2, 0, 2),
        155 => c(77, 77, 3, 0, 4),
        156 => c(78, 78, 4, 0, 4),
        _ => None,
    }
}

/// The driver's format for the app's, on a device that is decoded for.
fn driver_format(format: i32) -> i32 {
    codec(format).map_or(format, |c| c.image)
}

gfn! {
    unsafe fn features(pd: u64, out: *mut u32) -> () {
        // SAFETY: the loader's function and its result, in the guest's
        // structure (API contract).
        unsafe {
            host!(vkGetPhysicalDeviceFeatures(u64, *mut u32))(pd, out);
            if decoded(pd) {
                *out.add(TEXTURE_COMPRESSION_ETC2) = 1;
            }
        }
    }
}

macro_rules! features2 {
    ($($name:ident $vk:ident;)*) => {$(
        gfn! {
            unsafe fn $name(pd: u64, out: *mut VkPhysicalDeviceFeatures2) -> () {
                // SAFETY: as in `features`.
                unsafe {
                    host!($vk(u64, *mut VkPhysicalDeviceFeatures2))(pd, out);
                    if decoded(pd) {
                        let f = (&raw mut (*out).features).cast::<u32>();
                        *f.add(TEXTURE_COMPRESSION_ETC2) = 1;
                    }
                }
            }
        }
    )*};
}
features2! {
    features2 vkGetPhysicalDeviceFeatures2;
    features2_khr vkGetPhysicalDeviceFeatures2KHR;
}

fn offered_features(p: &mut VkFormatProperties) {
    p.linear_tiling_features = 0;
    p.optimal_tiling_features &= FORMAT_FEATURES;
    p.buffer_features = 0;
}

gfn! {
    unsafe fn format_properties(pd: u64, format: i32, out: *mut VkFormatProperties) -> () {
        // SAFETY: the loader's function and its result, in the guest's
        // structure (API contract).
        unsafe {
            let f = host!(vkGetPhysicalDeviceFormatProperties(u64, i32, *mut VkFormatProperties));
            match codec(format).filter(|_| decoded(pd)) {
                Some(c) => {
                    f(pd, c.image, out);
                    offered_features(&mut *out);
                }
                None => f(pd, format, out),
            }
        }
    }
}

macro_rules! format_properties2 {
    ($($name:ident $vk:ident;)*) => {$(
        gfn! {
            unsafe fn $name(pd: u64, format: i32, out: *mut VkFormatProperties2) -> () {
                // SAFETY: as in `format_properties`; the chain is the
                // guest's to be filled.
                unsafe {
                    let f = host!($vk(u64, i32, *mut VkFormatProperties2));
                    let Some(c) = codec(format).filter(|_| decoded(pd)) else {
                        return f(pd, format, out);
                    };
                    f(pd, c.image, out);
                    offered_features(&mut (*out).format_properties);
                    let mut n = (*out).p_next;
                    while !n.is_null() {
                        if let Some(p) = chain::cast_mut::<VkFormatProperties3>(n) {
                            p.linear_tiling_features = 0;
                            p.optimal_tiling_features &= u64::from(FORMAT_FEATURES);
                            p.buffer_features = 0;
                        }
                        n = (*n.cast::<VkBaseInStructure>()).p_next.cast_mut().cast();
                    }
                }
            }
        }
    )*};
}
format_properties2! {
    format_properties2 vkGetPhysicalDeviceFormatProperties2;
    format_properties2_khr vkGetPhysicalDeviceFormatProperties2KHR;
}

/// Whether an image of a decoded format may be like this: as on a device
/// with the format, only sampled 2D images in optimal tiling.
fn possible(ty: i32, tiling: i32, usage: u32, flags: u32) -> bool {
    ty == 1
        && tiling == 0
        && usage & !(USAGE_SAMPLED | USAGE_TRANSFER | USAGE_INPUT) == 0
        && flags & IMAGE_SPARSE == 0
}

/// The usage and create flags of the driver's image.
fn driver_usage(usage: u32, flags: u32) -> (u32, u32) {
    (
        usage | USAGE_STORAGE,
        flags & !IMAGE_BLOCK_VIEWS | IMAGE_MUTABLE | IMAGE_EXTENDED_USAGE,
    )
}

gfn! {
    unsafe fn image_format_properties(pd: u64, format: i32, ty: i32, tiling: i32, usage: u32, flags: u32, out: *mut VkImageFormatProperties) -> i32 {
        // SAFETY: the loader's function with the guest's structure.
        unsafe {
            let f = host!(vkGetPhysicalDeviceImageFormatProperties(
                u64, i32, i32, i32, u32, u32, *mut VkImageFormatProperties
            ) -> i32);
            let Some(c) = codec(format).filter(|_| decoded(pd)) else {
                return f(pd, format, ty, tiling, usage, flags, out);
            };
            if !possible(ty, tiling, usage, flags) {
                out.write(std::mem::zeroed());
                return FORMAT_NOT_SUPPORTED;
            }
            let (usage, flags) = driver_usage(usage, flags);
            let r = f(pd, c.image, ty, tiling, usage, flags, out);
            (*out).sample_counts &= 1;
            r
        }
    }
}

/// A chain without the list of an image's view formats, which would name
/// formats the driver does not have.
///
/// # Safety
///
/// `p` is null or a valid chain.
unsafe fn without_formats(p: *const c_void) -> Chain {
    // SAFETY: the caller's contract; `copy` hands out its own copies.
    unsafe {
        chain::copy(p, |n| {
            if chain::cast::<VkImageFormatListCreateInfo>(n).is_some() {
                Keep::No
            } else {
                Keep::Yes
            }
        })
    }
}

macro_rules! image_format_properties2 {
    ($($name:ident $vk:ident;)*) => {$(
        gfn! {
            unsafe fn $name(pd: u64, info: *const VkPhysicalDeviceImageFormatInfo2, out: *mut VkImageFormatProperties2) -> i32 {
                // SAFETY: the loader's function with the guest's
                // structures or a copy.
                unsafe {
                    let f = host!($vk(
                        u64, *const VkPhysicalDeviceImageFormatInfo2, *mut VkImageFormatProperties2
                    ) -> i32);
                    let mut i = *info;
                    let Some(c) = codec(i.format).filter(|_| decoded(pd)) else {
                        return f(pd, info, out);
                    };
                    if !possible(i.ty as _, i.tiling as _, i.usage, i.flags) {
                        (*out).image_format_properties = std::mem::zeroed();
                        return FORMAT_NOT_SUPPORTED;
                    }
                    let chain = without_formats(i.p_next);
                    i.p_next = chain.head();
                    i.format = c.image;
                    (i.usage, i.flags) = driver_usage(i.usage, i.flags);
                    let r = f(pd, &i, out);
                    (*out).image_format_properties.sample_counts &= 1;
                    r
                }
            }
        }
    )*};
}
image_format_properties2! {
    image_format_properties2 vkGetPhysicalDeviceImageFormatProperties2;
    image_format_properties2_khr vkGetPhysicalDeviceImageFormatProperties2KHR;
}

gfn! {
    unsafe fn sparse_properties(pd: u64, format: i32, ty: i32, samples: i32, usage: u32, tiling: i32, n: *mut u32, out: usize) -> () {
        // SAFETY: the guest's count, or the loader's function with the
        // guest's arguments.
        unsafe {
            if codec(format).is_some() && decoded(pd) {
                n.write(0);
                return;
            }
            host!(vkGetPhysicalDeviceSparseImageFormatProperties(
                u64, i32, i32, i32, u32, i32, *mut u32, usize
            ))(pd, format, ty, samples, usage, tiling, n, out)
        }
    }
}

macro_rules! sparse_properties2 {
    ($($name:ident $vk:ident;)*) => {$(
        gfn! {
            unsafe fn $name(pd: u64, info: *const VkPhysicalDeviceSparseImageFormatInfo2, n: *mut u32, out: usize) -> () {
                // SAFETY: as in `sparse_properties`.
                unsafe {
                    if codec((*info).format).is_some() && decoded(pd) {
                        n.write(0);
                        return;
                    }
                    host!($vk(u64, *const VkPhysicalDeviceSparseImageFormatInfo2, *mut u32, usize))(
                        pd, info, n, out,
                    )
                }
            }
        }
    )*};
}
sparse_properties2! {
    sparse_properties2 vkGetPhysicalDeviceSparseImageFormatProperties2;
    sparse_properties2_khr vkGetPhysicalDeviceSparseImageFormatProperties2KHR;
}

/// A family without compute gets no work that may copy: the app sees it
/// without transfer and sparse binding.
fn seen_family(f: &mut VkQueueFamilyProperties) {
    if f.queue_flags & 2 == 0 {
        f.queue_flags &= !(4 | 8);
    }
}

gfn! {
    unsafe fn queue_families(pd: u64, n: *mut u32, out: *mut VkQueueFamilyProperties) -> () {
        // SAFETY: the loader's function with the guest's count and array.
        unsafe {
            host!(vkGetPhysicalDeviceQueueFamilyProperties(
                u64, *mut u32, *mut VkQueueFamilyProperties
            ))(pd, n, out);
            if !out.is_null() && decoded(pd) {
                for i in 0..n.read() as usize {
                    seen_family(&mut *out.add(i));
                }
            }
        }
    }
}

macro_rules! queue_families2 {
    ($($name:ident $vk:ident;)*) => {$(
        gfn! {
            unsafe fn $name(pd: u64, n: *mut u32, out: *mut VkQueueFamilyProperties2) -> () {
                // SAFETY: as in `queue_families`.
                unsafe {
                    host!($vk(u64, *mut u32, *mut VkQueueFamilyProperties2))(pd, n, out);
                    if !out.is_null() && decoded(pd) {
                        for i in 0..n.read() as usize {
                            seen_family(&mut (*out.add(i)).queue_family_properties);
                        }
                    }
                }
            }
        }
    )*};
}
queue_families2! {
    queue_families2 vkGetPhysicalDeviceQueueFamilyProperties2;
    queue_families2_khr vkGetPhysicalDeviceQueueFamilyProperties2KHR;
}

// ---------------------------------------------------------------------------
// Devices.

/// The features a device is made with: the app's without
/// `textureCompressionETC2` and with what the shaders need. They are in
/// `chain`'s `VkPhysicalDeviceFeatures2`, or in the returned array for
/// `pEnabledFeatures`.
///
/// # Safety
///
/// `enabled` is null or the app's `VkPhysicalDeviceFeatures`.
pub unsafe fn device_features(
    chain: &mut Chain,
    enabled: *const c_void,
) -> Option<[u32; FEATURES]> {
    let edit = |f: &mut [u32; FEATURES]| {
        f[TEXTURE_COMPRESSION_ETC2] = 0;
        f[STORAGE_IMAGE_EXTENDED_FORMATS] = 1;
    };
    if let Some(f) = chain.find_mut::<VkPhysicalDeviceFeatures2>() {
        // SAFETY: the structure is 55 VkBool32.
        edit(unsafe { &mut *(&raw mut f.features).cast() });
        return None;
    }
    let mut f = [0u32; FEATURES];
    if !enabled.is_null() {
        // SAFETY: as above (the caller's contract).
        f = unsafe { enabled.cast::<[u32; FEATURES]>().read() };
    }
    edit(&mut f);
    Some(f)
}

/// The parameters of `shaders/etc2.comp`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Params {
    origin: [i32; 4],
    size: [i32; 2],
    first: u32,
    row: u32,
    layer: u32,
    alpha_bits: u32,
}

const _: () = assert!(size_of::<Params>() == 40);

/// The decoder's objects on a device.
pub struct Decoder {
    device: u64,
    set_layout: u64,
    layout: u64,
    pipelines: [u64; SHADERS.len()],
}

/// The decoders by device, for the functions that get a device.
static DECODERS: RwLock<Option<HashMap<u64, Arc<Decoder>>>> = RwLock::new(None);

fn decoder(device: u64) -> Option<Arc<Decoder>> {
    if !active() {
        return None;
    }
    let g = DECODERS.read().unwrap_or_else(|e| e.into_inner());
    g.as_ref()?.get(&device).cloned()
}

fn check(r: i32) -> Result<(), i32> {
    if r == result::SUCCESS { Ok(()) } else { Err(r) }
}

impl Decoder {
    fn new(device: u64) -> Result<Decoder, i32> {
        let mut d = Decoder {
            device,
            set_layout: 0,
            layout: 0,
            pipelines: [0; SHADERS.len()],
        };
        match d.fill() {
            Ok(()) => Ok(d),
            Err(e) => {
                d.destroy();
                Err(e)
            }
        }
    }

    fn fill(&mut self) -> Result<(), i32> {
        let binding = |binding, descriptor_type| VkDescriptorSetLayoutBinding {
            binding,
            descriptor_type,
            descriptor_count: 1,
            stage_flags: SHADER_COMPUTE,
            p_immutable_samplers: std::ptr::null(),
        };
        // A storage buffer and a storage image.
        let bindings = [binding(0, 7), binding(1, 3)];
        let mut si: VkDescriptorSetLayoutCreateInfo = new();
        si.flags = 1; // PUSH_DESCRIPTOR
        si.binding_count = 2;
        si.p_bindings = bindings.as_ptr();
        let range = VkPushConstantRange {
            stage_flags: SHADER_COMPUTE,
            offset: 0,
            size: size_of::<Params>() as u32,
        };
        // SAFETY: the loader's functions with valid structures on a live
        // device.
        unsafe {
            check(host!(
                vkCreateDescriptorSetLayout(
                    u64,
                    *const VkDescriptorSetLayoutCreateInfo,
                    Alloc,
                    *mut u64,
                ) -> i32
            )(
                self.device, &si, Alloc(0), &mut self.set_layout
            ))?;
            let mut li: VkPipelineLayoutCreateInfo = new();
            li.set_layout_count = 1;
            li.p_set_layouts = &self.set_layout;
            li.push_constant_range_count = 1;
            li.p_push_constant_ranges = &range;
            check(host!(
                vkCreatePipelineLayout(
                    u64,
                    *const VkPipelineLayoutCreateInfo,
                    Alloc,
                    *mut u64,
                ) -> i32
            )(self.device, &li, Alloc(0), &mut self.layout))?;
            for (code, pipeline) in SHADERS.iter().zip(&mut self.pipelines) {
                let mut mi: VkShaderModuleCreateInfo = new();
                mi.code_size = size_of_val(*code);
                mi.p_code = code.as_ptr();
                let mut module = 0u64;
                check(host!(
                    vkCreateShaderModule(
                        u64,
                        *const VkShaderModuleCreateInfo,
                        Alloc,
                        *mut u64,
                    ) -> i32
                )(self.device, &mi, Alloc(0), &mut module))?;
                let mut pi: VkComputePipelineCreateInfo = new();
                pi.stage = new();
                pi.stage.stage = SHADER_COMPUTE as i32;
                pi.stage.module = module;
                pi.stage.p_name = c"main".as_ptr();
                pi.layout = self.layout;
                pi.base_pipeline_index = -1;
                let r = host!(
                    vkCreateComputePipelines(
                        u64,
                        u64,
                        u32,
                        *const VkComputePipelineCreateInfo,
                        Alloc,
                        *mut u64,
                    ) -> i32
                )(self.device, 0, 1, &pi, Alloc(0), pipeline);
                host!(vkDestroyShaderModule(u64, u64, Alloc))(self.device, module, Alloc(0));
                check(r)?;
            }
        }
        Ok(())
    }

    fn destroy(&self) {
        // SAFETY: this decoder's objects (or null) on a live device whose
        // work has ended (the app destroys the device).
        unsafe {
            for p in self.pipelines {
                host!(vkDestroyPipeline(u64, u64, Alloc))(self.device, p, Alloc(0));
            }
            host!(vkDestroyPipelineLayout(u64, u64, Alloc))(self.device, self.layout, Alloc(0));
            host!(vkDestroyDescriptorSetLayout(u64, u64, Alloc))(
                self.device,
                self.set_layout,
                Alloc(0),
            );
        }
    }
}

/// Prepares a new device whose formats are decoded.
pub fn device_starts(device: u64) -> i32 {
    match Decoder::new(device) {
        Ok(d) => {
            DECODERS
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_default()
                .insert(device, Arc::new(d));
            result::SUCCESS
        }
        Err(e) => {
            crate::log(format_args!("the ETC2 decoder: error {e}"));
            e
        }
    }
}

/// Before `d` is destroyed.
pub fn device_ends(d: &Device) {
    let gone = DECODERS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|m| m.remove(&d.handle));
    let Some(gone) = gone else { return };
    let left: Vec<u64> = lock(&IMAGES).as_ref().map_or(vec![], |m| {
        m.iter()
            .filter(|(_, i)| i.device == d.handle)
            .map(|(k, _)| *k)
            .collect()
    });
    for i in left {
        forget_image(i);
    }
    if let Some(m) = lock(&RECORDINGS).as_mut() {
        m.retain(|_, r| lock(r).decoder.device != d.handle);
    }
    gone.destroy();
}

// ---------------------------------------------------------------------------
// Images and buffers.

struct Image {
    device: u64,
    codec: Codec,
    layers: u32,
    /// The app's usage flags, without the decoder's.
    usage: u32,
    /// Storage views of all layers, by mip level.
    views: Vec<u64>,
}

static IMAGES: Mutex<Option<HashMap<u64, Image>>> = Mutex::new(None);

fn forget_image(image: u64) {
    let Some(i) = lock(&IMAGES).as_mut().and_then(|m| m.remove(&image)) else {
        return;
    };
    for v in i.views {
        // SAFETY: the decoder's view (or null), whose work ended with the
        // image's.
        unsafe { host!(vkDestroyImageView(u64, u64, Alloc))(i.device, v, Alloc(0)) };
    }
}

/// The create info of the driver's image for an app's of a decoded format;
/// the chain is part of it.
///
/// # Safety
///
/// `info` is a valid create info.
unsafe fn driver_image(info: &VkImageCreateInfo) -> Option<(VkImageCreateInfo, Chain, Codec)> {
    let c = codec(info.format)?;
    // SAFETY: the caller's contract.
    let chain = unsafe { without_formats(info.p_next) };
    let mut i = *info;
    i.p_next = chain.head();
    i.format = c.image;
    (i.usage, i.flags) = driver_usage(i.usage, i.flags);
    Some((i, chain, c))
}

/// `vkCreateImage` of the driver, after the swapchain's part
/// (surface.rs).
///
/// # Safety
///
/// `info` and `out` are valid; `a` is a host allocator or null.
pub unsafe fn create_image(dev: u64, info: &VkImageCreateInfo, a: Alloc, out: *mut u64) -> i32 {
    // SAFETY: the caller's contract, and the loader's function with it.
    unsafe {
        let f = host!(vkCreateImage(u64, *const VkImageCreateInfo, Alloc, *mut u64) -> i32);
        if decoder(dev).is_none() {
            return f(dev, info, a, out);
        }
        let Some((i, _chain, codec)) = driver_image(info) else {
            return f(dev, info, a, out);
        };
        let r = f(dev, &i, a, out);
        if r == result::SUCCESS {
            lock(&IMAGES).get_or_insert_default().insert(
                *out,
                Image {
                    device: dev,
                    codec,
                    layers: info.array_layers,
                    usage: info.usage,
                    views: vec![0; info.mip_levels as usize],
                },
            );
        }
        r
    }
}

gfn! {
    unsafe fn destroy_image(dev: u64, image: u64, a: usize) -> () {
        guard((), || {
            if active() {
                forget_image(image);
            }
            let a = Alloc(if a == 0 { 0 } else { crate::callbacks::allocator(a) });
            // SAFETY: the loader's function with the guest's arguments.
            unsafe { host!(vkDestroyImage(u64, u64, Alloc))(dev, image, a) }
        })
    }
}

gfn! {
    unsafe fn create_view(dev: u64, info: *const VkImageViewCreateInfo, a: usize, out: *mut u64) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            let a = Alloc(if a == 0 { 0 } else { crate::callbacks::allocator(a) });
            // SAFETY: the guest's structures (API contract), and the
            // loader's function with them or a copy.
            unsafe {
                let f = host!(vkCreateImageView(u64, *const VkImageViewCreateInfo, Alloc, *mut u64) -> i32);
                let usage = if active() {
                    lock(&IMAGES).as_ref().and_then(|m| m.get(&(*info).image)).map(|i| i.usage)
                } else {
                    None
                };
                let Some(usage) = usage else { return f(dev, info, a, out) };
                let mut i = *info;
                i.format = driver_format(i.format);
                // Not for storage, which an sRGB view cannot be.
                let mut u: VkImageViewUsageCreateInfo = new();
                u.usage = usage;
                u.p_next = i.p_next;
                if chain::find::<VkImageViewUsageCreateInfo>(i.p_next).is_none() {
                    i.p_next = (&raw const u).cast();
                }
                f(dev, &i, a, out)
            }
        })
    }
}

/// The app's buffer as the decoder needs it: readable by a shader if it
/// may be copied from.
///
/// # Safety
///
/// `info` is a valid create info.
unsafe fn driver_buffer(info: &VkBufferCreateInfo) -> Option<(VkBufferCreateInfo, Chain)> {
    let mut changed = info.usage & BUFFER_TRANSFER_SRC != 0;
    // SAFETY: the caller's contract; `copy` hands out its own copies.
    let chain = unsafe {
        chain::copy(info.p_next, |n| {
            if let Some(u) = chain::cast_mut::<VkBufferUsageFlags2CreateInfo>(n)
                && u.usage & u64::from(BUFFER_TRANSFER_SRC) != 0
            {
                u.usage |= u64::from(BUFFER_STORAGE);
                changed = true;
            }
            Keep::Yes
        })
    };
    let mut i = *info;
    i.p_next = chain.head();
    if i.usage & BUFFER_TRANSFER_SRC != 0 {
        i.usage |= BUFFER_STORAGE;
    }
    changed.then_some((i, chain))
}

gfn! {
    unsafe fn create_buffer(dev: u64, info: *const VkBufferCreateInfo, a: usize, out: *mut u64) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            let a = Alloc(if a == 0 { 0 } else { crate::callbacks::allocator(a) });
            // SAFETY: the guest's structures (API contract), and the
            // loader's function with them or a copy.
            unsafe {
                let f = host!(vkCreateBuffer(u64, *const VkBufferCreateInfo, Alloc, *mut u64) -> i32);
                if decoder(dev).is_some()
                    && let Some((i, _chain)) = driver_buffer(&*info)
                {
                    return f(dev, &i, a, out);
                }
                f(dev, info, a, out)
            }
        })
    }
}

macro_rules! requirements {
    ($($name:ident $vk:ident $info:ident $change:ident;)*) => {$(
        gfn! {
            unsafe fn $name(dev: u64, info: *const $info, out: usize) -> () {
                guard((), || {
                    // SAFETY: the guest's structures (API contract), and
                    // the loader's function with them or a copy.
                    unsafe {
                        let f = host!($vk(u64, *const $info, usize));
                        if decoder(dev).is_some()
                            && let Some(c) = $change(&*(*info).p_create_info)
                        {
                            let mut i = *info;
                            i.p_create_info = &c.0;
                            return f(dev, &i, out);
                        }
                        f(dev, info, out)
                    }
                })
            }
        }
    )*};
}
requirements! {
    image_requirements vkGetDeviceImageMemoryRequirements VkDeviceImageMemoryRequirements driver_image;
    image_requirements_khr vkGetDeviceImageMemoryRequirementsKHR VkDeviceImageMemoryRequirements driver_image;
    buffer_requirements vkGetDeviceBufferMemoryRequirements VkDeviceBufferMemoryRequirements driver_buffer;
    buffer_requirements_khr vkGetDeviceBufferMemoryRequirementsKHR VkDeviceBufferMemoryRequirements driver_buffer;
}

// ---------------------------------------------------------------------------
// Command buffers.

struct Sets {
    layout: u64,
    first: u32,
    sets: Vec<u64>,
    offsets: Vec<u32>,
}

struct Constants {
    layout: u64,
    stages: u32,
    offset: u32,
    bytes: Vec<u8>,
}

/// What the app has set in a command buffer that a decoding dispatch
/// changes.
struct Recording {
    decoder: Arc<Decoder>,
    pool: u64,
    pipeline: u64,
    /// In the order they were bound, one for each first set.
    sets: Vec<Sets>,
    /// In the order they were pushed, one for each range.
    constants: Vec<Constants>,
}

static RECORDINGS: Mutex<Option<HashMap<u64, Arc<Mutex<Recording>>>>> = Mutex::new(None);

fn recording(cb: u64) -> Option<Arc<Mutex<Recording>>> {
    if !active() {
        return None;
    }
    lock(&RECORDINGS).as_ref()?.get(&cb).cloned()
}

gfn! {
    unsafe fn allocate_buffers(dev: u64, info: *const VkCommandBufferAllocateInfo, out: *mut u64) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            // SAFETY: the loader's function with the guest's arguments, and
            // the handles it wrote.
            unsafe {
                let r = host!(vkAllocateCommandBuffers(
                    u64, *const VkCommandBufferAllocateInfo, *mut u64
                ) -> i32)(dev, info, out);
                if r == result::SUCCESS
                    && let Some(d) = decoder(dev)
                {
                    let mut g = lock(&RECORDINGS);
                    let m = g.get_or_insert_default();
                    for i in 0..(*info).command_buffer_count as usize {
                        m.insert(*out.add(i), Arc::new(Mutex::new(Recording {
                            decoder: d.clone(),
                            pool: (*info).command_pool,
                            pipeline: 0,
                            sets: vec![],
                            constants: vec![],
                        })));
                    }
                }
                r
            }
        })
    }
}

gfn! {
    unsafe fn free_buffers(dev: u64, pool: u64, n: u32, v: *const u64) -> () {
        guard((), || {
            // SAFETY: the guest's array, and the loader's function with
            // the guest's arguments.
            unsafe {
                if active() && let Some(m) = lock(&RECORDINGS).as_mut() {
                    for i in 0..n as usize {
                        m.remove(&*v.add(i));
                    }
                }
                host!(vkFreeCommandBuffers(u64, u64, u32, *const u64))(dev, pool, n, v)
            }
        })
    }
}

gfn! {
    unsafe fn destroy_pool(dev: u64, pool: u64, a: usize) -> () {
        guard((), || {
            if active() && let Some(m) = lock(&RECORDINGS).as_mut() {
                m.retain(|_, r| {
                    let r = lock(r);
                    r.pool != pool || r.decoder.device != dev
                });
            }
            let a = Alloc(if a == 0 { 0 } else { crate::callbacks::allocator(a) });
            // SAFETY: the loader's function with the guest's arguments.
            unsafe { host!(vkDestroyCommandPool(u64, u64, Alloc))(dev, pool, a) }
        })
    }
}

gfn! {
    unsafe fn begin(cb: u64, info: usize) -> i32 {
        if let Some(r) = recording(cb) {
            let mut r = lock(&r);
            r.pipeline = 0;
            r.sets.clear();
            r.constants.clear();
        }
        // SAFETY: the loader's function with the guest's arguments.
        unsafe { host!(vkBeginCommandBuffer(u64, usize) -> i32)(cb, info) }
    }
}

gfn! {
    unsafe fn bind_pipeline(cb: u64, point: i32, pipeline: u64) -> () {
        if point == BIND_COMPUTE && let Some(r) = recording(cb) {
            lock(&r).pipeline = pipeline;
        }
        // SAFETY: the loader's function with the guest's arguments.
        unsafe { host!(vkCmdBindPipeline(u64, i32, u64))(cb, point, pipeline) }
    }
}

/// `n` items at `p`, which may be null for none.
unsafe fn items<T: Copy>(p: *const T, n: u32) -> Vec<T> {
    if n == 0 {
        return vec![];
    }
    // SAFETY: the caller's contract.
    unsafe { std::slice::from_raw_parts(p, n as usize) }.to_vec()
}

impl Recording {
    fn bound(&mut self, s: Sets) {
        self.sets.retain(|o| o.first != s.first);
        self.sets.push(s);
    }

    fn pushed(&mut self, c: Constants) {
        // A pipeline layout has a few ranges; an app that pushes single
        // values in ever new pieces keeps the last ones.
        self.constants.retain(|o| {
            (o.layout, o.stages, o.offset, o.bytes.len())
                != (c.layout, c.stages, c.offset, c.bytes.len())
        });
        if self.constants.len() == 64 {
            self.constants.remove(0);
        }
        self.constants.push(c);
    }

    /// Sets again what the decoder's dispatch changed.
    ///
    /// # Safety
    ///
    /// `cb` is this recording's command buffer.
    unsafe fn restore(&self, cb: u64) {
        // SAFETY: what the app itself recorded in this command buffer.
        unsafe {
            if self.pipeline != 0 {
                host!(vkCmdBindPipeline(u64, i32, u64))(cb, BIND_COMPUTE, self.pipeline);
            }
            for s in &self.sets {
                host!(
                    vkCmdBindDescriptorSets(u64, i32, u64, u32, u32, *const u64, u32, *const u32)
                )(
                    cb,
                    BIND_COMPUTE,
                    s.layout,
                    s.first,
                    s.sets.len() as u32,
                    s.sets.as_ptr(),
                    s.offsets.len() as u32,
                    s.offsets.as_ptr(),
                );
            }
            for c in &self.constants {
                host!(vkCmdPushConstants(u64, u64, u32, u32, u32, *const u8))(
                    cb,
                    c.layout,
                    c.stages,
                    c.offset,
                    c.bytes.len() as u32,
                    c.bytes.as_ptr(),
                );
            }
        }
    }
}

gfn! {
    unsafe fn bind_sets(cb: u64, point: i32, layout: u64, first: u32, n: u32, sets: *const u64, offsets_n: u32, offsets: *const u32) -> () {
        // SAFETY: the guest's arrays, and the loader's function with the
        // guest's arguments.
        unsafe {
            if point == BIND_COMPUTE && let Some(r) = recording(cb) {
                lock(&r).bound(Sets { layout, first, sets: items(sets, n), offsets: items(offsets, offsets_n) });
            }
            host!(vkCmdBindDescriptorSets(u64, i32, u64, u32, u32, *const u64, u32, *const u32))(
                cb, point, layout, first, n, sets, offsets_n, offsets,
            )
        }
    }
}

gfn! {
    unsafe fn push_constants(cb: u64, layout: u64, stages: u32, offset: u32, size: u32, p: *const u8) -> () {
        // SAFETY: as in `bind_sets`.
        unsafe {
            if let Some(r) = recording(cb) {
                lock(&r).pushed(Constants { layout, stages, offset, bytes: items(p, size) });
            }
            host!(vkCmdPushConstants(u64, u64, u32, u32, u32, *const u8))(cb, layout, stages, offset, size, p)
        }
    }
}

macro_rules! second_versions {
    ($($sets:ident $constants:ident = $vk_sets:ident $vk_constants:ident;)*) => {$(
        gfn! {
            unsafe fn $sets(cb: u64, info: *const VkBindDescriptorSetsInfo) -> () {
                // SAFETY: as in `bind_sets`.
                unsafe {
                    let i = &*info;
                    if i.stage_flags & SHADER_COMPUTE != 0 && let Some(r) = recording(cb) {
                        lock(&r).bound(Sets {
                            layout: i.layout,
                            first: i.first_set,
                            sets: items(i.p_descriptor_sets, i.descriptor_set_count),
                            offsets: items(i.p_dynamic_offsets, i.dynamic_offset_count),
                        });
                    }
                    host!($vk_sets(u64, *const VkBindDescriptorSetsInfo))(cb, info)
                }
            }
        }
        gfn! {
            unsafe fn $constants(cb: u64, info: *const VkPushConstantsInfo) -> () {
                // SAFETY: as in `bind_sets`.
                unsafe {
                    let i = &*info;
                    if let Some(r) = recording(cb) {
                        lock(&r).pushed(Constants {
                            layout: i.layout,
                            stages: i.stage_flags,
                            offset: i.offset,
                            bytes: items(i.p_values.cast(), i.size),
                        });
                    }
                    host!($vk_constants(u64, *const VkPushConstantsInfo))(cb, info)
                }
            }
        }
    )*};
}
second_versions! {
    bind_sets2 push_constants2 = vkCmdBindDescriptorSets2 vkCmdPushConstants2;
    bind_sets2_khr push_constants2_khr = vkCmdBindDescriptorSets2KHR vkCmdPushConstants2KHR;
}

/// Where a copy's blocks are: the parameters of the shader, the part of
/// the buffer it reads (start and length in bytes) and the work groups.
fn plan(r: &VkBufferImageCopy, words: u32, alpha_bits: u32) -> (Params, (u64, u64), [u32; 3]) {
    let blocks = |texels: u32| texels.div_ceil(4);
    let (w, h) = (r.image_extent.width, r.image_extent.height);
    let layers = r.image_subresource.layer_count;
    let row = blocks(if r.buffer_row_length == 0 {
        w
    } else {
        r.buffer_row_length
    }) * words;
    let rows = blocks(if r.buffer_image_height == 0 {
        h
    } else {
        r.buffer_image_height
    });
    let layer = row * rows;
    // No driver asks for more than 256 bytes of alignment (the API's
    // limit of minStorageBufferOffsetAlignment).
    let start = r.buffer_offset & !255;
    let first = ((r.buffer_offset - start) / 4) as u32;
    let used = u64::from(first)
        + u64::from(layer) * u64::from(layers.saturating_sub(1))
        + u64::from(row) * u64::from(blocks(h).saturating_sub(1))
        + u64::from(blocks(w) * words);
    let params = Params {
        origin: [
            r.image_offset.x,
            r.image_offset.y,
            r.image_subresource.base_array_layer as i32,
            0,
        ],
        size: [w as i32, h as i32],
        first,
        row,
        layer,
        alpha_bits,
    };
    (
        params,
        (start, used * 4),
        [w.div_ceil(8), h.div_ceil(8), layers],
    )
}

/// The storage view of mip level `mip`, made on first use.
fn storage_view(image: u64, mip: u32) -> Result<u64, i32> {
    let mut g = lock(&IMAGES);
    let i = g
        .as_mut()
        .and_then(|m| m.get_mut(&image))
        .ok_or(result::OUT_OF_HOST_MEMORY)?;
    let v = i
        .views
        .get_mut(mip as usize)
        .ok_or(result::OUT_OF_HOST_MEMORY)?;
    if *v == 0 {
        let mut u: VkImageViewUsageCreateInfo = new();
        u.usage = USAGE_STORAGE;
        let mut vi: VkImageViewCreateInfo = new();
        vi.p_next = (&raw const u).cast();
        vi.image = image;
        vi.view_type = 5; // VK_IMAGE_VIEW_TYPE_2D_ARRAY
        vi.format = i.codec.storage;
        vi.subresource_range = VkImageSubresourceRange {
            aspect_mask: 1,
            base_mip_level: mip,
            level_count: 1,
            base_array_layer: 0,
            layer_count: i.layers,
        };
        // SAFETY: the loader's function with a valid structure.
        check(unsafe {
            host!(vkCreateImageView(u64, *const VkImageViewCreateInfo, Alloc, *mut u64) -> i32)(
                i.device,
                &vi,
                Alloc(0),
                v,
            )
        })?;
    }
    Ok(*v)
}

/// Records the decoding of `regions`; false when the copy is the
/// driver's.
///
/// # Safety
///
/// The guest's arguments of a copy.
unsafe fn decode(
    cb: u64,
    buffer: u64,
    image: u64,
    layout: i32,
    regions: &[VkBufferImageCopy],
) -> bool {
    let Some(r) = recording(cb) else { return false };
    let r = lock(&r);
    let Some(codec) = lock(&IMAGES)
        .as_ref()
        .and_then(|m| m.get(&image))
        .map(|i| i.codec)
    else {
        return false;
    };
    let mut parts: Vec<(u32, u32)> = regions
        .iter()
        .flat_map(|r| {
            let s = r.image_subresource;
            (0..s.layer_count).map(move |l| (s.mip_level, s.base_array_layer + l))
        })
        .collect();
    parts.sort_unstable();
    parts.dedup();
    let barriers = |from, to, wrote, reads| -> Vec<VkImageMemoryBarrier> {
        parts
            .iter()
            .map(|&(mip, layer)| {
                let mut b: VkImageMemoryBarrier = new();
                b.src_access_mask = wrote;
                b.dst_access_mask = reads;
                b.old_layout = from;
                b.new_layout = to;
                b.src_queue_family_index = !0;
                b.dst_queue_family_index = !0;
                b.image = image;
                b.subresource_range = VkImageSubresourceRange {
                    aspect_mask: 1,
                    base_mip_level: mip,
                    level_count: 1,
                    base_array_layer: layer,
                    layer_count: 1,
                };
                b
            })
            .collect()
    };
    // The app has synchronized for a transfer; the shader is one in between.
    let mut memory: VkMemoryBarrier = new();
    memory.src_access_mask = ACCESS_TRANSFER_WRITE;
    memory.dst_access_mask = ACCESS_SHADER_READ;
    let before = barriers(
        layout,
        LAYOUT_GENERAL,
        ACCESS_TRANSFER_WRITE,
        ACCESS_SHADER_WRITE,
    );
    let after = barriers(
        LAYOUT_GENERAL,
        layout,
        ACCESS_SHADER_WRITE,
        ACCESS_TRANSFER_READ | ACCESS_TRANSFER_WRITE,
    );
    // SAFETY: the loader's functions with valid structures and this
    // module's objects, in a command buffer the app is recording outside a
    // render pass (a copy is only allowed there).
    unsafe {
        let barrier = host!(
            vkCmdPipelineBarrier(
                u64,
                u32,
                u32,
                u32,
                u32,
                *const VkMemoryBarrier,
                u32,
                usize,
                u32,
                *const VkImageMemoryBarrier,
            )
        );
        barrier(
            cb,
            STAGE_TRANSFER,
            STAGE_COMPUTE_SHADER,
            0,
            1,
            &memory,
            0,
            0,
            before.len() as u32,
            before.as_ptr(),
        );
        host!(vkCmdBindPipeline(u64, i32, u64))(
            cb,
            BIND_COMPUTE,
            r.decoder.pipelines[codec.shader],
        );
        for region in regions {
            let view = match storage_view(image, region.image_subresource.mip_level) {
                Ok(v) => v,
                Err(e) => {
                    crate::log(format_args!("a view for decoding ETC2: error {e}"));
                    continue;
                }
            };
            let (params, (offset, range), groups) = plan(region, codec.words, codec.alpha_bits);
            let b = VkDescriptorBufferInfo {
                buffer,
                offset,
                range,
            };
            let i = VkDescriptorImageInfo {
                sampler: 0,
                image_view: view,
                image_layout: LAYOUT_GENERAL,
            };
            let mut w: [VkWriteDescriptorSet; 2] = [new(), new()];
            w[0].descriptor_count = 1;
            w[0].descriptor_type = 7;
            w[0].p_buffer_info = &b;
            w[1].dst_binding = 1;
            w[1].descriptor_count = 1;
            w[1].descriptor_type = 3;
            w[1].p_image_info = &i;
            host!(vkCmdPushDescriptorSetKHR(u64, i32, u64, u32, u32, *const VkWriteDescriptorSet))(
                cb,
                BIND_COMPUTE,
                r.decoder.layout,
                0,
                2,
                w.as_ptr(),
            );
            host!(vkCmdPushConstants(u64, u64, u32, u32, u32, *const Params))(
                cb,
                r.decoder.layout,
                SHADER_COMPUTE,
                0,
                size_of::<Params>() as u32,
                &params,
            );
            host!(vkCmdDispatch(u64, u32, u32, u32))(cb, groups[0], groups[1], groups[2]);
        }
        barrier(
            cb,
            STAGE_COMPUTE_SHADER,
            STAGE_TRANSFER,
            0,
            0,
            std::ptr::null(),
            0,
            0,
            after.len() as u32,
            after.as_ptr(),
        );
        r.restore(cb);
    }
    if crate::tracing() {
        crate::log(format_args!(
            "decoded {} copies of ETC2 blocks",
            regions.len()
        ));
    }
    true
}

gfn! {
    unsafe fn copy_to_image(cb: u64, buffer: u64, image: u64, layout: i32, n: u32, regions: *const VkBufferImageCopy) -> () {
        guard((), || {
            // SAFETY: the guest's array, and the loader's function with the
            // guest's arguments.
            unsafe {
                if active() && decode(cb, buffer, image, layout, &items(regions, n)) {
                    return;
                }
                host!(vkCmdCopyBufferToImage(u64, u64, u64, i32, u32, *const VkBufferImageCopy))(
                    cb, buffer, image, layout, n, regions,
                )
            }
        })
    }
}

fn first_version(r: &VkBufferImageCopy2) -> VkBufferImageCopy {
    VkBufferImageCopy {
        buffer_offset: r.buffer_offset,
        buffer_row_length: r.buffer_row_length,
        buffer_image_height: r.buffer_image_height,
        image_subresource: r.image_subresource,
        image_offset: r.image_offset,
        image_extent: r.image_extent,
    }
}

/// Whether a copy of `image` to a buffer has to be left out.
fn unreadable(image: u64) -> bool {
    let u = active()
        && lock(&IMAGES)
            .as_ref()
            .is_some_and(|m| m.contains_key(&image));
    if u {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            crate::log(format_args!(
                "a copy from an ETC2 image to a buffer was left out: this driver has no ETC2"
            ));
        });
    }
    u
}

gfn! {
    unsafe fn copy_to_buffer(cb: u64, image: u64, layout: i32, buffer: u64, n: u32, regions: usize) -> () {
        if !unreadable(image) {
            // SAFETY: the loader's function with the guest's arguments.
            unsafe {
                host!(vkCmdCopyImageToBuffer(u64, u64, i32, u64, u32, usize))(
                    cb, image, layout, buffer, n, regions,
                )
            }
        }
    }
}

macro_rules! copies2 {
    ($($to_image:ident $to_buffer:ident = $vk_to_image:ident $vk_to_buffer:ident;)*) => {$(
        gfn! {
            unsafe fn $to_image(cb: u64, info: *const VkCopyBufferToImageInfo2) -> () {
                guard((), || {
                    // SAFETY: as in `copy_to_image`.
                    unsafe {
                        if active() {
                            let i = &*info;
                            let regions: Vec<_> =
                                items(i.p_regions, i.region_count).iter().map(first_version).collect();
                            if decode(cb, i.src_buffer, i.dst_image, i.dst_image_layout, &regions) {
                                return;
                            }
                        }
                        host!($vk_to_image(u64, *const VkCopyBufferToImageInfo2))(cb, info)
                    }
                })
            }
        }
        gfn! {
            unsafe fn $to_buffer(cb: u64, info: *const VkCopyImageToBufferInfo2) -> () {
                // SAFETY: the guest's structure, and the loader's function
                // with it.
                unsafe {
                    if !unreadable((*info).src_image) {
                        host!($vk_to_buffer(u64, *const VkCopyImageToBufferInfo2))(cb, info)
                    }
                }
            }
        }
    )*};
}
copies2! {
    copy_to_image2 copy_to_buffer2 = vkCmdCopyBufferToImage2 vkCmdCopyImageToBuffer2;
    copy_to_image2_khr copy_to_buffer2_khr = vkCmdCopyBufferToImage2KHR vkCmdCopyImageToBuffer2KHR;
}

/// The functions implemented here, by name.
pub fn intercepts() -> Vec<(&'static str, usize)> {
    vec![
        ("vkGetPhysicalDeviceFeatures", features as usize),
        ("vkGetPhysicalDeviceFeatures2", features2 as usize),
        ("vkGetPhysicalDeviceFeatures2KHR", features2_khr as usize),
        (
            "vkGetPhysicalDeviceFormatProperties",
            format_properties as usize,
        ),
        (
            "vkGetPhysicalDeviceFormatProperties2",
            format_properties2 as usize,
        ),
        (
            "vkGetPhysicalDeviceFormatProperties2KHR",
            format_properties2_khr as usize,
        ),
        (
            "vkGetPhysicalDeviceImageFormatProperties",
            image_format_properties as usize,
        ),
        (
            "vkGetPhysicalDeviceImageFormatProperties2",
            image_format_properties2 as usize,
        ),
        (
            "vkGetPhysicalDeviceImageFormatProperties2KHR",
            image_format_properties2_khr as usize,
        ),
        (
            "vkGetPhysicalDeviceSparseImageFormatProperties",
            sparse_properties as usize,
        ),
        (
            "vkGetPhysicalDeviceSparseImageFormatProperties2",
            sparse_properties2 as usize,
        ),
        (
            "vkGetPhysicalDeviceSparseImageFormatProperties2KHR",
            sparse_properties2_khr as usize,
        ),
        (
            "vkGetPhysicalDeviceQueueFamilyProperties",
            queue_families as usize,
        ),
        (
            "vkGetPhysicalDeviceQueueFamilyProperties2",
            queue_families2 as usize,
        ),
        (
            "vkGetPhysicalDeviceQueueFamilyProperties2KHR",
            queue_families2_khr as usize,
        ),
        ("vkDestroyImage", destroy_image as usize),
        ("vkCreateImageView", create_view as usize),
        ("vkCreateBuffer", create_buffer as usize),
        (
            "vkGetDeviceImageMemoryRequirements",
            image_requirements as usize,
        ),
        (
            "vkGetDeviceImageMemoryRequirementsKHR",
            image_requirements_khr as usize,
        ),
        (
            "vkGetDeviceBufferMemoryRequirements",
            buffer_requirements as usize,
        ),
        (
            "vkGetDeviceBufferMemoryRequirementsKHR",
            buffer_requirements_khr as usize,
        ),
        ("vkAllocateCommandBuffers", allocate_buffers as usize),
        ("vkFreeCommandBuffers", free_buffers as usize),
        ("vkDestroyCommandPool", destroy_pool as usize),
        ("vkBeginCommandBuffer", begin as usize),
        ("vkCmdBindPipeline", bind_pipeline as usize),
        ("vkCmdBindDescriptorSets", bind_sets as usize),
        ("vkCmdBindDescriptorSets2", bind_sets2 as usize),
        ("vkCmdBindDescriptorSets2KHR", bind_sets2_khr as usize),
        ("vkCmdPushConstants", push_constants as usize),
        ("vkCmdPushConstants2", push_constants2 as usize),
        ("vkCmdPushConstants2KHR", push_constants2_khr as usize),
        ("vkCmdCopyBufferToImage", copy_to_image as usize),
        ("vkCmdCopyBufferToImage2", copy_to_image2 as usize),
        ("vkCmdCopyBufferToImage2KHR", copy_to_image2_khr as usize),
        ("vkCmdCopyImageToBuffer", copy_to_buffer as usize),
        ("vkCmdCopyImageToBuffer2", copy_to_buffer2 as usize),
        ("vkCmdCopyImageToBuffer2KHR", copy_to_buffer2_khr as usize),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(
        offset: u64,
        row: u32,
        height: u32,
        (w, h): (u32, u32),
        layers: u32,
    ) -> VkBufferImageCopy {
        VkBufferImageCopy {
            buffer_offset: offset,
            buffer_row_length: row,
            buffer_image_height: height,
            image_subresource: VkImageSubresourceLayers {
                aspect_mask: 1,
                mip_level: 0,
                base_array_layer: 2,
                layer_count: layers,
            },
            image_offset: VkOffset3D { x: 4, y: 8, z: 0 },
            image_extent: VkExtent3D {
                width: w,
                height: h,
                depth: 1,
            },
        }
    }

    #[test]
    fn a_tight_copy_reads_its_blocks() {
        // 10x5 texels are 3x2 blocks of 8 bytes.
        let (p, part, groups) = plan(&region(0, 0, 0, (10, 5), 1), 2, 1);
        assert_eq!(
            p,
            Params {
                origin: [4, 8, 2, 0],
                size: [10, 5],
                first: 0,
                row: 6,
                layer: 12,
                alpha_bits: 1
            }
        );
        assert_eq!((part, groups), ((0, 48), [2, 1, 1]));
    }

    #[test]
    fn rows_layers_and_offsets_count() {
        // Rows of 16 texels and layers of 8: 4x2 blocks of 16 bytes.
        let (p, part, groups) = plan(&region(0x1030, 16, 8, (4, 4), 3), 4, 8);
        assert_eq!((p.first, p.row, p.layer), (12, 16, 32));
        assert_eq!(part, (0x1000, 48 + 2 * 128 + 16));
        assert_eq!(groups, [1, 1, 3]);
    }

    #[test]
    fn codecs_cover_the_ten_formats() {
        assert_eq!((140..170).filter(|&f| codec(f).is_some()).count(), 10);
        assert_eq!(codec(147).unwrap().words, 2);
        assert_eq!(codec(152).unwrap().image, 43);
        assert_eq!(driver_format(37), 37);
    }

    #[test]
    fn a_family_that_only_transfers_is_hidden() {
        for (flags, seen) in [(0xF, 0xF), (0x2, 0x2), (0xC, 0), (0x2C, 0x20), (0xE, 0xE)] {
            // SAFETY: plain numbers.
            let mut f: VkQueueFamilyProperties = unsafe { std::mem::zeroed() };
            f.queue_flags = flags;
            seen_family(&mut f);
            assert_eq!(f.queue_flags, seen);
        }
    }
}
