//! The command table: one slot per command with the loader's address, and
//! one thunk per slot from the guest convention (System V on x64) to the
//! loader's (Microsoft x64).
//!
//! `src/commands.rs` is generated from the registry
//! (`tools/gen_vulkan.py`). [`crate::loader`] fills the slots with what
//! `vkGetInstanceProcAddr` returns. For commands on a device these are the
//! loader's trampolines, which find the device's driver through the handle
//! they are given, so one slot serves every instance and device.
//!
//! A thunk holds no Rust code that can panic except the translation of
//! allocation callbacks, which is guarded.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

/// What a command is called on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// No handle (`vkCreateInstance`).
    Global,
    /// An instance or physical device.
    Instance,
    /// A device, queue or command buffer.
    Device,
}

/// One command.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub name: &'static str,
    pub level: Level,
    pub slot: usize,
    thunk: usize,
}

impl Entry {
    /// The address guest code calls.
    pub fn guest(&self) -> usize {
        self.thunk
    }
}

/// A `const VkAllocationCallbacks*` argument: the guest's functions are
/// replaced by host functions that call them.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Alloc(pub usize);

/// A thunk argument on its way to the host.
trait Arg: Copy {
    #[inline(always)]
    fn host(self) -> Self {
        self
    }
}

impl Arg for u16 {}
impl Arg for i32 {}
impl Arg for u32 {}
impl Arg for u64 {}
impl Arg for usize {}
impl Arg for f32 {}
impl Arg for Alloc {
    #[inline(always)]
    fn host(self) -> Self {
        if self.0 == 0 {
            self
        } else {
            Alloc(crate::callbacks::allocator(self.0))
        }
    }
}

macro_rules! entries {
    ($($i:literal $level:ident $name:ident($($a:ident: $t:ty),*) $(-> $r:ty)?;)*) => {
        /// Number of commands.
        pub const COUNT: usize = [$($i),*].len();

        /// The loader's address of each command (0: it has none).
        pub static SLOTS: [AtomicUsize; COUNT] = [const { AtomicUsize::new(0) }; COUNT];

        /// The slot of each command, by name.
        #[allow(non_upper_case_globals)]
        pub mod slot {
            $(pub const $name: usize = $i;)*
        }

        /// Every command, in slot order.
        pub fn entries() -> Vec<Entry> {
            vec![$(Entry {
                name: stringify!($name),
                level: Level::$level,
                slot: $i,
                thunk: guest::$name as usize,
            }),*]
        }

        #[allow(non_snake_case, clippy::too_many_arguments)]
        mod guest {
            use super::*;
            $(gfn! {
                pub unsafe fn $name($($a: $t),*) $(-> $r)? {
                    // SAFETY: `address` is the loader's function of this
                    // name, whose C prototype is this signature (generated
                    // from the registry), or `missing_host`, which takes
                    // no notice of its arguments.
                    unsafe {
                        let f: unsafe extern "C" fn($($t),*) $(-> $r)? =
                            core::mem::transmute(address($i));
                        f($(Arg::host($a)),*)
                    }
                }
            })*
        }
    };
}

include!("commands.rs");

/// `VK_ERROR_INITIALIZATION_FAILED`, for a command the loader does not
/// have; a command without a result does nothing.
unsafe extern "C" fn missing_host() -> isize {
    crate::result::INITIALIZATION_FAILED as isize
}

gfn! {
    /// The same for guest callers of an unknown name.
    ///
    /// # Safety
    /// None of the caller: it takes nothing.
    pub unsafe fn missing_guest() -> isize {
        crate::result::INITIALIZATION_FAILED as isize
    }
}

/// What to call for `slot`: the loader's function, or one that fails.
#[inline(always)]
pub fn address(slot: usize) -> usize {
    match SLOTS[slot].load(Ordering::Relaxed) {
        0 => missing_host as usize,
        p => p,
    }
}

/// The command `name`.
pub fn find(name: &str) -> Option<&'static Entry> {
    static I: OnceLock<HashMap<&'static str, Entry>> = OnceLock::new();
    I.get_or_init(|| entries().into_iter().map(|e| (e.name, e)).collect())
        .get(name)
}

/// The loader's function `$name` as an `unsafe extern "C" fn`; the types
/// are the registry's C prototype.
macro_rules! host {
    ($name:ident($($t:ty),* $(,)?) $(-> $r:ty)?) => {
        core::mem::transmute::<usize, unsafe extern "C" fn($($t),*) $(-> $r)?>(
            $crate::thunk::address($crate::thunk::slot::$name),
        )
    };
}
pub(crate) use host;
