//! `mem::commit_new_mappings_at_once`, in a process of its own: it holds for
//! the whole process from then on.

use andruna_lx::errno::Errno;
use andruna_lx::linux::mman::*;
use andruna_lx::mem;
use windows::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};

const RW: u32 = PROT_READ | PROT_WRITE;
const ANON: u32 = MAP_PRIVATE | MAP_ANONYMOUS;
/// More than what is committed on first touch otherwise.
const LEN: usize = 8 << 20;

/// Whether Windows has memory for the page at `a`: a first touch of it
/// raises no exception.
fn committed(a: usize) -> bool {
    let mut m = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: a query of the address space.
    let n = unsafe { VirtualQuery(Some(a as *const _), &mut m, size_of_val(&m)) };
    n != 0 && m.State == MEM_COMMIT
}

fn whole(a: usize) -> [bool; 3] {
    [a, a + LEN / 2, a + LEN - 4096].map(committed)
}

fn map(at: usize, len: usize, prot: u32, flags: u32) -> Result<usize, Errno> {
    mem::mmap(at, len, prot, ANON | flags, -1, 0)
}

#[test]
fn new_mappings_have_their_memory_at_once() {
    andruna_lx::signal::install_handler();
    let before = map(0, LEN, RW, 0).unwrap();
    assert_eq!(whole(before), [false; 3], "on first touch");

    mem::commit_new_mappings_at_once();

    let a = map(0, LEN, RW, 0).unwrap();
    assert_eq!(whole(a), [true; 3]);
    // As Go's heap grows: a reservation, then parts of it made usable.
    let heap = map(0, 8 * LEN, PROT_NONE, 0).unwrap();
    assert!(!committed(heap), "a reservation costs nothing");
    assert_eq!(map(heap, LEN, RW, MAP_FIXED), Ok(heap));
    assert_eq!(whole(heap), [true; 3]);
    assert!(!committed(heap + LEN));

    // Not what the app asks to have without a reservation of memory, and
    // not more than there is: 32 TiB.
    let sparse = map(0, LEN, RW, MAP_NORESERVE).unwrap();
    assert_eq!(whole(sparse), [false; 3]);
    let huge = map(0, 32 << 40, RW, 0).unwrap();
    assert!(!committed(huge));
    // SAFETY: mapped read-write above.
    unsafe {
        for p in [before, sparse, huge + (16 << 40)] {
            (p as *mut u64).write_volatile(7);
            assert_eq!((p as *const u64).read_volatile(), 7);
        }
    }
    for (p, len) in [
        (before, LEN),
        (a, LEN),
        (heap, 8 * LEN),
        (sparse, LEN),
        (huge, 32 << 40),
    ] {
        mem::munmap(p, len).unwrap();
    }
}
