//! Copies of `pNext` chains with some structures changed or left out.
//!
//! An app's structures are const: what the driver must see differently is
//! changed in a copy. The sizes come from the registry
//! ([`crate::vk::SIZES`]). A structure this registry does not know cannot
//! be copied: the chain then ends in the app's own structures from there.

use std::ffi::c_void;

use crate::vk::{Chained, SIZES, VkBaseInStructure};

/// What to do with a structure of the chain.
#[derive(PartialEq, Eq)]
pub enum Keep {
    Yes,
    No,
}

/// A copied chain; the driver may read it while this lives.
#[derive(Default)]
pub struct Chain {
    /// The structures, in 8-byte units for their alignment.
    nodes: Vec<Box<[u64]>>,
    head: *const c_void,
}

impl Chain {
    /// The first structure (null when there is none).
    pub fn head(&self) -> *const c_void {
        self.head
    }

    /// The copied `T`, to be changed.
    pub fn find_mut<T: Chained>(&mut self) -> Option<&mut T> {
        self.nodes
            .iter_mut()
            // SAFETY: the copies are whole chain structures of this chain.
            .find_map(|n| unsafe { cast_mut::<T>(n.as_mut_ptr().cast()) })
    }
}

fn size_of_type(ty: i32) -> Option<usize> {
    SIZES
        .binary_search_by_key(&ty, |e| e.0)
        .ok()
        .map(|i| SIZES[i].1 as usize)
}

/// The structure at `p` as a `T` if it is one.
///
/// # Safety
///
/// `p` is a live chain structure.
pub unsafe fn cast<'a, T: Chained>(p: *const c_void) -> Option<&'a T> {
    // SAFETY: every chain structure starts with its type (the caller's
    // contract), and that type fixes its layout.
    unsafe { ((*p.cast::<VkBaseInStructure>()).s_type == T::TYPE).then(|| &*p.cast::<T>()) }
}

/// [`cast`] for a structure of a copied chain that is to be changed.
///
/// # Safety
///
/// `p` is a live, exclusively owned chain structure.
pub unsafe fn cast_mut<'a, T: Chained>(p: *mut c_void) -> Option<&'a mut T> {
    // SAFETY: as in `cast`.
    unsafe { ((*p.cast::<VkBaseInStructure>()).s_type == T::TYPE).then(|| &mut *p.cast::<T>()) }
}

/// The first `T` of a chain.
///
/// # Safety
///
/// `p` is null or a valid chain.
pub unsafe fn find<'a, T: Chained>(mut p: *const c_void) -> Option<&'a T> {
    while !p.is_null() {
        // SAFETY: a live structure of the chain (the caller's contract).
        unsafe {
            if let Some(t) = cast::<T>(p) {
                return Some(t);
            }
            p = (*p.cast::<VkBaseInStructure>()).p_next.cast();
        }
    }
    None
}

/// Copies the chain at `p`; `edit` may change each copied structure (its
/// `pNext` is set afterwards) and says whether it stays.
///
/// # Safety
///
/// `p` is null or a valid chain.
pub unsafe fn copy(mut p: *const c_void, mut edit: impl FnMut(*mut c_void) -> Keep) -> Chain {
    let mut c = Chain::default();
    let link = |c: &mut Chain, to: *const c_void| match c.nodes.last_mut() {
        None => c.head = to,
        Some(n) => {
            // SAFETY: a copied structure, which starts with a
            // VkBaseInStructure (at least 16 bytes).
            unsafe { (*n.as_mut_ptr().cast::<VkBaseInStructure>()).p_next = to.cast() }
        }
    };
    while !p.is_null() {
        // SAFETY: a live structure of the chain (the caller's contract).
        let base = unsafe { *p.cast::<VkBaseInStructure>() };
        let Some(size) = size_of_type(base.s_type) else {
            if crate::tracing() {
                crate::log(format_args!("unknown structure {} in a chain", base.s_type));
            }
            link(&mut c, p);
            return c;
        };
        let mut n = vec![0u64; size.div_ceil(8)].into_boxed_slice();
        // SAFETY: the structure has the registry's size; the copy has room.
        unsafe { std::ptr::copy_nonoverlapping(p.cast::<u8>(), n.as_mut_ptr().cast(), size) };
        if edit(n.as_mut_ptr().cast()) == Keep::Yes {
            let at = n.as_ptr().cast();
            link(&mut c, at);
            c.nodes.push(n);
        }
        p = base.p_next.cast();
    }
    link(&mut c, std::ptr::null());
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vk::*;

    fn dedicated(image: u64, next: *const c_void) -> VkMemoryDedicatedAllocateInfo {
        VkMemoryDedicatedAllocateInfo {
            s_type: VkMemoryDedicatedAllocateInfo::TYPE,
            p_next: next,
            image,
            buffer: 0,
        }
    }

    fn images(mut p: *const c_void) -> Vec<u64> {
        let mut v = vec![];
        while !p.is_null() {
            // SAFETY: the test's chains hold only this structure.
            unsafe {
                let d = &*p.cast::<VkMemoryDedicatedAllocateInfo>();
                v.push(d.image);
                p = d.p_next;
            }
        }
        v
    }

    #[test]
    fn sizes_are_sorted_by_type() {
        assert!(SIZES.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn copies_change_and_drop_structures_and_leave_the_original() {
        let c = dedicated(3, std::ptr::null());
        let b = dedicated(2, (&raw const c).cast());
        let a = dedicated(1, (&raw const b).cast());
        let p = (&raw const a).cast();
        for (gone, want) in [
            (0, vec![10, 20, 30]),
            (1, vec![20, 30]),
            (2, vec![10, 30]),
            (3, vec![10, 20]),
        ] {
            // SAFETY: a valid chain.
            let out = unsafe {
                copy(p, |n| {
                    let d = cast_mut::<VkMemoryDedicatedAllocateInfo>(n).unwrap();
                    let keep = d.image != gone;
                    d.image *= 10;
                    if keep { Keep::Yes } else { Keep::No }
                })
            };
            assert_eq!(images(out.head()), want);
        }
        assert_eq!(images(p), [1, 2, 3]);
        // SAFETY: valid chains, one of them empty.
        unsafe {
            assert!(copy(std::ptr::null(), |_| Keep::Yes).head().is_null());
            assert!(copy(p, |_| Keep::No).head().is_null());
            assert!(find::<VkSubmitInfo>(p).is_none());
            assert_eq!(find::<VkMemoryDedicatedAllocateInfo>(p).unwrap().image, 1);
        }
    }

    #[test]
    fn an_unknown_structure_ends_the_copy() {
        let mut b = dedicated(2, std::ptr::null());
        b.s_type = 0x7FFF_FFFF;
        let a = dedicated(1, (&raw const b).cast());
        // SAFETY: a valid chain.
        let out = unsafe { copy((&raw const a).cast(), |_| Keep::Yes) };
        // SAFETY: the copy's first structure.
        let first = unsafe { &*out.head().cast::<VkMemoryDedicatedAllocateInfo>() };
        assert_eq!(first.p_next, (&raw const b).cast());
    }
}
