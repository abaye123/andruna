//! Windows calls of the stack overflow handling ([`crate::stack`]).

use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

/// Commits `size` bytes of zeroed memory of their own ([`super::mem::release`]
/// frees them). Not from a heap: the thread may hold a heap's lock.
pub fn allocate(size: usize) -> Option<usize> {
    // SAFETY: a new allocation, which touches no existing memory.
    let p = unsafe { VirtualAlloc(None, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    (!p.is_null()).then_some(p as usize)
}
