# 0232 - A native stack overflow reaches the guest's signal handler

**Status:** accepted, 2026-12-20, by the maintainer

## Context
When native code exhausts a thread's stack, Linux runs the `SIGSEGV` handler
on the alternate signal stack. Crash reporters and language runtimes rely on
it. In Andruna the process ended with `STATUS_ACCESS_VIOLATION`, without a
handler and without a report.

Windows writes an exception's context record (1.8 KiB with AVX, 11.7 KiB
with AMX, ADR 0205; 1.3 KiB on arm64 with SVE) below the stack pointer of the faulting code, and runs
the handlers below that. The guard under a guest stack was `PROT_NONE`
memory, so there was no place for the record, and Windows ends such a
process. Experiments on Windows 11 x64 (build 26300) showed this, and how
the kernel treats `PAGE_GUARD` pages at the end of a stack that the TEB
describes.

## Decision
- The guard below a guest stack (the `PROT_NONE` pages directly under it, at
  most 64 KiB) is committed with `PAGE_GUARD` while a thread runs on that
  stack. The TEB describes the stack with it: `DeallocationStack` one page
  below the guard, `GuaranteedStackBytes` one page less than the guard. The
  first access then opens the whole guard and raises
  `STATUS_STACK_OVERFLOW`, with room for the record.
- The kernel opens `GuaranteedStackBytes` and one page more, and only if that
  lies in one Windows allocation; otherwise it opens the page touched alone.
  Then the dispatch ended the process now and then, when it used more than
  that page. So a guard that lies in several allocations (a stack mapped
  over address space that earlier unmaps split) is made one, unless the
  guest left data in it.
- A thread waits for lx's mapping table to arm its guard. While an exception
  is handled it cannot wait, and arms the guard where it was.
- The first vectored handler does the rest on the thread's Windows stack. The
  exception becomes the access violation it is for the guest. The handler
  starts on the alternate stack, after the guard is armed again, so the next
  overflow works too.
- Without an alternate stack or a handler, the process ends by `SIGSEGV`, and
  the crash report names the overflow.
- Another exception near the end of the stack, or host code called there, can
  use the guard without an overflow. The first time the thread goes on with
  only the lowest 8 KiB armed (16 KiB on a processor with AMX, whose
  record would not fit: Windows ended the process there); the whole guard is armed again when that
  exception is over or at a later system call.
- The guest's view stays: `/proc/self/maps` and `pthread_getattr_np` show the
  same guard, and other accesses to it are `SEGV_ACCERR` as before. The main
  thread's guard grows from 4 to 32 KiB.
- Translated arm64 code runs on a stack of its own, where the JIT finds the
  fault. Its signal frames now go to the alternate stack for `SA_ONSTACK`.
  Amended 2026-12-24: the handlers of signals sent to the thread too, with
  the registers of the interrupted call in their `ucontext`. The
  translator's own x64 handler for them stays on the host's stack. An x64
  handler for a fault below an arm64 one on the alternate stack starts below
  the arm64 code's stack pointer, which the translator tells lx.

`PAGE_GUARD` and `SetThreadStackGuarantee` are documented. The TEB fields
`DeallocationStack` and `GuaranteedStackBytes`, and what the kernel does with
them, are not. All of it is in one module, `crates/andruna-lx/src/stack.rs`.
If a Windows version behaves differently, an overflow can end the process as
before; code that does not reach the guard is not affected.

## Alternatives
- Open the guard in the handler: too late, no handler runs.
- Keep the guest's stack in a Windows thread's own stack: the guest chooses
  its stacks (`clone`, `pthread_attr_setstack`), so it cannot cover them.
- Check the stack pointer in guest code: the code is not ours to change.

## Consequences
- 16 KiB more commit charge per bionic thread (measured with 200 idle
  threads: 1091 KiB before, 1109 KiB after, per thread) and no measurable
  change of the working set. A thread that overflowed keeps a 32 KiB buffer.
- A frame that reaches so far into the guard that the record and the
  dispatch do not fit below it still ends the process silently. That needs
  about 2.6 KiB with AVX, and more with AVX-512 and AMX.
- Stacks without a guard, and stacks the guest switches to by itself, behave
  as before (docs/plan/quality-debt.md).
