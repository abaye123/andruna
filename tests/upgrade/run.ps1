<#
.SYNOPSIS
Upgrade in place: the previous release installed with apps, their data and
the user's decisions, then the current build installed over it, twice.

.DESCRIPTION
Runs with Windows PowerShell 5.1, as the user (no administrator rights).
Two modes:

 -Mode Installer (the release gate, CI)
    The real installers. The previous release (-OldInstaller, by default
    downloaded with `gh release download <-OldTag>` into scratch\upgrade)
    is installed silently into -InstallDir, then the current one
    (-NewInstaller, by default the newest in out\installer) over it, with
    its sysd still running, then again with /UPDATE as the manager's
    updater starts it. The product keeps its data in the user's
    %LOCALAPPDATA%\Andruna, which no option moves, so this mode refuses to
    start when the profile has any Andruna state (that folder, Andruna's
    "Installed apps" entry or a running Andruna): it runs only in a
    throwaway profile (a CI runner, Windows Sandbox). At the end it removes
    everything it made: the apps through sysd, their keystore keys and
    AppContainer profiles, Andruna through its uninstaller and the data
    folder.

 -Mode DataRoot (any PC, isolated)
    No installer: the previous release's program folder (-OldDir) and the
    current one (-NewDir, at least andruna-sysd.exe) each run sysd on a
    private data root under -OutDir (`--root`, `--instance`), so nothing
    of the user's Andruna is read or written. It checks what the data root
    keeps across the update; the app start is checked only when -NewDir
    has a runtime (art\). -CaptureFixture copies the previous release's
    data root, as it left it, for the in-process test
    (crates/andruna-sysd/tests/upgrade.rs).

Steps of both modes, each timed and recorded in <OutDir>\results.json and
results.md:

 1. The previous release: installed (Installer); its sysd started.
 2. Packages installed through its sysd: tests/upgrade/fixtures/apks (a
    plain app, an app with a runtime permission, an arm64 app that keeps
    its libraries in the APK) and the headless test APK.
 3. What the user decides: the location permission allowed, the "installed
    from Google Play" choice turned off.
 4. App data written into the apps' data folders: a file, shared
    preferences, a read-only file, and a socket file as andruna-lx keeps
    one (a file with the Linux mode in the ANDRUNA.MODE extended attribute).
 5. The update: the current installer over the running previous version
    (Installer), or the current sysd on the same data root (DataRoot).
    The installer must succeed, leave no .new/.old folder and no read-only
    file in the program folder.
 6. After it: every package is listed, the permission and the choice are as
    the user left them, the data files are byte for byte the same with
    their attributes and the socket's mode, an arm64 app's libraries are
    extracted on x64, and the headless test APK starts and reaches onResume.
 7. A second update over the result (/UPDATE, result.ini says ok), checked
    again.
 8. The packages uninstalled through sysd, the read-only file included;
    Andruna uninstalled; nothing left.

.EXAMPLE
# CI runner or Windows Sandbox:
powershell -ExecutionPolicy Bypass -File tests\upgrade\run.ps1 -Mode Installer -NewInstaller out\installer\Andruna-0.1.0-alpha.5-setup-arm64-x64.exe
# Any PC:
powershell -ExecutionPolicy Bypass -File tests\upgrade\run.ps1 -Mode DataRoot -OldDir <previous program folder> -NewDir <folder with the current andruna-sysd.exe>
#>
[CmdletBinding()]
param(
    [ValidateSet('Installer', 'DataRoot')]
    [string] $Mode = 'DataRoot',
    [string] $OldTag = 'v0.1.0-alpha.4',
    [string] $OldInstaller,
    [string] $NewInstaller,
    [string] $OldDir,
    [string] $NewDir,
    [string] $InstallDir,
    [string] $OutDir,
    [string] $CaptureFixture
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
function ConvertTo-FullPath([string] $Path) { $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path) }
if (-not $OutDir) { $OutDir = Join-Path $Repo 'out\upgrade' }
$OutDir = ConvertTo-FullPath $OutDir
$Work = Join-Path $OutDir 'work'
Import-Module (Join-Path $Repo 'tests\e2e\SysdPipe.psm1') -Force

$MachineArch = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment').PROCESSOR_ARCHITECTURE
$Isa = if ($MachineArch -eq 'ARM64') { 'arm64' } else { 'x86_64' }
$ProductRoot = Join-Path $env:LOCALAPPDATA 'Andruna'
$UninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Andruna'
$ProcessNames = @('Andruna.Manager', 'andruna-sysd', 'andruna-launch', 'andruna-app', 'andruna-elf')
$Fixtures = Join-Path $PSScriptRoot 'fixtures'

if ($Mode -eq 'Installer') {
    # Never over a user's Andruna: only a profile without any of its state.
    $state = @()
    if (Test-Path $ProductRoot) { $state += $ProductRoot }
    if (Test-Path $UninstallKey) { $state += 'the "Installed apps" entry of Andruna' }
    $running = @(Get-Process -Name $ProcessNames -ErrorAction SilentlyContinue)
    if ($running.Count -gt 0) { $state += "running $($running[0].Name)" }
    if ($state.Count -gt 0) {
        throw "-Mode Installer runs only in a profile without Andruna (a CI runner, Windows Sandbox); this one has: $($state -join ', '). -Mode DataRoot runs anywhere."
    }
    if (-not $InstallDir) { $InstallDir = Join-Path $OutDir 'Programs\Andruna' }
    $InstallDir = ConvertTo-FullPath $InstallDir
    if (Test-Path $InstallDir) { throw "$InstallDir exists; remove it or choose another -InstallDir" }
    if (-not $NewInstaller) {
        $NewInstaller = Get-ChildItem (Join-Path $Repo 'out\installer') -Filter 'Andruna-*-setup-*.exe' -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
        if (-not $NewInstaller) { throw 'no installer in out\installer; build it with installer\build.ps1 or pass -NewInstaller' }
    }
    $NewInstaller = ConvertTo-FullPath $NewInstaller
    if (-not $OldInstaller) {
        $dir = Join-Path $Repo "scratch\upgrade\$OldTag"
        $OldInstaller = Get-ChildItem $dir -Filter 'Andruna-*-setup-*.exe' -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty FullName
        if (-not $OldInstaller) {
            New-Item -ItemType Directory -Force $dir | Out-Null
            & gh release download $OldTag --repo abaye123/andruna --pattern 'Andruna-*-setup-*.exe' --dir $dir
            if ($LASTEXITCODE -ne 0) { throw "gh release download $OldTag failed" }
            $OldInstaller = Get-ChildItem $dir -Filter 'Andruna-*-setup-*.exe' | Select-Object -First 1 -ExpandProperty FullName
        }
    }
    $OldInstaller = ConvertTo-FullPath $OldInstaller
    $Root = $ProductRoot
    $Instance = 'default'
    $OldProgram = $InstallDir
    $NewProgram = $InstallDir
}
else {
    if (-not $OldDir -or -not $NewDir) { throw '-Mode DataRoot needs -OldDir (the previous program folder) and -NewDir (a folder with the current andruna-sysd.exe)' }
    $OldProgram = ConvertTo-FullPath $OldDir
    $NewProgram = ConvertTo-FullPath $NewDir
    foreach ($d in $OldProgram, $NewProgram) {
        if (-not (Test-Path (Join-Path $d 'andruna-sysd.exe'))) { throw "no andruna-sysd.exe in $d" }
    }
    $Root = Join-Path $OutDir 'data'
    $Instance = "upgrade-$PID"
}

foreach ($d in $Work) {
    if (Test-Path $d) { Remove-Item -Recurse -Force $d }
    New-Item -ItemType Directory -Force $d | Out-Null
}
if ($Mode -eq 'DataRoot' -and (Test-Path $Root)) { Remove-Item -Recurse -Force $Root }
$SysdLog = Join-Path $Root 'logs\sysd.log'

$results = [ordered]@{
    started = (Get-Date).ToString('s')
    mode = $Mode
    machine = "$env:COMPUTERNAME, $MachineArch, $([Environment]::OSVersion.Version)"
    old = if ($Mode -eq 'Installer') { $OldInstaller } else { $OldProgram }
    new = if ($Mode -eq 'Installer') { $NewInstaller } else { $NewProgram }
    steps = [Collections.Generic.List[object]]::new()
}
$failures = [Collections.Generic.List[string]]::new()
$skips = [Collections.Generic.List[string]]::new()

function Add-Step([string] $Name, [bool] $Ok, [string] $Detail, [double] $Ms = -1, [switch] $Skipped) {
    $results.steps.Add([ordered]@{ step = $Name; ok = $Ok; skipped = [bool]$Skipped; ms = [math]::Round($Ms, 1); detail = $Detail })
    $mark = if ($Skipped) { 'skip' } elseif ($Ok) { 'ok  ' } else { 'FAIL' }
    $t = if ($Ms -ge 0) { " ($([math]::Round($Ms)) ms)" } else { '' }
    Write-Host "[$mark] $Name$t - $Detail"
    if ($Skipped) { $skips.Add($Name) } elseif (-not $Ok) { $failures.Add($Name) }
}

$SkipPrefix = 'andruna-upgrade-skip: '
function Skip-Step([string] $Reason) { throw "$SkipPrefix$Reason" }

function Test-Step([string] $Name, [scriptblock] $Body) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    try {
        $d = & $Body
        Add-Step $Name $true ([string]($d -join '; ')) $sw.Elapsed.TotalMilliseconds
    }
    catch {
        $m = $_.Exception.Message
        if ($m.StartsWith($SkipPrefix)) { Add-Step $Name $true $m.Substring($SkipPrefix.Length) $sw.Elapsed.TotalMilliseconds -Skipped }
        else { Add-Step $Name $false $m $sw.Elapsed.TotalMilliseconds }
    }
}

# The Linux mode andruna-lx keeps in a file's extended attribute ANDRUNA.MODE
# (crates/andruna-lx/src/sys/ea.rs): 4 bytes, little endian.
Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class AndrunaUpgradeEa {
    [StructLayout(LayoutKind.Sequential)] struct IoStatus { public IntPtr Status; public IntPtr Information; }
    [DllImport("ntdll.dll")] static extern int NtSetEaFile(SafeFileHandle h, out IoStatus io, byte[] buf, uint len);
    [DllImport("ntdll.dll")] static extern int NtQueryEaFile(SafeFileHandle h, out IoStatus io, byte[] buf, uint len,
        byte single, byte[] list, uint listLen, IntPtr index, byte restart);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern SafeFileHandle CreateFileW(string name, uint access, uint share, IntPtr sa, uint disposition, uint flags, IntPtr template);
    static readonly byte[] Name = System.Text.Encoding.ASCII.GetBytes("ANDRUNA.MODE");
    static SafeFileHandle Open(string path, uint access) {
        var h = CreateFileW(path, access, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero);
        if (h.IsInvalid) throw new IOException("cannot open " + path + ": error " + Marshal.GetLastWin32Error());
        return h;
    }
    public static void SetMode(string path, uint mode) {
        // FILE_FULL_EA_INFORMATION: next offset, flags, name length, value length, name, NUL, value.
        var b = new byte[8 + Name.Length + 1 + 4];
        b[5] = (byte)Name.Length;
        b[6] = 4;
        Array.Copy(Name, 0, b, 8, Name.Length);
        BitConverter.GetBytes(mode).CopyTo(b, 8 + Name.Length + 1);
        using (var h = Open(path, 0x10)) {
            IoStatus io;
            int st = NtSetEaFile(h, out io, b, (uint)b.Length);
            if (st != 0) throw new IOException("NtSetEaFile: 0x" + st.ToString("x8"));
        }
    }
    // The stored mode, or -1 when the file has none.
    public static long GetMode(string path) {
        // FILE_GET_EA_INFORMATION: next offset, name length, name, NUL.
        var list = new byte[5 + Name.Length + 1];
        list[4] = (byte)Name.Length;
        Array.Copy(Name, 0, list, 5, Name.Length);
        var b = new byte[128];
        using (var h = Open(path, 0x08)) {
            IoStatus io;
            int st = NtQueryEaFile(h, out io, b, (uint)b.Length, 1, list, (uint)list.Length, IntPtr.Zero, 1);
            if (st != 0) return -1;
        }
        if (BitConverter.ToUInt16(b, 6) != 4) return -1;
        return BitConverter.ToUInt32(b, 8 + b[5] + 1);
    }
}
'@

function Invoke-Native([string] $Exe, [string[]] $ArgList) {
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $out = & $Exe @ArgList 2>&1 | ForEach-Object { "$_" }
        [pscustomobject]@{ Code = $LASTEXITCODE; Output = @($out) }
    }
    finally { $ErrorActionPreference = $old }
}

# Ends the processes that run from a program folder (sysd, its
# servicemanager and andruna_inputd, apps).
function Stop-Folder([string] $Dir) {
    Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith("$Dir\", [StringComparison]::OrdinalIgnoreCase) } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    Start-Sleep -Milliseconds 500
}

$script:conn = $null
$script:sysd = $null
function Start-Sysd([string] $Dir) {
    if ($script:conn) { $script:conn.Close(); $script:conn = $null }
    $exe = Join-Path $Dir 'andruna-sysd.exe'
    $script:sysd = if ($Mode -eq 'DataRoot') {
        Start-Process $exe -ArgumentList '--root', "`"$Root`"", '--instance', $Instance -PassThru -WindowStyle Hidden
    }
    else { Start-Process $exe -PassThru -WindowStyle Hidden }
    $deadline = (Get-Date).AddSeconds(30)
    while (-not $script:conn) {
        try { $script:conn = Connect-Sysd -ExpectedDir $Dir -TimeoutMs 1000 -Instance $Instance }
        catch {
            if ($script:sysd.HasExited) { throw "sysd exited with $($script:sysd.ExitCode)" }
            if ((Get-Date) -gt $deadline) { throw }
            Start-Sleep -Milliseconds 200
        }
    }
    $s = Invoke-SysdStatus $script:conn
    "sysd $($s.Version) pid $($s.Pid)"
}

function Get-LogLineCount { if (Test-Path $SysdLog) { @(Get-Content $SysdLog).Count } else { 0 } }

# --- What the previous version leaves -------------------------------------

$Apks = [ordered]@{
    'org.andruna.e2e' = Join-Path $Fixtures 'apks\e2e.apk'
    'org.andruna.location' = Join-Path $Fixtures 'apks\location.apk'
    'org.andruna.nativeapp.arm64.mapped' = Join-Path $Fixtures 'apks\native-arm64-mapped.apk'
    'org.andruna.headless' = Join-Path $Repo 'tests\headless-activity\headless.apk'
}
$DataPackages = @('org.andruna.e2e', 'org.andruna.location')
$SocketMode = [uint32]0xC1FF  # S_IFSOCK | 0777
$expected = [ordered]@{}

function Get-GuestDataDir([string] $Package) { Join-Path $Root "data\$Package\data\user\0\$Package" }

# The files an app keeps, written into its data folder as the user that owns
# it (the folder's ACL gives the user full access); their hashes, attributes
# and the socket's mode are what must survive.
function Write-AppData([string] $Package) {
    $d = Get-GuestDataDir $Package
    foreach ($s in 'files', 'shared_prefs', 'cache') { New-Item -ItemType Directory -Force (Join-Path $d $s) | Out-Null }
    $note = Join-Path $d 'files\note.txt'
    [IO.File]::WriteAllText($note, "kept across the update $([Guid]::NewGuid())`n")
    $prefs = Join-Path $d "shared_prefs\$Package`_preferences.xml"
    [IO.File]::WriteAllText($prefs, "<?xml version='1.0' encoding='utf-8' standalone='yes' ?>`n<map>`n    <string name=`"name`">$([Guid]::NewGuid())</string>`n    <int name=`"count`" value=`"42`" />`n</map>`n")
    $ro = Join-Path $d 'files\readonly.bin'
    [IO.File]::WriteAllBytes($ro, [byte[]](1..64))
    (Get-Item $ro).Attributes = 'ReadOnly'
    $sock = Join-Path $d 'files\service.sock'
    [IO.File]::WriteAllBytes($sock, [byte[]]@())
    [AndrunaUpgradeEa]::SetMode($sock, $SocketMode)
    foreach ($f in $note, $prefs, $ro, $sock) {
        $expected[$f] = [ordered]@{ hash = (Get-FileHash $f).Hash; readonly = (Get-Item $f).IsReadOnly; mode = [AndrunaUpgradeEa]::GetMode($f) }
    }
    "$Package`: 4 files"
}

function Test-AppData {
    $bad = @()
    foreach ($f in $expected.Keys) {
        if (-not (Test-Path $f)) { $bad += "missing $f"; continue }
        $e = $expected[$f]
        if ((Get-FileHash $f).Hash -ne $e.hash) { $bad += "changed $f" }
        if ((Get-Item $f).IsReadOnly -ne $e.readonly) { $bad += "read-only attribute of $f" }
        $m = [AndrunaUpgradeEa]::GetMode($f)
        if ($m -ne $e.mode) { $bad += "mode of $f is $m, was $($e.mode)" }
    }
    if ($bad.Count -gt 0) { throw ($bad -join '; ') }
    "$($expected.Count) files the same, read-only attribute and socket mode kept"
}

$Location = 'android.permission-group.LOCATION'
function Test-Decisions {
    $p = Invoke-SysdGetPermissions $script:conn 'org.andruna.location'
    if (-not $p.Contains($Location)) { throw "no $Location in $(($p.Keys) -join ', ')" }
    if ($p[$Location] -ne 1) { throw "$Location is $($p[$Location]), was allowed (1)" }
    $s = Invoke-SysdGetInstallerSource $script:conn 'org.andruna.e2e'
    if ($s.Choice -ne 2) { throw "the installed-from-Google-Play choice is $($s.Choice), was off (2)" }
    "$Location allowed; installed-from-Google-Play off"
}

function Test-Listed([string[]] $Before) {
    $now = @(Invoke-SysdListInfo $script:conn 'en' | ForEach-Object Package)
    $missing = @($Before | Where-Object { $now -notcontains $_ })
    if ($missing.Count -gt 0) { throw "not listed: $($missing -join ', ')" }
    foreach ($p in $Apks.Keys) {
        if (-not (Test-Path (Join-Path $Root "app\$p\base.apk"))) { throw "app\$p\base.apk is missing" }
    }
    "$($now.Count) packages listed: $($now -join ', ')"
}

function Test-TranslatedLibraries {
    $lib = Join-Path $Root 'app\org.andruna.nativeapp.arm64.mapped\lib\arm64'
    if ($Isa -ne 'x86_64') { Skip-Step 'arm64 is this machine''s own ABI: its libraries are mapped from the APK' }
    $n = @(Get-ChildItem $lib -Filter *.so -ErrorAction SilentlyContinue).Count
    if ($n -eq 0) { throw "no libraries in $lib (issue 111: an arm64 app installed before the fix keeps them in the APK)" }
    "$n libraries in app\...\lib\arm64"
}

function Test-ProgramFolder {
    foreach ($d in "$InstallDir.new", "$InstallDir.old") { if (Test-Path $d) { throw "$d was left" } }
    $ro = @(Get-ChildItem $InstallDir -Recurse -File -Force | Where-Object { $_.IsReadOnly })
    if ($ro.Count -gt 0) { throw "read-only files would block the next update: $(($ro | Select-Object -First 5 | ForEach-Object FullName) -join ', ')" }
    $v = (Get-ItemProperty $UninstallKey).DisplayVersion
    "version $v; no .new or .old folder; no read-only file"
}

function Test-Start([string] $Dir) {
    if (-not (Test-Path (Join-Path $Dir 'art\lib64\libart.so'))) { Skip-Step "no runtime in $Dir (art\)" }
    $before = Get-LogLineCount
    $r = Invoke-SysdStartPackage $script:conn 'org.andruna.headless'
    $deadline = (Get-Date).AddSeconds(180)
    $resumed = $null
    $failed = $null
    while ((Get-Date) -lt $deadline -and -not $resumed -and -not $failed) {
        Start-Sleep -Milliseconds 250
        $new = @(Get-Content $SysdLog | Select-Object -Skip $before)
        $resumed = $new | Where-Object { $_ -match 'event=activity_resumed' -and $_ -match 'org\.andruna\.headless' } | Select-Object -First 1
        $failed = $new | Where-Object { $_ -match 'event=(framework_unavailable|launch_failed|system_server_failed)' } | Select-Object -First 1
    }
    if ($failed) { throw "start failed: $failed" }
    if (-not $resumed) { throw "no activity_resumed within 180 s; sysd log: $(@(Get-Content $SysdLog | Select-Object -Skip $before | Select-Object -Last 6) -join ' | ')" }
    "host pid $($r.HostPid) reached onResume"
}

function Test-AfterUpdate([string] $Label) {
    Test-Step "$Label`: sysd starts" { Start-Sysd $NewProgram }
    if (-not $script:conn) { throw "sysd of the update did not start" }
    Test-Step "$Label`: every package listed" { Test-Listed $script:listed }
    Test-Step "$Label`: permission and choice as the user left them" { Test-Decisions }
    Test-Step "$Label`: app data unchanged" { Test-AppData }
    Test-Step "$Label`: an arm64 app's libraries extracted" { Test-TranslatedLibraries }
    Test-Step "$Label`: the headless test APK starts" { Test-Start $NewProgram }
}

# --- The test ------------------------------------------------------------

$script:listed = @()
try {
    # 1. The previous version.
    if ($Mode -eq 'Installer') {
        Test-Step "install $OldTag (silent)" {
            $p = Start-Process $OldInstaller -ArgumentList '/S', "/D=$InstallDir" -Wait -PassThru
            if ($p.ExitCode -ne 0) { throw "installer exit code $($p.ExitCode)" }
            "version $((Get-ItemProperty $UninstallKey).DisplayVersion) in $InstallDir"
        }
    }
    Test-Step 'previous sysd starts' { Start-Sysd $OldProgram }
    if (-not $script:conn) { throw 'the previous sysd did not start' }

    # 2. Packages.
    foreach ($pkg in $Apks.Keys) {
        $apk = Join-Path $Work "$pkg.apk"
        Copy-Item $Apks[$pkg] $apk
        Test-Step "previous: install $pkg" {
            $r = Invoke-SysdInstall $script:conn @($apk)
            if ($r.Package -ne $pkg) { throw "installed $($r.Package)" }
            "compile $($r.Compile)"
        }
    }
    # 3. The user's decisions.
    Test-Step 'previous: allow location, turn installed-from-Google-Play off' {
        [void](Invoke-SysdSetPermission $script:conn 'org.andruna.location' $Location $true)
        [void](Invoke-SysdSetInstallerSource $script:conn 'org.andruna.e2e' 2)
        Test-Decisions
    }
    # 4. App data.
    foreach ($pkg in $DataPackages) { Test-Step "previous: data of $pkg" { Write-AppData $pkg } }
    Test-Step 'previous: the headless test APK starts' { Test-Start $OldProgram }
    $script:listed = @(Invoke-SysdListInfo $script:conn 'en' | ForEach-Object Package)
    Add-Step 'previous: packages listed' $true ($script:listed -join ', ')

    if ($CaptureFixture) {
        Test-Step 'fixture captured' {
            $script:conn.Close(); $script:conn = $null
            Stop-Folder $OldProgram
            $dst = ConvertTo-FullPath $CaptureFixture
            if (Test-Path $dst) { Remove-Item -Recurse -Force $dst }
            & robocopy.exe (Join-Path $Root 'system') (Join-Path $dst 'system') /E /XD keystore /NFL /NDL /NJH /NJS /NP | Out-Null
            if ($LASTEXITCODE -ge 8) { throw 'robocopy failed' }
            "$dst (system\ without the keystore)"
        }
        Start-Sysd $OldProgram | Out-Null
    }

    # 5. The update.
    if ($Mode -eq 'Installer') {
        $script:conn.Close(); $script:conn = $null
        # The previous sysd and apps still run, as on a user's PC.
        $installer = Join-Path $Work (Split-Path -Leaf $NewInstaller)
        Copy-Item $NewInstaller $installer
        Test-Step 'update: current installer over the running previous version (silent)' {
            $p = Start-Process $installer -ArgumentList '/S', "/D=$InstallDir" -Wait -PassThru
            if ($p.ExitCode -ne 0) { throw "installer exit code $($p.ExitCode)" }
            Test-ProgramFolder
        }
    }
    else {
        Test-Step 'update: previous sysd ended' {
            $script:conn.Close(); $script:conn = $null
            Stop-Folder $OldProgram
            'the current sysd takes the same data root'
        }
    }
    # 6. After it.
    Test-AfterUpdate 'after the update'

    # 7. A second update over the result.
    if ($Mode -eq 'Installer') {
        $script:conn.Close(); $script:conn = $null
        Test-Step 'second update: /UPDATE as the manager starts it' {
            $ini = Join-Path $Work 'result.ini'
            Remove-Item $ini -ErrorAction SilentlyContinue
            $p = Start-Process $installer -ArgumentList '/UPDATE', '/S', "/D=$InstallDir" -Wait -PassThru
            if ($p.ExitCode -ne 0) { throw "installer exit code $($p.ExitCode)" }
            $status = (Get-Content $ini -ErrorAction SilentlyContinue | Where-Object { $_ -match '^status=' }) -replace '^status=', ''
            if ($status -ne 'ok') { throw "result.ini says status=$status" }
            "result.ini status=ok; $(Test-ProgramFolder)"
        }
    }
    else {
        $script:conn.Close(); $script:conn = $null
        Stop-Folder $NewProgram
    }
    Test-AfterUpdate 'after the second update'

    # 8. Uninstall.
    foreach ($pkg in $Apks.Keys) {
        Test-Step "uninstall $pkg" {
            $deadline = (Get-Date).AddSeconds(30)
            while ($true) {
                try { Invoke-SysdUninstall $script:conn $pkg $false; break }
                catch {
                    if ("$_" -notmatch 'is running' -or (Get-Date) -gt $deadline) { throw }
                    Start-Sleep -Milliseconds 500
                }
            }
            foreach ($d in "app\$pkg", "data\$pkg") { if (Test-Path (Join-Path $Root $d)) { throw "$d is still there" } }
            'app and data folders removed'
        }
    }
}
catch {
    Add-Step 'aborted' $false $_.Exception.Message
}
finally {
    if ($script:conn) { $script:conn.Close(); $script:conn = $null }
    # Packages left by a failed step go through sysd, which deletes their
    # AppContainer profiles.
    $left = @(Get-ChildItem (Join-Path $Root 'app') -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -notlike '.*' -and $Apks.Contains($_.Name) } | ForEach-Object Name)
    if ($left.Count -gt 0) {
        try {
            Start-Sysd $NewProgram | Out-Null
            foreach ($p in $left) { try { Invoke-SysdUninstall $script:conn $p $false } catch { Write-Host "cleanup: uninstall $p`: $_" } }
            $script:conn.Close(); $script:conn = $null
        }
        catch { Write-Host "cleanup: $_" }
    }
    foreach ($d in $OldProgram, $NewProgram) { if ($d) { Stop-Folder $d } }
    if (Test-Path $SysdLog) { Copy-Item -Force $SysdLog (Join-Path $OutDir 'sysd.log') }
    if ($Mode -eq 'Installer' -and (Test-Path (Join-Path $InstallDir 'andruna-sysd.exe'))) {
        # As the uninstaller does when the user removes the data: keystore
        # keys and AppContainer profiles first (this profile had none before).
        [void](Invoke-Native (Join-Path $InstallDir 'andruna-sysd.exe') @('--remove-keystore-keys'))
        [void](Invoke-Native (Join-Path $InstallDir 'andruna-sysd.exe') @('--remove-profiles'))
        Copy-Item -Force (Join-Path $ProductRoot 'logs\installer.log') (Join-Path $OutDir 'installer.log') -ErrorAction SilentlyContinue
        $un = Join-Path $InstallDir 'Uninstall Andruna.exe'
        if (Test-Path $un) {
            Start-Process $un -ArgumentList '/S' -Wait | Out-Null
            $deadline = (Get-Date).AddSeconds(120)
            while ((Test-Path $InstallDir) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
        }
        $gone = -not (Test-Path $InstallDir) -and -not (Test-Path $UninstallKey)
        # What stayed, and what still runs (the uninstaller runs from a copy
        # in %TEMP%), to tell a file in use from a step that hangs.
        $stayed = @()
        if (-not $gone) {
            if (Test-Path $UninstallKey) { $stayed += 'the entry in Installed apps' }
            $files = @(Get-ChildItem $InstallDir -Recurse -File -ErrorAction SilentlyContinue)
            if (Test-Path $InstallDir) { $stayed += "$($files.Count) files" }
            $stayed += @($files | Select-Object -First 10 | ForEach-Object { $_.FullName.Substring($InstallDir.Length + 1) })
            $stayed += @(Get-Process -ErrorAction SilentlyContinue |
                Where-Object { $_.Path -like "$InstallDir\*" -or $_.Name -like 'Un*' -or $_.Name -like '*andruna*' } |
                ForEach-Object { "process $($_.Name) $($_.Id)" })
        }
        Add-Step 'uninstall Andruna' $gone $(if ($gone) { 'program folder and entry removed' } else { "left behind: $($stayed -join ', ')" })
        Remove-Item -Recurse -Force $ProductRoot -ErrorAction SilentlyContinue
    }
    if ($Mode -eq 'DataRoot') {
        [void](Invoke-Native (Join-Path $NewProgram 'andruna-sysd.exe') @('--remove-profiles', '--root', $Root))
        Remove-Item -Recurse -Force $Root -ErrorAction SilentlyContinue
    }

    $results.finished = (Get-Date).ToString('s')
    $results.failures = @($failures)
    $results.skipped = @($skips)
    $results | ConvertTo-Json -Depth 5 | Set-Content -Encoding UTF8 (Join-Path $OutDir 'results.json')
    $md = @('| Step | Result | Time | Detail |', '| --- | --- | ---: | --- |')
    foreach ($s in $results.steps) {
        $t = if ($s.ms -ge 0) { "$([math]::Round($s.ms)) ms" } else { '' }
        $md += "| $($s.step) | $(if ($s.skipped) { 'skipped' } elseif ($s.ok) { 'ok' } else { '**failed**' }) | $t | $(($s.detail -replace '\|', '/') -replace "`r?`n", ' ') |"
    }
    [IO.File]::WriteAllLines((Join-Path $OutDir 'results.md'), $md, [Text.UTF8Encoding]::new($false))
    Write-Host "Results: $(Join-Path $OutDir 'results.md')"
}
if ($failures.Count -gt 0) {
    Write-Host "FAILED: $($failures -join ', ')"
    exit 1
}
Write-Host "All steps passed ($($results.steps.Count - $skips.Count) passed, $($skips.Count) skipped)."
