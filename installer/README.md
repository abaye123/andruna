# installer

The Andruna installer, built with NSIS
([ADR 0017](../docs/decisions/0017-installer-nsis.md)).

| File | Contents |
| --- | --- |
| `andruna.nsi` | The installer script |
| `lang/<language>.nsh` | Installer strings, `en-US` and `he-IL` (NSIS's own pages come translated with NSIS) |
| `lang/terms-<language>.txt` | The terms page's text, also shown by the manager; Hebrew is shown from `lang/terms-he-IL.rtf`, the same text with each paragraph right to left and right aligned, which a manager test keeps in step |
| `build.ps1` | Publishes, stages, signs, builds and verifies |
| `components/` | Makes the packages of the manager's page "Extra components", which are not in the installer ([README](components/README.md)) |

## Build

```powershell
$env:ANDRUNA_SIGN_THUMBPRINT = '<certificate thumbprint>'
powershell -ExecutionPolicy Bypass -File installer\build.ps1            # x64 and arm64
powershell -ExecutionPolicy Bypass -File installer\build.ps1 -Arch x64  # one architecture
powershell -ExecutionPolicy Bypass -File installer\build.ps1 -Unsigned  # local development only
powershell -ExecutionPolicy Bypass -File installer\build.ps1 -NoRuntime # manager, sysd, launcher only
powershell -ExecutionPolicy Bypass -File installer\build.ps1 -NoFramework # the runtime without the Android framework
powershell -ExecutionPolicy Bypass -File installer\build.ps1 -NoWebView # the framework without the WebView provider
```

Output: `out\installer\Andruna-<version>-setup-<arches>.exe`. The version
is `VersionPrefix` and `VersionSuffix` in `ui\Directory.Build.props`
(`0.1.0` and `alpha.1` make `0.1.0-alpha.1`), which must equal the
workspace version in `Cargo.toml` (sysd reports that one); the build
stops when they differ. The version resource takes the numeric part.

NSIS 3.11 is downloaded once into `.cache\nsis-3.11` and checked against its
SHA-256, or taken from `ANDRUNA_NSIS` (a folder with `makensis.exe`).

## What the installer does

- Installs per user into `%LOCALAPPDATA%\Programs\Andruna`, no administrator
  rights (`RequestExecutionLevel user`).
- Refuses to run before Windows 11, and when it has no build for the PC's
  processor; otherwise installs the matching architecture.
- Ends running Andruna processes of this user that run from the install
  folder (manager, sysd, launcher, andruna-app) before it replaces files.
- Prepares the runtime (see "The runtime" below).
- Creates the Start menu shortcut "Andruna" for `Andruna.Manager.exe`.
- Registers the package file types per user (P-3,
  [ADR 0034](../docs/decisions/0034-file-association-and-shortcuts.md)):
  ProgID `Andruna.Package` ("Install with Andruna" runs
  `Andruna.Manager.exe --install "%1"`) under `OpenWithProgids` of `.apk`,
  `.apks`, `.xapk` and `.apkm`; it becomes the default only for an
  extension that has no default in `HKCU\Software\Classes`.
- Registers the uninstaller in Windows "Installed apps" (HKCU).
- The uninstaller ends Andruna's processes, asks whether to remove
  installed Android apps and their data in `%LOCALAPPDATA%\Andruna`
  (default: keep; `/S` keeps them), then removes the manager's
  notification registration (`Andruna.Manager.exe --unregister`, and the
  `AppUserModelId\<manager path>` key Windows keeps after it), the Start
  menu shortcuts and "Installed apps" entries of Android apps that start
  this folder's `andruna-launch.exe` (ADR 0027) and the link schemes of
  Android apps it registered (ADR 0199), the program folder, the
  shortcut, the file types (only values it added) and the uninstall
  registration. When the user chose to remove the data, it first runs
  `andruna-sysd.exe --remove-keystore-keys` (hidden, before the program
  folder goes), which deletes the user's keystore keys from the TPM and
  software key storage providers (ADR 0091), and removes
  `%LOCALAPPDATA%\Andruna` at the end. Kept data keeps the keys.
  The updater's folder in it (`updates`) always goes.
- Ending the processes and removing what points into the program folder
  are done by the signed `andruna-sysd.exe` (`--stop-folder <dir>`,
  `--remove-registrations <dir>`, `crates/andruna-sysd/src/uninstall.rs`),
  not by a PowerShell script: a policy that blocks scripts on a managed PC
  does not stop them. Only when no sysd that knows `--stop-folder` is at
  hand (a folder an interrupted installation left, or one of a version
  from before it) the processes are ended by a single PowerShell command,
  which a script execution policy does not block.
- `/S` installs or uninstalls silently.

## Updates

Over an installed Andruna (its uninstaller is in the folder) the installer
unpacks everything into `<install folder>.new`, ends Andruna's processes,
and renames: the installed folder to `.old`, the new one into its place.
Until then the installed version is untouched. When a file is in use the
rename fails; it is tried for several seconds, then the installer says so
(Retry or Cancel) or, in an update, gives up. A file that cannot be written
ends the installation too. In both cases the installed version stays whole
and the exit code is 2. `.new` and `.old` left by a power cut are removed by
the next installation. This needs room for a second copy of the program.

The manager's updater ([ADR 0193](../docs/decisions/0193-automatic-updates.md))
starts the installer with parameters. **A manager starts installers of later
versions, so every later installer must understand these**, and must write
the same results:

| Parameter | Effect |
| --- | --- |
| `/UPDATE` | No welcome, terms and finish pages, no questions; writes `result.ini` next to the installer |
| `/RESTART` | Starts the manager at the end, also when the installed version was kept |
| `/IFIDLE` | After unpacking runs the installed `Andruna.Manager.exe --may-update`, and gives up when it exits with 10 (something is open) |
| `/LANG=<id>` | 1033 or 1037: the language of the window |
| `/S` | Silent |
| `/D=<folder>` | The install folder; the last parameter, never quoted |

`result.ini` has `status=` under `[result]`: `started` (written first; still
there when the installation broke off), `ok`, `busy` (`/IFIDLE` gave up) or
`in-use` (a file was in use, the installed version was kept).

`tests/installer/run.ps1` checks all this with the real script, stand-in
programs, and registry keys, shortcut and folders of its own. It never
touches an installed Andruna. CI runs it.

## The runtime

Unless `-NoRuntime` is given, each architecture's staging folder also gets
the runtime ([ADR 0043](../docs/decisions/0043-runtime-in-the-installer-and-boot-image-at-install.md)):

| Installed as | Taken from |
| --- | --- |
| `andruna-app.exe` | `target\<triple>\release\`, like sysd and the launcher |
| `art\` (`lib64`, `bin`, `javalib`, `icu`, and `tzdata` when built) | the guest ART root: `-ArtRootX64` / `-ArtRootArm64`, else `ANDRUNA_ART_ROOT_X64` / `ANDRUNA_ART_ROOT_ARM64`, else `out\guest\<arch>\art-root` (`python aosp/tools/build_guest.py --arch <arch> sysroot builtins bionic libcxx aosp art`, after `cargo xtask fetch`, `cargo xtask patch` and `python spikes/s1/java/build_boot.py`; arm64 is cross-built on x64) |
| `angle\`, `gles\` | ANGLE's DLLs ([ADR 0029](../docs/decisions/0029-angle-build-cmake-llvm-mingw.md)) and andruna-gles's guest stubs (see "Graphics runtime" below): `-AngleDirX64` / `-AngleDirArm64` and `-GlesDirX64` / `-GlesDirArm64`, else `ANDRUNA_ANGLE_DIR_<ARCH>` / `ANDRUNA_GLES_DIR_<ARCH>`, else `out\angle\<arch>\bin` and `out\gles\<arch>\guest` |
| `andruna-elf.exe`, `system\` (`bin\servicemanager`, `bin\andruna_inputd`, `lib64\`, `usr\keylayout`, `usr\keychars`) | the guest loader from `target\<triple>\release\`, and the system root sysd starts servicemanager and andruna_inputd from (see "System root" below): `-SystemRootX64` / `-SystemRootArm64`, else `ANDRUNA_SYSTEM_ROOT_<ARCH>`, else `out\guest\<arch>\system-root` |

Unless `-NoFramework` is given, the runtime also carries the Android
framework (ADR 0024, 0051, ADR 0043's amendment), so that sysd starts
framework packages through the system server:

| Installed as | Taken from |
| --- | --- |
| `art\bin\andruna_app_process`, `art\lib64\libandroid_runtime.so` and the libraries it links, `art\framework\` (`framework.jar`, `framework-location.jar`, `framework-telecom.jar`, the module jars, `framework-res.apk`) | the ART root, where the guest farm's framework-java and framework stages stage them (`cargo xtask fetch-guest --stage framework-java --stage framework`); the build fails when `andruna_sysd::framework_files` would |
| `art\framework\andruna-services.jar` | the system server's services: `-ServicesJar`, else `ANDRUNA_SERVICES_JAR`, else `out\services\andruna-services.jar` (`python java/services/build.py`) |
| `art\framework\andruna-webkit.jar` | the WebView provider ([ADR 0116](../docs/decisions/0116-webview-on-webview2.md), [ADR 0144](../docs/decisions/0144-webview-provider-package.md)): `-WebkitJar`, else `ANDRUNA_WEBKIT_JAR`, else `out\webkit\andruna-webkit.jar` (`python java/webkit/build.py`). Without it every app that creates a WebView fails (`MissingWebViewPackageException`), so a missing jar fails the build; `-NoWebView` builds without it on purpose (and leaves out one the ART root carries) |
| `system\lib64\` (added to the system root below) | every shared library of the hwui stage's output that the staged system and ART roots do not have (`libhwui.so`, `libgui.so`, `libui.so`, `libnativewindow.so`, `libnativedisplay.so`, `libandruna_overlay.so`, `libbinder_ndk.so`, ...), with the `DT_NEEDED` closure of the required ones checked: `-HwuiDirX64` / `-HwuiDirArm64`, else `ANDRUNA_HWUI_DIR_<ARCH>`, else `out\guest\<arch>\hwui\out` |

The framework's boot image extension (`art\framework\<isa>\`) is left
out like the boot image and written at install (below).

Every guest folder above is a stage of the guest build farm
([docs/plan/ci-build-farm.md](../docs/plan/ci-build-farm.md)):
`cargo xtask fetch-guest --stage art --stage angle --stage gles --stage input --stage hwui --stage framework-java --stage framework --arch <arch>`
puts them at the default paths, as the Installer workflow does.

The build checks that each ART root has what andruna-app needs and that
`libart.so`, the stubs and the DLLs are for the architecture, moves the
DWARF of the ELF files to the symbol archive (below) and strips it from
the staged copies (`llvm-strip --strip-debug`; `.symtab` stays for crash
reports), leaves out any boot image (`javalib\<isa>\`),
and signs the ANGLE DLLs with the rest. A missing or incomplete input fails the
build with the command that makes it; `-BuildRuntime` runs those commands
for a missing one. The build prints the staged sizes and the installer
size.

At install, after copying the files, the installer runs
`andruna-sysd --prepare-runtime`: it grants the `andrunaRuntime`
capability read and execute on the install folder (ADR 0036) and writes
the boot image with `andruna-app --compile-boot` into
`art\javalib\<isa>\` (x64: 9 files, 36.4 MiB, 1.5 to 3.3 s), then, with
the framework, its boot image extension with `andruna-app --framework
--compile-boot` into `art\framework\<isa>\`. The
program folder is new in every update, so an update never keeps the
previous runtime's boot image. If the step fails the install still succeeds; sysd
grants again and writes a missing boot image in the background at a
start, up to three failures per runtime build.

The step is bounded (ADR 0221): it needs free disk space and memory to
start, runs in a job with a memory limit, keeps a capped part of the
compiler's output and is stopped when it writes too much, the disk runs
low or it takes more than 10 minutes. Each step is logged with its timing
and sizes to `%LOCALAPPDATA%\Andruna\logs\sysd.log`. `--prepare-runtime`
ends with 5 for too little disk space and 6 for too little memory, which
the installer tells the user. Before it changes anything, the installer
checks that the install drive has room for the unpacked files
(`STAGE_<ARCH>_MB`, written by `build.ps1`) and the runtime step; if not,
it ends with 3 and reports `no-space` in `result.ini`.

The installer logs each step with a timestamp and the free space on the
install drive and the drive of `$TEMP` to
`%LOCALAPPDATA%\Andruna\logs\installer.log` (one older copy,
`installer.1.log`, past 256 KiB): start, space check, unpacking and its
size, every external command with its exit code, the swap and the end.
Only one installer runs at a time; a second one ends with 4 and reports
`busy-installer` (ADR 0221).

## Slots for the Rust executables

Each architecture's staging folder gets, next to the manager:

| File | Taken from |
| --- | --- |
| `andruna-sysd.exe` | `target\<triple>\release\` (`cargo xtask build --arch <arch> --release`) |
| `andruna-launch.exe` | the same folder |
| `andruna-app.exe` | the same folder (with the runtime) |
| `andruna-elf.exe` | the same folder (with the runtime; runs the system root's programs) |

`<triple>` is `x86_64-pc-windows-gnullvm` or `aarch64-pc-windows-gnullvm`.
`build.ps1` builds them first (`cargo xtask build --arch <arch> --release`,
then `cargo xtask sign --arch <arch> --release` unless `-Unsigned`), so it
needs Rust and llvm-mingw (`cargo xtask toolchain`). `-SkipRustBuild` uses
the files already in `target\`; `-RustBinDir <dir>` takes them from
`<dir>\x64\` and `<dir>\arm64\`. A missing file fails the build.

### Graphics runtime

OpenGL ES for app processes ([ADR 0048](../docs/decisions/0048-gles-runtime-layout-and-native-programs.md))
goes next to `andruna-app.exe`:

| Folder | Files | Taken from |
| --- | --- | --- |
| `angle\` | `libEGL.dll`, `libGLESv2.dll` (ANGLE on Direct3D 11) | `out\angle\<arch>\bin\` (`cargo xtask angle-build --arch <arch>`) |
| `gles\` | `libEGL.so`, `libGLESv1_CM.so`, `libGLESv2.so`, `libGLESv3.so`, `libandruna_window.so` (guest stubs, Android ELF; required) and the other guest libraries of the folder (`libandruna_gralloc.so`) | `out\gles\<arch>\guest\` (`python crates/andruna-gles/tools/build_guest.py --arch <arch>`) |

andruna-app finds them there (`ANDRUNA_ANGLE_DIR` and `ANDRUNA_GLES_GUEST`
override the folders). The ANGLE DLLs are signed like the other DLLs; the
guest `.so` files are not Windows binaries and are not signed. The test
programs in `out\gles\<arch>\guest\` (`gles_test`, `gles_window`,
`gles_demo`) are not shipped.

### System root

sysd starts servicemanager (ADR 0041) and then andruna_inputd (ADR 0054)
when `system\bin\servicemanager` is next to it, with `andruna-elf.exe`
from the same folder (`crates/andruna-sysd/src/binder.rs`, `input.rs`).
The build stages, from the input stage's `system-root`:

| Installed as | Files |
| --- | --- |
| `system\bin\` | `servicemanager`, `andruna_inputd` (not the stages' test programs) |
| `system\lib64\` | the libraries those two need, found by following their `DT_NEEDED` entries in the system root's `lib64` (today bionic with `ld-android.so` and `libdl_android.so`, `libc++.so.1`, liblog, libbase, libcutils, libutils, libvndksupport, libapexsupport, libbinder, libinput; `libandruna_host.so` is andruna-elf's own) |
| `system\usr\` | the generic key maps (`keylayout\Generic.kl`, `keychars\Generic.kcm`, `Virtual.kcm`) |

The ELF files are stripped like the ART root's, their DWARF goes to the
symbol archive. The installer removes `system\` before copying, like
`art\`. The `andrunaRuntime` ACE that `--prepare-runtime` sets on the
install folder is inherited by `system\` and `andruna-elf.exe`.

The build checks with llvm-objdump that the Rust executables import no DLL
that llvm-mingw ships (libc++, libunwind, libwinpthread and the like): the
installer does not carry them, so the executables use only Windows system
DLLs and the UCRT.

## Symbol archive

Every build also writes, per architecture,
`out\symbols\Andruna-<version>-symbols-<arch>.zip` (`-SymbolsDir` for
another folder). It is published with the release, beside the installer
([ADR 0280](../docs/decisions/0280-an-app-problem-given-to-the-users-own-agent.md)),
and never goes into the installer (the build fails if a `.debug` or `.pdb`
file is in a staging folder). It holds:

| What | Where in the archive | Key |
| --- | --- | --- |
| DWARF of every staged guest ELF file (`art\`, `gles\`, `system\`), split off with `llvm-objcopy --only-keep-debug` before the staged copy is stripped | `.build-id/<xx>/<rest>.debug` | GNU build id (every guest link passes `--build-id=sha1`) |
| A copy of the Rust executables and of ANGLE's DLLs as built, with their DWARF (release builds keep line tables) | `pe/<name>/<CodeView id>/<name>` | CodeView id (`pdb-id=` in crash reports) |
| The Manager's PDBs (removed from the staging folder) | `dotnet/<path>` | path |
| `manifest.tsv`: every staged file with its kind, id, shipped size, debug size, installed path and archive path (`-` when it carries no debug information) | | |

ANGLE's DLLs are stripped in the staging folder only when they are not
signed yet (stripping breaks a signature); the Rust executables ship as
built. `cargo xtask symbolize <report> [--symbols <zip-or-dir>]` resolves a
crash report with it; see
[docs/plan/phase4/symbols.md](../docs/plan/phase4/symbols.md). CI uploads
the archives as the `symbols` artifact of the installer workflow.

## Tests

`tests/e2e/run.ps1` installs the built installer into a separate folder,
installs real packages through sysd, runs Java code from one, takes
screenshots of the manager, uninstalls everything and restores the user's
profile (`tests/e2e/README.md`); it checks that the installed sysd runs
servicemanager and andruna_inputd. CI builds the installer with the
runtime for both architectures from the guest farm's outputs
(`.github/workflows/installer.yml`, unsigned).

## Signing

Every `.exe` and `.dll` in the staging folder without a signature (our own
binaries) is signed with `signtool sign /sha1 <thumbprint> /fd sha256 /tr
http://timestamp.digicert.com /td sha256`; files already signed by their
vendor keep that signature. The installer and the uninstaller inside it are
signed by makensis (`!finalize`, `!uninstfinalize`). The build then checks
signer thumbprint and timestamp of each file it signed. A self-signed
development certificate makes `Get-AuthenticodeSignature` report
`UnknownError`; that is expected.

`signtool.exe` is the newest one in the Windows 10/11 SDK, or
`ANDRUNA_SIGNTOOL`.
