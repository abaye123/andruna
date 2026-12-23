# Memory baseline per app process

Date 2026-12-04, main at `a0a9086`. Question: is the target of
[05-performance.md](../spec/05-performance.md) ("private memory per app
process beyond the app" under 60 MB: private working set after the first
frame, minus the app's Java heap and native allocations) reachable, and
why are we far from it today?

**Status of the fixes** (the numbers up to "Ranked fixes" are from before
them): fixes 1 and 4 are in place ([ADR 0171](../decisions/0171-shared-views-for-elf-segments.md)),
fix 3 is in place ([ADR 0173](../decisions/0173-boot-image-shared-pages.md)),
fix 5 is in place except for not reading `.symtab` at load. Fix 2
(graphics) is open. After fixes 1, 4 and 5 Editor was at 87.3 MiB of private
working set and Notally at 81.6; see the measurements at the end.

Short answer on 2026-12-04, before the fixes: each app costs about 150 MiB
of private working set,
of which about 14 MiB is the app's own heaps, so about **136 to 141 MiB
beyond the app**. Four items explain about 105 MiB of it, and each has a
known fix. With all four, the estimate is 55 to 65 MiB: the target is
reachable, but only with every fix below, and the graphics part is the
least certain.

## Setup

- Guest stages from the farm (`cargo xtask stage-dev`): framework and
  framework-java from run 47296395571 (`a0a9086`), the other stages from
  earlier main runs; framework boot image extension compiled
  (`stage-dev --boot-ext`); `andruna-services.jar` built locally.
- Release `andruna-sysd.exe`, `andruna-app.exe`, `andruna-elf.exe`
  (x86_64-pc-windows-gnullvm) from this branch.
- `cargo xtask app-sweep --stage window --survive 50` with Notally 6.2,
  2048 1.4.2 and Editor 1.98, each in its window (phone portrait), one
  after another, with `ANDRUNA_APP_ENV=ANDRUNA_MEMORY_MAPS=1`.
- A sampler (not checked in) took, 12 s and 42 s after each
  `andruna-app.exe` appeared (first frame is 2 to 5 s after start), the
  performance counters (`WorkingSet`, `WorkingSetPrivate`,
  `PrivateBytes`, GPU process memory) and ran
  `cargo xtask mem-regions` with the guest maps the process wrote.
- Machine: Core Ultra 7 258V (integrated GPU), 32 GB, Windows 11 build
  26300. **Not idle:** other agents were building (7 to 31 cargo, rustc
  and java processes during the samples, about 7 GB of RAM free), and
  another agent's Andruna instance was running; the sampler only read
  processes of this run's runtime folder. Load changes timing, not the
  page counts below, which were stable between the 12 s and 42 s samples
  (within 1 MiB except one Editor sample, see below).

### The tool

`cargo xtask mem-regions --pid <pid> [--guest-maps <file>] [--out <csv>]`
walks every committed region (`VirtualQueryEx`), asks `QueryWorkingSetEx`
for every page (in the working set, shareable, share count), names mapped
and image regions by file, marks Windows thread stacks (from the TEBs),
and splits regions by the guest's `/proc/self/maps`. andruna-app writes
those maps when `ANDRUNA_MEMORY_MAPS` is set and a request file
`andruna-maps-<pid>.req` appears in its data directory; lines in an ELF
object the linker loaded are named `[elf]<path>`. Output: one CSV row per
region piece, and a summary by category. Checked against `explorer.exe`:
145.9 MiB private by the tool, 149.5 MiB `WorkingSetPrivate` (the counter
also counts page-table and other pages the tool does not see).

## Numbers per process

MiB, sample 42 s after the process started (about 40 s after the first
frame). "Private WS" is `WorkingSetPrivate`; commit is `PrivateBytes`;
"GPU shared" is the counter `GPU Process Memory\Shared Usage` (system RAM
the integrated GPU uses for this process, not in the working set).

| Process | Working set | Private WS | Shareable WS | Commit | GPU shared |
| --- | ---: | ---: | ---: | ---: | ---: |
| Editor 1.98 | 255 | 149 | 106 | 307 | 32 |
| Notally 6.2 | 261 | 152 | 110 | 324 | 25 |
| 2048 1.4.2 | 257 | 144 | 113 | 316 | 27 |
| System server (no window) | 163 | 100 | 63 | 248 | 0 |
| andruna-sysd.exe (compositor) | 85 to 102 | 35 to 50 | - | 55 to 72 | 18 to 27 |

The shared working set (all of the shareable pages here had a share
count above one) is the boot image view (47 to 59 MiB), Windows and
graphics DLLs (37 to 40 MiB) and ICU and fonts (1 to 4 MiB): paid once
for all processes.

One exception to "stable": Editor grew from 152 to 176 MiB private between
16 s and 44 s in one run (a second run stayed flat); not investigated.
sysd's private working set grew from 35 to 49 MiB as task windows were
opened and closed and did not come back.

### Three apps at once: not measured

`app-sweep --keep-installed` still ends each app (sysd reports
`killed=true`) before it starts the next one, and Notally crashed once in
that run (exit `0xE0A00009`), so at no point were three apps open
together. The private working set is by definition not shared, so the
cost of N apps is the system server and sysd once plus N times the
per-app private set; the boot image and DLL pages are shared already (see
the share counts above). A harness that keeps several apps running is
still needed to confirm this and to see the compositor's growth.

## Where the private memory goes (Editor, private WS 150 MiB)

From `mem-regions` with the guest maps; Notally and 2048 within a few MiB
of each line except where noted.

| Category | Private | How it is backed | Shareable in principle? |
| --- | ---: | --- | --- |
| Host private: Rust and Windows heaps, lx tables, graphics driver | 66.6 | private | part: see below |
| ELF libraries, text (`r-x`) | 33.1 | private copies | **yes** (position-independent, never written) |
| ELF libraries, read-only and RELRO | 12.8 | private copies | read-only part yes; RELRO only at a fixed address |
| Boot image `.art` (written pages) | 15.5 | copy-on-write of the shared view | mostly; Android keeps about 3 MiB dirty |
| Malloc arenas (scudo) | 8.7 | anonymous | no (the app's own) |
| Java heap spaces | 5.0 | anonymous | no (the app's own) |
| ELF libraries, data and `.bss` | 2.2 | private | no |
| Windows and graphics DLLs, private pages | 3.5 | image | no (relocations, data) |
| Binder buffer, guest stacks, LinearAlloc, ART tables, host stacks | 3.4 | anonymous | no |
| App odex (Notally: 8.1, Editor: 0.6) | 0.6 | private copy of an executable mapping | **yes** |
| Total | 150.1 | | |

Detail:

- **ELF libraries: 48 MiB, all copies.** Every page of every guest `.so`
  is Windows private memory. Largest: libhwui 14.6, libart 12.0,
  libicui18n 2.9, libandroid_runtime 2.3, libicuuc 2.0, libcrypto 1.9,
  libgui, libc++ and libjavacore 1.3 each. The same 48 MiB is in the
  system server, so it is copied once per process. Cause: the linker maps
  each segment read-write at a fixed address inside the object's
  reservation and lx makes a section view only when address and file
  offset agree modulo 64 KiB, which ELF segments (4 KiB aligned) rarely
  do; otherwise it fills private memory from the file
  (crates/andruna-linker/src/image.rs, crates/andruna-lx/src/mem/file.rs).
  Text is not relocated (no text relocations), so these pages are
  identical in every process.
- **Boot image: shared, as designed.** sysd maps one section at
  `0x60000000` (`boot_image_ready ... size=182714368`), and 47 to 59 MiB
  of it is in the working set with a share count above one. Not copied,
  not relocated per process. What is private is 15.5 MiB of the `.art`
  images (`rw-p`, `PAGE_WRITECOPY` turned `PAGE_READWRITE`): pages the
  runtime wrote (class initialisation, dex cache and hash table updates,
  GC marking). On Android these writes happen once in zygote before fork;
  the ART guide's system server sample has about 3 MiB of the boot `.art`
  private dirty.
- **Host private: 66.6 MiB in an app with a window, 28.1 MiB in the
  system server.** The difference, about 38 MiB, comes with the window:
  ANGLE, the D3D11 driver and the surface. Of it, one allocation of 14.3
  MiB is write-combined (`PAGE_READWRITE | PAGE_WRITECOMBINE`), which only
  the graphics driver makes. The remaining 28 MiB common to both processes
  is not broken down yet (lx's tables, Rust heaps, the Windows heap of
  andruna-app). Next step there: per-heap counters inside andruna-app.
- **App odex.** Notally's 8.1 MiB of compiled code is a private copy: lx
  makes a non-executable view into copies when it is made executable. It
  grows with the app's compiled code.
- **ICU data and fonts:** mapped views, shared, under 1 MiB private.
  ICU is not copied.
- **JIT code cache, thread stacks:** committed (32 and 25 MiB of commit)
  but under 1 MiB in the working set after lazy commit.
- **Commit (300 to 320 MiB per app)** is mostly the boot image view (230
  MiB of committed view, charged as the section's commit once), the JIT
  cache and stacks reserved and committed whole, and the DLLs' commit.

## Host private memory broken down (fix 5)

Date 2026-12-05, main at `a19ad72`, same setup and tool as above (Editor
1.98 in its window, `--survive 60`; boot image extension compiled). Two
measurement aids were added to andruna-app for this:

- `andruna-heap-<pid>.txt`, written with the maps on each request: one
  line per Windows heap of the process (committed, uncommitted, bytes in
  use and blocks in use, from `HeapWalk`).
- With `ANDRUNA_MEMORY_SITES=1` as well, the live Rust heap by allocation
  site: andruna-app's global allocator records the call stack of every
  allocation (crates/andruna-app/src/alloc_sites.rs); the report lists
  sites by live bytes, frames as `andruna-app.exe+0x...` for
  `llvm-symbolizer`. Off by default; with it off the allocator is the
  system allocator plus one atomic load per call. With it on every block
  carries 16 more bytes, so the counters below come from runs without it
  and the owners from a run with it.

Cost of the wrapper as shipped (variable unset), measured with the
ignored test `alloc_sites::tests::alloc_cost_with_tracking_off` (release,
10 million allocate-free pairs of 32 bytes, best of five interleaved
rounds): System 21.9 to 22.5 ns per pair, the wrapper 21.7 to 22.2 ns, a
difference of -0.1 to -0.3 ns in three runs. Not measurable, so the
wrapper ships in release builds without a cargo feature.

MiB, 42 s after start:

| | System server | Editor (window) |
| --- | ---: | ---: |
| Private WS (counter) | 100.5 | 148.2 |
| Host private (`mem-regions`) | 28.2 | 64.7 |
| Windows process heap: committed | 32.8 | 58.7 |
| Windows process heap: in use (blocks) | 26.0 (218,715) | 47.1 (252,387) |
| Other Windows heaps, committed | 2.2 | 2.2 |
| Live Rust heap (all of andruna-app's Rust code) | 24.6 | 25.0 |

Owners of the live Rust heap (from the allocation sites):

| Owner | System server | Editor |
| --- | ---: | ---: |
| andruna-linker: `.symtab` function symbols read for every loaded object (`debug::read_symtab`, kept in `Object.local_symbols`) | 13.1 (106,671 blocks) | 13.1 |
| andruna-linker: a second copy of the same symbols in the crash report's ranges (`debug::register` clones `local_symbols`) | 10.6 (106,769 blocks) | 10.6 |
| andruna-linker: everything else (objects, headers, lx's address space and names as called from the linker) | 0.6 | 0.6 |
| andruna-app, andruna-lx (fd table, properties, signals, fs), andruna-gles, andruna-media, andruna-ipc together | under 0.3 | about 0.6 |

Findings:

- **The 28 MiB is the loader's symbol tables, kept twice.** About 24
  MiB of the system server's 28 MiB of host private memory is the
  `.symtab` function symbols of every guest library: one `String` per
  symbol (about 107,000 per copy), once in the object and once more in
  the crash handler's ranges. The rest of the Windows heap's committed
  size (32.8 MiB committed for 26.0 MiB in use) is the heap's own
  overhead on 218,000 small blocks.
- **lx and andruna-app are not where the memory goes.** lx's address
  space, names, fd table (grown on demand, no preallocation), properties
  and signal tables, and andruna-app's own state are together under 1
  MiB of the Rust heap. Thread stacks are reserved and committed but
  under 1 MiB in the working set (see above). Nothing there is worth
  trimming.
- **Editor's extra 36 MiB is not Rust.** Its process heap has about 22
  MiB more in use than the Rust heap explains: allocations of ANGLE, the
  D3D11 driver and the C runtime through the process heap, plus the
  write-combined driver allocation seen above. That belongs to fix 2.

### What was changed, before and after

In andruna-linker (debug.rs; linker.rs `protect_and_register` and the
object's initializer; object.rs):

1. One copy: `protect_and_register` moves `local_symbols` into
   `debug::register` (`std::mem::take`) instead of cloning it; nothing
   else reads them.
2. Compact storage: `debug::Symbols` keeps one string table per object
   and a 24-byte `(start, size, name offset, length)` record per symbol,
   sorted as the old `(start, size, name)` list was, instead of a
   `String` per symbol.

Crash reports are unchanged in content: the frame lookup answers as the
old sorted list did (unit test
`compact_symbols_answer_as_the_sorted_list_did`, which compares both on
overlapping, equal-start and size-zero symbols), and a real guest object
loaded by the production loader still has its `static` function named in
the frame the crash report prints (`tests/guest.rs`,
`crash_report_frames_name_local_symbols`).

Same setup, MiB, 42 s after start, one app at a time; before is main at
`a19ad72` with the measurement aids, after is this change:

| | System server before | after | Editor before | after |
| --- | ---: | ---: | ---: | ---: |
| Private WS (counter) | 100.5 | 83.7 | 148.2 | 131.9 |
| Host private (`mem-regions`) | 28.2 | 11.4 | 64.7 | 48.2 |
| Windows process heap: committed | 32.8 | 12.3 | 58.7 | 38.2 |
| Windows process heap: blocks in use | 218,715 | 5,475 | 252,387 | 38,997 |
| Live Rust heap | 24.6 | 10.0 | 25.0 | 10.4 |
| of it, `.symtab` symbols | 23.7 | 9.0 | 23.7 | 9.0 |

Saving: 16.8 MiB of private working set in the system server and 16.3
MiB in Editor, per process. The symbols now take 9.0 MiB (6.5 MiB of
names, 2.4 MiB of records) in about 100 blocks.

### Not done: not reading `.symtab` at load (the maintainer's decision)

The remaining 9 MiB per process could go too, by not reading `.symtab`
at load. The trade-off:

- For: about 9 MiB of private memory per process and the time to read
  every library's symbol table at load. A crash report already carries,
  for every frame, the object's file, build id and offset, and
  `cargo xtask symbolize` resolves those to function, file and line with
  the symbol archive of the build (ADR 0043), even for stripped files.
- Against: the report written in the field would no longer name the
  function of a guest frame (`libfoo.so+0x1234 (bar+0x10)` becomes
  `libfoo.so+0x1234`). Reading a report without the symbol archive (a
  user's log, a quick look at standard error) gets harder, and a build
  without an archive cannot be resolved at all.
- Middle ways: read `.symtab` lazily in the crash handler (it runs once,
  at the end of the process, but then reads files from a fault handler);
  or keep only symbols of the libraries most often in crash reports.

## Ranked fixes

Savings are per app process (and per system server), private working set,
estimated from the measured categories.

| # | Fix | Saving | Effort | Where |
| --- | --- | ---: | --- | --- |
| 1 | Map ELF text and read-only segments as shared file views: place each object so that its segments' address and file offset agree modulo 64 KiB (or build guest libraries with 64 KiB `max-page-size`), map text read-execute from a section created with execute access, and never through a read-write copy | 40 to 45 | medium (linker and lx; libraries' alignment in the farm) | andruna-linker image.rs, lx mem/file.rs, farm build flags |
| 2 | Graphics in the app process: find and cut the 38 MiB that comes with a window (driver staging and write-combined buffers, swap chain count and size, ANGLE caches; one D3D11 device per process) | 15 to 25 (uncertain) | medium to high; needs a D3D11 and ANGLE breakdown first | andruna-gles, ANGLE configuration, compositor |
| 3 | Keep boot image `.art` pages clean (design and measurements: [ADR 0173](../decisions/0173-boot-image-shared-pages.md); 13.1 of the 15.6 MiB is ART's start-up fixup of the boot ArtMethods) | 10 to 12 | high | sysd boot image, ART patches |
| 4 | Executable views for compiled app code (odex) and JIT-free framework: open with execute access and map `PAGE_EXECUTE_WRITECOPY` from the start, instead of converting a view to copies | 1 to 8 (grows with the app) | low | lx mem/file.rs |
| 5 | Broken down (see above): 24 MiB of the 28 was andruna-linker's `.symtab` symbols, kept twice. Done: one compact copy (measured 16.3 to 16.8). Open: not reading `.symtab` at load, a further 9 (maintainer's decision) | 16.3 to 16.8 done, 9 more possible | low | andruna-linker debug.rs, linker.rs, object.rs |

Arithmetic for Editor: 136 MiB beyond the app (150.1 minus 5.0 Java heap
and 8.7 scudo); minus 42 (fix 1), 20 (fix 2), 11 (fix 3) and 1 to 8
(fix 4) gives 55 to 62 MiB. Fix 1 alone brings it to about 94 MiB, and
also takes 42 MiB off the system server.

The 60 MB target is reachable, but only with fixes 1 to 3 all done; fix 5
is the margin. Fixes 1 and 4 belong to the current performance work
(phase 6) and are low-risk; fix 3 is architecture (warm processes, ADR
0035) and needs a decision.

## Fixes 1 and 4: measured (2026-12-04)

[ADR 0171](../decisions/0171-shared-views-for-elf-segments.md), branch
`p6-memory-shared-views`. Same setup as above (window stage, sample 40 to
45 s after start, `mem-regions` with the guest maps), one run each, with
the farm's guest libraries as they are (linked for 4 KiB pages). Before:
main at `ea5c31a`; after: the branch's andruna-sysd, andruna-app and
andruna-elf.

| Process | Private WS before | After | Saved |
| --- | ---: | ---: | ---: |
| Editor 1.98 | 148.9 | 115.3 | 33.6 |
| Notally 6.2 | 151.4 | 111.9 | 39.5 |
| System server (no window) | 100.7 | 68.2 | 32.5 |

Where it comes from (Editor, private MiB; the other processes within
0.5 MiB except Notally's odex):

| Part | Before | After |
| --- | ---: | ---: |
| ELF text (`r-x`) | 33.1 | 1.8 (copied heads of segments sharing a 64 KiB block) |
| ELF read-only and RELRO (`r--`) | 12.8 | 12.1 |
| ELF data and `.bss` | 2.2 | 2.0 |
| App odex (Notally) | 8.1 | under 0.1 |
| App odex (Editor) | 0.6 | under 0.1 |

- Text is a view of the file in every process, shared (`r-x`, from a
  section with execute access): 31 MiB per process.
- Read-only data and RELRO stay private copies with 4 KiB libraries:
  with lld's layout only one class of segments can agree with the file
  modulo 64 KiB, and the linker aligns the code (6.3 MiB in libraries
  opened by guest path, 5.8 MiB in those opened by Windows handle, which
  lx names `[elf]`). How much of the 12.1 MiB is RELRO, which relocation
  writes and which stays private by design, was not split out. The
  read-only part becomes shared once the guest libraries are linked with
  `-z max-page-size=65536` (`aosp/cmake/toolchain-android-elf.cmake`,
  from this change); measured below.
- Compiled app code: ART maps the odex without execute and then makes it
  executable; that was a copy, now it stays a view (fix 4). Notally's 8.1
  MiB is gone; Editor's 0.6 MiB too.
- Apps' own native libraries (4 KiB or 16 KiB alignment) get the same
  treatment as the farm's 4 KiB libraries: their code is shared.

### With the guest libraries linked for 64 KiB pages (2026-12-06)

Farm runs 47337077981 and 47582251244 (branch at `f9f74a4f`, which also
includes fix 5 from main); one run, same setup. Every `PT_LOAD` segment
of the farm's libraries is 64 KiB aligned, so each is a view.

| Process | Private WS | ELF libraries, private |
| --- | ---: | ---: |
| Editor 1.98 | 87.3 | 3.4 |
| Notally 6.2 | 81.6 | 3.4 |
| System server (no window) | 39.7 | 3.4 |

- ELF libraries: 15.6 MiB private per process with 4 KiB libraries,
  3.4 MiB with 64 KiB ones: read-only data is shared now. What stays
  private is RELRO pages relocation wrote (1.3 MiB, copy-on-write pages
  of the view), `.data` and `.bss` (2.0 MiB) and code under 0.1 MiB.
- The rest of the drop from the 4 KiB numbers above is fix 5 (host
  private memory, from main): about 16 MiB per process (Editor 65.6 to
  49.8 MiB of host private, system server 28.7 to 12.0). The two are
  not separated in the totals, only in the categories.
- Against main before fixes 1, 4 and 5 (148.9, 151.4 and 100.7 MiB):
  Editor 61.6 MiB less, Notally 69.8, system server 61.0.

## Fix 3: measured (2026-12-06)

### First attempt: `.vdex` files after the images

[ADR 0173](../decisions/0173-boot-image-shared-pages.md) option 2, branch
`land/boot-image` (`a6d85f91`, farm run 47625412477). Window stage,
`--survive 60`, framework boot image extension compiled
(`stage-dev --boot-ext`), `boot-image-writes` 30 s after the app's host
started, one run each. Before: the branch's andruna-sysd and andruna-app
with main's farm outputs (`75f2ca0f`, libart without ART patch 0007, so
sysd builds the view as on main). After: the branch's farm outputs.

Boot image private pages, MiB:

| Process | Before | After |
| --- | ---: | ---: |
| Notally 6.2 | 15.60 | 15.65 |
| 2048 1.4.2 | 15.46 | 15.46 |
| Editor 1.98 | 15.58 | 15.66 |
| System server | 14.41 to 14.43 | 14.41 to 14.43 |

No change: `ArtMethod.data_` is still the majority on 3,357 pages
(747,799 changed words) in every app. sysd fixes the view up
(`boot_image_fixed` for all ten images), but the `.vdex` files ART keeps
are not at their place in the view:

- ART reserves the 64 MiB after the boot image for its non-moving space
  (`0x6ae40000` to `0x6ee40000`, an anonymous `MAP_FIXED` mapping) before
  it opens the `.vdex` files it keeps, and the view had placed the
  `.vdex` files exactly there. A diagnostic print in lx showed each
  `.vdex` placed and unmapped once (the validation in `BootImageLayout`),
  then the reservation, then the second open refused. The guest maps
  show the `.vdex` files outside the view and the non-moving space where
  the view had placed them.
- After an `rw-p` `.vdex` mapping is unmapped, lx kept its pages marked
  not pristine, so a later mapping could not be placed there either.

ART patch 0007 then finds every `data_` outside the dex files, reads the
code item offset from the image file for each method and writes it.

Time to first frame (app sweep, window stage, `--survive 5`, five runs
each, the three apps in one sweep), ms:

| App | Before (median, range) | After (median, range) |
| --- | --- | --- |
| Notally | 780 (601 to 4730) | 1405 (1305 to 1436) |
| 2048 | 647 (626 to 1077) | 1323 (1222 to 3934) |
| Editor | 2467 (1646 to 4899) | 4910 (3916 to 9033) |

The start-up is about 0.6 to 2.4 s slower, consistent with one `pread`
of the image file per boot image method in the patch's fallback; it was
not profiled. The before and after runs were not interleaved.

### The fix: `.vdex` files below the image base

The `.vdex` files go below the image base, lx marks an unmapped
copy-on-write run pristine again when Windows still reports all its
pages as copy-on-write, and ART patch 0007 reads each image's ArtMethods
section once. Branch `land/boot-image` at `f6a88cae` (farm run
47633494143), same setup as above. Before and after ran on the same
staged `out/` and binaries, one after the other, with only libart.so
swapped: main's (farm run 47337077981, without patch 0007, so sysd builds
the view as on main) for before, the branch's for after. The guest maps
show the ten `.vdex` files at their place in the view (`0x5c810000` to
`0x5fff4000`).

Boot image private pages, MiB (one run each, before and after
interleaved):

| Process | Before | After |
| --- | ---: | ---: |
| Notally 6.2 | 15.60 | 5.98 |
| 2048 1.4.2 | 15.46 | 5.82 |
| Editor 1.98 | 15.58 | 5.96 |
| System server | 14.41 to 14.43 | 4.37 to 4.39 |

About 9.6 MiB less per app and 10.0 MiB less for the system server. Of
what stays in 2048 (5.82 MiB): ArtMethods 3.46 (the framework image 341
pages instead of 2,632; the core images about as before), class static
fields 1.27, `Class.name_` 0.48, other `Class` fields 0.36. The tool
compares with the image file, not with the fixed-up view, so the
ArtMethods pages are listed under `data_` whatever else was written on
them; what ART still writes there (for example entry points when a class
is initialised) was not broken down.

Time to first frame (app sweep, window stage, `--survive 5`, the three
apps in one sweep, five rounds, each round before then after), ms:

| App | Before (median, range) | After (median, range) |
| --- | --- | --- |
| Notally | 865 (848 to 1356) | 884 (533 to 1360) |
| 2048 | 675 (602 to 1156) | 656 (600 to 948) |
| Editor | 1551 (1466 to 2406) | 1570 (1464 to 1592) |

No difference beyond the run-to-run spread. Every run reached the first
frame and survived.

## Comparison with Android

Android does not publish a reference number for a simple app, and the
measures differ (PSS divides shared pages between processes; Windows'
private working set does not count them at all). Public samples:

- The memory guide's `dumpsys meminfo` sample of an app under memory
  pressure: TOTAL PSS 33 MB, TOTAL RSS 168 MB, most of its heaps in ZRAM
  ([Quick assessment tools](https://developer.android.com/topic/performance/memory/guide/tools-overview)).
  Its "System" line (31.8 MB of PSS) is the share of zygote's boot image
  and libraries, which on Andruna is the shared working set.
- The ART memory mapping guide's system server: boot `.art` private dirty
  3.2 MB, total private dirty 191 MB
  ([Analyzing ART memory mappings](https://android.googlesource.com/platform/art/+/4e35a8f689/MEMORY_MAPPING_GUIDE.md)).

The difference that matters: on Android, libraries and the boot image are
mapped from zygote before fork, so the libraries' text and the boot image
pages written during preloading are shared by every app. Andruna shares
the boot image view but copies every library and re-dirties the `.art`
pages in each process; these two are 57 to 60 MiB of the gap.

## Reproducing

```
cargo xtask stage-dev
cargo xtask stage-dev --no-fetch --no-services --boot-ext
cargo build -p andruna-sysd -p andruna-app --release --target x86_64-pc-windows-gnullvm
cargo build -p andruna-linker --bin andruna-elf --release --target x86_64-pc-windows-gnullvm
set ANDRUNA_APP_ENV=ANDRUNA_MEMORY_MAPS=1
cargo xtask app-sweep --stage window --survive 50 --out out/app-sweep-mem --app com.omgodse.notally --app org.secuso.privacyfriendly2048 --app org.billthefarmer.editor
```

While an app runs: create `andruna-maps-<pid>.req` in
`out/app-sweep-mem/root/data/<package>`, wait for
`andruna-maps-<pid>.txt`, then
`cargo xtask mem-regions --pid <pid> --guest-maps <that file> --out <csv>`.
