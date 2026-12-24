# 0213 - Raw `syscall` instructions in x86_64 app code

**Status:** accepted, 2026-12-13, by the maintainer. Amends
[ADR 0016](0016-guest-bionic-system-calls.md) for code that bionic did not
build.

## Context
ADR 0016 sends bionic's system calls to the host: Andruna's bionic calls
`__andruna_syscall` instead of executing `syscall`. Code in an app's own
x86_64 libraries may execute the instruction itself: packers and
anti-tamper libraries do it so that no `libc` hook sees the call, and Go
programs do it for most calls. On Windows that instruction enters the NT
kernel with a Linux number taken as an NT service number and Linux
arguments taken as NT arguments. Whatever NT service that is runs, and
`rax` comes back with an `NTSTATUS`. Neither andruna-linker nor andruna-lx
did anything about it.

Report #69 (`com.anker.charging`, version code 82) fits it: the app ends at
start in `libexec_x86.so+0x7c709`, a write to `0xffffffffc0000005`, that
is `STATUS_ACCESS_VIOLATION` sign-extended. On Windows 11 build 26300 a
plain process that executes `syscall` with a Linux anonymous `mmap`
(number 9, `NULL, 4096, PROT_READ | PROT_WRITE,
MAP_PRIVATE | MAP_ANONYMOUS, -1, 0`) gets exactly `0xffffffffc0000005`
back, and `getpid` (39) gets `0xc0000003`. The value is not in Linux's
error range (-4095 to -1), so code that maps memory this way takes it as
the address and faults on the first write, as the report shows. The
library itself could not be disassembled: the mirror's download was
blocked on the maintainer's network.

Windows gives a process no way to keep the instruction from reaching the
kernel. There is no equivalent of Linux's syscall user dispatch; the
instrumentation callback runs on the return to user mode, after the NT
service already ran with the wrong arguments; a vectored handler sees no
exception, since none is raised. So the instruction has to be replaced
before it runs.

## Options
1. **Scan the library's code at load and replace each `syscall` with a
   trap (`ud2`, two bytes, the same length).** A vectored handler that
   finds the trap at a replaced site sends the call to `__andruna_syscall`.
   Risks: bytes that only look like the instruction (inside another
   instruction, in data in a code segment, in encrypted code) would be
   corrupted; code written at run time is not covered; the app sees the
   changed bytes if it reads its own code.
2. **Run the library's code under a translator or single-stepping.**
   Covers everything, at a cost of a large slowdown for every
   instruction, to catch a few.
3. **Leave it** and keep the crash. Honest, but the app never opens.

## Decision
Option 1, x86_64 only (arm64 code runs in the translator, ADR 0118,
whose `svc` already reaches lx), with these rules:

- **Only instructions, never bytes.** A site is a `syscall` the scan
  decodes as an instruction: in a function described by the object's
  `.eh_frame` (decoded from its start; one undecodable instruction drops
  the whole function), or on a path of recursive descent (direct jumps,
  calls and branches) from the object's entry, its exported functions,
  its initializers and finalizers, and its `.eh_frame` functions. Byte
  pairs `0f 05` reached neither way stay as they are. A linear sweep of
  whole segments is never used.
- **Never in encrypted or packed regions.** A site whose 4 KiB around it
  has an entropy above 7.2 bits per byte (encrypted or compressed bytes;
  compiled code is below about 6.5) is left as it is and counted in the
  report.
- **Per library, at load,** after relocation and before its
  initializers, so no thread runs the code while it changes. Patched
  pages become private copies (lx's copy-on-write views); the file and
  other processes are untouched. Unloading forgets the sites.
- **Only the sites the scan recorded trap.** A `ud2` elsewhere stays an
  illegal instruction (`SIGILL`). At a site, the handler moves the stack
  pointer below the red zone and resumes the thread in a host routine
  that saves the registers Linux preserves (general and all vector
  state), calls `__andruna_syscall`, and returns after the site with
  `rcx` and `r11` set as the `syscall` instruction sets them. Signals
  are delivered after the call as for bionic's calls.
- **Integrity checks keep their honest result.** Andruna does not hide
  the change: an app that reads or hashes its own code sees the trap
  bytes, as it would under any debugger or instrumentation. Andruna does
  not answer such checks, skip them, or change any other byte.
- **A line in the log** names the library and the number of sites
  trapped and left, so a report shows it.

- **Andruna's own libraries are not scanned** (`/system`, `/apex`,
  `/vendor`, `/product`, `/system_ext`, `/odm`): their calls all go
  through bionic's stubs. App libraries, wherever the app put them, are.

### Amendment, 2026-12-22: code that is in no object
A report made the follow-up named below necessary. Report #106 (`com.anker.charging`
on 0.1.0-alpha.5) ends on a `ud2` in memory the app allocated, and the
bytes around it are those of a site trapped in `libexec_x86.so`: the
packer copied its own code after the loader had changed it. Report #108
(`com.oceanwing.soundcore`) ends on a `hlt` with the bytes that follow the
same call in #106, where the code halts when `mmap` does not return the
address it asked for: there the copied instruction was a `syscall` the
load-time scan had left (the entropy rule), and it reached NT.

- **A copied trap is taken for the call it was.** A `ud2` at no recorded
  site is a system call when the 16 bytes on each side of it are those of
  a trapped site. Any other `ud2` stays an illegal instruction.
- **Memory the app makes executable is looked at** when its `mprotect`
  with `PROT_EXEC` succeeds. There is no entry point to decode from, so
  the rule "only instructions" becomes: a pair `0f 05` right after an
  instruction that loads a system call number, or right before the
  comparison with Linux's error range. The entropy rule is not applied: it
  measures 4 KiB, and small unpacking code lies beside compressed data.
  Bytes that match by chance are expected about once in 2^31 places.
- A site in such memory is checked again each time it is reached, as the
  app may have written other code there.

### Amendment, 2026-12-24: calls in functions that only a pointer leads to
A library made with Go has no `.eh_frame` for its Go code, and much of its
runtime is called through pointers, so neither rule for finding
instructions reaches it: of about 41 calls in the `libgojni.so` of
`proton.android.pass.fdroid` 1.43.0, 30 were trapped and the log said
nothing of the others. Those reached NT. The app ended a second after it
loaded the library, with the status `STATUS_INVALID_HANDLE` and no fault to
report: NT's service 15, for one, is `NtClose`, and Linux's call 15 is
`rt_sigreturn`.

- **In code of an object that no path reaches, the neighbours decide,** as
  in memory the app makes executable: a pair `0f 05` right after an
  instruction that loads a system call number, or right before the
  comparison with Linux's error range. A function `.eh_frame` describes
  still decides about its own bytes, and the entropy rule still applies.

## Verification
`andruna-linker`'s `rawsys` tests: the scan on hand-made code (pairs
inside an instruction, past a jump, in a function that does not decode,
among random bytes), and code with raw `syscall` instructions in lx
memory, trapped by the loader's path: `getpid`, the anonymous `mmap` of
the report (an address, written to), `munmap`, a pipe written and read,
`openat` of a missing file (`-ENOENT`), a futex wait on a changed value
(`-EAGAIN`) and a wake, and the registers after the call. The guest test
`raw_syscall_test` (a bionic program) makes the same calls through the
loader. Measured on a Core Ultra 7 258V, release build: a trapped `getpid`
takes about 1.0 us against 11 ns dispatched directly. The scan of an
object without any `0f 05` pair is a byte search (libc.so 0.7 ms); the
worst case measured, libart.so loaded by a Windows path (in an app it is
an `/apex` library and not scanned), took 83 ms with recursive descent.

## Consequences
- Raw system calls in app libraries reach lx and get Linux's results.
  `clone`, `fork` and `vfork` keep ADR 0016's `ENOSYS`.
- Each trapped call costs an exception (about 1 us) instead of a call;
  acceptable for packers' few calls, slow for Go's.
- An app library with `0f 05` pairs outside its `.eh_frame` functions
  costs a recursive descent at each load (tens of milliseconds for
  10 MiB of code).
- Code generated or decrypted at run time is looked at when `mprotect`
  makes it executable (amendment above); code written into memory that is
  executable already is not (quality debt).
- An app whose integrity check covers the changed bytes fails that check,
  honestly; it failed earlier without this.
- A new dependency, `iced-x86` (MIT), decodes the instructions.
