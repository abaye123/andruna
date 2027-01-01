# 0226 - mksh as the guest's /system/bin/sh, under its MirOS license

**Status:** accepted, 2026-12-18, by the maintainer. Amends
[ADR 0006](0006-open-source-permissive-dependencies.md) for mksh only and completes the
`/system/bin` part of [ADR 0225](0225-child-processes.md).

## Context
Apps run shell commands: `Runtime.exec(new String[] {"sh", "-c", ...})`,
`Runtime.exec("/system/bin/sh")`, and scripts that start with
`#!/system/bin/sh`. Since ADR 0225 child processes work, but
`/system/bin` holds only `getprop`, so each of these fails with `ENOENT`.
Android's shell is mksh (AOSP's `external/mksh`, built as
`/system/bin/sh`). Its license is the MirOS license: a short permissive
notice (use, modify and redistribute, keep the notice and the
disclaimer), with the Unicode data terms for its character width table.
MirOS is not on the list of allowed licenses (ADR 0006), so mksh needs
the maintainer's decision. Writing a shell for Andruna instead would
cost far more and behave less like Android.

## Decision
- **The MirOS license is allowed for mksh**, as a named exception like
  OFL-1.1 for fonts (ADR 0046). It places no condition on Andruna's own
  license. mksh is recorded in `THIRD_PARTY_NOTICES` with its NOTICE, and
  AGENTS.md's license rule names it. Other MirOS-licensed code still needs
  a decision.
- **mksh is built by the framework stage**, from `external/mksh` at the
  pinned tag (`aosp/aosp.lock`, fetched at build time), with the sources
  and definitions of its `Android.bp` (`aosp/guest/framework.cmake`). It
  is staged into the ART root's `system-bin` as `sh` (as on Android) and
  as `mksh`, next to `getprop`, and mounted read-only as `/system/bin`.
- **External commands start with `vfork`**: Andruna has no `fork`, and
  `execve` works only in a `vfork` child (ADR 0225). A patch
  (`patches/external/mksh`, gated on `defined(ANDRUNA)`) starts an
  external command, whose words the shell has already expanded, with
  `vfork` and `execve`; the child changes no shell state before `execve`.
  A command the shell would `exec` in place (the last command of
  `sh -c`, `exec cmd`) runs as a child the shell waits for, and the shell
  exits with its status.

- **System programs are reported executable**: the installation records
  no Linux modes, so `stat` gave `0644` for `/system/bin/getprop` and the
  shell refused to run it. andruna-lx's `fstatat` adds the execute bits
  for regular files without a stored mode in Android's program
  directories (`/system/bin`, `/system/xbin`, `/vendor/bin`, an APEX
  module's `bin` and the like), which are `0755` on Android.

## Amendment, 2027-01-01 (proposed): subshells without fork
`( ... )`, pipelines, `$(...)` and `&` failed with "can't fork" and ended
the shell. Apps use them: a root shell library starts with
`(echo -17 > /proc/$$/oom_adj) &> /dev/null` and then waits without a limit
for the answer of a shell that is gone (report 226).
- **A subshell is a new shell that is given the old one's state.** Where
  mksh forks to run anything but a program, it starts `/system/bin/sh` with
  `vfork` and `execve` and writes its state and the tree to run into a pipe:
  variables with their attributes, arrays and the locals of the functions
  that run, positional parameters, functions, aliases, options, ignored
  signals, `$$`, `$PPID`, `$!`, `$?`. Traps are reset, as POSIX says;
  descriptors, the working directory and the umask are inherited. The new
  shell then does what the forked child would. The state is in the shell's
  binary form, not text: both are the same file, the first bytes check it,
  and mksh's printer of commands is for people and loses quoting.
- **The pipe stays private.** Its number is an argument of the new shell,
  which closes it before it runs anything; the shell writes after `execve`
  has succeeded, so a subshell that cannot start is mksh's "can't fork".
- **A program is started without a subshell in between** when its words and
  redirections only read (text, patterns, `$name`), so that the shell can
  expand them itself with the same result. `$!` is then the program's pid.
- **What the shell would exec in place is executed in place** (ADR 0225,
  amendment): the program has another pid, but to end the shell ends it.
  This replaces the last sentence of "External commands" above.
- **A pipeline in the background has a shell of its own.** What goes through
  a pipe between two children goes through the process that made it, and
  that one must not be the shell, which may end first. `$!` is that shell's
  pid; ending it ends the pipeline's input and output.
- **Files share their offset with a child** (andruna-lx): on Linux both have
  one description, so `{ echo 1; (echo 2); echo 3; } > f` writes three
  lines. lx kept the offset per process, and each wrote over the other; once
  a child has the file, the offset is the Windows file object's.
- **A process that ends first hands over what its pipes hold** to its
  children, for 2 s at most.

A subshell costs a process. With an unoptimized andruna-app on the
development PC (mean of 10): `/system/bin/true` 139 ms, `sh -c :` 154 ms,
`$(echo a)` 157 ms, `echo a | cat` 194 ms, `sh -c 'echo a | cat'` 353 ms.

## Consequences
- `sh -c` with built-ins and external commands in sequence, `if`, `&&`
  and the like works, as does running a `#!/system/bin/sh` script; the
  external commands are those in `/system/bin` (`getprop`, and since
  [ADR 0276](0276-toybox-the-commands-of-system-bin.md) toybox's) and the
  app's own allowed programs.
- Subshells, pipelines, command substitution and background jobs work
  since the amendment of 2027-01-01; what differs from a forked subshell is
  in `docs/plan/quality-debt.md`.
- An `exec` in the shell leaves the shell process running as the
  program's parent: the program has another pid than the shell had.
- toybox (`ls`, `cat`, `ps` and the rest of Android's commands) is not
  part of this decision; ADR 0276 adds it.
