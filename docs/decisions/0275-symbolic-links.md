# 0275 - Symbolic links are made and followed by lx

**Status:** proposed, 2026-12-24

## Context
Apps make symbolic links in their own directories: programs they unpack
(a version directory with `current` beside it), profile and lock files,
short names for the directories of sockets. `Os.symlink` and
`Files.createSymbolicLink` always work there on Android.

lx made Windows symbolic links. Windows lets a user make one only in
developer mode or with a privilege that users do not have, so on most PCs
`symlink` failed with `EPERM` in every app. Where they could be made,
Windows followed them by its own rules: at most 63 in a path, no target
that lx makes itself (`/proc/self/fd/3`), the kind (file or directory)
fixed when the link is made, a target rewritten to a Windows path, and
`..` behind a link counted from the link.

## Decision
- **A link is a file with WSL's reparse tag** (`IO_REPARSE_TAG_LX_SYMLINK`)
  that holds the Linux target as the app gave it. Any process that may
  write to the directory can make one; it was measured in an app's
  AppContainer. `lstat` gives the length of the target as the size, up to
  4095 bytes of it.
- **lx follows it** (`crates/andruna-lx/src/fs/links.rs`). Windows opens no
  path through such a link and says so with an error of its own
  (`ERROR_CANT_ACCESS_FILE`). Only then does lx walk the path, put the
  targets in and make the call again, 40 links at most (`ELOOP`). A path
  without links costs what it did.
- **A target goes through the mount table** like every path of the process.
  A link reaches nothing that the process could not name itself, and
  the container's access checks apply to where it ends. `execve` judges the
  place of the program a link leads to, not of the link (ADR 0225).
- **Nothing outside lx follows it.** For a Windows program, sysd included,
  it is a file that cannot be opened, or deleted as a link. An app cannot
  lead a program with more rights somewhere by a link, as it could with a
  Windows one in developer mode.
- **Shared storage has no links**, as on Android: `EPERM`, and `EXDEV` when
  one is renamed to there. Neither has a volume without reparse points
  (FAT, exFAT).
- **Windows' own links** in an app's directory (made by an earlier version
  in developer mode) are still read and followed.

## Alternatives
- **Asking for developer mode or the privilege:** a setting of the whole PC,
  for something every Android device does.
- **Hard links or junctions:** a hard link needs an existing file and does
  not follow a rename, a junction is for directories and absolute.
- **A list of links kept by lx:** lost when files are moved, and shared by
  several processes of an app.

## Consequences
- Files unpacked with links are complete. A tool that copies an app's
  directory from Windows has to copy reparse points as they are.
- `..` behind a link leads out of the directory the link leads to, for
  which such a path is walked; `missing/..` is still no error.
- A backup of an app's data (ADR 0263) leaves links out, as Android's does.
- A directory with links in it can still be renamed to shared storage; sysd
  and Windows follow them there no more than elsewhere.
- Hard links stay `ENOSYS`; Android denies them to apps too.
