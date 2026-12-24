# 0283 - fork in app processes

**Status:** proposed, 2026-12-24. Would confirm the part of
[ADR 0225](0225-child-processes.md) that has `fork` fail with `ENOSYS`, and
corrects its reason.

## Context
On Linux an app's process can fork: the child has a copy of the memory, the
same descriptors, and only the thread that called. Andruna answers `ENOSYS`
to `fork` and to `clone` without `CLONE_VM`. ADR 0225 gives as the reason
that a Windows process cannot be copied. That is not exact: NT can clone a
process, and Windows' own snapshots use it.

The question came up with report #149 (`com.unicell.pangoandroid`). Its
protection library, `libpairipcore.so`, makes the arm64 call 220 (`clone`)
with all arguments 0, which is a fork, and gets `ENOSYS`. What its trace shows
(version 13.2405, five runs of debug builds of `andruna-app`, one of them of
this branch):

- The library goes on for about 190 ms and a hundred more calls. It reads
  `/proc/self/maps` and `/proc/self/status` several times, looks for
  `/proc/self/map_files/` (`ENOENT`), and reads `/dev/urandom`.
- It never waits for a child, makes no pipe and sends no signal.
- Then its interpreter reads from a descriptor that never existed
  (`0x5fa2993`, `EBADF`) and runs past the end of its own program: a read
  after the last page, `SIGSEGV`. In the four runs whose registers were
  compared, all but addresses and one hash are the same.

So the refused fork is not where the app ends. Whether its result leads there
later is not known: the library keeps its values in an encoded program, and
the trace does not say which of its observations it did not accept. A
protection that runs into nonsense after looking at its environment is
consistent with a deliberate refusal. We do not take it apart to find out.

## What a fork would need
Measured with small programs on Windows 11 build 26300, x86_64
(`RtlCloneUserProcess`, 16 to 512 MB of touched private memory):

| | Result |
|---|---|
| Private memory, thread-local data, stack | copied; writes stay apart |
| Views of `MapViewOfFile3` in placeholders | present; shared ones shared, copy-on-write ones keep their written pages |
| Time | 4 to 6 ms (16 MB), 18 to 24 ms (512 MB) |
| Commit charge | all of the parent's private memory again (532 MB for 512) |
| Vectored handlers, commit on first touch | work, also in an AppContainer |
| Handles that are not inheritable | gone. In an AppContainer the use of one raises `STATUS_INVALID_HANDLE`, which ends the process |
| A new thread in the child | works in a plain process. In an AppContainer it ends the child, each time (3 of 3), with `STATUS_INVALID_HANDLE` |
| `CreateProcess` in the child | access violation |
| Several children at once | work |
| Reliability | about 120 clones; one child never ran, cause not found (4 threads used the heap; 30 more such runs did not show it) |

Apps run in an AppContainer, so the child would have one thread and only the
handles we arranged for. On top of the clone, Andruna needs:

- **A moment when lx is at rest.** lx is the kernel here. Its tables, the
  loader's and the translator's are behind about a hundred process-wide locks
  and thread-local values. A lock that another thread holds at the clone is
  held forever in the child. On Linux that is true of the app's locks, never
  of the kernel's.
- **Descriptors.** Files, sections and events must be inheritable at that
  moment and not for a `CreateProcess` on another thread. lx's pipes,
  eventfds, epoll sets and local sockets are objects in our memory: the clone
  would copy them, where Linux shares them. Between processes they work
  today with threads that move the data, which the child cannot have. A
  file's offset is kept in our memory too, where Linux shares it.
- **Futexes** in shared mappings: a wake reaches one process today, and a
  waiter in another sees the change only when it looks again.
- **The child's own state:** pid, signal queue and mask, timers, no other
  threads, `MADV_WIPEONFORK`, `pthread_atfork`. `execve` and thread creation
  in the child have to go through the parent or sysd.
- **ART, graphics and Binder** are not usable in the child. That is so on
  Android too, for a fork without `execve`.

## Options
1. **Clone the process through NT.** The copy itself is good and fast. The
   work is in lx: all of the list above. The interface is not documented for
   this use, a Windows update may change it, and security software watches
   processes that clone themselves (not tested). Large, with risk in the
   locks and descriptors of every app.
2. **A new suspended process, with the memory copied to the same addresses.**
   Windows' own state in the process (its heap, loader and handles), the
   JIT's code and lx cannot be copied into a process that has its own. They
   would have to be made anew around the guest's memory, and hundreds of MB
   copied at each fork. More work than option 1 and a weaker result.
3. **A restricted fork:** option 1, where the child may only use memory, read
   and write files and pipes, and end; every other call is `ENOSYS`. Honest,
   as for a `vfork` child. But it still needs lx at rest, the inheritance and
   pipes shared between two processes without helper threads, which are the
   hard parts.
4. **`fork` as `vfork`,** with the child on the parent's memory while the
   parent waits. Wrong: the child's writes would change the parent, and a
   parent and child that talk over a pipe would stop each other. A result
   that is not true, so not allowed by the
   [compatibility policy](../spec/06-compatibility-policy.md).
5. **Keep `ENOSYS`.**

## Decision (proposed)
Option 5. No small and honest form was found, and no app is known that a fork
would make work.

- `fork` and `clone` without `CLONE_VM` keep failing with `ENOSYS`, and the
  log keeps naming the call when arm64 code makes it.
- Andruna does not return a made-up pid, does not run a child that did not
  run, and does not change what a protection library sees or does.
- When an app needs fork for its own function (a crash handler, a helper
  that forks and works on its own), option 3 is where to start, in this
  order: pipes that two processes share without helper threads, then lx at
  rest, then the clone.

## Consequences
- Nothing changes for apps. #149 stays open, with an unknown cause; a fork
  alone cannot be promised to fix it. If its library refuses the environment
  on purpose, Andruna leaves it so.
- Code that forks without `execve` still fails with an honest error; `vfork`,
  `posix_spawn` and `Runtime.exec` work as before.
- `/proc/self/map_files` is a real part of Linux that Andruna lacks. It is a
  gap of its own, to be judged on its own.
- Not measured: the clone of a real app process (GPU memory, translated
  code, many threads), Windows on Arm, other Windows builds, security
  software.
