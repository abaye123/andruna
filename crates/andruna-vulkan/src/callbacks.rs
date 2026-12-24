//! Callbacks from the driver into guest code: host memory allocation,
//! debug messages and device memory reports.
//!
//! The guest passes functions with its convention; the driver calls with
//! the Microsoft convention. Each set of guest functions is replaced by
//! host functions whose user data is a record of the guest's.
//!
//! Guest code runs only on guest threads. The driver may also call from
//! its own threads: a message or report is dropped there, an allocation
//! comes from the host heap (and is recognised when it is freed), and a
//! guest allocation the driver frees there is given back at the next call
//! of the same callbacks on a guest thread.

use std::alloc::Layout;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::chain::{self, Chain, Keep};
use crate::thunk::{Alloc, host};
use crate::vk::*;
use crate::{guard, result};

/// A function pointer type with the guest convention.
macro_rules! guest_fn {
    ($p:expr, fn($($t:ty),*) $(-> $r:ty)?) => {{
        #[cfg(target_arch = "x86_64")]
        type F = unsafe extern "sysv64" fn($($t),*) $(-> $r)?;
        #[cfg(not(target_arch = "x86_64"))]
        type F = unsafe extern "C" fn($($t),*) $(-> $r)?;
        core::mem::transmute::<usize, F>($p)
    }};
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether guest code may run on this thread (it has the guest's thread
/// pointer).
fn on_guest_thread() -> bool {
    andruna_linker::tls::current() != 0
}

// ---------------------------------------------------------------------------
// Host memory allocation (VkAllocationCallbacks).

/// One set of the guest's allocation functions.
struct Allocator {
    guest: VkAllocationCallbacks,
    /// What the driver gets.
    host: VkAllocationCallbacks,
    /// Guest allocations freed on a driver thread.
    pending: Mutex<Vec<usize>>,
}

// SAFETY: the records are read-only but for `pending`, which has a lock;
// the pointers in them are the guest's user data, passed through.
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

/// The sets by their contents. An object may be destroyed with a copy of
/// the structure it was created with, at any time later, so a set is kept
/// for the process; an app has a few.
static ALLOCATORS: OnceLock<Mutex<HashMap<[usize; 6], &'static Allocator>>> = OnceLock::new();

/// Blocks from the host heap (driver threads), by address.
static FOREIGN: Mutex<Option<HashMap<usize, Layout>>> = Mutex::new(None);
static FOREIGN_COUNT: AtomicUsize = AtomicUsize::new(0);

/// The host's version of the guest's `VkAllocationCallbacks` at `guest`
/// (not null).
pub fn allocator(guest: usize) -> usize {
    guard(0, || {
        // SAFETY: the guest passes a valid structure (API contract).
        let g = unsafe { *(guest as *const VkAllocationCallbacks) };
        let key = [
            g.p_user_data as usize,
            g.pfn_allocation,
            g.pfn_reallocation,
            g.pfn_free,
            g.pfn_internal_allocation,
            g.pfn_internal_free,
        ];
        let mut m = lock(ALLOCATORS.get_or_init(Mutex::default));
        let a: &'static Allocator = m.entry(key).or_insert_with(|| {
            let a = Box::leak(Box::new(Allocator {
                guest: g,
                host: g,
                pending: Mutex::new(Vec::new()),
            }));
            let user = (&raw const *a).cast_mut().cast();
            a.host = VkAllocationCallbacks {
                p_user_data: user,
                pfn_allocation: allocate as usize,
                pfn_reallocation: reallocate as usize,
                pfn_free: free as usize,
                // Both or neither (the API's rule).
                pfn_internal_allocation: if g.pfn_internal_allocation == 0 {
                    0
                } else {
                    internal_allocated as usize
                },
                pfn_internal_free: if g.pfn_internal_free == 0 {
                    0
                } else {
                    internal_freed as usize
                },
            };
            a
        });
        (&raw const a.host) as usize
    })
}

fn foreign_new(size: usize, align: usize) -> *mut c_void {
    let Ok(l) = Layout::from_size_align(size.max(1), align.max(1)) else {
        return std::ptr::null_mut();
    };
    // SAFETY: a layout of at least one byte.
    let p = unsafe { std::alloc::alloc(l) };
    if !p.is_null() {
        lock(&FOREIGN).get_or_insert_default().insert(p as usize, l);
        FOREIGN_COUNT.fetch_add(1, Ordering::Release);
    }
    p.cast()
}

/// Takes `p` off the host heap's list if it is on it.
fn foreign_take(p: usize) -> Option<Layout> {
    if FOREIGN_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    let l = lock(&FOREIGN).as_mut()?.remove(&p)?;
    FOREIGN_COUNT.fetch_sub(1, Ordering::Release);
    Some(l)
}

impl Allocator {
    /// Frees what driver threads left (on a guest thread).
    fn settle(&self) {
        let v = std::mem::take(&mut *lock(&self.pending));
        for p in v {
            self.guest_free(p);
        }
    }

    fn guest_free(&self, p: usize) {
        // SAFETY: the guest's PFN_vkFreeFunction with its user data and a
        // block it allocated, on a guest thread.
        unsafe { guest_fn!(self.guest.pfn_free, fn(*mut c_void, usize))(self.guest.p_user_data, p) }
    }
}

unsafe extern "C" fn allocate(
    user: *const Allocator,
    size: usize,
    align: usize,
    scope: i32,
) -> *mut c_void {
    guard(std::ptr::null_mut(), || {
        if !on_guest_thread() {
            return foreign_new(size, align);
        }
        // SAFETY: `user` is a leaked record.
        let a = unsafe { &*user };
        a.settle();
        // SAFETY: the guest's PFN_vkAllocationFunction, on a guest thread.
        unsafe {
            guest_fn!(
                a.guest.pfn_allocation,
                fn(*mut c_void, usize, usize, i32) -> *mut c_void
            )(a.guest.p_user_data, size, align, scope)
        }
    })
}

unsafe extern "C" fn reallocate(
    user: *const Allocator,
    old: usize,
    size: usize,
    align: usize,
    scope: i32,
) -> *mut c_void {
    guard(std::ptr::null_mut(), || {
        // SAFETY: `user` is a leaked record.
        let a = unsafe { &*user };
        let foreign = lock(&FOREIGN).as_ref().and_then(|m| m.get(&old).copied());
        if on_guest_thread() && foreign.is_none() {
            a.settle();
            // SAFETY: the guest's PFN_vkReallocationFunction, on a guest
            // thread, with its own block or null.
            return unsafe {
                guest_fn!(
                    a.guest.pfn_reallocation,
                    fn(*mut c_void, usize, usize, usize, i32) -> *mut c_void
                )(a.guest.p_user_data, old, size, align, scope)
            };
        }
        if size == 0 {
            // SAFETY: this module's function with the same record.
            unsafe { free(user, old) };
            return std::ptr::null_mut();
        }
        if old != 0 && foreign.is_none() {
            // The guest's block, whose size only the guest knows: this
            // thread cannot move it. The old block stays valid.
            return std::ptr::null_mut();
        }
        let p = foreign_new(size, align);
        if let (Some(l), false) = (foreign, p.is_null()) {
            // SAFETY: both blocks have at least the copied size.
            unsafe {
                std::ptr::copy_nonoverlapping(old as *const u8, p.cast(), l.size().min(size));
                free(user, old);
            }
        }
        p
    })
}

unsafe extern "C" fn free(user: *const Allocator, p: usize) {
    guard((), || {
        if p == 0 {
            return;
        }
        if let Some(l) = foreign_take(p) {
            // SAFETY: a block of `foreign_new` with its layout.
            unsafe { std::alloc::dealloc(p as *mut u8, l) };
            return;
        }
        // SAFETY: `user` is a leaked record.
        let a = unsafe { &*user };
        if on_guest_thread() {
            a.settle();
            a.guest_free(p);
        } else {
            lock(&a.pending).push(p);
        }
    })
}

unsafe extern "C" fn internal_allocated(user: *const Allocator, size: usize, ty: i32, scope: i32) {
    // SAFETY: as in `allocate`.
    unsafe { internal((*user).guest.pfn_internal_allocation, user, size, ty, scope) }
}

unsafe extern "C" fn internal_freed(user: *const Allocator, size: usize, ty: i32, scope: i32) {
    // SAFETY: as in `allocate`.
    unsafe { internal((*user).guest.pfn_internal_free, user, size, ty, scope) }
}

unsafe fn internal(f: usize, user: *const Allocator, size: usize, ty: i32, scope: i32) {
    guard((), || {
        if on_guest_thread() {
            // SAFETY: the guest's notification function with its data.
            unsafe {
                guest_fn!(f, fn(*mut c_void, usize, i32, i32))(
                    (*user).guest.p_user_data,
                    size,
                    ty,
                    scope,
                )
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Messages: VK_EXT_debug_utils, VK_EXT_debug_report and
// VK_EXT_device_memory_report.

/// A guest callback and its user data; its address is the driver's user
/// data, so it stays boxed and in place while the driver may call.
pub struct Hook {
    f: usize,
    user: *mut c_void,
}

// SAFETY: read-only; the pointer is the guest's, passed through.
unsafe impl Send for Hook {}
// SAFETY: as above.
unsafe impl Sync for Hook {}

/// The hooks of one object: they go with it.
pub type Hooks = Vec<Box<Hook>>;

unsafe extern "C" fn utils_message(sev: i32, types: u32, data: usize, user: *const Hook) -> u32 {
    guard(0, || {
        if !on_guest_thread() {
            return 0;
        }
        // SAFETY: `user` is a live hook; the guest's callback on a guest
        // thread with the driver's data.
        unsafe {
            guest_fn!((*user).f, fn(i32, u32, usize, *mut c_void) -> u32)(
                sev,
                types,
                data,
                (*user).user,
            )
        }
    })
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn report_message(
    flags: u32,
    ty: i32,
    object: u64,
    location: usize,
    code: i32,
    prefix: usize,
    message: usize,
    user: *const Hook,
) -> u32 {
    guard(0, || {
        if !on_guest_thread() {
            return 0;
        }
        // SAFETY: as in `utils_message`. Eight arguments: the last two are
        // on the stack in the guest's convention.
        unsafe {
            guest_fn!(
                (*user).f,
                fn(u32, i32, u64, usize, i32, usize, usize, *mut c_void) -> u32
            )(
                flags,
                ty,
                object,
                location,
                code,
                prefix,
                message,
                (*user).user,
            )
        }
    })
}

unsafe extern "C" fn memory_report(data: usize, user: *const Hook) {
    guard((), || {
        if on_guest_thread() {
            // SAFETY: as in `utils_message`.
            unsafe { guest_fn!((*user).f, fn(usize, *mut c_void))(data, (*user).user) }
        }
    })
}

/// Points a guest callback field and its user data at a host function and
/// a new hook.
fn hook(f: &mut usize, user: &mut *mut c_void, with: usize, hooks: &mut Hooks) {
    if *f != 0 {
        let h = Box::new(Hook { f: *f, user: *user });
        *f = with;
        *user = (&raw const *h).cast_mut().cast();
        hooks.push(h);
    }
}

/// Translates the callbacks of structure `n` of a copied chain, if it has
/// any.
///
/// # Safety
///
/// `n` is a live, exclusively owned chain structure.
pub unsafe fn translate(n: *mut c_void, hooks: &mut Hooks) {
    // SAFETY: the caller's contract.
    unsafe {
        if let Some(c) = chain::cast_mut::<VkDebugUtilsMessengerCreateInfoEXT>(n) {
            let with = utils_message as usize;
            hook(&mut c.pfn_user_callback, &mut c.p_user_data, with, hooks);
        } else if let Some(c) = chain::cast_mut::<VkDebugReportCallbackCreateInfoEXT>(n) {
            let with = report_message as usize;
            hook(&mut c.pfn_callback, &mut c.p_user_data, with, hooks);
        } else if let Some(c) = chain::cast_mut::<VkDeviceDeviceMemoryReportCreateInfoEXT>(n) {
            let with = memory_report as usize;
            hook(&mut c.pfn_user_callback, &mut c.p_user_data, with, hooks);
        }
    }
}

/// Copies the chain at `p` with its callbacks translated.
///
/// # Safety
///
/// `p` is null or a valid chain.
pub unsafe fn translated(p: *const c_void, hooks: &mut Hooks) -> Chain {
    // SAFETY: the caller's contract; `copy` hands out its own copies.
    unsafe {
        chain::copy(p, |n| {
            translate(n, hooks);
            Keep::Yes
        })
    }
}

/// Hooks of the live messengers and report callbacks, by handle.
static MESSENGERS: Mutex<Option<HashMap<u64, Hooks>>> = Mutex::new(None);

/// Creates a messenger or report callback with `create`.
///
/// # Safety
///
/// `info` is a valid create info and `out` writable.
unsafe fn create_hooked(info: *const c_void, out: *mut u64, create: impl Fn(usize) -> i32) -> i32 {
    let mut hooks = Hooks::new();
    // SAFETY: a create info is a chain that starts with itself.
    let c = unsafe { translated(info, &mut hooks) };
    let r = create(c.head() as usize);
    if r == result::SUCCESS {
        // SAFETY: the driver wrote the handle there.
        let h = unsafe { *out };
        lock(&MESSENGERS).get_or_insert_default().insert(h, hooks);
    }
    r
}

fn forget(handle: u64) {
    let gone = lock(&MESSENGERS).as_mut().and_then(|m| m.remove(&handle));
    drop(gone);
}

gfn! {
    unsafe fn create_utils(inst: u64, info: *const c_void, a: usize, out: *mut u64) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            let a = Alloc(if a == 0 { 0 } else { allocator(a) });
            // SAFETY: the loader's function with the guest's arguments and
            // a translated create info.
            unsafe {
                create_hooked(info, out, |i| {
                    host!(vkCreateDebugUtilsMessengerEXT(u64, usize, Alloc, *mut u64) -> i32)(inst, i, a, out)
                })
            }
        })
    }
}

gfn! {
    unsafe fn destroy_utils(inst: u64, h: u64, a: usize) -> () {
        guard((), || {
            let a = Alloc(if a == 0 { 0 } else { allocator(a) });
            // SAFETY: the loader's function with the guest's arguments.
            unsafe { host!(vkDestroyDebugUtilsMessengerEXT(u64, u64, Alloc))(inst, h, a) };
            forget(h);
        })
    }
}

gfn! {
    unsafe fn create_report(inst: u64, info: *const c_void, a: usize, out: *mut u64) -> i32 {
        guard(result::OUT_OF_HOST_MEMORY, || {
            let a = Alloc(if a == 0 { 0 } else { allocator(a) });
            // SAFETY: as in `create_utils`.
            unsafe {
                create_hooked(info, out, |i| {
                    host!(vkCreateDebugReportCallbackEXT(u64, usize, Alloc, *mut u64) -> i32)(inst, i, a, out)
                })
            }
        })
    }
}

gfn! {
    unsafe fn destroy_report(inst: u64, h: u64, a: usize) -> () {
        guard((), || {
            let a = Alloc(if a == 0 { 0 } else { allocator(a) });
            // SAFETY: the loader's function with the guest's arguments.
            unsafe { host!(vkDestroyDebugReportCallbackEXT(u64, u64, Alloc))(inst, h, a) };
            forget(h);
        })
    }
}

/// The functions implemented here, by name.
pub fn intercepts() -> Vec<(&'static str, usize)> {
    vec![
        ("vkCreateDebugUtilsMessengerEXT", create_utils as usize),
        ("vkDestroyDebugUtilsMessengerEXT", destroy_utils as usize),
        ("vkCreateDebugReportCallbackEXT", create_report as usize),
        ("vkDestroyDebugReportCallbackEXT", destroy_report as usize),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    static CALLS: Mutex<Vec<(&str, usize)>> = Mutex::new(Vec::new());
    static SERIAL: Mutex<()> = Mutex::new(());

    gfn! {
        unsafe fn g_alloc(user: usize, size: usize, align: usize, scope: i32) -> usize {
            CALLS.lock().unwrap().push(("alloc", user));
            assert_eq!((align, scope), (16, 3));
            size + 0x1000
        }
    }
    gfn! {
        unsafe fn g_realloc(user: usize, old: usize, size: usize, _align: usize, _scope: i32) -> usize {
            CALLS.lock().unwrap().push(("realloc", user));
            old + size
        }
    }
    gfn! {
        unsafe fn g_free(_user: usize, p: usize) -> () {
            CALLS.lock().unwrap().push(("free", p));
        }
    }

    fn guest_allocator(user: usize) -> VkAllocationCallbacks {
        VkAllocationCallbacks {
            p_user_data: user as *mut c_void,
            pfn_allocation: g_alloc as usize,
            pfn_reallocation: g_realloc as usize,
            pfn_free: g_free as usize,
            pfn_internal_allocation: 0,
            pfn_internal_free: 0,
        }
    }

    /// Runs `f` as a guest thread would: with a guest thread pointer.
    fn as_guest(f: impl FnOnce() + Send) {
        std::thread::scope(|s| {
            s.spawn(|| {
                let block = vec![0u64; 64];
                andruna_linker::tls::set_thread_pointer(block.as_ptr() as u64);
                f();
                andruna_linker::tls::set_thread_pointer(0);
            });
        });
    }

    #[test]
    fn equal_allocators_share_a_record_and_others_do_not() {
        let (a, b, c) = (guest_allocator(1), guest_allocator(1), guest_allocator(2));
        let at = |x: &VkAllocationCallbacks| allocator(&raw const *x as usize);
        assert_eq!(at(&a), at(&b));
        assert_ne!(at(&a), at(&c));
    }

    #[test]
    fn allocations_reach_the_guest_only_on_guest_threads() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        CALLS.lock().unwrap().clear();
        let g = guest_allocator(0x77);
        // SAFETY: the record `allocator` returns lives for the process.
        let h = unsafe { *(allocator(&raw const g as usize) as *const VkAllocationCallbacks) };
        let user = h.p_user_data as *const Allocator;
        // SAFETY: the module's functions with their record.
        unsafe {
            // A driver thread: the host heap, grown and freed there.
            let p = allocate(user, 8, 16, 3);
            assert!(!p.is_null() && (p as usize).is_multiple_of(16));
            p.cast::<u64>().write(0xABCD);
            let q = reallocate(user, p as usize, 64, 16, 3);
            assert_eq!(q.cast::<u64>().read(), 0xABCD);
            assert!(CALLS.lock().unwrap().is_empty());
            // A guest block cannot be moved here, and is freed later.
            assert!(reallocate(user, 0x5000, 64, 16, 3).is_null());
            free(user, 0x5000);
            assert!(CALLS.lock().unwrap().is_empty());
            let (user, q) = (user as usize, q as usize);
            as_guest(move || {
                let user = user as *const Allocator;
                assert_eq!(allocate(user, 0x20, 16, 3) as usize, 0x1020);
                assert_eq!(reallocate(user, 0x1020, 0x40, 16, 3) as usize, 0x1060);
                free(user, 0x1060);
                // The host's block is not the guest's to free.
                free(user, q);
            });
        }
        assert_eq!(
            *CALLS.lock().unwrap(),
            [
                ("free", 0x5000),
                ("alloc", 0x77),
                ("realloc", 0x77),
                ("free", 0x1060)
            ]
        );
        assert_eq!(FOREIGN_COUNT.load(Ordering::Acquire), 0);
    }

    gfn! {
        unsafe fn g_report(flags: u32, ty: i32, object: u64, location: usize, code: i32, prefix: usize, message: usize, user: usize) -> u32 {
            assert_eq!((flags, ty, object, location, code, prefix, message), (1, 2, 3, 4, 5, 6, 7));
            CALLS.lock().unwrap().push(("report", user));
            1
        }
    }

    #[test]
    fn a_report_callback_keeps_all_its_arguments() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        CALLS.lock().unwrap().clear();
        let info = VkDebugReportCallbackCreateInfoEXT {
            s_type: VkDebugReportCallbackCreateInfoEXT::TYPE,
            p_next: std::ptr::null(),
            flags: 1,
            pfn_callback: g_report as usize,
            p_user_data: 0x99 as *mut c_void,
        };
        let mut hooks = Hooks::new();
        // SAFETY: a valid chain of one structure.
        let c = unsafe { translated((&raw const info).cast(), &mut hooks) };
        // SAFETY: the copy's first structure.
        let t = unsafe { &*c.head().cast::<VkDebugReportCallbackCreateInfoEXT>() };
        assert_eq!(t.pfn_callback, report_message as usize);
        assert_eq!(hooks.len(), 1);
        let user = t.p_user_data as usize;
        let call = move || {
            // SAFETY: the host function with its hook.
            unsafe { report_message(1, 2, 3, 4, 5, 6, 7, user as *const Hook) }
        };
        assert_eq!(call(), 0, "dropped on a driver thread");
        as_guest(move || assert_eq!(call(), 1));
        assert_eq!(*CALLS.lock().unwrap(), [("report", 0x99)]);
    }
}
