# 0219 - The system's libraries at their Android path

**Status:** proposed, 2026-12-13, for the maintainer's review (issue 95).

## Context
On Android an app finds the system's shared libraries as files in
`/system/lib64` (and the APEX directories). Most apps never look: they
call `System.loadLibrary` and the linker finds the libraries by name. Some
load native code themselves. A native library loader that resolves
dependencies on its own (SoLoader, used by many large apps) parses each
library's `DT_NEEDED` entries and looks for every one in a list of
directories that ends with `/system/lib64`, `/system_ext/lib64` and
`/vendor/lib64`; a dependency it finds nowhere is an error. In an Andruna
app process `/system/lib64` did not exist: the system's libraries are in
the directories the linker searches (the system root's `lib64`, the ART
root's `lib64`, the guest GLES directory), which are not in the app's file
tree. Such a loader failed for `libdl.so`
(`SoLoaderDSONotFoundError: couldn't find DSO to load: libdl.so`) and the
app ended with an `UnsatisfiedLinkError` right at start (issue 95).

## Decision
Framework processes (apps and the system server) get a search mount at
`/system/lib64`: a name below it is taken from the first of the linker's
search directories that has it, in the linker's order, so a file there is
the library the linker loads for that name. lx's mount table has search
mounts for this (`andruna_lx::fs::mount::mount_search`); the existing
`/system/lib64/andruna` mount below it (ADR 0116) stays its own. The
files are the system's: an app reads them, it cannot write them (lx gives
an app the other bits under `/system/`).

## Consequences
- Loaders that check for a system library by path find it, and then load
  it by name or path through the linker as on Android. The test app of
  `crates/andruna-sysd/tests/platform_services.rs` checks the C library,
  the NDK's libraries and GLES there.
- Apps see the system's private libraries there too, as on Android, where
  `/system/lib64` holds them; the linker's namespaces still refuse to load
  a private library into an app's namespace.
- Listing `/system/lib64` shows only the first directory's entries
  (docs/plan/quality-debt.md). `/system_ext/lib64` and `/vendor/lib64`
  stay absent, as on a device whose partitions have no libraries there.
