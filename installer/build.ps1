<#
.SYNOPSIS
Builds the Andruna installer (ADR 0017).

.DESCRIPTION
1. Builds the Rust release executables (andruna-sysd.exe, andruna-launch.exe)
   for each architecture with `cargo xtask build --arch <arch> --release` and
   signs them with `cargo xtask sign`. -SkipRustBuild uses the existing
   target\<triple>\release\ files, -RustBinDir another folder.
2. Checks that the Rust executables import no llvm-mingw runtime DLL
   (libc++, libunwind, libwinpthread, ...), which the installer does not carry.
   With the runtime (the default), andruna-app.exe is one of them, and the
   guest ART root of each architecture is checked and staged as art\ next
   to it (debug sections stripped, no boot image: the installer writes the
   boot image on the user's PC, ADR 0043). The ART root comes from
   -ArtRootX64 / -ArtRootArm64, ANDRUNA_ART_ROOT_X64 / ANDRUNA_ART_ROOT_ARM64
   or out\guest\<arch>\art-root. ANGLE's libEGL.dll and libGLESv2.dll (ADR
   0029) are staged in angle\ from -AngleDirX64 / -AngleDirArm64,
   ANDRUNA_ANGLE_DIR_X64 / ANDRUNA_ANGLE_DIR_ARM64 or out\angle\<arch>\bin
   and signed with the rest; andruna-gles's guest stubs (ADR 0048) in gles\
   from -GlesDirX64 / -GlesDirArm64, ANDRUNA_GLES_DIR_X64 /
   ANDRUNA_GLES_DIR_ARM64 or out\gles\<arch>\guest. The system root sysd
   starts servicemanager and andruna_inputd from is staged as system\
   (bin\servicemanager, bin\andruna_inputd, the libraries they need in
   lib64, the key maps in usr) from -SystemRootX64 / -SystemRootArm64,
   ANDRUNA_SYSTEM_ROOT_X64 / ANDRUNA_SYSTEM_ROOT_ARM64 or
   out\guest\<arch>\system-root (the guest farm's input stage), with
   andruna-elf.exe next to sysd. -BuildRuntime builds a
   missing ART root (aosp/tools/build_guest.py), ANGLE build (cargo xtask
   angle-build), stub set (crates/andruna-gles/tools/build_guest.py) or
   system root (aosp/tools/build_guest.py input). The guest farm has all of
   them: cargo xtask fetch-guest --stage art,angle,gles,input --arch <arch>.
   A missing or incomplete one fails the build; -NoRuntime builds an
   installer without the runtime (manager, sysd and launcher only).
   With the runtime, the Android framework is staged too (ADR 0024, 0051):
   the framework's jars, framework-res.apk, andruna_app_process and the
   framework natives come with the ART root (the guest farm's
   framework-java and framework stages stage them there), the system
   server's andruna-services.jar from -ServicesJar, ANDRUNA_SERVICES_JAR or
   out\services\andruna-services.jar (python java/services/build.py), and
   the graphics libraries (libhwui.so and the libraries it links, the
   farm's hwui stage) into system\lib64 from -HwuiDirX64 / -HwuiDirArm64,
   ANDRUNA_HWUI_DIR_X64 / ANDRUNA_HWUI_DIR_ARM64 or out\guest\<arch>\hwui\out.
   The framework's boot image extension is written at install, like the
   boot image. A missing piece fails the build; -NoFramework builds an
   installer whose runtime refuses framework apps, as before. The WebView
   provider (ADR 0116, 0144), andruna-webkit.jar, comes with the framework
   from -WebkitJar, ANDRUNA_WEBKIT_JAR or out\webkit\andruna-webkit.jar
   (python java/webkit/build.py); a missing one fails the build too, and
   -NoWebView builds an installer whose apps get no WebView (creating one
   fails as on a device without a WebView package). microG (ADR 0178),
   the release files pinned in microg.json, comes with the framework as
   microg\ from -MicrogDir, ANDRUNA_MICROG_DIR or out\microg (cargo xtask
   fetch-microg), checked against the pinned SHA-256; a missing or
   different file fails the build, and -NoMicrog builds an installer
   without Google services.
3. Publishes Andruna.Manager self-contained for each architecture and stages
   the Rust executables next to it.
4. Signs every .exe and .dll in the staged files that has no signature yet
   (our own binaries; files already signed by their vendor keep that signature).
5. Builds one installer with NSIS that installs the files matching the PC's
   processor, and signs the installer and its uninstaller.
6. Checks the signatures: signer thumbprint and timestamp.
7. Writes the symbol archive of each architecture,
   <SymbolsDir>\Andruna-<version>-symbols-<arch>.zip (default out\symbols),
   with `cargo xtask symbols` (docs/plan/phase4/symbols.md, ADR 0043): the
   DWARF of every staged guest ELF file, split off with llvm-objcopy
   --only-keep-debug before the staged copy is stripped, stored by GNU
   build id; a copy of every staged PE image of ours that carries DWARF
   (the Rust executables, ANGLE), stored by CodeView id; the Manager's
   PDBs; and manifest.tsv listing every file with its id and sizes. The
   archive is kept with the release and never goes into the installer.

Signing uses the certificate whose thumbprint is in ANDRUNA_SIGN_THUMBPRINT,
from the current user's or the machine's certificate store. -Unsigned builds
an unsigned installer for local development and CI.

NSIS is taken from ANDRUNA_NSIS (a folder containing makensis.exe) or
downloaded once into .cache\nsis-<version> and checked against its pinned
SHA-256.

.EXAMPLE
pwsh installer\build.ps1
pwsh installer\build.ps1 -Arch x64 -Unsigned
pwsh installer\build.ps1 -Arch x64 -Unsigned -NoWebView
#>
[CmdletBinding()]
param(
    [ValidateSet('x64', 'arm64')]
    [string[]] $Arch = @('x64', 'arm64'),
    [string] $Configuration = 'Release',
    [string] $OutDir,
    [string] $RustBinDir,
    [switch] $SkipRustBuild,
    [switch] $Unsigned,
    [switch] $NoRuntime,
    [switch] $BuildRuntime,
    [string] $ArtRootX64,
    [string] $ArtRootArm64,
    [string] $AngleDirX64,
    [string] $AngleDirArm64,
    [string] $GlesDirX64,
    [string] $GlesDirArm64,
    [string] $SystemRootX64,
    [string] $SystemRootArm64,
    [switch] $NoFramework,
    [string] $ServicesJar,
    [switch] $NoWebView,
    [string] $WebkitJar,
    [string] $HwuiDirX64,
    [string] $HwuiDirArm64,
    [switch] $NoMicrog,
    [string] $MicrogDir,
    [string] $SymbolsDir
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Repo = Split-Path -Parent $PSScriptRoot
if (-not $OutDir) { $OutDir = Join-Path $Repo 'out\installer' }
if (-not $SymbolsDir) { $SymbolsDir = Join-Path $Repo 'out\symbols' }

# Pinned NSIS release (zlib/libpng license; see ADR 0017).
$NsisVersion = '3.11'
$NsisUrl = "https://downloads.sourceforge.net/project/nsis/NSIS%203/$NsisVersion/nsis-$NsisVersion.zip"
$NsisSha256 = 'c7d27f780ddb6cffb4730138cd1591e841f4b7edb155856901cdf5f214394fa1'

$TimestampUrl = 'http://timestamp.digicert.com'
$RustTriples = @{ x64 = 'x86_64-pc-windows-gnullvm'; arm64 = 'aarch64-pc-windows-gnullvm' }
# Rust executables the installer carries; the build fails when one is missing.
$RustBinaries = @('andruna-sysd.exe', 'andruna-launch.exe')
# andruna-elf runs the system root's programs (servicemanager, andruna_inputd).
if (-not $NoRuntime) { $RustBinaries += 'andruna-app.exe', 'andruna-elf.exe' }
# ELF e_machine of each architecture's guest code.
$ElfMachine = @{ x64 = 62; arm64 = 183 }
# What andruna-app needs in the ART root (crates/andruna-app/src/layout.rs:
# BOOT_JARS, libart, bionic, dalvikvm, dex2oat, Conscrypt's JNI library and
# the time zone data).
$ArtRequired = @('lib64\libart.so', 'lib64\libdexfile.so', 'lib64\libc.so', 'bin\dalvikvm', 'bin\dex2oat',
    'javalib\core-oj.jar', 'javalib\core-libart.jar', 'javalib\core-icu4j.jar', 'javalib\bouncycastle.jar',
    'javalib\conscrypt.jar', 'javalib\okhttp.jar', 'lib64\libjavacrypto.so', 'tzdata\etc\tz\tzdata')
# What sysd needs in the ART root to start framework packages
# (andruna_sysd::framework_files), andruna-services.jar aside, which the
# build adds.
$FrameworkRequired = @('bin\andruna_app_process', 'lib64\libandroid_runtime.so', 'framework\framework.jar',
    'framework\framework-location.jar', 'framework\framework-telecom.jar', 'framework\framework-res.apk')
# The graphics libraries framework processes load from the system root
# (ADR 0076: the android.graphics JNI is in libhwui.so).
$HwuiRequired = @('libhwui.so', 'libandruna_overlay.so', 'libgui.so', 'libui.so', 'libnativewindow.so', 'libnativedisplay.so')

function Invoke-Cargo([string[]] $CargoArgs) {
    Push-Location $Repo
    try {
        & cargo @CargoArgs
        if ($LASTEXITCODE -ne 0) { throw "cargo $($CargoArgs -join ' ') failed" }
    }
    finally { Pop-Location }
}

# Adds staged files to an architecture's symbol directory (cargo xtask
# symbols add; paths in the manifest relative to the staged install folder).
# -Strip then strips their debug sections (.symtab stays): only for files
# not yet signed, since stripping a signed PE image breaks its signature.
function Add-Symbols([string] $Dir, [string] $Root, [string[]] $Files, [switch] $Strip) {
    $Files = @($Files | Where-Object { $_ })
    for ($i = 0; $i -lt $Files.Count; $i += 40) {
        $batch = $Files[$i..([Math]::Min($i + 39, $Files.Count - 1))]
        $a = @('xtask', 'symbols', 'add', '--dir', $Dir, '--root', $Root)
        if ($Strip) { $a += '--strip' }
        Invoke-Cargo ($a + $batch)
    }
}

function Get-LlvmMingw {
    $dir = if ($env:ANDRUNA_LLVM_MINGW) { $env:ANDRUNA_LLVM_MINGW } else { 'C:\tools\llvm-mingw' }
    if (-not (Test-Path (Join-Path $dir 'bin\llvm-objdump.exe'))) {
        throw "llvm-mingw not found at $dir (run cargo xtask toolchain or set ANDRUNA_LLVM_MINGW)"
    }
    $dir
}

# The installer carries no llvm-mingw runtime DLL, so the Rust executables must
# not import one: every DLL that llvm-mingw ships for any target is refused.
function Test-NoToolchainDlls([string] $LlvmMingw, [string[]] $Files) {
    $objdump = Join-Path $LlvmMingw 'bin\llvm-objdump.exe'
    $forbidden = Get-ChildItem $LlvmMingw -Recurse -Filter *.dll | ForEach-Object { $_.Name.ToLowerInvariant() } | Sort-Object -Unique
    foreach ($f in $Files) {
        $imports = & $objdump -p $f | Select-String 'DLL Name:\s*(\S+)' | ForEach-Object { $_.Matches[0].Groups[1].Value }
        if ($LASTEXITCODE -ne 0) { throw "llvm-objdump failed on $f" }
        $bad = @($imports | Where-Object { $forbidden -contains $_.ToLowerInvariant() })
        if ($bad.Count -gt 0) { throw "$f imports llvm-mingw runtime DLLs: $($bad -join ', ')" }
        Write-Host "  imports of $(Split-Path -Leaf $f): $((@($imports) | Sort-Object -Unique) -join ', ')"
    }
}

# WebView2Loader.dll for an architecture, from the webview2-com-sys package
# cargo fetched (its x64 and arm64 directories carry Microsoft's loader).
function Resolve-WebView2Loader([string] $A) {
    $meta = & cargo metadata --format-version 1 --manifest-path (Join-Path $Repo 'crates\andruna-webview\Cargo.toml') | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
    $pkg = $meta.packages | Where-Object { $_.name -eq 'webview2-com-sys' } | Select-Object -First 1
    if (-not $pkg) { throw 'webview2-com-sys is not among the dependencies' }
    $dll = Join-Path (Split-Path -Parent $pkg.manifest_path) "$A\WebView2Loader.dll"
    if (-not (Test-Path $dll)) { throw "$dll does not exist" }
    $dll
}

# The product version from ui\Directory.Build.props: VersionPrefix (a.b.c)
# and an optional VersionSuffix (alpha.1), as `a.b.c[-suffix]`. Cargo.toml's
# workspace version must be the same.
function Get-Version {
    $props = [xml](Get-Content (Join-Path $Repo 'ui\Directory.Build.props') -Raw)
    $group = $props.Project.PropertyGroup | Where-Object { $_.VersionPrefix } | Select-Object -First 1
    if (-not $group) { throw 'ui\Directory.Build.props has no VersionPrefix' }
    $prefix = $group.VersionPrefix
    if ($prefix -notmatch '^\d+\.\d+\.\d+$') { throw "ui\Directory.Build.props has no a.b.c VersionPrefix (found '$prefix')" }
    $suffix = $group.VersionSuffix
    $v = if ($suffix) { "$prefix-$suffix" } else { $prefix }
    $cargo = Select-String -Path (Join-Path $Repo 'Cargo.toml') -Pattern '^version = "(.+)"' | Select-Object -First 1
    if (-not $cargo -or $cargo.Matches[0].Groups[1].Value -ne $v) {
        throw "Cargo.toml's workspace version is not $v (ui\Directory.Build.props)"
    }
    [pscustomobject]@{ Full = $v; Numeric = $prefix }
}

function Get-Makensis {
    if ($env:ANDRUNA_NSIS) {
        $exe = Join-Path $env:ANDRUNA_NSIS 'makensis.exe'
        if (-not (Test-Path $exe)) { throw "ANDRUNA_NSIS is set but $exe does not exist" }
        return $exe
    }

    $dir = Join-Path $Repo ".cache\nsis-$NsisVersion"
    $exe = Join-Path $dir "nsis-$NsisVersion\makensis.exe"
    if (Test-Path $exe) { return $exe }

    New-Item -ItemType Directory -Force $dir | Out-Null
    $zip = Join-Path $dir "nsis-$NsisVersion.zip"
    Write-Host "Downloading NSIS $NsisVersion"
    & curl.exe -sSfL -o $zip $NsisUrl
    if ($LASTEXITCODE -ne 0) { throw "downloading $NsisUrl failed" }
    $hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant()
    if ($hash -ne $NsisSha256) {
        Remove-Item $zip
        throw "NSIS archive SHA-256 is $hash, expected $NsisSha256"
    }
    & tar.exe -xf $zip -C $dir
    if ($LASTEXITCODE -ne 0) { throw "extracting $zip failed" }
    $exe
}

function Get-SignTool {
    if ($env:ANDRUNA_SIGNTOOL) { return $env:ANDRUNA_SIGNTOOL }
    $kits = 'C:\Program Files (x86)\Windows Kits\10\bin'
    $hostArch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }
    $found = Get-ChildItem $kits -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^10\.' } |
        Sort-Object { [version]$_.Name } -Descending |
        ForEach-Object { Join-Path $_.FullName "$hostArch\signtool.exe" } |
        Where-Object { Test-Path $_ } |
        Select-Object -First 1
    if (-not $found) { throw 'signtool.exe not found; install the Windows SDK or set ANDRUNA_SIGNTOOL' }
    $found
}

function Invoke-Sign([string] $SignTool, [string] $Thumbprint, [string[]] $Files) {
    if (-not $Files) { return }
    # signtool accepts many files per call; batches keep the command line short.
    for ($i = 0; $i -lt $Files.Count; $i += 50) {
        $batch = $Files[$i..([Math]::Min($i + 49, $Files.Count - 1))]
        & $SignTool sign /sha1 $Thumbprint /fd sha256 /tr $TimestampUrl /td sha256 /q @batch
        if ($LASTEXITCODE -ne 0) { throw "signtool failed on: $($batch -join ', ')" }
    }
}

function Test-Signature([string] $File, [string] $Thumbprint) {
    $sig = Get-AuthenticodeSignature $File
    if (-not $sig.SignerCertificate) { throw "$File is not signed" }
    if ($sig.SignerCertificate.Thumbprint -ne $Thumbprint) {
        throw "$File is signed by $($sig.SignerCertificate.Thumbprint), expected $Thumbprint"
    }
    if (-not $sig.TimeStamperCertificate) { throw "$File has no timestamp" }
    [pscustomobject]@{
        File = Split-Path -Leaf $File
        Status = $sig.Status
        Signer = $sig.SignerCertificate.Thumbprint
        Timestamp = $sig.TimeStamperCertificate.Subject
    }
}

function Get-ArtRootProblem([string] $Dir, [string] $A) {
    if (-not (Test-Path $Dir)) { return "$Dir does not exist" }
    $missing = @($ArtRequired | Where-Object { -not (Test-Path (Join-Path $Dir $_)) })
    if (-not (Get-ChildItem (Join-Path $Dir 'icu') -Filter 'icudt*.dat' -ErrorAction SilentlyContinue)) { $missing += 'icu\icudt*.dat' }
    if ($missing.Count -gt 0) { return "$Dir is incomplete; missing: $($missing -join ', ')" }
    # The guest code must be for this architecture.
    $head = [byte[]]::new(20)
    $fs = [IO.File]::OpenRead((Join-Path $Dir 'lib64\libart.so'))
    try { [void]$fs.Read($head, 0, 20) } finally { $fs.Dispose() }
    $machine = [BitConverter]::ToUInt16($head, 18)
    if ($head[0] -ne 0x7f -or $machine -ne $ElfMachine[$A]) {
        return "$Dir\lib64\libart.so is not an ELF file for $A (e_machine $machine)"
    }
    $null
}

# Builds the guest ART root of one architecture (crates/andruna-app/README.md):
# boot class path jars, then the guest userland and ART (arm64 is cross-built).
function Invoke-ArtRootBuild([string] $A) {
    Push-Location $Repo
    try {
        if (-not (Test-Path 'third_party\aosp\art\.git')) {
            & cargo xtask fetch; if ($LASTEXITCODE -ne 0) { throw 'cargo xtask fetch failed' }
        }
        & cargo xtask patch; if ($LASTEXITCODE -ne 0) { throw 'cargo xtask patch failed' }
        $jars = if ($env:ANDRUNA_BOOT_JARS) { $env:ANDRUNA_BOOT_JARS } else { 'out\s1\java' }
        if (-not (Test-Path (Join-Path $jars 'core-oj.jar'))) {
            & python spikes/s1/java/build_boot.py --skip-verify
            if ($LASTEXITCODE -ne 0) { throw 'spikes/s1/java/build_boot.py failed' }
        }
        $steps = @('sysroot', 'builtins', 'bionic', 'libcxx', 'aosp', 'art')
        & python aosp/tools/build_guest.py --arch $A @steps
        if ($LASTEXITCODE -ne 0) { throw "aosp/tools/build_guest.py --arch $A failed" }
    }
    finally { Pop-Location }
}

function Resolve-ArtRoot([string] $A) {
    $given = if ($A -eq 'x64') { $ArtRootX64 } else { $ArtRootArm64 }
    $envName = "ANDRUNA_ART_ROOT_$($A.ToUpperInvariant())"
    $fromEnv = [Environment]::GetEnvironmentVariable($envName)
    $dir = if ($given) { $given } elseif ($fromEnv) { $fromEnv } else { Join-Path $Repo "out\guest\$A\art-root" }
    $dir = [IO.Path]::GetFullPath($dir)
    $problem = Get-ArtRootProblem $dir $A
    if ($problem -and $BuildRuntime -and -not $given -and -not $fromEnv) {
        Write-Host "Building the ART root for $A ($problem)"
        Invoke-ArtRootBuild $A
        $problem = Get-ArtRootProblem $dir $A
    }
    if ($problem) {
        throw "No usable ART root for ${A}: $problem. Build it (python aosp/tools/build_guest.py --arch $A sysroot builtins bionic libcxx aosp art, see crates/andruna-app/README.md), pass -BuildRuntime, point -ArtRoot$(if ($A -eq 'x64') { 'X64' } else { 'Arm64' }) or $envName at one, or pass -NoRuntime for an installer without the runtime."
    }
    $dir
}

# Stages the ART root as <stage>\art: everything except boot images and
# the framework's boot image extension (the installer writes them on the
# user's PC, ADR 0043). The DWARF of the ELF files goes to the symbol
# directory and their debug sections are stripped (.symtab stays for crash
# reports).
function Copy-ArtRoot([string] $Src, [string] $Dst, [string] $SymDir, [string] $Stage) {
    New-Item -ItemType Directory -Force $Dst | Out-Null
    foreach ($d in Get-ChildItem $Src -Directory) {
        if ($d.Name -in 'javalib', 'framework') {
            New-Item -ItemType Directory -Force (Join-Path $Dst $d.Name) | Out-Null
            Get-ChildItem $d.FullName -File | Copy-Item -Destination (Join-Path $Dst $d.Name)
        }
        else {
            Copy-Item -Recurse $d.FullName (Join-Path $Dst $d.Name)
        }
    }
    # system-bin: the programs of the guest's /system/bin (ADR 0225, ADR 0276).
    $elfDirs = @('lib64', 'bin', 'system-bin') | ForEach-Object { Join-Path $Dst $_ } | Where-Object { Test-Path $_ }
    $elf = foreach ($f in Get-ChildItem $elfDirs -File) {
        $b = [byte[]]::new(4)
        $fs = [IO.File]::OpenRead($f.FullName)
        try { [void]$fs.Read($b, 0, 4) } finally { $fs.Dispose() }
        if ($b[0] -eq 0x7f -and $b[1] -eq 0x45 -and $b[2] -eq 0x4c -and $b[3] -eq 0x46) { $f.FullName }
    }
    Add-Symbols $SymDir $Stage @($elf) -Strip
}

$AngleDlls = @('libEGL.dll', 'libGLESv2.dll')
$PeMachine = @{ x64 = 0x8664; arm64 = 0xAA64 }

function Get-AngleProblem([string] $Dir, [string] $A) {
    foreach ($d in $AngleDlls) {
        $p = Join-Path $Dir $d
        if (-not (Test-Path $p)) { return "$p does not exist" }
        $b = [IO.File]::ReadAllBytes($p)
        $pe = [BitConverter]::ToInt32($b, 0x3c)
        $m = [BitConverter]::ToUInt16($b, $pe + 4)
        if ($m -ne $PeMachine[$A]) { return "$p is not a $A DLL (machine 0x$('{0:X4}' -f $m))" }
    }
    $null
}

# ANGLE's DLLs (crates/andruna-gles/README.md: andruna-gles loads them from
# the angle folder next to the executable).
function Resolve-AngleDir([string] $A) {
    $given = if ($A -eq 'x64') { $AngleDirX64 } else { $AngleDirArm64 }
    $envName = "ANDRUNA_ANGLE_DIR_$($A.ToUpperInvariant())"
    $fromEnv = [Environment]::GetEnvironmentVariable($envName)
    $dir = if ($given) { $given } elseif ($fromEnv) { $fromEnv } else { Join-Path $Repo "out\angle\$A\bin" }
    $dir = [IO.Path]::GetFullPath($dir)
    $problem = Get-AngleProblem $dir $A
    if ($problem -and $BuildRuntime -and -not $given -and -not $fromEnv) {
        Write-Host "Building ANGLE for $A ($problem)"
        Invoke-Cargo @('xtask', 'angle-build', '--arch', $A)
        $problem = Get-AngleProblem $dir $A
    }
    if ($problem) {
        throw "No usable ANGLE build for ${A}: $problem. Build it with cargo xtask angle-build --arch $A, pass -BuildRuntime, point -AngleDir$(if ($A -eq 'x64') { 'X64' } else { 'Arm64' }) or $envName at one, or pass -NoRuntime."
    }
    $dir
}

# andruna-gles's guest stub libraries (ADR 0048), ELF for the guest.
$GlesStubs = @('libEGL.so', 'libGLESv1_CM.so', 'libGLESv2.so', 'libGLESv3.so', 'libandruna_window.so',
    # HostBridge's natives of the WebView provider (ADR 0116).
    'libandruna_webview.so',
    # Vulkan's library (ADR 0265), which apps see only where the PC's driver
    # is usable: in a directory of its own.
    'vulkan\libvulkan.so')

function Get-GlesProblem([string] $Dir, [string] $A) {
    foreach ($s in $GlesStubs) {
        $p = Join-Path $Dir $s
        if (-not (Test-Path $p)) { return "$p does not exist" }
        $b = [byte[]]::new(20)
        $fs = [IO.File]::OpenRead($p)
        try { [void]$fs.Read($b, 0, 20) } finally { $fs.Dispose() }
        if ($b[0] -ne 0x7f -or [BitConverter]::ToUInt16($b, 18) -ne $ElfMachine[$A]) { return "$p is not an ELF file for $A" }
    }
    $null
}

function Resolve-GlesDir([string] $A) {
    $given = if ($A -eq 'x64') { $GlesDirX64 } else { $GlesDirArm64 }
    $envName = "ANDRUNA_GLES_DIR_$($A.ToUpperInvariant())"
    $fromEnv = [Environment]::GetEnvironmentVariable($envName)
    $dir = if ($given) { $given } elseif ($fromEnv) { $fromEnv } else { Join-Path $Repo "out\gles\$A\guest" }
    $dir = [IO.Path]::GetFullPath($dir)
    $problem = Get-GlesProblem $dir $A
    if ($problem -and $BuildRuntime -and -not $given -and -not $fromEnv) {
        Write-Host "Building the GLES guest stubs for $A ($problem)"
        Push-Location $Repo
        try {
            foreach ($c in 'andruna-gles', 'andruna-vulkan') {
                & python crates/$c/tools/build_guest.py --arch $A
                if ($LASTEXITCODE -ne 0) { throw "crates/$c/tools/build_guest.py failed" }
            }
        }
        finally { Pop-Location }
        $problem = Get-GlesProblem $dir $A
    }
    if ($problem) {
        throw "No GLES guest stubs for ${A}: $problem. Build them with python crates/andruna-gles/tools/build_guest.py --arch $A, pass -BuildRuntime, point -GlesDir$(if ($A -eq 'x64') { 'X64' } else { 'Arm64' }) or $envName at them, or pass -NoRuntime."
    }
    $dir
}

# The system root (crates/andruna-sysd/src/binder.rs, input.rs): the
# programs sysd starts and what they need. The test programs of the binder
# and input stages stay out.
$SystemPrograms = @('servicemanager', 'andruna_inputd')
$SystemRequired = @('bin\servicemanager', 'bin\andruna_inputd', 'lib64\libbinder.so', 'lib64\libinput.so', 'lib64\libc.so',
    'usr\keychars\Generic.kcm', 'usr\keylayout\Generic.kl')

function Get-SystemRootProblem([string] $Dir, [string] $A) {
    if (-not (Test-Path $Dir)) { return "$Dir does not exist" }
    $missing = @($SystemRequired | Where-Object { -not (Test-Path (Join-Path $Dir $_)) })
    if ($missing.Count -gt 0) { return "$Dir is incomplete; missing: $($missing -join ', ')" }
    foreach ($p in $SystemPrograms) {
        $b = [byte[]]::new(20)
        $fs = [IO.File]::OpenRead((Join-Path $Dir "bin\$p"))
        try { [void]$fs.Read($b, 0, 20) } finally { $fs.Dispose() }
        if ($b[0] -ne 0x7f -or [BitConverter]::ToUInt16($b, 18) -ne $ElfMachine[$A]) { return "$Dir\bin\$p is not an ELF file for $A" }
    }
    $null
}

function Resolve-SystemRoot([string] $A) {
    $given = if ($A -eq 'x64') { $SystemRootX64 } else { $SystemRootArm64 }
    $envName = "ANDRUNA_SYSTEM_ROOT_$($A.ToUpperInvariant())"
    $fromEnv = [Environment]::GetEnvironmentVariable($envName)
    $dir = if ($given) { $given } elseif ($fromEnv) { $fromEnv } else { Join-Path $Repo "out\guest\$A\system-root" }
    $dir = [IO.Path]::GetFullPath($dir)
    $problem = Get-SystemRootProblem $dir $A
    if ($problem -and $BuildRuntime -and -not $given -and -not $fromEnv) {
        Write-Host "Building the system root for $A ($problem)"
        Push-Location $Repo
        try {
            if (-not (Test-Path 'out\host\x64\bin\aidl.exe')) {
                & python aosp/tools/build_host.py --arch x64 aidl
                if ($LASTEXITCODE -ne 0) { throw 'aosp/tools/build_host.py aidl failed' }
            }
            $env:ANDRUNA_AIDL = Join-Path $Repo 'out\host\x64\bin\aidl.exe'
            & python aosp/tools/build_guest.py --arch $A sysroot builtins bionic libcxx input
            if ($LASTEXITCODE -ne 0) { throw "aosp/tools/build_guest.py --arch $A input failed" }
        }
        finally { Pop-Location }
        $problem = Get-SystemRootProblem $dir $A
    }
    if ($problem) {
        throw "No usable system root for ${A}: $problem. Fetch it (cargo xtask fetch-guest --stage input --arch $A), build it (python aosp/tools/build_guest.py --arch $A sysroot builtins bionic libcxx input), pass -BuildRuntime, point -SystemRoot$(if ($A -eq 'x64') { 'X64' } else { 'Arm64' }) or $envName at one, or pass -NoRuntime."
    }
    $dir
}

# The DT_NEEDED closure of the system programs inside the system root's
# lib64 (the libraries the loader opens for them), without the one the
# loader provides itself.
function Get-SystemLibraries([string] $Dir, [string] $LlvmMingw) {
    $readelf = Join-Path $LlvmMingw 'bin\llvm-readelf.exe'
    $lib64 = Join-Path $Dir 'lib64'
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $queue = [Collections.Generic.Queue[string]]::new()
    foreach ($p in $SystemPrograms) { $queue.Enqueue((Join-Path $Dir "bin\$p")) }
    while ($queue.Count -gt 0) {
        $f = $queue.Dequeue()
        $out = & $readelf --needed-libs $f
        if ($LASTEXITCODE -ne 0) { throw "llvm-readelf failed on $f" }
        $needed = @($out | ForEach-Object { if ($_ -match '^\s+(\S+\.so[.\d]*)\s*$') { $Matches[1] } })
        # libandruna_host.so is the loader's own (andruna-linker host.rs).
        foreach ($n in @($needed | Where-Object { $_ -ne 'libandruna_host.so' })) {
            $p = Join-Path $lib64 $n
            if (-not (Test-Path $p)) { throw "$f needs $n, which is not in $lib64" }
            if ($seen.Add($n)) { $queue.Enqueue($p) }
        }
    }
    @($seen | Sort-Object)
}

# Stages the system root as <stage>\system: the system programs, their
# libraries and the key maps; DWARF to the symbol directory, debug sections
# stripped.
function Copy-SystemRoot([string] $Src, [string] $Dst, [string] $SymDir, [string] $Stage, [string] $LlvmMingw) {
    foreach ($d in 'bin', 'lib64') { New-Item -ItemType Directory -Force (Join-Path $Dst $d) | Out-Null }
    $elf = @()
    foreach ($p in $SystemPrograms) {
        Copy-Item (Join-Path $Src "bin\$p") (Join-Path $Dst 'bin')
        $elf += Join-Path $Dst "bin\$p"
    }
    $libs = Get-SystemLibraries $Src $LlvmMingw
    foreach ($l in $libs) {
        Copy-Item (Join-Path $Src "lib64\$l") (Join-Path $Dst 'lib64')
        $elf += Join-Path $Dst "lib64\$l"
    }
    Copy-Item -Recurse (Join-Path $Src 'usr') (Join-Path $Dst 'usr')
    Add-Symbols $SymDir $Stage $elf -Strip
    Write-Host "  system root: $($SystemPrograms -join ', '); lib64: $($libs -join ', ')"
}

function Get-FrameworkProblem([string] $ArtRoot) {
    $missing = @($FrameworkRequired | Where-Object { -not (Test-Path (Join-Path $ArtRoot $_)) })
    if ($missing.Count -gt 0) { return "$ArtRoot has no framework; missing: $($missing -join ', ')" }
    $null
}

function Resolve-ServicesJar {
    $p = if ($ServicesJar) { $ServicesJar } elseif ($env:ANDRUNA_SERVICES_JAR) { $env:ANDRUNA_SERVICES_JAR } else { Join-Path $Repo 'out\services\andruna-services.jar' }
    $p = [IO.Path]::GetFullPath($p)
    if (-not (Test-Path $p)) {
        throw "No andruna-services.jar at $p. Build it with python java/services/build.py (after cargo xtask fetch-guest --stage framework-java), point -ServicesJar or ANDRUNA_SERVICES_JAR at one, or pass -NoFramework."
    }
    $p
}

# The WebView provider (ADR 0116, 0144). Without it every app that shows a
# WebView fails (MissingWebViewPackageException), so a missing one fails
# the build unless -NoWebView says so.
function Resolve-WebkitJar {
    $p = if ($WebkitJar) { $WebkitJar } elseif ($env:ANDRUNA_WEBKIT_JAR) { $env:ANDRUNA_WEBKIT_JAR } else { Join-Path $Repo 'out\webkit\andruna-webkit.jar' }
    $p = [IO.Path]::GetFullPath($p)
    if (-not (Test-Path $p)) {
        throw "No andruna-webkit.jar at $p. Build it with python java/webkit/build.py (after cargo xtask fetch-guest --stage framework-java), point -WebkitJar or ANDRUNA_WEBKIT_JAR at one, or pass -NoWebView for an installer whose apps get no WebView."
    }
    $p
}

# microG's release files (ADR 0178), fetched by cargo xtask fetch-microg and
# checked here again against microg.json: the same files for both
# architectures (microG's APKs carry native code for both).
function Resolve-MicrogFiles {
    $dir = if ($MicrogDir) { $MicrogDir } elseif ($env:ANDRUNA_MICROG_DIR) { $env:ANDRUNA_MICROG_DIR } else { Join-Path $Repo 'out\microg' }
    $dir = [IO.Path]::GetFullPath($dir)
    $pin = Get-Content -Raw (Join-Path $Repo 'microg.json') | ConvertFrom-Json
    foreach ($p in $pin.packages) {
        $f = Join-Path $dir $p.file
        if (-not (Test-Path $f)) {
            throw "No $($p.file) in $dir. Fetch microG $($pin.version) with cargo xtask fetch-microg, point -MicrogDir or ANDRUNA_MICROG_DIR at the files, or pass -NoMicrog for an installer without Google services."
        }
        $sha = (Get-FileHash -Algorithm SHA256 $f).Hash.ToLowerInvariant()
        if ($sha -ne $p.sha256) { throw "$f has SHA-256 $sha; microg.json pins $($p.sha256)" }
        $f
    }
}

function Get-HwuiProblem([string] $Dir, [string] $A) {
    foreach ($l in $HwuiRequired) {
        $p = Join-Path $Dir $l
        if (-not (Test-Path $p)) { return "$p does not exist" }
        $b = [byte[]]::new(20)
        $fs = [IO.File]::OpenRead($p)
        try { [void]$fs.Read($b, 0, 20) } finally { $fs.Dispose() }
        if ($b[0] -ne 0x7f -or [BitConverter]::ToUInt16($b, 18) -ne $ElfMachine[$A]) { return "$p is not an ELF file for $A" }
    }
    $null
}

function Resolve-HwuiDir([string] $A) {
    $given = if ($A -eq 'x64') { $HwuiDirX64 } else { $HwuiDirArm64 }
    $envName = "ANDRUNA_HWUI_DIR_$($A.ToUpperInvariant())"
    $fromEnv = [Environment]::GetEnvironmentVariable($envName)
    $dir = if ($given) { $given } elseif ($fromEnv) { $fromEnv } else { Join-Path $Repo "out\guest\$A\hwui\out" }
    $dir = [IO.Path]::GetFullPath($dir)
    $problem = Get-HwuiProblem $dir $A
    if ($problem) {
        throw "No usable graphics libraries for ${A}: $problem. Fetch them (cargo xtask fetch-guest --stage hwui --arch $A), point -HwuiDir$(if ($A -eq 'x64') { 'X64' } else { 'Arm64' }) or $envName at them, or pass -NoFramework."
    }
    $dir
}

# Stages the graphics libraries into <stage>\system\lib64: every shared
# library of the hwui stage's output (libhwui.so, the libraries it links,
# JNI libraries built with it) that the staged system or ART root does not
# already have. The DT_NEEDED closure of the required ones must resolve in
# system\lib64, art\lib64 or gles\. DWARF to the symbol directory, stripped.
function Copy-Graphics([string] $Src, [string] $Stage, [string] $SymDir, [string] $LlvmMingw) {
    $lib = Join-Path $Stage 'system\lib64'
    $art = Join-Path $Stage 'art\lib64'
    $gles = Join-Path $Stage 'gles'
    $added = @()
    foreach ($f in Get-ChildItem $Src -File -Filter '*.so') {
        if ((Test-Path (Join-Path $lib $f.Name)) -or (Test-Path (Join-Path $art $f.Name))) { continue }
        Copy-Item $f.FullName $lib
        $added += Join-Path $lib $f.Name
    }
    $readelf = Join-Path $LlvmMingw 'bin\llvm-readelf.exe'
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $queue = [Collections.Generic.Queue[string]]::new()
    foreach ($l in $HwuiRequired) { $queue.Enqueue((Join-Path $lib $l)) }
    while ($queue.Count -gt 0) {
        $f = $queue.Dequeue()
        $out = & $readelf --needed-libs $f
        if ($LASTEXITCODE -ne 0) { throw "llvm-readelf failed on $f" }
        $needed = @($out | ForEach-Object { if ($_ -match '^\s+(\S+\.so[.\d]*)\s*$') { $Matches[1] } })
        foreach ($n in @($needed | Where-Object { $_ -ne 'libandruna_host.so' })) {
            if (-not $seen.Add($n)) { continue }
            $p = Join-Path $lib $n
            if (Test-Path $p) { $queue.Enqueue($p); continue }
            if (Test-Path (Join-Path $art $n)) { continue }
            # The GLES stubs app processes load from gles\ beside andruna-app.
            if (Test-Path (Join-Path $gles $n)) { continue }
            throw "$f needs $n, which is in none of $lib, $art and $gles"
        }
    }
    Add-Symbols $SymDir $Stage $added -Strip
    Write-Host "  graphics libraries: $(@($added | ForEach-Object { Split-Path -Leaf $_ }) -join ', ')"
}

function Get-DirSize([string] $Dir) {
    $s = (Get-ChildItem $Dir -Recurse -File | Measure-Object Length -Sum).Sum
    if ($s) { [int64]$s } else { [int64]0 }
}

function Format-MiB([int64] $Bytes) { '{0:N1} MiB' -f ($Bytes / 1MB) }

$versionInfo = Get-Version
$version = $versionInfo.Full
$thumbprint = $null
$signTool = $null
if (-not $Unsigned) {
    $thumbprint = $env:ANDRUNA_SIGN_THUMBPRINT
    if (-not $thumbprint) { throw 'Set ANDRUNA_SIGN_THUMBPRINT to the code signing certificate thumbprint, or pass -Unsigned for a local development build.' }
    $thumbprint = $thumbprint.ToUpperInvariant()
    $signTool = Get-SignTool
}

$stageRoot = Join-Path $OutDir 'stage'
if (Test-Path $stageRoot) { Remove-Item -Recurse -Force $stageRoot }
New-Item -ItemType Directory -Force $stageRoot | Out-Null
$project = Join-Path $Repo 'ui\src\Andruna.Manager\Andruna.Manager.csproj'
$defines = @("!define VERSION `"$version`"", "!define VERSION_NUMERIC `"$($versionInfo.Numeric)`"")
$signedOwn = @()
$llvmMingw = Get-LlvmMingw

$artRoots = @{}
if (-not $NoRuntime) {
    # Checked first: a missing ART root fails before anything is built.
    foreach ($a in $Arch) { $artRoots[$a] = Resolve-ArtRoot $a }
    $angleDirs = @{}
    foreach ($a in $Arch) { $angleDirs[$a] = Resolve-AngleDir $a }
    $glesDirs = @{}
    foreach ($a in $Arch) { $glesDirs[$a] = Resolve-GlesDir $a }
    $systemRoots = @{}
    foreach ($a in $Arch) { $systemRoots[$a] = Resolve-SystemRoot $a }
    if (-not $NoFramework) {
        foreach ($a in $Arch) {
            $problem = Get-FrameworkProblem $artRoots[$a]
            if ($problem) {
                throw "No framework for ${a}: $problem. Fetch it (cargo xtask fetch-guest --stage framework-java --stage framework --arch $a), or pass -NoFramework."
            }
        }
        $servicesJar = Resolve-ServicesJar
        $webkitJarPath = if ($NoWebView) { $null } else { Resolve-WebkitJar }
        $hwuiDirs = @{}
        foreach ($a in $Arch) { $hwuiDirs[$a] = Resolve-HwuiDir $a }
        $microgFiles = if ($NoMicrog) { @() } else { @(Resolve-MicrogFiles) }
    }
}
$sizes = @()

if (Test-Path $SymbolsDir) {
    Get-ChildItem $SymbolsDir -Directory -Filter 'stage-*' | Remove-Item -Recurse -Force
}
$symbolArchives = @{}

foreach ($a in $Arch) {
    $stage = Join-Path $stageRoot $a
    # Outside the stage: nothing in it reaches the installer.
    $symDir = Join-Path $SymbolsDir "stage-$a"

    if (-not $RustBinDir -and -not $SkipRustBuild) {
        Write-Host "Building the Rust executables for $a"
        Invoke-Cargo @('xtask', 'build', '--arch', $a, '--release')
        if (-not $Unsigned) {
            # xtask reads the thumbprint from ANDRUNA_SIGN_THUMBPRINT, as this script does.
            Invoke-Cargo @('xtask', 'sign', '--arch', $a, '--release')
        }
    }

    $binDir = if ($RustBinDir) { Join-Path $RustBinDir $a } else { Join-Path $Repo "target\$($RustTriples[$a])\release" }
    $rustFiles = foreach ($name in $RustBinaries) {
        $src = Join-Path $binDir $name
        if (-not (Test-Path $src)) { throw "$src does not exist; build it with cargo xtask build --arch $a --release" }
        $src
    }
    Write-Host "Checking the imports of the Rust executables ($a)"
    Test-NoToolchainDlls $llvmMingw @($rustFiles)

    Write-Host "Publishing Andruna.Manager for $a"
    & dotnet publish $project -c $Configuration -r "win-$a" --self-contained -o $stage -nologo -v q
    if ($LASTEXITCODE -ne 0) { throw "dotnet publish for $a failed" }
    # The Manager's PDBs go to the symbol archive, not to users' PCs.
    $pdbs = @(Get-ChildItem $stage -Filter *.pdb -Recurse | ForEach-Object FullName)
    Add-Symbols $symDir $stage $pdbs
    $pdbs | Remove-Item

    foreach ($src in $rustFiles) {
        Copy-Item $src $stage
        Write-Host "  $(Split-Path -Leaf $src) ($a): $src"
        if (-not $Unsigned -and (Get-AuthenticodeSignature $src).Status -ne 'NotSigned') {
            # Signed by cargo xtask sign; checked with the rest below.
            $signedOwn += Join-Path $stage (Split-Path -Leaf $src)
        }
    }
    # Signed already (or signed below): archived as they ship, not stripped.
    Add-Symbols $symDir $stage @($rustFiles | ForEach-Object { Join-Path $stage (Split-Path -Leaf $_) })
    if ($RustBinaries -contains 'andruna-app.exe') {
        # Microsoft's WebView2 loader (BSD-3-Clause, signed by Microsoft)
        # beside andruna-app.exe: the GNU targets open it when an app shows
        # its first WebView (crates/andruna-webview/src/loader.rs, ADR 0116).
        $loader = Resolve-WebView2Loader $a
        Copy-Item $loader $stage
        Write-Host "  WebView2Loader.dll ($a): $loader"
    }

    if (-not $NoRuntime) {
        $src = $artRoots[$a]
        Write-Host "Staging the ART root ($a): $src"
        $before = Get-DirSize $src
        Copy-ArtRoot $src (Join-Path $stage 'art') $symDir $stage
        $after = Get-DirSize (Join-Path $stage 'art')
        Write-Host "  ART root ($a): $(Format-MiB $before) as built (with boot image if any), $(Format-MiB $after) staged"
        $angleStage = Join-Path $stage 'angle'
        New-Item -ItemType Directory -Force $angleStage | Out-Null
        foreach ($d in $AngleDlls) { Copy-Item (Join-Path $angleDirs[$a] $d) $angleStage }
        # Unsigned DLLs are archived, then stripped (and signed below);
        # signed ones are archived as they are.
        $angleFiles = @($AngleDlls | ForEach-Object { Join-Path $angleStage $_ })
        $unsignedAngle = @($angleFiles | Where-Object { (Get-AuthenticodeSignature $_).Status -eq 'NotSigned' })
        Add-Symbols $symDir $stage $unsignedAngle -Strip
        Add-Symbols $symDir $stage @($angleFiles | Where-Object { $unsignedAngle -notcontains $_ })
        # Ours: signed below when they are not yet, and checked with the rest.
        if (-not $Unsigned) { foreach ($d in $AngleDlls) { $signedOwn += Join-Path $angleStage $d } }
        Write-Host "  ANGLE ($a): $($angleDirs[$a])"
        # The guest GLES stubs (ELF, not Authenticode-signed): DWARF to the
        # symbol directory, debug sections stripped.
        $glesStage = Join-Path $stage 'gles'
        New-Item -ItemType Directory -Force $glesStage | Out-Null
        # The stubs and the other guest libraries built with them (the
        # gralloc HWUI allocates through); the test programs stay out.
        $stubs = foreach ($s in Get-ChildItem $glesDirs[$a] -File -Filter '*.so') { Copy-Item $s.FullName $glesStage; Join-Path $glesStage $s.Name }
        New-Item -ItemType Directory -Force (Join-Path $glesStage 'vulkan') | Out-Null
        $vulkan = Join-Path $glesStage 'vulkan\libvulkan.so'
        Copy-Item (Join-Path $glesDirs[$a] 'vulkan\libvulkan.so') $vulkan
        Add-Symbols $symDir $stage (@($stubs) + $vulkan) -Strip
        Write-Host "  GLES guest stubs ($a): $($glesDirs[$a])"
        # The system root sysd starts servicemanager and andruna_inputd
        # from (ELF, not Authenticode-signed).
        Write-Host "Staging the system root ($a): $($systemRoots[$a])"
        Copy-SystemRoot $systemRoots[$a] (Join-Path $stage 'system') $symDir $stage $llvmMingw
        Write-Host "  system root ($a): $(Format-MiB (Get-DirSize (Join-Path $stage 'system'))) staged"
        if (-not $NoFramework) {
            # The framework came with the ART root; the system server's
            # services and the graphics libraries are added here.
            Copy-Item $servicesJar (Join-Path $stage 'art\framework')
            Write-Host "  andruna-services.jar: $servicesJar"
            # The WebView provider (ADR 0116, 0144), checked before the build.
            $stagedWebkit = Join-Path $stage 'art\framework\andruna-webkit.jar'
            if ($webkitJarPath) {
                Copy-Item $webkitJarPath (Join-Path $stage 'art\framework')
                Write-Host "  andruna-webkit.jar: $webkitJarPath"
            }
            else {
                # -NoWebView: one the ART root carries does not ship either.
                if (Test-Path $stagedWebkit) { Remove-Item $stagedWebkit }
                Write-Host "  andruna-webkit.jar: none (-NoWebView), apps get no WebView"
            }
            Copy-Graphics $hwuiDirs[$a] $stage $symDir $llvmMingw
            # microG (ADR 0178): sysd installs it as system packages from
            # microg\ at its next start.
            if ($microgFiles.Count -gt 0) {
                $microgStage = Join-Path $stage 'microg'
                New-Item -ItemType Directory -Force $microgStage | Out-Null
                foreach ($f in $microgFiles) { Copy-Item $f $microgStage }
                Write-Host "  microG: $(Format-MiB (Get-DirSize $microgStage)) staged"
            }
            else {
                Write-Host "  microG: none (-NoMicrog), no Google services"
            }
            Write-Host "  framework ($a): $(Format-MiB (Get-DirSize (Join-Path $stage 'art\framework'))) of jars staged"
        }
        elseif (-not (Get-FrameworkProblem (Join-Path $stage 'art'))) {
            # -NoFramework: an ART root that carries the framework does not
            # ship it.
            foreach ($f in $FrameworkRequired) { Remove-Item (Join-Path $stage "art\$f") }
        }
    }

    if (-not $Unsigned) {
        $toSign = Get-ChildItem $stage -Recurse -Include *.exe, *.dll |
            Where-Object { (Get-AuthenticodeSignature $_.FullName).Status -eq 'NotSigned' } |
            ForEach-Object FullName
        Write-Host "  signing $(@($toSign).Count) unsigned binaries ($a)"
        Invoke-Sign $signTool $thumbprint @($toSign)
        $signedOwn += @($toSign)
    }

    # The symbol archive of this architecture.
    $zip = Join-Path $SymbolsDir "Andruna-$version-symbols-$a.zip"
    Invoke-Cargo @('xtask', 'symbols', 'pack', '--dir', $symDir, '--out', $zip)
    $symbolArchives[$a] = $zip
    $leaked = @(Get-ChildItem $stage -Recurse -File | Where-Object { $_.Extension -in '.debug', '.pdb' })
    if ($leaked.Count -gt 0) { throw "debug files in the installer's stage: $($leaked.FullName -join ', ')" }

    $defines += "!define STAGE_$($a.ToUpperInvariant()) `"$stage`""
    # The unpacked size, for the installer's free space check (MiB, rounded up).
    $defines += "!define STAGE_$($a.ToUpperInvariant())_MB $([int64][Math]::Ceiling((Get-DirSize $stage) / 1MB))"
    $sizes += [pscustomobject]@{
        Arch = $a
        Staged = Format-MiB (Get-DirSize $stage)
        Runtime = if ($NoRuntime) { '-' } else { Format-MiB (Get-DirSize (Join-Path $stage 'art')) }
        System = if ($NoRuntime) { '-' } else { Format-MiB (Get-DirSize (Join-Path $stage 'system')) }
        Symbols = Format-MiB (Get-Item $zip).Length
    }
}
if (-not $NoRuntime) { $defines += '!define RUNTIME' }

New-Item -ItemType Directory -Force $OutDir | Out-Null
$archTag = ($Arch | Sort-Object) -join '-'
$installer = Join-Path $OutDir "Andruna-$version-setup-$archTag.exe"
$defines += "!define OUTFILE `"$installer`""
$defines += "!define ICON `"$(Join-Path $Repo 'ui\src\Andruna.Manager\Assets\Andruna.ico')`""
if (-not $Unsigned) {
    $defines += "!define SIGN_CMD '`"$signTool`" sign /sha1 $thumbprint /fd sha256 /tr $TimestampUrl /td sha256 /q `"%1`"'"
}
$definesFile = Join-Path $OutDir 'defines.nsh'
[IO.File]::WriteAllLines($definesFile, $defines, [Text.UTF8Encoding]::new($true))

$makensis = Get-Makensis
Write-Host "Building $installer"
& $makensis /V2 /INPUTCHARSET UTF8 "/DDEFINES=$definesFile" (Join-Path $PSScriptRoot 'andruna.nsi')
if ($LASTEXITCODE -ne 0) { throw 'makensis failed' }

if (-not $Unsigned) {
    Write-Host 'Checking signatures (a self-signed development certificate reports UnknownError; signer and timestamp are what is checked)'
    $checked = @($installer) + $signedOwn | ForEach-Object { Test-Signature $_ $thumbprint }
    $checked | Sort-Object File -Unique | Format-Table -AutoSize | Out-String | Write-Host
}

$sizes | Format-Table -AutoSize | Out-String | Write-Host
Write-Host "Installer: $installer ($(Format-MiB (Get-Item $installer).Length))"
foreach ($a in $Arch) {
    Write-Host "Symbols ($a): $($symbolArchives[$a]) ($(Format-MiB (Get-Item $symbolArchives[$a]).Length)), not part of the installer"
}
