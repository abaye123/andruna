# 0225 - Child processes: vfork and exec, without fork

**Status:** accepted (maintainer, 2026-12-18). Supersedes the part of
[ADR 0016](0016-guest-bionic-system-calls.md) that has `vfork` fail with
`ENOSYS`.

## Context
Apps run programs: `Runtime.exec` and `ProcessBuilder` (libcore's
`UNIXProcess`, which uses `vfork` and `execve`), `posix_spawn` in native
code. A banking app runs `getprop` at start to read a property and ended
with `IOException: error=38` (report #103): Andruna had no child processes
at all. A Windows process cannot be copied, so `fork` cannot be had. But
`vfork` does not copy: the child borrows the parent's memory and thread
until it executes a program or exits, and the parent waits. That much a
Windows process can do on one thread.

## Decision
- **`vfork`** is a host function, `__andruna_vfork` (andruna-linker),
  called by bionic's `vfork` (replaced in `aosp/bionic/arch-*/vfork.S`).
  It saves the parent's callee-saved registers, stack pointer and return
  address and returns 0: the caller runs as the child on the same thread.
  andruna-lx gives the child its own descriptor table (the parent's
  descriptions), working directory, umask, signal actions and mask,
  process group and a provisional pid, so what it changes before `execve`
  does not touch the parent. Calls a child has no use for fail with
  `ENOSYS`; signals are not delivered to it.
- **`execve`** in the child starts the program in a new process,
  `andruna-app --child`, created by the app's own process from its own
  executable: it inherits the app's AppContainer token and job, nothing
  more. The child's descriptors without `FD_CLOEXEC` go to it as Windows
  handles (files, standard streams) or are opened again (directories,
  devices); an lx pipe becomes a Windows pipe with a copy thread in the
  parent. Mounts, properties, ids, the target SDK, ignored signals and the
  mask go in a start record over an inherited pipe. The system call entry
  then resumes the parent from the saved registers, with the new
  process's id as the child's pid. `_exit` in the child resumes the
  parent the same way, the child becoming a zombie with that status.
- **The parent** keeps a child table: `wait4` and `waitid` (by pid, group
  or any, `WNOHANG`, `WNOWAIT`), `SIGCHLD` with Linux's `siginfo`,
  automatic reaping when `SIGCHLD` is ignored or has `SA_NOCLDWAIT`,
  `kill` of a child or a group (the signal's default action: end with
  the signal's status, stop, continue), `/proc/<pid>` of a child, process
  groups and sessions for the process and its children.
- **What may run** follows Android: system programs (`/system`, `/apex`,
  `/vendor` and the like, mounted read-only from the installation) and
  the installed package's files (`/data/app`); files the app wrote only
  for target SDK 28 and lower (Android's W^X rule from API 29), with an
  execute bit; shared storage never. The file must be an ELF executable
  of this machine or a `#!` script; anything else is `ENOEXEC`.
- **`fork`** stays `ENOSYS`, an honest failure. bionic's `posix_spawn`
  always uses `vfork` (patch 0008); `clone(CLONE_VM | CLONE_VFORK, fn)`
  is `vfork` followed by `fn` in the child. `execve` outside a `vfork`
  child is `ENOSYS`: the process cannot be replaced (amended below).
- **`/system/bin`** is mounted read-only from the ART root's
  `system-bin`, built by the framework stage. It has `getprop`, written
  for Andruna, which prints the properties bionic maps, and since
  [ADR 0226](0226-mksh-as-the-guest-shell.md) mksh as `sh` (the
  maintainer allowed its MirOS license) and since
  [ADR 0276](0276-toybox-the-commands-of-system-bin.md) toybox's commands.

## Amendment, 2026-12-24 (proposed): a program that becomes another one
`env`, `nice`, `nohup` and `setsid` change something about themselves and
then call `execve` without `vfork`. A Windows process cannot become another
program, but its parent sees little of it: the pid, when it ends, and how.
- **`execve` of a program's own process** starts the new program in a
  process of its own, by the same way as a child's. The caller stays in
  its place and runs none of its code any more: it closes its descriptors,
  so that whoever reads the program's output sees its end in time, waits,
  and ends with the same status. The new program is in a job that ends with
  the caller, so to end the one ends both; what the program itself left
  running goes on, as on Linux.
- **An app's own process** still gets `ENOSYS`: its windows and services
  belong to it. So does a program with more than one thread, whose other
  threads Linux would end first.
- **What differs:** the program has another pid than its caller had, and a
  stop or a signal that a handler should see does not reach it.
- **Arguments and environment are bytes** from the start record to the
  program's stack; they were turned into text on the way, which changes
  those that are not UTF-8.
- **`/proc/self/exe`** can be executed, as can the other links of `/proc`
  that lead to a file.

## Consequences
- `Runtime.exec`, `ProcessBuilder` and `posix_spawn` of the programs that
  exist work, with pipes, exit status and `waitFor`/`waitpid`; a program
  that does not exist or may not run fails with Linux's errno.
- An app that forks without exec (rare in apps: crash handlers,
  daemonizing native code) gets `ENOSYS` from `fork`, as before.
- A child process costs a process start (an andruna-app process loading
  the program with andruna-linker) and a copy thread per piped stream.
- Deviations recorded in andruna-lx's `child` module and in
  `docs/plan/quality-debt.md`: the pid a child sees for itself before
  `execve`, descriptors of sockets and other objects not reaching the
  program, signals to a child always taking their default action, no stop
  or continue reports from `wait`, no rusage besides CPU times.
