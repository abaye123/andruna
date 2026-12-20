//! Virtual memory: placeholders, private allocations, commit and protection.
//!
//! All addresses are passed as `usize`. The wrappers never dereference them;
//! Windows validates the ranges and fails the call when they do not describe
//! memory in the expected state. Callers ([`crate::mem`]) only pass ranges
//! they own in their address-space table, so these calls cannot change
//! memory that other code in the process owns.

use core::ffi::c_void;

use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, PAGE_PROTECTION_FLAGS,
    PAGE_TYPE, VIRTUAL_ALLOCATION_TYPE, VIRTUAL_FREE_TYPE, VirtualAlloc2, VirtualFree,
    VirtualProtect, VirtualQuery,
};

use crate::errno::{Errno, SysResult};

/// `MEM_PRESERVE_PLACEHOLDER` for `VirtualFree` (the crate types it for
/// `UnmapViewOfFile2`).
const MEM_PRESERVE_PLACEHOLDER: u32 = 0x2;

/// `MEM_COALESCE_PLACEHOLDERS`, likewise.
const MEM_COALESCE_PLACEHOLDERS: u32 = 0x1;

fn last_error() -> Errno {
    Errno::from(windows::core::Error::from_thread())
}

/// Reserves `size` bytes as one placeholder, at `addr` or anywhere.
pub fn reserve_placeholder(addr: Option<usize>, size: usize) -> SysResult<usize> {
    // SAFETY: reserving address space does not touch existing memory; with a
    // fixed address Windows fails if any part of the range is in use.
    let p = unsafe {
        VirtualAlloc2(
            None,
            addr.map(|a| a as *const c_void),
            size,
            MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
            PAGE_NOACCESS.0,
            None,
        )
    };
    if p.is_null() {
        Err(last_error())
    } else {
        Ok(p as usize)
    }
}

/// Splits the placeholder that starts at `addr` so that `[addr, addr+size)`
/// becomes a placeholder of its own.
pub fn split_placeholder(addr: usize, size: usize) -> SysResult<()> {
    free(addr, size, MEM_RELEASE.0 | MEM_PRESERVE_PLACEHOLDER)
}

/// Replaces the placeholder `[addr, addr+size)` with a private allocation,
/// committed with `protect` when it is given, reserved only otherwise.
pub fn replace_placeholder(
    addr: usize,
    size: usize,
    protect: Option<PAGE_PROTECTION_FLAGS>,
) -> SysResult<()> {
    let (ty, prot) = match protect {
        Some(p) => (MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER, p),
        None => (MEM_RESERVE | MEM_REPLACE_PLACEHOLDER, PAGE_NOACCESS),
    };
    alloc_at(addr, size, ty, prot)
}

/// Turns the whole private allocation `[addr, addr+size)` back into a
/// placeholder.
pub fn release_to_placeholder(addr: usize, size: usize) -> SysResult<()> {
    free(addr, size, MEM_RELEASE.0 | MEM_PRESERVE_PLACEHOLDER)
}

/// Makes one placeholder of the adjacent ones that fill `[addr, addr+size)`.
pub fn join_placeholders(addr: usize, size: usize) -> SysResult<()> {
    free(addr, size, MEM_RELEASE.0 | MEM_COALESCE_PLACEHOLDERS)
}

/// Releases the placeholder (or allocation) that starts at `addr`.
pub fn release(addr: usize) -> SysResult<()> {
    free(addr, 0, MEM_RELEASE.0)
}

/// Commits pages of a reserved private allocation (zero-filled).
pub fn commit(addr: usize, size: usize, protect: PAGE_PROTECTION_FLAGS) -> SysResult<()> {
    alloc_at(addr, size, MEM_COMMIT, protect)
}

/// Decommits pages of a private allocation; their contents are discarded.
pub fn decommit(addr: usize, size: usize) -> SysResult<()> {
    free(addr, size, MEM_DECOMMIT.0)
}

/// Changes the protection of committed pages.
pub fn protect(addr: usize, size: usize, protect: PAGE_PROTECTION_FLAGS) -> SysResult<()> {
    let mut old = PAGE_PROTECTION_FLAGS(0);
    // SAFETY: Windows validates that the range is committed memory; a
    // protection change does not move or free memory.
    unsafe { VirtualProtect(addr as *const c_void, size, protect, &mut old) }.map_err(Errno::from)
}

/// What `VirtualQuery` reports for the region containing an address.
#[derive(Clone, Copy, Debug)]
pub struct Region {
    /// The start of the allocation it is part of.
    pub alloc: usize,
    pub base: usize,
    pub size: usize,
    pub state: VIRTUAL_ALLOCATION_TYPE,
    pub protect: PAGE_PROTECTION_FLAGS,
    /// `MEM_PRIVATE`, `MEM_MAPPED` or `MEM_IMAGE`.
    pub kind: PAGE_TYPE,
}

/// Copies `buf.len()` bytes of this process's memory at `addr` into `buf`
/// through the kernel, as Linux's `access_remote_vm` does for `/proc`
/// files; false when any of it is not readable (nothing is faulted).
pub fn read_own(addr: usize, buf: &mut [u8]) -> bool {
    use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows::Win32::System::Threading::GetCurrentProcess;
    if buf.is_empty() {
        return true;
    }
    // SAFETY: writes at most `buf.len()` bytes into `buf`; the kernel
    // validates the source range and fails the call when it is not
    // readable.
    addr != 0
        && unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                addr as *const c_void,
                buf.as_mut_ptr().cast(),
                buf.len(),
                None,
            )
        }
        .is_ok()
}

/// `VirtualQuery`, or `None` for an address outside the user address space.
pub fn query(addr: usize) -> Option<Region> {
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: `info` is a valid out buffer of the size passed.
    let n = unsafe {
        VirtualQuery(
            Some(addr as *const c_void),
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    (n != 0).then_some(Region {
        alloc: info.AllocationBase as usize,
        base: info.BaseAddress as usize,
        size: info.RegionSize,
        state: info.State,
        protect: info.Protect,
        kind: info.Type,
    })
}

fn alloc_at(
    addr: usize,
    size: usize,
    ty: VIRTUAL_ALLOCATION_TYPE,
    prot: PAGE_PROTECTION_FLAGS,
) -> SysResult<()> {
    // SAFETY: the range is reserved by lx (see the module documentation);
    // committing or replacing a placeholder does not affect other memory.
    let p = unsafe { VirtualAlloc2(None, Some(addr as *const c_void), size, ty, prot.0, None) };
    if p.is_null() {
        Err(last_error())
    } else {
        debug_assert_eq!(p as usize, addr);
        Ok(())
    }
}

fn free(addr: usize, size: usize, ty: u32) -> SysResult<()> {
    // SAFETY: the range is owned by lx (see the module documentation);
    // Windows rejects ranges that do not match the requested operation.
    unsafe { VirtualFree(addr as *mut c_void, size, VIRTUAL_FREE_TYPE(ty)) }.map_err(Errno::from)
}

/// The memory state of the process and the system, for crash reports.
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryState {
    /// Bytes committed by the process for itself.
    pub private: u64,
    /// What the process may still commit, and the system's commit limit.
    pub commit_available: u64,
    pub commit_limit: u64,
    /// Physical memory that is free, and all of it.
    pub physical_available: u64,
    pub physical: u64,
    /// The largest free range of addresses, below 4 GiB and anywhere.
    pub largest_free_low: u64,
    pub largest_free: u64,
}

pub fn memory_state() -> MemoryState {
    use windows::Win32::System::Memory::MEM_FREE;
    use windows::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::GetCurrentProcess;

    let mut s = MemoryState::default();
    let mut g = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: a writable structure with its size set.
    if unsafe { GlobalMemoryStatusEx(&mut g) }.is_ok() {
        s.commit_available = g.ullAvailPageFile;
        s.commit_limit = g.ullTotalPageFile;
        s.physical_available = g.ullAvailPhys;
        s.physical = g.ullTotalPhys;
    }
    let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of_val(&c) as u32;
    // SAFETY: the extended structure with its own size, which the function
    // accepts in place of the plain one.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        )
    };
    if ok.as_bool() {
        s.private = c.PrivateUsage as u64;
    }
    const LOW: u64 = 1 << 32;
    let mut at = 0u64;
    let mut m = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: queries the address space only.
    while unsafe { VirtualQuery(Some(at as *const c_void), &mut m, size_of_val(&m)) } != 0 {
        let (start, end) = (
            m.BaseAddress as u64,
            m.BaseAddress as u64 + m.RegionSize as u64,
        );
        if m.State == MEM_FREE {
            s.largest_free = s.largest_free.max(end - start);
            s.largest_free_low = s.largest_free_low.max(end.min(LOW).saturating_sub(start));
        }
        if end <= at {
            break;
        }
        at = end;
    }
    s
}

impl core::fmt::Display for MemoryState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let m = |b: u64| b >> 20;
        write!(
            f,
            "private {} MB, can commit {} of {} MB, physical {} of {} MB free, \
             largest free address range {} MB ({} MB below 4 GB)",
            m(self.private),
            m(self.commit_available),
            m(self.commit_limit),
            m(self.physical_available),
            m(self.physical),
            m(self.largest_free),
            m(self.largest_free_low)
        )
    }
}
