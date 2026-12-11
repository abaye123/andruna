# 0205 - ART's stack overflow gap on x86_64 is 20 KiB

**Status:** proposed, 2026-12-11

## Context
Compiled Java code checks for a stack overflow by reading memory a fixed
distance (the gap) below its stack pointer. Near the end of the stack that
read hits a protected page, and ART turns the fault into a
`StackOverflowError`. On Windows the fault is an exception whose context
record is written to the faulting stack, so the record and the frames of the
exception handler, up to the switch to the alternate stack, must fit in the
gap. When they do not, Windows ends the process with
`STATUS_ACCESS_VIOLATION` and no handler runs.

The gap was Android's 8 KiB. The context record holds all the extended
state Windows has enabled for the processor, whether the thread uses it or
not. Measured with `andruna-lx`'s test
`stack_overflow_is_delivered_on_the_alternate_stack` (test profile, the most
of 100 overflows, bytes below the faulting stack pointer; the same Xeon
8573C comes with and without AMX, as the virtual machine's host gives it;
"before" was not measured on the 8370C and on the 8573C with AMX):

| Processor | Extended state | Down to the context record | In all, before | In all, after |
| --- | --- | ---: | ---: | ---: |
| Core Ultra 7 258V | AVX | 1808 to 1824 | 4536 | 3608 |
| EPYC 7763 (hosted runner) | AVX | 1808 to 1824 | 4768 | 3608 |
| EPYC 9V74, 9V45, Xeon 8370C, 8573C (hosted runners) | AVX-512 | 3408 to 3424 | 6040 to 6944 | 5208 |
| Xeon 6973P-C, 8573C (hosted runners) | AVX-512, AMX | 11664 to 11680 | **14624** | 13464 |

With AMX the record alone is larger than the gap: every stack overflow of
compiled code ended the app there. A Java program's endless recursion
(`Faults`, every method compiled) on a Xeon 8573C with AMX died with the
8 KiB build of ART and caught its `StackOverflowError` with the 20 KiB one,
twice each. That is also what ended `andruna-lx`'s
unit tests now and then in CI, when a job got such a runner. With AVX-512
between 1.2 and 2.1 KiB were left.

"Before" and "after" are lx's fault path: it looked the faulting address up
through a heap allocation, whose cost on the stack depends on the state of
the heap. It no longer allocates.

## Decision
`ART_STACK_OVERFLOW_GAP_x86_64` is 20 KiB
(`aosp/modules/libartbase.cmake`). It is the value Android itself uses for
x86_64 builds with large frames (its address sanitizer builds). arm64 keeps
its 16 KiB.

The test measures with a large gap first, then repeats the overflow with
ART's gap, each in a process of its own, and fails when less than 2 KiB of
the gap would stay free.

## Alternatives
- Only less stack in lx's handler: cannot work, the context record alone
  needs 11.6 KiB with AMX, and Windows has no setting for a process to
  leave a state out of it.
- 16 KiB: would hold today's numbers with lx's smaller fault path, with
  under 3 KiB for the loader's handler around lx's, other Windows versions
  (dispatch differed by about 1 KiB between two of them) and the next
  processor state. It would save 8 KiB of commit charge per Java thread.
- A gap chosen at run time for the processor: the distance is a constant in
  compiled code, and boot images are compiled on another machine.

## Consequences
- ART adds the gap twice to each Java thread's stack, so a Java thread takes
  24 KiB more commit charge (1.4 MiB for 60 threads). The pages take memory
  only when a thread recurses that deep.
- The size of compiled code does not change: the probe's displacement has
  four bytes with either value.
- Compiled code and libart must agree on the gap, or ART does not recognize
  the fault. The guest farm rebuilds the art and boot image stages. Code of
  installed apps compiled before is not used with the new boot image, whose
  checksum covers its compiled code, and sysd compiles it again
  (`andruna_pkg::compile::stale_reason`).
- While ART creates the `StackOverflowError` there are 24 KiB of stack
  instead of 12, so a first touch of heap memory has room there too.
