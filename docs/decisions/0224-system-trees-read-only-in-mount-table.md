# 0224 - The system's trees are read-only mounts for an app

**Status:** accepted, 2026-12-18, by the maintainer.

## Context
Android mounts `/system`, `/system_ext`, `/product`, `/vendor` and the
APEX modules read-only. lx described every mount by its Windows volume, so
an app read `/system ... ntfs rw,nosuid,nodev` in `/proc/mounts` and
`statfs("/system")` had no `ST_RDONLY`, although the app cannot write
there: its AppContainer gets read and execute on the runtime's files only
(ADR 0036), and `access(W_OK)` already says no (lx gives an app the other
bits of the system's files). A writable `/system` is what a rooted device
shows; apps that check for root read the mount table for it, and a
banking app refused to run ("not supported on a rooted device", issue 103;
which of its checks fired is not known).

## Decision
For a process of an app's uid, a mount at or below one of those trees is
`ro` in `/proc/mounts` and `/proc/self/mountinfo`, and `statfs` and
`fstatfs` of a path there report `ST_RDONLY`. Processes that are not an
app's (the system server, tests) keep what the volume allows.

## Consequences
- The mount table tells an app the truth about what it may write, as
  Android's does. Nothing about root is hidden: Andruna's processes have
  no root.
- A write that an app attempts there still fails with `EACCES` (the
  container's refusal), where Linux says `EROFS`; documented in
  `crates/andruna-lx/src/fs/mounts.rs`.
- The other differences of the mount table (an `ntfs` source of `C:`)
  remain.
