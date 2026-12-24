//! The Windows Vulkan loader, `vulkan-1.dll`.
//!
//! It is loaded from the system directory only, when guest code first
//! needs it. Implicit layers (overlays and capture tools that register
//! themselves for every program of the PC) are turned off: they hook
//! window handles and swapchains, which an app here does not have.

use std::ffi::{CString, c_char};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::Environment::SetEnvironmentVariableW;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{s, w};

use crate::thunk::{self, Level};

type GetInstanceProcAddr = unsafe extern "C" fn(u64, *const c_char) -> usize;

static LOADER: OnceLock<Option<GetInstanceProcAddr>> = OnceLock::new();

/// The loader's `vkGetInstanceProcAddr`; `None` when the PC has no loader.
pub fn load() -> Option<GetInstanceProcAddr> {
    *LOADER.get_or_init(|| {
        // SAFETY: Win32 calls with constant strings; the DLL is never
        // unloaded, and its export has this prototype.
        let gipa = unsafe {
            let _ = SetEnvironmentVariableW(w!("VK_LOADER_LAYERS_DISABLE"), w!("~implicit~"));
            let dll = match LoadLibraryExW(w!("vulkan-1.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
                Ok(d) => d,
                Err(e) => {
                    if crate::tracing() {
                        crate::log(format_args!("vulkan-1.dll: {e}"));
                    }
                    return None;
                }
            };
            let p = GetProcAddress(dll, s!("vkGetInstanceProcAddr"))?;
            core::mem::transmute::<unsafe extern "system" fn() -> isize, GetInstanceProcAddr>(p)
        };
        for e in thunk::entries() {
            if e.level == Level::Global {
                store(gipa, 0, &e);
            }
        }
        Some(gipa)
    })
}

fn store(gipa: GetInstanceProcAddr, instance: u64, e: &thunk::Entry) {
    let Ok(name) = CString::new(e.name) else {
        return;
    };
    // SAFETY: the loader's function with a live instance (or none) and a
    // NUL-terminated name.
    let p = unsafe { gipa(instance, name.as_ptr()) };
    if p == 0 {
        return;
    }
    let slot = &thunk::SLOTS[e.slot];
    match slot.compare_exchange(0, p, Ordering::AcqRel, Ordering::Acquire) {
        Err(old) if old != p => crate::log(format_args!(
            "the loader has another address for {} in this instance",
            e.name
        )),
        _ => {}
    }
}

/// Fills the slots of the commands `instance` provides that were empty.
/// Always in table order: the loader numbers the trampolines of commands
/// it does not know in the order they are asked for, per instance, so the
/// same order gives every instance the same addresses.
pub fn fill(instance: u64) {
    static ORDER: Mutex<()> = Mutex::new(());
    let _g = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(gipa) = load() {
        for e in thunk::entries() {
            if e.level != Level::Global {
                store(gipa, instance, &e);
            }
        }
    }
}
