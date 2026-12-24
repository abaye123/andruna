# 0143 - Commit anonymous memory on first touch

**Status:** proposed, 2026-12-03

## Context
Linux overcommits: a private anonymous mapping is address space until a
page is touched. andruna-lx committed every writable private mapping when
it was created (`VirtualAlloc` with `MEM_COMMIT` over the whole range), so
ART's region space (twice the heap size, ADR 0140) and the other large
reservations of a process counted against the Windows commit limit at
once: 1.1 to 1.4 GB of commit per app process for a working set of 160 to
520 MB. On a PC with little RAM or a small page file that limits how many
apps run, and it kept the heap limits below a current phone's.

## Decision
andruna-lx (`crates/andruna-lx/src/mem/lazy.rs`) reserves *lazy* mappings
and commits their pages when they are first touched:

- **Which.** Private anonymous mappings of 1 MiB or more, and any made
  with `MAP_NORESERVE`. Smaller ones and file copies are committed when
  created, as before; so are mappings made with `MAP_STACK`,
  `MAP_GROWSDOWN`, `MAP_POPULATE` or `MAP_LOCKED`. Laziness is decided per
  mapping and survives `mprotect`, so a large `PROT_NONE` reservation
  opened in parts later (ART, allocators) stays uncommitted.
- **First touch.** The access violation handler finds the address in a
  table of lazy ranges, separate from the address-space table (the
  faulting thread may hold that lock), checks that the range's protection
  allows the access, commits the 256 KiB block around it (clipped to the
  range; the region size of ART's heap) with that protection, and retries
  the access. The linker's first
  vectored handler does this before the translator's and lx's signal
  handling. If Windows refuses the commit (commit limit), the fault is
  delivered as `SIGBUS` (`BUS_ADRERR`), as Linux raises it for a fault it
  cannot back; it is never retried silently.
- **Windows I/O.** Windows fails I/O on reserved pages (`ERROR_NOACCESS`)
  instead of faulting them in, so every guest buffer lx hands to Windows
  (`UserBuf`) has its lazy pages committed first.
- **Stacks.** Windows writes a fault's exception record onto the faulting
  thread's stack in kernel mode and cannot commit a page for it. The
  mapping a new thread's stack lies in (`clone`, the loader's own
  threads) and a signal stack (`sigaltstack`) are committed in full and
  stop being lazy.
- **The calls.** `mprotect` changes committed pages and records the
  protection for the rest; `munmap` and `MAP_FIXED` drop the lazy ranges;
  `madvise(MADV_DONTNEED/MADV_FREE)` decommits without recommitting, so
  the pages read as zero and are charged again only when touched;
  `mremap` keeps grown or moved memory lazy and copies only committed
  pages. There is no `fork` (threads share the table).

### Amendment, 2026-12-24: not after a library made with Go is loaded
A first touch raises an exception on the stack of the thread that touches,
and Windows writes its record below the stack pointer. Go's goroutines run on
stacks of a few KiB in the runtime's heap, which lx cannot tell from other
memory, and there the record overwrites what lies next to them
([ADR 0213](0213-raw-syscall-instructions-in-x86-64-app-code.md)). So once an
app loads an x86_64 library with a Go runtime, its new mappings are committed
when they are made, with two exceptions that stay as decided above: those with
`MAP_NORESERVE`, which Go does not make, and those Windows has too little
memory for. Go maps its heap in steps of 4 MiB as it grows, so this costs
little commit charge; reservations (`PROT_NONE`) still cost none. Mappings
from before the library was loaded are not changed.

## Consequences
- Commit charge follows use, as on Linux. Peak commit charge
  (`PeakPageFileUsage`) and peak working set of one process, window stage
  of the app sweep (`cargo xtask app-sweep --app
  org.secuso.privacyfriendlynotes --stage window --survive 30`), one app at
  a time on the development PC, heap 256m/192m (ADR 0140), release builds
  of the same commit with and without this change, sampled once a second:

  | | Notes app | system server |
  |---|---|---|
  | committed when mapped (3 runs) | 1164 MB (274 to 276) | 1133 MB (160) |
  | committed on first touch (5 runs) | 339 to 344 MB (275 to 279) | 247 to 248 MB (160) |

  About 820 MB (app) and 885 MB (system server) less commit per process;
  the working set is unchanged.
- A first touch costs an exception and a commit per block. The
  measurement test `first_touch_cost` (`cargo test -p andruna-lx --release
  --lib -- --ignored --nocapture first_touch_cost`: 256 MiB written page
  by page, discarded, written again, medians of 7) on the loaded
  development PC: committed when mapped 98 to 102 ms, on first touch 101
  to 108 ms with 256 KiB blocks (0 to 8 % slower); with 64 KiB blocks it
  was 20 to 28 % slower (95 to 116 ms against 122 to 150 ms), so the
  block is 256 KiB. That test does nothing but touch pages; the app's own
  times from process start to first frame (2.5 to 5.6 s after, 5.5 to
  10.9 s before) are dominated by the PC's load and show no slowdown.
- The heap limits of a current phone (512m/256m, ADR 0140) no longer cost
  commit charge up front; raising them is a separate decision.
- A guest that runs a thread on memory lx did not see become a stack
  (its own stack switching onto a lazy mapping) can end the process on its
  first fault there (not Go's, amendment above); thread stacks stay committed in full. An I/O buffer
  Windows cannot commit fails with `EFAULT` where Linux would kill the
  process for lack of memory. Recorded in `docs/plan/quality-debt.md`.
