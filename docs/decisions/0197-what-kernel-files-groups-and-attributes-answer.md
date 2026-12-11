# 0197 - What kernel files, file groups and extended attributes answer

**Status:** proposed, 2026-12-11. Amends ADR 0020 (groups) and ADR 0039
(`/proc`).

## Context
Nearly every problem report had the same warnings from `ContextImpl`, up to
45 lines for each start of an app: `chown` of the cache directories to the
app's cache group failed with `EPERM`, and `setxattr` of
`user.inode_cache` with `ENOSYS`. Android answers 0 to both. They took a
good part of a report's log. `/proc/meminfo` and `/proc/cpuinfo`, which crash
reporters, media and game libraries read, did not exist (issue 67), and the
files Android refuses an app were "not found" instead of refused.

## Decision
1. **Groups.** An app's process has the supplementary groups Android gives
   it for the first user: 9997 (everybody), its cache group (20000 + app
   id) and its shared group (50000 + app id), in `getgroups` and
   `/proc/self/status`. `chown` to one of them succeeds, is stored with the
   file (`ANDRUNA.GID`) and shown by `stat`; any other owner or group
   stays `EPERM`. Groups give no access: Windows' access control decides.
2. **Extended attributes.** `user.` attributes are stored with the file
   (one NTFS attribute, `ANDRUNA.XATTR`, less than 64 KiB in all) by the
   twelve `xattr` calls. `security.` (SELinux's label) and `trusted.` read
   as not set and cannot be written; `system.` is not supported.
3. **`/proc/meminfo`** has Windows' figures: total and available physical
   memory, the page files as swap, and the commit charge. Memory that is
   available at once is both free and available, as in `sysinfo`.
4. **`/proc/cpuinfo`** has what the processor says about itself (CPUID), and
   on arm64 the features Windows reports. Fields nobody states are left out.
5. **`/proc/self/{statm,comm,cwd}`** and the sizes in `status` describe the
   Windows process. `/sys/devices/system/cpu` lists the processors.
6. **Refused files.** `/proc/stat`, `uptime`, `vmstat`, `swaps`,
   `slabinfo`, `pagetypeinfo`, `vmallocinfo` and `kmsg` are `EACCES`, what
   Android's policy for apps answers.

## Alternatives
- Answer 0 to `chown` and `setxattr` and store nothing: a `stat` or
  `getxattr` after it would show that nothing happened.
- Invented values for the fields Windows does not have: the compatibility
  policy forbids it.

## Consequences
- An app's data that another PC restores without extended attributes reports
  the app's own group again, and the framework sets both at the next start.
- The name of the PC's processor is readable by apps, as a phone's is.
- What is left out is in `docs/plan/quality-debt.md`.
