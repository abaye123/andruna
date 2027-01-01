# 0276 - toybox: Android's commands in /system/bin

**Status:** accepted, 2026-12-25. Completes the `/system/bin` part of
[ADR 0225](0225-child-processes.md) and
[ADR 0226](0226-mksh-as-the-guest-shell.md).

## Context
Apps run `ls`, `cat`, `ps`, `id`, `chmod`, `tar` and the like, alone or
inside `sh -c`. On Android they are always there: toybox, one program under
some 190 names. `/system/bin` had `getprop` and the shell, so each of them
failed with `ENOENT`.

Some apps do worse than fail. A widely used library that looks for a root
shell opens `sh`, writes `id` to it and waits for a line. Without `id` no
line comes, and the app stands still in its `onCreate` until the library's
timeout, once for every kind of root shell it tries.

toybox is 0BSD, which ADR 0006 allows, and it has a configuration for
systems without `fork`.

## Decision
- **toybox is built by the framework stage**, from `external/toybox` at the
  pinned tag (`aosp/aosp.lock`), with the sources, options and
  configuration of its `Android.bp` for a device. The lists of sources and
  names are read from that file, so they follow the tag.
- **Three things differ from Android's configuration**
  (`aosp/guest/system_bin/toybox/generated/config.h`): no `fork`, so that
  toybox uses `vfork` and `execve` and a command that needs a copy of itself
  starts itself again; none of the six commands for SELinux, which Andruna
  does not have and says so in `android.os.SELinux`; toybox's own hashes in
  place of libcrypto. There is no patch.
- **One library, many small programs.** Android has links from every name to
  one program. The installer writes no links, and 180 copies of the program
  would be 100 MB. So the commands are in `libtoybox.so`, and what is copied
  under every name is a program of 4 KB that only has the library's `main`.
- **What the commands can do is decided where it is for every program**: they
  run as the app, in its container, on its files. Nothing is given to them,
  and a command that asks for more gets the error that Android gives an app.

## Alternatives
- **Links made by lx**: a table of names in the mount of `/system/bin`. It
  would save the files, for a second meaning of that mount; they are 1 MB.
- **Commands written for Andruna**, as `getprop` is: a copy of what exists
  under a license that fits.

## Consequences
- `ls`, `cat`, `grep`, `find -exec`, `tar -z`, `xargs` and the rest work from
  `Runtime.exec` and in the shell, in pipelines too since the amendment of
  ADR 0226.
- `env`, `nice` and `nohup` replace themselves by a program, for which
  ADR 0225 is amended.
- Android's own programs (`am`, `pm`, `logcat`, `settings`) are not part of
  toybox and are still missing (`docs/plan/quality-debt.md`).
