//! Instances, physical devices and devices: which extensions and devices
//! an app sees, and what is added for this crate's swapchains.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::Instant;

use crate::callbacks::{self, Hooks};
use crate::etc2;
use crate::extensions::{COMMAND_EXTENSIONS, OFFERED};
use crate::present::Gpu;
use crate::thunk::{self, Alloc, Level, host};
use crate::vk::*;
use crate::{guard, result, write_list};

pub const ANDROID_SURFACE: &str = "VK_KHR_android_surface";
pub const SURFACE: &str = "VK_KHR_surface";
pub const SWAPCHAIN: &str = "VK_KHR_swapchain";
/// The regions of a present that changed: a hint, which this crate's
/// swapchains take and do not need. Android asks for the extension.
const INCREMENTAL_PRESENT: &str = "VK_KHR_incremental_present";
/// What this crate's swapchains need of the driver beyond core 1.1.
const NEEDED: [&str; 3] = [
    SWAPCHAIN,
    "VK_KHR_external_memory_win32",
    "VK_KHR_external_semaphore_win32",
];

const fn version(major: u32, minor: u32) -> u32 {
    (major << 22) | (minor << 12)
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Instance {
    extensions: HashSet<String>,
    /// Callbacks of the create info's chain.
    _hooks: Hooks,
}

static INSTANCES: Mutex<Option<HashMap<u64, Instance>>> = Mutex::new(None);

/// A queue the app may submit to.
#[derive(Clone)]
pub struct Queue {
    pub device: Arc<Device>,
    pub family: u32,
}

/// A device an app made.
pub struct Device {
    pub handle: u64,
    pub physical: u64,
    extensions: HashSet<String>,
    /// The queue that signals the semaphores and fences of image
    /// acquisition: one of ours, so that nothing the app has submitted
    /// delays it.
    signal: Mutex<u64>,
    /// `signal` is also the app's (the PC's driver has no queue to
    /// spare): the app's use of its queues takes the lock too.
    shared: bool,
    /// The Direct3D side, made with the first swapchain.
    pub gpu: Mutex<Option<Arc<Gpu>>>,
    /// The device was found lost; it never comes back.
    lost: AtomicBool,
    /// Since when a test has it lost ([`Device::lose`]).
    forced: OnceLock<Instant>,
    _hooks: Hooks,
}

impl Device {
    pub fn has(&self, extension: &str) -> bool {
        self.extensions.contains(extension)
    }

    /// Submits work without wait operations on the signalling queue.
    pub fn signal(&self, info: &VkSubmitInfo, fence: u64) -> i32 {
        if self.known_lost() {
            return result::DEVICE_LOST;
        }
        if let Some(t) = self.forced.get()
            && t.elapsed() >= crate::present::FOUND_AFTER
        {
            return self.note(result::DEVICE_LOST);
        }
        let q = lock(&self.signal);
        // SAFETY: the loader's function on a live queue nobody else uses
        // while the lock is held.
        let r = unsafe {
            host!(vkQueueSubmit(u64, u32, *const VkSubmitInfo, u64) -> i32)(*q, 1, info, fence)
        };
        self.note(r)
    }

    /// Remembers `r` if it says that the device is lost.
    pub fn note(&self, r: i32) -> i32 {
        if r == result::DEVICE_LOST {
            self.lost.store(true, Ordering::Release);
        }
        r
    }

    /// The device counts as lost ([`crate::present::loses_device`]).
    pub fn lose(&self) {
        let _ = self.forced.set(Instant::now());
    }

    pub fn known_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// Asks the driver, with an empty submission, whether the device is
    /// lost.
    pub fn is_lost(&self) -> bool {
        self.signal(&crate::present::new(), 0) == result::DEVICE_LOST
    }

    /// Held while the app's own queues are used, if one of them is ours too.
    fn exclude(&self) -> Option<MutexGuard<'_, u64>> {
        self.shared.then(|| lock(&self.signal))
    }
}

static DEVICES: RwLock<Option<HashMap<u64, Arc<Device>>>> = RwLock::new(None);
static QUEUES: RwLock<Option<HashMap<u64, Queue>>> = RwLock::new(None);
/// A live device shares its signalling queue with the app.
static ANY_SHARED: AtomicBool = AtomicBool::new(false);

fn read<T: Clone>(m: &RwLock<Option<HashMap<u64, T>>>, k: u64) -> Option<T> {
    m.read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(&k)
        .cloned()
}

fn write<T, R>(
    m: &RwLock<Option<HashMap<u64, T>>>,
    f: impl FnOnce(&mut HashMap<u64, T>) -> R,
) -> R {
    f(m.write()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default())
}

pub fn device(handle: u64) -> Option<Arc<Device>> {
    read(&DEVICES, handle)
}

pub fn queue(handle: u64) -> Option<Queue> {
    read(&QUEUES, handle)
}

// ---------------------------------------------------------------------------
// Extensions.

fn name_of(p: &VkExtensionProperties) -> &str {
    // SAFETY: the driver's NUL-terminated name in its array.
    unsafe { CStr::from_ptr(p.extension_name.as_ptr()) }
        .to_str()
        .unwrap_or("")
}

fn offered(name: &str, device: bool) -> bool {
    OFFERED
        .binary_search_by_key(&name, |e| e.0)
        .is_ok_and(|i| OFFERED[i].1 == device)
}

fn properties(name: &str, revision: u32) -> VkExtensionProperties {
    let mut p = VkExtensionProperties {
        extension_name: [0; 256],
        spec_version: revision,
    };
    for (d, s) in p.extension_name.iter_mut().zip(name.bytes()) {
        *d = s as c_char;
    }
    p
}

/// A list the driver returns in two calls.
fn list<T: Copy>(empty: T, call: impl Fn(*mut u32, *mut T) -> i32) -> Result<Vec<T>, i32> {
    loop {
        let mut n = 0u32;
        let r = call(&mut n, std::ptr::null_mut());
        if r < 0 {
            return Err(r);
        }
        let mut v = vec![empty; n as usize];
        let r = call(&mut n, v.as_mut_ptr());
        if r < 0 {
            return Err(r);
        }
        if r == result::SUCCESS {
            v.truncate(n as usize);
            return Ok(v);
        }
    }
}

/// The instance extensions an app sees.
fn instance_extensions() -> Result<Vec<VkExtensionProperties>, i32> {
    crate::loader::load().ok_or(result::INCOMPATIBLE_DRIVER)?;
    let mut v = list(properties("", 0), |n, p| {
        // SAFETY: the loader's function with a count and an array of it.
        unsafe {
            host!(
                vkEnumerateInstanceExtensionProperties(
                    usize,
                    *mut u32,
                    *mut VkExtensionProperties,
                ) -> i32
            )(0, n, p)
        }
    })?;
    v.retain(|p| offered(name_of(p), false));
    if v.iter().any(|p| name_of(p) == SURFACE) {
        v.push(properties(ANDROID_SURFACE, 6));
    }
    Ok(v)
}

fn driver_extensions(pd: u64) -> Result<Vec<VkExtensionProperties>, i32> {
    list(properties("", 0), |n, p| {
        // SAFETY: as in `instance_extensions`, on a live physical device.
        unsafe {
            host!(
                vkEnumerateDeviceExtensionProperties(
                    u64,
                    usize,
                    *mut u32,
                    *mut VkExtensionProperties,
                ) -> i32
            )(pd, 0, n, p)
        }
    })
}

/// The names in a create info's array.
///
/// # Safety
///
/// `p` points to `n` NUL-terminated strings.
unsafe fn names(n: u32, p: *const usize) -> Vec<String> {
    (0..n as usize)
        .map(|i| {
            // SAFETY: the caller's contract.
            unsafe { CStr::from_ptr(*p.add(i) as *const c_char) }
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

/// Strings for a create info's array.
struct Names {
    _strings: Vec<CString>,
    pointers: Vec<*const c_char>,
}

impl Names {
    fn new(v: &[String]) -> Names {
        let strings: Vec<CString> = v
            .iter()
            .filter_map(|s| CString::new(s.as_str()).ok())
            .collect();
        Names {
            pointers: strings.iter().map(|s| s.as_ptr()).collect(),
            _strings: strings,
        }
    }
}

// ---------------------------------------------------------------------------
// Instances.

/// Creates an instance with extensions `wanted` (checked by the caller).
unsafe fn make_instance(
    info: &VkInstanceCreateInfo,
    wanted: &[String],
    alloc: Alloc,
    out: *mut u64,
) -> i32 {
    // The swapchain needs core 1.1; an app made for 1.0 gets the same
    // driver either way, and sees the driver's own version.
    let mut app = if info.p_application_info.is_null() {
        VkApplicationInfo {
            s_type: VkApplicationInfo::TYPE,
            p_next: std::ptr::null(),
            p_application_name: std::ptr::null(),
            application_version: 0,
            p_engine_name: std::ptr::null(),
            engine_version: 0,
            api_version: 0,
        }
    } else {
        // SAFETY: the guest's structure (API contract).
        unsafe { *info.p_application_info }
    };
    app.api_version = app.api_version.max(version(1, 1));
    let host_names: Vec<String> = wanted
        .iter()
        .filter(|n| *n != ANDROID_SURFACE)
        .cloned()
        .collect();
    let n = Names::new(&host_names);
    let mut hooks = Hooks::new();
    // SAFETY: the guest's chain (API contract).
    let chain = unsafe { callbacks::translated(info.p_next, &mut hooks) };
    let mut i = *info;
    i.p_next = chain.head();
    i.p_application_info = &app;
    i.enabled_extension_count = n.pointers.len() as u32;
    i.pp_enabled_extension_names = n.pointers.as_ptr().cast();
    // SAFETY: the loader's function with a valid create info.
    let r = unsafe {
        host!(vkCreateInstance(*const VkInstanceCreateInfo, Alloc, *mut u64) -> i32)(&i, alloc, out)
    };
    if r == result::SUCCESS {
        // SAFETY: the loader wrote the new handle.
        let h = unsafe { *out };
        crate::loader::fill(h);
        lock(&INSTANCES).get_or_insert_default().insert(
            h,
            Instance {
                extensions: wanted.iter().cloned().collect(),
                _hooks: hooks,
            },
        );
    }
    if crate::tracing() {
        crate::log(format_args!("instance with {wanted:?}: {r}"));
    }
    r
}

fn alloc(a: usize) -> Alloc {
    Alloc(if a == 0 { 0 } else { callbacks::allocator(a) })
}

gfn! {
    unsafe fn create_instance(info: *const VkInstanceCreateInfo, a: usize, out: *mut u64) -> i32 {
        guard(result::INITIALIZATION_FAILED, || {
            let have = match instance_extensions() {
                Ok(v) => v,
                Err(e) => return e,
            };
            // SAFETY: the guest's structures (API contract).
            unsafe {
                let info = &*info;
                if info.enabled_layer_count != 0 {
                    return result::LAYER_NOT_PRESENT;
                }
                let wanted = names(info.enabled_extension_count, info.pp_enabled_extension_names.cast());
                if !wanted.iter().all(|w| have.iter().any(|h| name_of(h) == w)) {
                    return result::EXTENSION_NOT_PRESENT;
                }
                make_instance(info, &wanted, alloc(a), out)
            }
        })
    }
}

gfn! {
    unsafe fn destroy_instance(h: u64, a: usize) -> () {
        guard((), || {
            if h == 0 {
                return;
            }
            // SAFETY: the loader's function with the guest's arguments.
            unsafe { host!(vkDestroyInstance(u64, Alloc))(h, alloc(a)) };
            let gone = lock(&INSTANCES).as_mut().and_then(|m| m.remove(&h));
            drop(gone);
        })
    }
}

gfn! {
    unsafe fn enumerate_instance_extensions(layer: *const c_char, n: *mut u32, p: *mut VkExtensionProperties) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            if !layer.is_null() {
                return result::LAYER_NOT_PRESENT;
            }
            match instance_extensions() {
                // SAFETY: the guest's count and array (API contract).
                Ok(v) => unsafe { write_list(&v, n, p) },
                Err(e) => e,
            }
        })
    }
}

gfn! {
    /// The PC's layers are Windows programs' tools: an app sees none, as
    /// on a device without developer options.
    unsafe fn enumerate_instance_layers(n: *mut u32, _p: usize) -> i32 {
        // SAFETY: the guest's count (API contract).
        unsafe { n.write(0) };
        result::SUCCESS
    }
}

gfn! {
    unsafe fn enumerate_device_layers(_pd: u64, n: *mut u32, _p: usize) -> i32 {
        // SAFETY: the guest's count (API contract).
        unsafe { n.write(0) };
        result::SUCCESS
    }
}

gfn! {
    unsafe fn enumerate_version(out: *mut u32) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            if crate::loader::load().is_none() {
                return result::INCOMPATIBLE_DRIVER;
            }
            // SAFETY: the loader's function with the guest's pointer.
            unsafe { host!(vkEnumerateInstanceVersion(*mut u32) -> i32)(out) }
        })
    }
}

// ---------------------------------------------------------------------------
// Physical devices.

fn all_physical(instance: u64) -> Result<Vec<u64>, i32> {
    list(0u64, |n, p| {
        // SAFETY: the loader's function on a live instance.
        unsafe { host!(vkEnumeratePhysicalDevices(u64, *mut u32, *mut u64) -> i32)(instance, n, p) }
    })
}

/// The device's properties and identity.
pub fn describe(pd: u64) -> (VkPhysicalDeviceProperties, VkPhysicalDeviceIDProperties) {
    // SAFETY: plain data (numbers, arrays, null pointers), filled by the
    // driver.
    unsafe {
        let mut id: VkPhysicalDeviceIDProperties = std::mem::zeroed();
        id.s_type = VkPhysicalDeviceIDProperties::TYPE;
        let mut p: VkPhysicalDeviceProperties2 = std::mem::zeroed();
        p.s_type = VkPhysicalDeviceProperties2::TYPE;
        p.p_next = (&raw mut id).cast();
        host!(vkGetPhysicalDeviceProperties2(u64, *mut VkPhysicalDeviceProperties2))(pd, &mut p);
        (p.properties, id)
    }
}

/// Why this crate cannot present with a device, if it cannot.
fn unusable(pd: u64) -> Option<&'static str> {
    // SAFETY: the loader's function on a live physical device; plain data.
    let p = unsafe {
        let mut p: VkPhysicalDeviceProperties = std::mem::zeroed();
        host!(vkGetPhysicalDeviceProperties(u64, *mut VkPhysicalDeviceProperties))(pd, &mut p);
        p
    };
    if p.api_version < version(1, 1) {
        return Some("older than Vulkan 1.1");
    }
    if describe(pd).1.device_luid_valid == 0 {
        return Some("no Direct3D adapter");
    }
    let have = driver_extensions(pd).unwrap_or_default();
    if !NEEDED.iter().all(|n| have.iter().any(|h| name_of(h) == *n)) {
        return Some("no swapchain or no sharing with Direct3D");
    }
    if !crate::present::shares(pd) {
        return Some("cannot import Direct3D textures and fences");
    }
    if etc2::decoded(pd)
        && !(etc2::can_decode(pd) && have.iter().any(|h| name_of(h) == etc2::PUSH_DESCRIPTOR))
    {
        return Some("no ETC2 textures and no way to decode them");
    }
    None
}

/// The devices of `instance` an app sees.
fn physical(instance: u64) -> Result<Vec<u64>, i32> {
    // By the device's identity: handles are per instance.
    type Known = HashMap<([u8; 16], u32), bool>;
    static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
    let mut v = all_physical(instance)?;
    v.retain(|&pd| {
        let (p, id) = describe(pd);
        let key = (id.device_uuid, p.driver_version);
        *lock(&KNOWN)
            .get_or_insert_default()
            .entry(key)
            .or_insert_with(|| {
                let why = unusable(pd);
                if crate::tracing() {
                    crate::log(format_args!(
                        "device {:#x}:{:#x}: {}",
                        p.vendor_id,
                        p.device_id,
                        why.unwrap_or("usable")
                    ));
                }
                why.is_none()
            })
    });
    Ok(v)
}

gfn! {
    unsafe fn enumerate_physical(inst: u64, n: *mut u32, p: *mut u64) -> i32 {
        guard(result::INITIALIZATION_FAILED, || match physical(inst) {
            // SAFETY: the guest's count and array (API contract).
            Ok(v) => unsafe { write_list(&v, n, p) },
            Err(e) => e,
        })
    }
}

gfn! {
    unsafe fn enumerate_groups(inst: u64, n: *mut u32, p: *mut VkPhysicalDeviceGroupProperties) -> i32 {
        guard(result::INITIALIZATION_FAILED, || {
            // SAFETY: plain data; the type and chain are set.
            let mut empty: VkPhysicalDeviceGroupProperties = unsafe { std::mem::zeroed() };
            empty.s_type = VkPhysicalDeviceGroupProperties::TYPE;
            let groups = list(empty, |n, p| {
                // SAFETY: the loader's function on a live instance.
                unsafe {
                    host!(vkEnumeratePhysicalDeviceGroups(u64, *mut u32, *mut VkPhysicalDeviceGroupProperties) -> i32)(inst, n, p)
                }
            });
            let (mut groups, usable) = match (groups, physical(inst)) {
                (Ok(g), Ok(u)) => (g, u),
                (Err(e), _) | (_, Err(e)) => return e,
            };
            groups.retain(|g| {
                g.physical_devices[..g.physical_device_count as usize].iter().all(|d| usable.contains(d))
            });
            // SAFETY: the guest's count and array, whose structures keep
            // their own chains (API contract).
            unsafe {
                if p.is_null() {
                    n.write(groups.len() as u32);
                    return result::SUCCESS;
                }
                let k = groups.len().min(n.read() as usize);
                for (i, g) in groups.iter().take(k).enumerate() {
                    let next = (*p.add(i)).p_next;
                    p.add(i).write(*g);
                    (*p.add(i)).p_next = next;
                }
                n.write(k as u32);
                if k < groups.len() { result::INCOMPLETE } else { result::SUCCESS }
            }
        })
    }
}

gfn! {
    unsafe fn enumerate_device_extensions(pd: u64, layer: *const c_char, n: *mut u32, p: *mut VkExtensionProperties) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            if !layer.is_null() {
                return result::LAYER_NOT_PRESENT;
            }
            match driver_extensions(pd) {
                Ok(mut v) => {
                    v.retain(|e| offered(name_of(e), true) && name_of(e) != INCREMENTAL_PRESENT);
                    v.push(properties(INCREMENTAL_PRESENT, 2));
                    // SAFETY: the guest's count and array (API contract).
                    unsafe { write_list(&v, n, p) }
                }
                Err(e) => e,
            }
        })
    }
}

/// The device an app that looks for one finds first, for what Android
/// reports about Vulkan (`PackageManager.FEATURE_VULKAN_*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Best {
    pub name: String,
    pub api_version: u32,
    /// The driver has `textureCompressionETC2`, which Android's hardware
    /// level 0 asks for; without it this crate decodes the formats.
    pub etc2: bool,
    /// The features of Android's hardware level 1.
    pub level1: bool,
    /// Variable pointers and 16 storage buffers a stage: Android's compute
    /// level 0.
    pub compute: bool,
}

/// `android.hardware.vulkan.version` this library stands for: 1.0.3, the
/// first Android had. 1.1 and up also promise
/// `VK_ANDROID_external_memory_android_hardware_buffer` and `SYNC_FD`
/// handles, which it does not have; the version of the API itself, which
/// apps ask the device for, is the driver's.
const FEATURE_VERSION: u32 = 1 << 22 | 3;

/// The features `PackageManager` declares for the PC's Vulkan, with their
/// versions; none without a usable device.
pub fn features() -> Vec<(&'static str, u32)> {
    best_device().map_or(vec![], |b| features_of(&b))
}

fn features_of(b: &Best) -> Vec<(&'static str, u32)> {
    let mut v = vec![
        ("android.hardware.vulkan.version", FEATURE_VERSION),
        ("android.hardware.vulkan.level", u32::from(b.level1)),
    ];
    if b.compute {
        v.push(("android.hardware.vulkan.compute", 0));
    }
    v
}

/// The PC's first usable device; `None` when an app gets no Vulkan.
pub fn best_device() -> Option<Best> {
    static B: OnceLock<Option<Best>> = OnceLock::new();
    B.get_or_init(|| {
        crate::loader::load()?;
        let info = VkInstanceCreateInfo {
            s_type: VkInstanceCreateInfo::TYPE,
            p_next: std::ptr::null(),
            flags: 0,
            p_application_info: std::ptr::null(),
            enabled_layer_count: 0,
            pp_enabled_layer_names: std::ptr::null(),
            enabled_extension_count: 0,
            pp_enabled_extension_names: std::ptr::null(),
        };
        let mut h = 0;
        // SAFETY: a valid create info; the instance is destroyed below.
        if unsafe { make_instance(&info, &[], Alloc(0), &mut h) } != result::SUCCESS {
            return None;
        }
        let best = physical(h).ok().and_then(|v| v.first().copied()).map(|pd| {
            let (p, _) = describe(pd);
            // VkPhysicalDeviceFeatures: 55 VkBool32.
            let mut features = [0u32; 55];
            // SAFETY: the loader's function with room for the structure.
            unsafe { host!(vkGetPhysicalDeviceFeatures(u64, *mut u32))(pd, features.as_mut_ptr()) };
            Best {
                // SAFETY: the driver's NUL-terminated name.
                name: unsafe { CStr::from_ptr(p.device_name.as_ptr()) }
                    .to_string_lossy()
                    .into_owned(),
                api_version: p.api_version,
                etc2: features[ETC2] != 0,
                level1: LEVEL_1.iter().all(|&i| features[i] != 0 || i == ETC2),
                compute: p.limits.max_per_stage_descriptor_storage_buffers >= 16
                    && variable_pointers(pd),
            }
        });
        // SAFETY: the instance made above, with nothing left on it.
        unsafe { host!(vkDestroyInstance(u64, Alloc))(h, Alloc(0)) };
        let _ = lock(&INSTANCES).as_mut().and_then(|m| m.remove(&h));
        best
    })
    .clone()
}

/// The indices in `VkPhysicalDeviceFeatures` of what Android's hardware
/// level 1 asks for: fullDrawIndexUint32, imageCubeArray, independentBlend,
/// geometryShader, tessellationShader, sampleRateShading,
/// textureCompressionETC2, textureCompressionASTC_LDR,
/// fragmentStoresAndAtomics, shaderImageGatherExtended and the dynamic
/// indexing of uniform buffer and sampled image arrays.
const LEVEL_1: [usize; 12] = [1, 2, 3, 4, 5, 6, 20, 21, 26, 28, 33, 34];

fn variable_pointers(pd: u64) -> bool {
    let mut v: VkPhysicalDeviceVariablePointersFeatures = crate::present::new();
    let mut f: VkPhysicalDeviceFeatures2 = crate::present::new();
    f.p_next = (&raw mut v).cast();
    // SAFETY: the loader's function with a valid chain.
    unsafe {
        host!(vkGetPhysicalDeviceFeatures2(u64, *mut VkPhysicalDeviceFeatures2))(pd, &mut f);
    }
    v.variable_pointers != 0
}

/// The index of `textureCompressionETC2` in `VkPhysicalDeviceFeatures`.
const ETC2: usize = 20;

// ---------------------------------------------------------------------------
// Devices.

pub(crate) fn families(pd: u64) -> Vec<VkQueueFamilyProperties> {
    let mut n = 0u32;
    // SAFETY: the loader's function, first for the count, then with an
    // array of it; plain data.
    unsafe {
        let f = host!(
            vkGetPhysicalDeviceQueueFamilyProperties(u64, *mut u32, *mut VkQueueFamilyProperties)
        );
        f(pd, &mut n, std::ptr::null_mut());
        let mut v = vec![std::mem::zeroed::<VkQueueFamilyProperties>(); n as usize];
        f(pd, &mut n, v.as_mut_ptr());
        v.truncate(n as usize);
        v
    }
}

const GRAPHICS: u32 = 1;
const COMPUTE: u32 = 2;
const TRANSFER: u32 = 4;

/// The family to take one more queue from, given each family's flags and
/// queue count and how many the app takes: compute or transfer rather
/// than graphics, and rather one the app does not use.
fn spare(families: &[(u32, u32)], taken: &[u32]) -> Option<u32> {
    (0..families.len())
        .filter(|&i| {
            families[i].0 & (GRAPHICS | COMPUTE | TRANSFER) != 0
                && taken.get(i).copied().unwrap_or(0) < families[i].1
        })
        .min_by_key(|&i| {
            (
                families[i].0 & GRAPHICS != 0,
                taken.get(i).copied().unwrap_or(0) != 0,
                i,
            )
        })
        .map(|i| i as u32)
}

gfn! {
    unsafe fn create_device(pd: u64, info: *const VkDeviceCreateInfo, a: usize, out: *mut u64) -> i32 {
        guard(result::INITIALIZATION_FAILED, || {
            // SAFETY: the guest's structures (API contract).
            unsafe { make_device(pd, &*info, alloc(a), out) }
        })
    }
}

unsafe fn make_device(pd: u64, info: &VkDeviceCreateInfo, alloc: Alloc, out: *mut u64) -> i32 {
    // SAFETY: the guest's structures (API contract).
    let (wanted, asked) = unsafe {
        (
            names(
                info.enabled_extension_count,
                info.pp_enabled_extension_names.cast(),
            ),
            std::slice::from_raw_parts(
                info.p_queue_create_infos,
                info.queue_create_info_count as usize,
            ),
        )
    };
    let have = match driver_extensions(pd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if !wanted.iter().all(|w| {
        w == INCREMENTAL_PRESENT || offered(w, true) && have.iter().any(|h| name_of(h) == w)
    }) {
        return result::EXTENSION_NOT_PRESENT;
    }
    let mut host_names = wanted.clone();
    // Structures of ours are the driver's only where it has the extension.
    host_names.retain(|w| have.iter().any(|h| name_of(h) == w));
    let decoded = etc2::decoded(pd);
    if decoded && !wanted.iter().any(|w| w == etc2::PUSH_DESCRIPTOR) {
        host_names.push(etc2::PUSH_DESCRIPTOR.into());
    }
    let mut queues = asked.to_vec();
    let presents = wanted.iter().any(|w| w == SWAPCHAIN);
    let mut own = None;
    // The priorities of the family that gets one queue more.
    let mut priorities: Vec<f32> = Vec::new();
    if presents {
        host_names.extend(NEEDED[1..].iter().map(|s| s.to_string()));
        let fam = families(pd);
        let mut taken = vec![0u32; fam.len()];
        for q in &queues {
            if let Some(t) = taken.get_mut(q.queue_family_index as usize) {
                *t += q.queue_count;
            }
        }
        let shape: Vec<(u32, u32)> = fam.iter().map(|f| (f.queue_flags, f.queue_count)).collect();
        if let Some(f) = spare(&shape, &taken) {
            // A create info with flags (protected queues) stays as it is.
            let same = queues.iter().position(|q| q.queue_family_index == f);
            match same {
                None => {
                    priorities.push(1.0);
                    queues.push(VkDeviceQueueCreateInfo {
                        s_type: VkDeviceQueueCreateInfo::TYPE,
                        p_next: std::ptr::null(),
                        flags: 0,
                        queue_family_index: f,
                        queue_count: 1,
                        p_queue_priorities: priorities.as_ptr(),
                    });
                    own = Some((f, 0));
                }
                Some(i) if queues[i].flags == 0 => {
                    let q = &mut queues[i];
                    // SAFETY: the guest's array of priorities.
                    priorities.extend(unsafe {
                        std::slice::from_raw_parts(q.p_queue_priorities, q.queue_count as usize)
                    });
                    priorities.push(1.0);
                    own = Some((f, q.queue_count));
                    q.queue_count += 1;
                    q.p_queue_priorities = priorities.as_ptr();
                }
                Some(_) => {}
            }
        }
    }
    let n = Names::new(&host_names);
    let mut hooks = Hooks::new();
    // SAFETY: the guest's chain (API contract).
    let mut chain = unsafe { callbacks::translated(info.p_next, &mut hooks) };
    let mut i = *info;
    let features;
    if decoded {
        // SAFETY: the guest's features (API contract).
        features = unsafe { etc2::device_features(&mut chain, i.p_enabled_features.cast()) };
        if let Some(f) = &features {
            i.p_enabled_features = f.as_ptr().cast();
        }
    }
    i.p_next = chain.head();
    i.enabled_layer_count = 0;
    i.enabled_extension_count = n.pointers.len() as u32;
    i.pp_enabled_extension_names = n.pointers.as_ptr().cast();
    i.queue_create_info_count = queues.len() as u32;
    i.p_queue_create_infos = queues.as_ptr();
    // SAFETY: the loader's function with a valid create info.
    let r = unsafe {
        host!(vkCreateDevice(u64, *const VkDeviceCreateInfo, Alloc, *mut u64) -> i32)(
            pd, &i, alloc, out,
        )
    };
    if crate::tracing() {
        crate::log(format_args!(
            "device with {} extensions, own queue {own:?}: {r}",
            wanted.len()
        ));
    }
    if r != result::SUCCESS {
        return r;
    }
    // SAFETY: the loader wrote the new handle.
    let handle = unsafe { *out };
    if decoded {
        let r = etc2::device_starts(handle);
        if r != result::SUCCESS {
            // SAFETY: the loader's function on the new device.
            unsafe { host!(vkDestroyDevice(u64, Alloc))(handle, alloc) };
            return r;
        }
    }
    let shared = presents && own.is_none();
    let (family, index) = own.unwrap_or((queues.first().map_or(0, |q| q.queue_family_index), 0));
    let mut signal = 0u64;
    if presents {
        // SAFETY: the loader's function for a queue the device was
        // created with.
        unsafe {
            host!(vkGetDeviceQueue(u64, u32, u32, *mut u64))(handle, family, index, &mut signal)
        };
    }
    if shared {
        ANY_SHARED.store(true, Ordering::Release);
    }
    let d = Arc::new(Device {
        handle,
        physical: pd,
        extensions: wanted.into_iter().collect(),
        signal: Mutex::new(signal),
        shared,
        gpu: Mutex::new(None),
        lost: AtomicBool::new(false),
        forced: OnceLock::new(),
        _hooks: hooks,
    });
    write(&DEVICES, |m| m.insert(handle, d));
    r
}

gfn! {
    unsafe fn destroy_device(h: u64, a: usize) -> () {
        guard((), || {
            if h == 0 {
                return;
            }
            if let Some(d) = device(h) {
                crate::surface::device_ends(&d);
                etc2::device_ends(&d);
            }
            write(&QUEUES, |m| m.retain(|_, q| q.device.handle != h));
            let d = write(&DEVICES, |m| m.remove(&h));
            // SAFETY: the loader's function with the guest's arguments.
            unsafe { host!(vkDestroyDevice(u64, Alloc))(h, alloc(a)) };
            // The callbacks end after the device that may call them.
            drop(d);
        })
    }
}

fn note_queue(dev: u64, family: u32, q: u64) {
    if q != 0
        && queue(q).is_none()
        && let Some(device) = device(dev)
    {
        write(&QUEUES, |m| m.insert(q, Queue { device, family }));
    }
}

gfn! {
    unsafe fn get_queue(dev: u64, family: u32, index: u32, out: *mut u64) -> () {
        guard((), || {
            // SAFETY: the loader's function with the guest's arguments,
            // which wrote the queue.
            unsafe {
                host!(vkGetDeviceQueue(u64, u32, u32, *mut u64))(dev, family, index, out);
                note_queue(dev, family, *out);
            }
        })
    }
}

gfn! {
    unsafe fn get_queue2(dev: u64, info: *const VkDeviceQueueInfo2, out: *mut u64) -> () {
        guard((), || {
            // SAFETY: as in `get_queue`.
            unsafe {
                host!(vkGetDeviceQueue2(u64, *const VkDeviceQueueInfo2, *mut u64))(dev, info, out);
                note_queue(dev, (*info).queue_family_index, *out);
            }
        })
    }
}

/// Runs `f` with the app's queue `q` to itself.
pub(crate) fn with_queue<R>(q: u64, f: impl FnOnce() -> R) -> R {
    if !ANY_SHARED.load(Ordering::Acquire) {
        return f();
    }
    let q = queue(q);
    let _g = q.as_ref().and_then(|q| q.device.exclude());
    f()
}

macro_rules! queue_functions {
    ($($name:ident = $vk:ident(q $(, $a:ident: $t:ty)*) $(-> $r:ty)?;)*) => {
        $(gfn! {
            unsafe fn $name(q: u64 $(, $a: $t)*) $(-> $r)? {
                // SAFETY: the loader's function with the guest's arguments.
                with_queue(q, || unsafe { host!($vk(u64 $(, $t)*) $(-> $r)?)(q $(, $a)*) })
            }
        })*
        fn queue_intercepts() -> Vec<(&'static str, usize)> {
            vec![$((stringify!($vk), $name as usize)),*]
        }
    };
}

queue_functions! {
    queue_submit = vkQueueSubmit(q, n: u32, s: usize, f: u64) -> i32;
    queue_submit2 = vkQueueSubmit2(q, n: u32, s: usize, f: u64) -> i32;
    queue_submit2_khr = vkQueueSubmit2KHR(q, n: u32, s: usize, f: u64) -> i32;
    queue_bind_sparse = vkQueueBindSparse(q, n: u32, s: usize, f: u64) -> i32;
    queue_wait_idle = vkQueueWaitIdle(q) -> i32;
    queue_begin_label = vkQueueBeginDebugUtilsLabelEXT(q, l: usize);
    queue_end_label = vkQueueEndDebugUtilsLabelEXT(q);
    queue_insert_label = vkQueueInsertDebugUtilsLabelEXT(q, l: usize);
}

gfn! {
    /// The app keeps its own queues idle for this; ours is kept so here.
    unsafe fn device_wait_idle(dev: u64) -> i32 {
        guard(result::DEVICE_LOST, || {
            let d = device(dev);
            let _g = d.as_ref().map(|d| lock(&d.signal));
            // SAFETY: the loader's function on the guest's device.
            unsafe { host!(vkDeviceWaitIdle(u64) -> i32)(dev) }
        })
    }
}

// ---------------------------------------------------------------------------
// Function addresses.

/// Whether a command is there for something with extensions `enabled`:
/// core commands always are.
fn provided(name: &str, enabled: impl Fn(&str) -> bool) -> bool {
    COMMAND_EXTENSIONS
        .binary_search_by_key(&name, |e| e.0)
        .map_or(true, |i| COMMAND_EXTENSIONS[i].1.iter().any(|e| enabled(e)))
}

gfn! {
    /// # Safety
    /// The arguments are what the API asks of its callers.
    pub unsafe fn get_instance_proc_addr(inst: u64, name: *const c_char) -> usize {
        guard(0, || {
            if name.is_null() {
                return 0;
            }
            // SAFETY: the guest's NUL-terminated name.
            let n = unsafe { CStr::from_ptr(name) }.to_string_lossy();
            let Some(e) = thunk::find(&n) else { return 0 };
            if e.level == Level::Global {
                return crate::resolve(&n).unwrap_or(0);
            }
            let known = match lock(&INSTANCES).as_ref().and_then(|m| m.get(&inst)) {
                None => return 0,
                // A device extension's command is there whether or not a
                // device enables the extension.
                Some(i) => provided(&n, |x| i.extensions.contains(x) || offered(x, true)),
            };
            if known && (thunk::SLOTS[e.slot].load(Ordering::Acquire) != 0 || ours(&n)) {
                crate::resolve(&n).unwrap_or(0)
            } else {
                0
            }
        })
    }
}

gfn! {
    /// # Safety
    /// The arguments are what the API asks of its callers.
    pub unsafe fn get_device_proc_addr(dev: u64, name: *const c_char) -> usize {
        guard(0, || {
            if name.is_null() {
                return 0;
            }
            // SAFETY: the guest's NUL-terminated name.
            let n = unsafe { CStr::from_ptr(name) }.to_string_lossy();
            let (Some(e), Some(d)) = (thunk::find(&n), device(dev)) else { return 0 };
            if e.level != Level::Device || !provided(&n, |x| d.has(x) || instance_has(x)) {
                return 0;
            }
            // SAFETY: the loader's function with the guest's arguments.
            let real = unsafe { host!(vkGetDeviceProcAddr(u64, *const c_char) -> usize)(dev, name) };
            if real == 0 || thunk::SLOTS[e.slot].load(Ordering::Acquire) == 0 {
                return 0;
            }
            crate::resolve(&n).unwrap_or(0)
        })
    }
}

/// Commands of instance extensions on a device's objects (debug labels).
fn instance_has(x: &str) -> bool {
    lock(&INSTANCES)
        .as_ref()
        .is_some_and(|m| m.values().any(|i| i.extensions.contains(x)))
}

/// Commands the Windows loader does not have.
fn ours(name: &str) -> bool {
    name == "vkCreateAndroidSurfaceKHR"
}

/// The functions implemented here, by name.
pub fn intercepts() -> Vec<(&'static str, usize)> {
    let mut v = queue_intercepts();
    v.extend([
        ("vkCreateInstance", create_instance as usize),
        ("vkDestroyInstance", destroy_instance as usize),
        (
            "vkEnumerateInstanceExtensionProperties",
            enumerate_instance_extensions as usize,
        ),
        (
            "vkEnumerateInstanceLayerProperties",
            enumerate_instance_layers as usize,
        ),
        ("vkEnumerateInstanceVersion", enumerate_version as usize),
        ("vkEnumeratePhysicalDevices", enumerate_physical as usize),
        ("vkEnumeratePhysicalDeviceGroups", enumerate_groups as usize),
        (
            "vkEnumeratePhysicalDeviceGroupsKHR",
            enumerate_groups as usize,
        ),
        (
            "vkEnumerateDeviceExtensionProperties",
            enumerate_device_extensions as usize,
        ),
        (
            "vkEnumerateDeviceLayerProperties",
            enumerate_device_layers as usize,
        ),
        ("vkCreateDevice", create_device as usize),
        ("vkDestroyDevice", destroy_device as usize),
        ("vkGetDeviceQueue", get_queue as usize),
        ("vkGetDeviceQueue2", get_queue2 as usize),
        ("vkDeviceWaitIdle", device_wait_idle as usize),
        ("vkGetInstanceProcAddr", get_instance_proc_addr as usize),
        ("vkGetDeviceProcAddr", get_device_proc_addr as usize),
    ]);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spare_queue_is_not_a_graphics_queue_if_possible() {
        let intel = [(0xF, 1), (2, 4), (0xC, 1), (0x20, 2)];
        assert_eq!(spare(&intel, &[1, 0, 0, 0]), Some(1));
        // The app uses compute too: transfer is untouched.
        assert_eq!(spare(&intel, &[1, 1, 0, 0]), Some(2));
        assert_eq!(spare(&intel, &[1, 1, 1, 0]), Some(1));
        assert_eq!(spare(&intel, &[1, 4, 1, 0]), None);
        // One family of many queues, and one of a single queue.
        assert_eq!(spare(&[(0xF, 16)], &[1]), Some(0));
        assert_eq!(spare(&[(0xF, 1)], &[1]), None);
        assert_eq!(spare(&[], &[]), None);
    }

    #[test]
    fn extensions_offered_are_those_with_code_behind_them() {
        assert!(OFFERED.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(COMMAND_EXTENSIONS.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(offered(SWAPCHAIN, true) && !offered(SWAPCHAIN, false));
        assert!(offered(ANDROID_SURFACE, false));
        for n in [
            "VK_KHR_win32_surface",
            "VK_KHR_external_memory_win32",
            "VK_ANDROID_external_memory_android_hardware_buffer",
            "VK_KHR_present_wait",
            "VK_KHR_display",
            "VK_NO_SUCH",
        ] {
            assert!(!offered(n, true) && !offered(n, false), "{n}");
        }
        assert!(provided("vkCmdDraw", |_| false));
        assert!(!provided("vkCreateSwapchainKHR", |_| false));
        assert!(provided("vkCreateSwapchainKHR", |x| x == SWAPCHAIN));
    }
}
