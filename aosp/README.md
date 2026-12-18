# aosp

AOSP is not vendored. Its sources are fetched at build time at one pinned
release tag, listed in [`aosp.lock`](aosp.lock):

```
cargo xtask fetch                              # all projects in the lock
cargo xtask fetch --project system/libbase     # one project
cargo xtask patch                              # apply patches/<path>/*.patch
```

`fetch` makes a shallow clone (`--depth 1`) of each project at the tag into
`third_party/aosp/<path>` (ignored by git) and checks that the checkout is the
commit recorded in the lock. A project already present at that commit is
skipped. Clones use `core.autocrlf=false` so files stay byte-exact and patches
apply the same way on every host, and `core.symlinks=true` because several
projects share headers through symbolic links (for example
`system/core/libutils/include`). On Windows, creating symbolic links needs
Developer Mode or an elevated shell; without it git writes each link as a
text file holding the target path, and the build fails on those headers.

### Excluded directories

`fetch` clones with `--no-checkout` and checks every name in the tree before
writing anything: characters Windows does not allow (`<>:"|?*`, `\`,
control characters), a trailing dot or space, reserved device names (`CON`,
`NUL`, `COM1` and so on, also with an extension). A project whose tree has
such a name fails unless the name is below a directory listed in its
`exclude` key in the lock. Paths that differ only in case are printed as
warnings: git checks them out (one spelling overwrites the other), so the
build must not need both. At this tag that is bionic's
`libc/kernel/uapi/linux/netfilter*` headers (for example `xt_CONNMARK.h`
and `xt_connmark.h`), which nothing built so far includes. Excluded directories
are never written: they are left out with a cone-mode sparse checkout and a
sparse index (`core.sparseCheckoutCone`, `index.sparse`), and `fetch` checks
that the index holds every other path of the tree and each excluded
directory as one sparse entry. `core.protectNTFS` stays on. Single files
cannot be excluded: with NTFS protection on, git refuses such a path in the
index even when it is not checked out, so only a sparse index (which stores
the excluded directory as one tree entry) avoids it, and that requires cone
mode, which works on directories.

Excluded at this tag:

| Project | Directory | Why |
| --- | --- | --- |
| libcore | `luni/src/test/resources/org/apache/harmony/tests/java/lang` | Holds `test?.properties`; the directory has three test resources and nothing else |

A checkout with excluded directories reports them in
`git ls-files --sparse`; commands that expand the index to every file (plain
`git ls-files`, for example) fail on Windows there, which is expected.

To change the tag: update `tag` and every `commit` together (`git ls-remote
<remote>/<name> 'refs/tags/<tag>^{}'`), delete `third_party/aosp`, fetch, and
refresh the patches in [../patches](../patches). The current tag is recorded
in [ADR 0011](../docs/decisions/0011-initial-aosp-tag.md).

## Building

```
cargo xtask aosp-build --arch x64      # or arm64; default: the host
cargo xtask aosp-build --arch arm64 --keep-going --target libdexfile
```

`aosp-build` applies the patches, configures this directory with CMake
(Ninja generator, [`cmake/toolchain-llvm-mingw.cmake`](cmake/toolchain-llvm-mingw.cmake))
into `out/aosp/<arch>` and builds it. CMake and Ninja are taken from PATH,
from `ANDRUNA_CMAKE` / `ANDRUNA_NINJA`, or from their default Windows install
locations. Only static libraries are produced: nothing links a program yet,
because the Linux runtime they need (andruna-lx, bionic and a libc++ built
for it) does not exist yet.

Each file in [`modules/`](modules) mirrors one `Android.bp` module, with the
sources of its Android target:

| Module | Project | Notes |
| --- | --- | --- |
| `liblog` | system/logging | All Android sources, including the logd and pmsg transports |
| `libbase`, `fmtlib` | system/libbase, external/fmtlib | |
| `libcutils` | system/core | Subset: the common sources, ashmem and trace; ART includes no libcutils header |
| `libutils` | system/core | Subset: `SystemClock.cpp`, `Timers.cpp` (used by `runtime/hprof`) |
| `libz`, `liblz4` | external/zlib, external/lz4 | lz4: `lib/` only (BSD-2-Clause) |
| `libziparchive` | system/libziparchive | |
| `libtinyxml2` | external/tinyxml2 | For libartbase's metrics |
| `libartpalette` | art | The host variant (`palette_fake.cc`); Android loads `libartpalette-system.so` instead |
| `libartbase`, `libdexfile` | art | ART defaults from `art/build` (`art_defaults`, `art.go` device flags) |
| `libart_runtime` | art | Only with `--runtime` (`-DANDRUNA_AOSP_RUNTIME=ON`); does not build yet |

`tools/aconfig_cc.py` writes the aconfig flag headers that ART includes
(`com_android_art_flags.h`, `com_android_art_rw_flags.h`). Android generates
them with the aconfig tool; here every flag is a compile-time constant at
its default value (disabled), until Andruna has a flag configuration.

`tools/undefined_symbols.py <llvm-nm> out/aosp/<arch>` prints what the built
libraries leave undefined, grouped by provider (the andruna-lx export list:
[S1-lx-symbols.md](../docs/plan/spike-results/S1-lx-symbols.md)).

### Skia and HWUI (guest)

`python aosp/tools/build_guest.py --arch x64 hwui` builds Skia, its codecs
and font libraries, minikin and the HWUI sources that compile today
(`modules/skia*.cmake`, `modules/hwui*.cmake`, `guest/hwui.cmake`) and the
Skia scene test, linked against andruna-gles' guest GLES libraries.
`ANDRUNA_JOBS` limits Ninja's parallel jobs. Details, results and next
steps: [docs/plan/phase3/hwui.md](../docs/plan/phase3/hwui.md).

### Guest stages from the CI build farm

CI builds the guest stages once per input key and keeps them as artifacts
([ADR 0059](../docs/decisions/0059-guest-build-farm.md),
[ci-build-farm.md](../docs/plan/ci-build-farm.md)). Fetch them instead of
building locally:

```
cargo xtask fetch-guest                         # art (with sysroot and java), host arch
cargo xtask fetch-guest --arch arm64 --stage art --stage hwui
cargo xtask fetch-guest --stage all             # every stage
cargo xtask fetch-guest --branch p3-hwui        # newest farm outputs of a branch
cargo xtask fetch-guest --run 123456789         # one run; or --commit <sha>
cargo xtask fetch-guest --dry-run               # show what would be fetched
```

Stages: `sysroot` (sysroot, libcxx-install, builtins), `java` (out/s1/java:
boot jars, classes, test dex files), `host` (out/host/<arch>/bin: aidl.exe, rsg-generator.exe),
`angle` (out/angle/<arch>/bin), `tests` (liblog.so, libbase.so,
libbase_test, bionic_tests), `art` (art-root), `binder` (system-root and
the binder build's programs), `hwui` (hwui/out), `libcore-tests`
(out/libcore-tests) and `boot-image` (art-root/javalib/<isa>). A stage
brings the stages it is built from.

The files land where build_guest.py puts them; a directory a stage owns
(for example `art-root`) is replaced as a whole. Every file is checked
against the stage's manifest, which stays in `out/farm/manifests`. By
default fetch-guest takes a farm run whose key matches HEAD; if there is
none, one matching the merge base with origin/main, with a warning when
your branch changes that stage's inputs. With no match it stops and says
so: run the farm on your branch (`gh workflow run guest-farm.yml --ref
<branch>`) and fetch when it is done. `cargo xtask farm-key` prints the
keys; `--material` shows what goes into one. It needs the GitHub CLI
(`gh auth login`).

A stage's key covers only the glue of `aosp/` it lists (`glue` in
`xtask/src/farm.rs`), so a change to the framework's natives does not
rebuild art. CI deletes the unlisted glue before building and fails a
stage whose build names a repository file outside its key; when that
happens, add the file to the stage's `glue` (or `inputs`).

### Checking a change before the farm

```
cargo xtask guest-check --stage framework             # what your branch changed
cargo xtask guest-check --stage framework --files aosp/guest/jni/debug_partial.cpp
cargo xtask guest-check --stage hwui --arch arm64
cargo xtask guest-check --stage framework --target android_runtime_so   # also link
```

`guest-check` configures the stage exactly as the farm does
(`build_guest.py` in configure-only mode, `ANDRUNA_GUEST_CHECK_DIR`) into
`out/guest/<arch>/check/<step>`, against the farm's outputs and the stage's
AOSP projects, and builds only the objects of the translation units your
change touches, with the generated headers they wait for. It covers the
CMake guest stages: `tests`, `art`, `binder`, `input`, `hwui` and
`framework` (which configures `input` first, as the farm does, for
libbinder's and libinput's generated headers).

What it compiles, by default for the files changed since the merge base
with origin/main (committed, uncommitted and untracked; `--base <rev>` to
diff against another revision, `--files a,b` to name files):

- a C, C++ or assembly source: itself;
- a header: the sources in its directory and those that include a file of
  that name;
- a patch in `patches/<project>/`: every file the patch changes;
- a CMake file: every source of the targets it defines, or whose sources,
  include directories, definitions or flags it sets (CMake file API).

More than `--max` translation units (default 200) stops with a message.
Before configuring it fetches what is missing: the farm outputs the stage
is configured against (`fetch-guest --stage <stage>`, by key of HEAD or the
merge base) and the stage's AOSP projects, then applies the patches.
`--no-fetch` skips both; a changed patch needs `--reset-patches`, which
restores the stage's projects to the locked commit first (this discards
edits made directly in `third_party/aosp`). `--jobs` (default 4) limits
Ninja. The check directory is kept, so a later run recompiles only what
changed since; `--target <ninja target>` builds a library or program too,
which links it but first compiles all its objects (as long as the farm the
first time). At the end it reports the build steps that failed and any
repository file the build read that the stage's farm key does not list
(the farm would fail on those).

## The local inner loop

The farm stays the source of truth: what merges is built and tested from
farm outputs. For iterating on a change, `cargo xtask guest-dev` rebuilds
only what the change touches, locally, and installs it into `out/`
([ADR 0103](../docs/decisions/0103-local-inner-loop.md)):

```
cargo xtask guest-dev framework          # framework natives (libandroid_runtime, ...)
cargo xtask guest-dev hwui               # Skia, libhwui, libgui, ...
cargo xtask guest-dev binder             # also: input, art, tests
cargo xtask guest-dev framework-java     # changed Java sources of framework.jar
cargo xtask guest-dev framework-java --files frameworks/base/core/java/android/app/ActivityThread.java
cargo xtask guest-dev services           # andruna-services.jar, when its inputs changed
cargo xtask stage-dev                    # out/ ready for the headless, window and app-sweep tests
cargo xtask stage-dev --boot-ext         # ... with the framework boot image extension compiled
```

### Native stages

`guest-dev <stage>` builds in a development root shared by every worktree
of the machine: `out/guest-dev/<arch>` of the main checkout
(`$ANDRUNA_GUEST_DEV_DIR/<arch>` if set). It holds a copy of the stage's
glue and inputs (the paths of its farm key) from the calling worktree,
the farm outputs of the stages it is built from (the files of their
manifests, from the worktree's `out/`, fetched first when missing; with
`--fetch` always) and the stage's CMake build directories, which persist.
The AOSP projects are one shared shallow checkout, `out/guest-dev/aosp`,
patched with the calling worktree's `patches/`.

Every copy is by content. A file whose bytes did not change keeps its time
stamp, also when the patches are reset and applied again (when another
worktree used the checkout, or a patch changed): files that end up as they
were get their old time stamp back. So Ninja rebuilds exactly what differs
from the last build, whichever worktree ran it. The steps are the farm's
(`input framework` for framework, `hwui`, ...), run through
[`tools/guest_dev.py`](tools/guest_dev.py), which only skips CMake's
configure step when its command line did not change (Ninja reconfigures by
itself when a CMake file changed). `--jobs` (default 2) limits Ninja.

The stage's outputs (its farm outputs) are then copied into the worktree's
`out/`. Files that differ from the farm's are recorded as local overrides
in `out/farm/local/<stage>-<arch>.json`, with a copy, so that `stage-dev`
can put them back after fetching. A change to the framework's jars removes
the framework boot image extension (see below). One guest-dev runs at a
time on the machine (`out/guest-dev/lock`); a second one waits.

The first `guest-dev` of a stage on the machine compiles the whole stage
once (the AOSP checkout and the farm outputs are not built locally);
every later run, from any worktree, is incremental. Measured times are in
[ADR 0103](../docs/decisions/0103-local-inner-loop.md).

### framework.jar and the system server

`guest-dev framework-java` compiles only the changed Java sources against
the farm's classes (`out/framework/*-classes.jar`, the boot module and the
compile-only stubs of `aosp/framework/stubs`), with the absent-module
rewrite and the repair rounds of `aosp/framework/build.py`, and replaces
every class of those sources (inner classes included) in a copy of the
farm's jar; only the jars that changed are dexed again
([`tools/java_dev.py`](tools/java_dev.py)). By default the sources are the
Java files of the patches changed since the commit the farm built
framework-java from (in the shared checkout); `--files` names others (also
files edited in place). The jars go to `out/framework` and the ART root.
What it does not see: a change that breaks other classes (they are not
recompiled), generated sources (AIDL, aconfig, resources) and changes to
`aosp/framework` itself; those need the farm or `aosp/framework/build.py`.

`guest-dev services` runs `java/services/build.py --stage` only when its
sources, tools or the framework's classes changed (a hash in
`out/services/inputs.sha256`).

### Staging for the tests

`stage-dev` fetches the farm stages the tests use (art, boot-image, input,
framework, hwui, gles, angle; a stage with local overrides is not fetched,
its dependencies are), puts the local overrides back on top, builds or
stages andruna-services.jar (`--no-services` skips it) and removes a
framework boot image extension that is older than the framework's jars,
keeping its directory. The sysd tests copy ANGLE (`out/angle/<arch>/bin`)
beside andruna-app with the guest GLES libraries. Then it
prints, per stage, the farm run its files come from and which files are
local. `--drop-local` forgets the overrides and takes everything from the
farm; `--no-fetch` stages what is there.

### The framework boot image extension in development

andruna-app uses the framework's boot image extension
(`art-root/framework/<isa>/boot-framework.art`) only when it exists;
without it the framework's jars are opened as they are and run in the
interpreter and the JIT. Nothing in the product path changes: sysd and the
installer do not compile the extension. So during development the
extension is not compiled after each jar change; `guest-dev` removes a
stale one, and `stage-dev --boot-ext` (or `andruna-app --art-root <root>
--framework --compile-boot`) compiles it when a test needs it. The cost of
each choice is measured in
[ADR 0103](../docs/decisions/0103-local-inner-loop.md).

### Farm outputs and sources shared by the worktrees

With `--run`, `--branch` or `--commit` the key of each stage comes from the
run's small marker artifact (`farm-key-<stage>-<arch>-<key>`, which holds
the stage's manifest), so every mode knows it before the outputs are
downloaded; only a run without a marker for the stage is downloaded
outright. Before downloading a stage, `fetch-guest` looks in the
other worktrees of the repository (and the main checkout): when one has
installed the same key and every file still matches the manifest (size
and SHA-256), it copies those files instead. Next it looks in
`out/guest-dev/farm-cache` of the main checkout, where it keeps each
artifact it downloads (the two newest keys per stage and architecture).
`ANDRUNA_FARM_CACHE=0` turns both off. guest-dev clones a project missing
from the shared AOSP checkout from another worktree's checkout at the
locked commit (a local clone shares the objects) and copies the SDK
build-tools archive from another worktree (build_boot.py checks its
SHA-256), before going to the network.

## How AOSP code is compiled

AOSP code is compiled **as Android code for a Windows target**: the clang
target is `x86_64-w64-windows-gnu` or `aarch64-w64-windows-gnu` (COFF
objects, Windows calling convention, the same ABI as Rust's gnullvm
targets), but the sources see an Android system. This follows the
architecture: AOSP C/C++ code "is compiled against Linux headers (bionic's)
and links to andruna-lx exports" ([02-architecture](../docs/spec/02-architecture.md);
andruna-lx in [03-components](../docs/spec/03-components.md)). The
alternative, the Windows code paths that libbase, liblog, libziparchive,
libartbase and libdexfile have for the SDK host tools, is not used: it runs
on the UCRT (its errno numbering, its file descriptors, no fork or Linux mmap
semantics), and libart has no Windows code path, so one process would mix
two C runtimes.

[`cmake/android.cmake`](cmake/android.cmake) does this with:

- `-nostdinc -nostdinc++` and this search order: the overlay
  ([`overlay/include`](overlay/include)), libc++ headers, bionic's
  `libc/include`, the kernel UAPI headers (`libc/kernel/uapi`, the
  architecture's `asm-*`, `libc/kernel/android/uapi`), clang's own headers.
- The Windows macros of the target removed (`-U_WIN32 -U__MINGW32__ ...`)
  and Android's defined: `__ANDROID__`, `__linux__`, `__unix__`, `ANDRUNA`,
  `__ANDROID_MIN_SDK_VERSION__=10000` (a platform build: every bionic API is
  declared).
- Linux layout rules where clang allows them: `-fno-short-wchar` (32-bit
  `wchar_t`) and `-mno-ms-bitfields` (GCC bitfield layout).
- Android defaults: `-fno-exceptions`, `-funwind-tables`, CodeView line
  tables (`-gline-tables-only -gcodeview`). Upstream warning sets with
  `-Werror` are not used (`-w`): the toolchain is newer than AOSP's.

The libc++ headers are llvm-mingw's. With `_WIN32` undefined they select
their Linux configuration (pthread threads, bionic locale), so the
**compiled** libc++ in llvm-mingw (Windows threads, UCRT locale) does not
match them. A libc++ and libc++abi built with the same flags against bionic
are needed before anything links. That libc++ is newer than AOSP's and no
longer includes some headers transitively;
[`andruna/libcxx_compat.h`](overlay/include/andruna/libcxx_compat.h) adds the
ones ART relies on.

### Data model

Windows targets are LLP64: `long` is 32 bits. Android's 64-bit ABI is LP64.
clang has no option to change the width of `long` on a Windows target (its
`x86_64-pc-cygwin` target is LP64 with the Windows calling convention, but
there is no ARM64 equivalent). The build therefore defines `__LP64__`, so
that bionic and AOSP choose their 64-bit layouts, and fixes the places where
bionic uses `long` for a 64-bit type:

- [`andruna/data_model.h`](overlay/include/andruna/data_model.h) (forced
  with `-include`) defines the kernel's `__kernel_long_t` and
  `__kernel_ulong_t` as `long long`, as the kernel headers allow for x32.
  `size_t`, `ssize_t`, `off_t`, `time_t`, `clock_t`, `suseconds_t`, `ino_t`
  and the other derived types are 64 bits.
- `patches/bionic/0001`: `int64_t` and `intptr_t` without `long`.
- `patches/bionic/0002`: the thread pointer passed to `arch_prctl`.

**Not fixed yet** (no compile error, but a layout or a value that differs
from Linux): every struct field, typedef and function parameter that bionic
or the UAPI headers spell `long` directly. Examples: `struct timespec`
(`tv_nsec`), `struct stat` on x86_64 (`st_nlink`, `st_blksize`,
`st_blocks`), `struct statvfs`, `rlim_t`, `fd_mask` (and so `fd_set`),
`sigset_t`, `struct sigaction` (`sa_flags`), `pthread_t` and the pthread
attribute types, `jmp_buf`, `ucontext_t`, `blkcnt_t`, `blksize_t`,
`fsblkcnt_t`, and functions that return or take `long` (`strtol`,
`sysconf`, `ftell`, `syscall`, `random`, `telldir`). There are about 190
such lines in `libc/include` alone. Two tools measure what is left:

- `python aosp/tools/data_model/compare.py` compiles bionic's headers both
  ways (this build, and a real Android LP64 build) and prints every size
  and offset that differs.
- Configuring with `-DANDRUNA_AOSP_WARNINGS=ON` replaces `-w` with
  `-Wformat`, `-Wshorten-64-to-32` and the pointer-cast warnings, which
  show AOSP code that stores 64-bit values in `long`.

The measurements, the options and a recommendation are in
[S1.md](../docs/plan/spike-results/S1.md#data-model); this needs a decision
before andruna-lx's export ABI grows.

## Licenses

Only permissively licensed parts of these projects are built and shipped
([ADR 0006](../docs/decisions/0006-open-source-permissive-dependencies.md)).
Some fetched repositories also contain files under other terms (for example
command-line programs or kernel headers), and a few components are public
domain rather than one of the listed licenses (dlmalloc, the LZMA SDK). The
build must not use files under non-permissive terms, and every AOSP module
that ships is recorded in `THIRD_PARTY_NOTICES`.

Built so far: Apache-2.0 (art, the bionic headers, system/*, the
libnativehelper headers, modules-utils; libbase also has BSD-licensed
files), MIT (fmtlib), Zlib (zlib, tinyxml2) and BSD-2-Clause (lz4 `lib/`).
The bionic kernel UAPI headers are generated from Linux headers and, as
their header comment says, contain only constants, structures and macros.
The libart attempt also reads dlmalloc's header (public domain). Not used:
lz4's GPL `programs/`, and libcap (BSD or GPL): libartbase's Android target
links it, but only the `art_exec` tool uses it.
