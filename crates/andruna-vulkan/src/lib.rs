//! `andruna-vulkan`: Vulkan for guest code (ADR 0265).
//!
//! Guest code links against or opens `libvulkan.so` as on Android. Here it
//! is a small generated stub library (`guest/libvulkan.c`): each exported
//! function jumps through a slot that the library's constructor fills with
//! [`__andruna_vulkan_resolve`](resolve_entry). The slots, and what
//! `vkGetInstanceProcAddr` and `vkGetDeviceProcAddr` return, point to:
//!
//! - a generated thunk from the guest convention to the Windows loader
//!   (`vulkan-1.dll`), see [`thunk`];
//! - a function of this crate, for what differs from Windows: instances
//!   and devices ([`instance`]), callbacks into guest code
//!   ([`callbacks`]), surfaces and swapchains ([`surface`]).
//!
//! The device an app sees is the PC's driver with its own properties,
//! limits and features. A PC without a driver this crate can present with
//! has no Vulkan at all ([`instance::best_device`]).

/// Defines a host function that guest code calls, with the guest
/// convention (System V on x64, AAPCS64 on arm64).
macro_rules! gfn {
    ($(#[$m:meta])* $v:vis unsafe fn $name:ident($($a:ident : $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        #[cfg(target_arch = "x86_64")]
        $(#[$m])* $v unsafe extern "sysv64" fn $name($($a: $t),*) $(-> $r)? $body
        #[cfg(not(target_arch = "x86_64"))]
        $(#[$m])* $v unsafe extern "C" fn $name($($a: $t),*) $(-> $r)? $body
    };
}

pub mod callbacks;
pub mod chain;
pub mod etc2;
pub mod extensions;
pub mod instance;
pub mod loader;
pub mod present;
pub mod surface;
#[macro_use]
pub mod thunk;
pub mod vk;

use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::sync::{Once, OnceLock};

pub(crate) use andruna_linker::host::guard;

/// `VkResult` values this crate returns.
pub mod result {
    pub const SUCCESS: i32 = 0;
    pub const NOT_READY: i32 = 1;
    pub const TIMEOUT: i32 = 2;
    pub const INCOMPLETE: i32 = 5;
    pub const OUT_OF_HOST_MEMORY: i32 = -1;
    pub const OUT_OF_DEVICE_MEMORY: i32 = -2;
    pub const INITIALIZATION_FAILED: i32 = -3;
    pub const DEVICE_LOST: i32 = -4;
    pub const LAYER_NOT_PRESENT: i32 = -6;
    pub const EXTENSION_NOT_PRESENT: i32 = -7;
    pub const INCOMPATIBLE_DRIVER: i32 = -9;
    pub const SURFACE_LOST: i32 = -1000000000;
    pub const NATIVE_WINDOW_IN_USE: i32 = -1000000001;
    pub const SUBOPTIMAL: i32 = 1000001003;
    pub const OUT_OF_DATE: i32 = -1000001004;
}

/// Writes a diagnostic line to standard error.
pub fn log(args: std::fmt::Arguments<'_>) {
    eprintln!("[andruna-vulkan] {args}");
}

/// `ANDRUNA_VULKAN_TRACE`: report instances, devices and swapchains.
pub fn tracing() -> bool {
    static T: OnceLock<bool> = OnceLock::new();
    *T.get_or_init(|| std::env::var_os("ANDRUNA_VULKAN_TRACE").is_some())
}

/// Vulkan's way to return a list: the count alone without an array, else
/// as many items as fit, and `VK_INCOMPLETE` when some did not.
///
/// # Safety
///
/// `count` is writable; `out` is null or has room for `*count` items.
pub(crate) unsafe fn write_list<T: Copy>(items: &[T], count: *mut u32, out: *mut T) -> i32 {
    // SAFETY: the caller's contract.
    unsafe {
        if out.is_null() {
            count.write(items.len() as u32);
            return result::SUCCESS;
        }
        let n = items.len().min(count.read() as usize);
        std::ptr::copy_nonoverlapping(items.as_ptr(), out, n);
        count.write(n as u32);
        if n < items.len() {
            result::INCOMPLETE
        } else {
            result::SUCCESS
        }
    }
}

/// The functions implemented here in place of the loader's, by name.
fn intercepts() -> &'static HashMap<&'static str, usize> {
    static H: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    H.get_or_init(|| {
        instance::intercepts()
            .into_iter()
            .chain(callbacks::intercepts())
            .chain(surface::intercepts())
            .chain(etc2::intercepts())
            .collect()
    })
}

/// What guest code calls for command `name`: this crate's function or the
/// thunk to the loader's; `None` for a name that is not a known command.
pub fn resolve(name: &str) -> Option<usize> {
    intercepts()
        .get(name)
        .copied()
        .or_else(|| thunk::find(name).map(|e| e.guest()))
}

gfn! {
    /// `__andruna_vulkan_resolve(name)`: the stub library's binding
    /// function. Never returns null.
    ///
    /// # Safety
    ///
    /// `name` is null or a NUL-terminated string.
    pub unsafe fn resolve_entry(name: *const c_char) -> usize {
        guard(thunk::missing_guest as usize, || {
            if name.is_null() {
                return thunk::missing_guest as usize;
            }
            // SAFETY: the stub library passes NUL-terminated names.
            let n = unsafe { CStr::from_ptr(name) }.to_string_lossy();
            resolve(&n).unwrap_or(thunk::missing_guest as usize)
        })
    }
}

/// The host symbols guest code imports from this crate.
pub fn symbols() -> Vec<(&'static str, u64)> {
    vec![("__andruna_vulkan_resolve", resolve_entry as usize as u64)]
}

/// Adds this crate's host symbols to andruna-linker's table (once).
pub fn register() {
    static R: Once = Once::new();
    R.call_once(|| andruna_linker::host::register(&symbols()));
}
