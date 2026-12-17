# 0216 - arm64 code made at run time, and instructions emulated one at a time

**Status:** accepted, 2026-12-13, by the maintainer. Amends
[ADR 0118](0118-arm64-translation-architecture.md).

## Context
ADR 0118 registers guest arm64 code only where the loader maps a library's
executable segments. Code an app writes at run time (a JIT compiler, a
game engine's scripting, a packer that decrypts or unpacks itself) lives in
anonymous memory, or in a library's own pages made executable again; the
translator did not know it was code, treated a jump there as a call to an
x64 function, and the process crashed. Worse, the guest's `mprotect` with
`PROT_EXEC` reached andruna-lx unchanged and made those pages executable
for the x64 processor, so x64 code calling into them ran arm64 bytes as
x64 instead of faulting into the translator. Nothing dropped translations
when such memory was unmapped or rewritten, except the guest's own cache
maintenance (`ic ivau`).

Two smaller gaps had the same effect, a crash on code Linux runs: the
pinned dynarmic has no ARMv8.1 LSE atomics (code built for armv8.1-a or
later uses them without asking `AT_HWCAP`), and no `mrs` of the ID
registers, which Linux emulates for EL0 and announces with `HWCAP_CPUID`
on every arm64 CPU.

## Decision
- **The guest's memory calls describe its code.** `mmap`, `mmap64`,
  `mprotect`, `pkey_mprotect`, `munmap`, `mremap` and `madvise` from guest
  code are overrides, and the same calls through `syscall()` and `svc #0`
  are handled in the system call table. `PROT_EXEC` makes the pages guest
  code; taking it away (the write half of a W^X flip), unmapping, mapping
  over, or moving them takes them out (`mremap` moves the code with the
  mapping); every such change drops the translations of the range in every
  thread's JIT, and so does `madvise` that discards pages of code. Code
  changed in place in writable and executable memory is dropped by the
  guest's `ic ivau`, as the architecture requires.
- **The host never gets `PROT_EXEC` from guest code.** It gets the same
  protection without execute (and readable, for the JIT), as for the
  libraries the loader maps, so x64 calls into run-time code fault into
  the translator. `/proc/self/maps` therefore shows such pages without
  `x`, as it already did for translated libraries (quality debt).
- **The registry holds ranges that can be split.** Code ranges never
  overlap; registering replaces what was there; a range made executable
  inside a loaded library is named after it, else `anonymous`; offsets in
  traces count from the library's first page.
- **Instructions dynarmic lacks are emulated in its interpreter fallback**,
  without leaving the JIT: the LSE atomics (CAS, CASP, the LD<op> family
  and its ST<op> aliases, SWP) as compare-and-swap loops on the host,
  sequentially consistent; a misaligned one raises SIGBUS (`BUS_ADRALN`),
  as without LSE2. LDAPR as a load (x86 loads are acquire loads). `mrs` of
  MIDR_EL1, MPIDR_EL1, REVIDR_EL1 and the ID_AA64* registers, with the
  values Linux gives EL0 for a CPU with exactly the features `AT_HWCAP`
  reports (MIDR: implementer 0, reserved for software use), and of
  CNTVCT_EL0. Anything else stays SIGILL.
- **`AT_HWCAP` stays honest.** It adds CPUID, which is now true. It does
  not yet report ATOMICS or LRCPC, so code that asks (compiler-rt's
  outline atomics) keeps the LDXR/STXR path it took before; reporting
  them is a separate, measured decision (see Consequences). The ID
  registers say the same (ID_AA64ISAR0 Atomic 0).
- **The raw system call table** covers every call of lx's arm64 numbering
  (a test checks it), with `struct stat`, `struct epoll_event`, open flags
  and `rt_sigaction` converted; unknown calls, `clone`, `execve` and
  `rt_sigreturn` fail with ENOSYS, as on a kernel without them.

## Consequences
- JIT engines and self-unpacking libraries run translated; their code is
  retranslated after each change the guest makes visible.
- Each W^X flip halts every JIT thread once (dynarmic's invalidation);
  a JIT that flips per function pays that, as it pays a TLB shootdown on
  Linux.
- An emulated LSE instruction costs a callback from the JIT. Measured
  with `benchmark_emulated_atomics` (one thread, release build): 34 to
  72 ns per `ldaddal`, against 513 to 528 ns per LDAXR/STLXR loop, whose
  exclusive monitor the JIT emulates under a global lock. Reporting
  ATOMICS could therefore make outline atomics faster; it is left for a
  decision with app measurements. Code without these instructions is
  unchanged.
- Memory released by x64 code (`free` of a guest's `mprotect`ed heap
  block) does not unregister code; a later guest mapping of the range
  does (quality debt).

## Amendment of 2026-12-18: x64 code stays x64 code
Report #110 (`com.dreame.smartlife`): an arm64 library called `mprotect`
with `PROT_EXEC` on a page of libart.so's text (x64 code, found with
`dlsym`). The rule above registered the page as guest code and took
execute from the host, so libart's next call into it (`FindClass`
making a local reference) faulted into the translator, which ran
`push rbp; mov rbp, rsp` as the arm64 word `0xe5894855` and raised
SIGILL. A guest `mprotect` (libc, `syscall()` or `svc`) now goes to the
host in pieces: pages the host executes now, and pages of x64 code the
guest took execute from before (until unmapped or mapped over), get the
protection as asked, execute included, and are never registered; the
rest follows the rule above. The SIGILL report names the object when
registered code lies in one that is no arm64 module, and a guest fault
report gives the host's view of the page.
