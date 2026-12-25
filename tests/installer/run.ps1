<#
.SYNOPSIS
Tests what installer\andruna.nsi does over an installed Andruna (ADR 0193).

.DESCRIPTION
Compiles the real installer script with small stand-in programs, and with
registry keys, a shortcut and a data folder of its own, so it never touches
an installed Andruna. Then it installs, updates, updates with a file in use,
with an app open and with a file that cannot be written, and checks that the
installed version is always either the old or the new one, as a whole.
With a built andruna-sysd.exe (-Sysd) it then uninstalls, optionally with
PowerShell scripts blocked by policy (-BlockScripts), and checks that a
program of the folder was ended and that the "Installed apps" entry, link
scheme and Start menu shortcut of an Android app that pointed into the
folder are gone, and those of another folder stay. These few
registrations are in the user's real keys and Start menu, under names of
the run only.

Everything is in a temporary folder and in
HKCU\Software\AndrunaInstallerTest, and is removed at the end.

NSIS is taken from ANDRUNA_NSIS (a folder containing makensis.exe) or from
.cache\nsis-3.11, where installer\build.ps1 puts it.
#>
[CmdletBinding()]
param(
    # A built andruna-sysd.exe to put into the installers (the default: the
    # x64 release build in target\, when there). With it the installers end
    # processes through it, and the uninstall test runs.
    [string] $Sysd,
    # Turns off PowerShell scripts by the user's Group Policy
    # (EnableScripts=0 under HKCU\Software\Policies, which
    # -ExecutionPolicy Bypass does not override) for the uninstall, as on a
    # managed PC. Needs a process that may write the policy key (CI
    # runners); the key is removed at the end.
    [switch] $BlockScripts
)

$ErrorActionPreference = 'Stop'
$Repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if (-not $Sysd) {
    $built = Join-Path $Repo 'target\x86_64-pc-windows-gnullvm\release\andruna-sysd.exe'
    if (Test-Path $built) { $Sysd = $built }
}
if ($BlockScripts -and -not $Sysd) { throw '-BlockScripts needs andruna-sysd.exe (-Sysd)' }
if ($Sysd) { $Sysd = (Resolve-Path $Sysd).Path }
$makensis = if ($env:ANDRUNA_NSIS) { Join-Path $env:ANDRUNA_NSIS 'makensis.exe' } else { Join-Path $Repo '.cache\nsis-3.11\nsis-3.11\makensis.exe' }
if (-not (Test-Path $makensis)) { throw "no makensis.exe at $makensis (run installer\build.ps1 once, or set ANDRUNA_NSIS)" }

$Work = Join-Path ([IO.Path]::GetTempPath()) ('andruna-installer-test-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$Key = 'HKCU:\Software\AndrunaInstallerTest'
$Install = Join-Path $Work 'programs\Andruna test'
$Downloads = Join-Path $Work 'downloads'
$script:failed = 0
# The uninstall test's registrations, in the user's real keys and Start menu
# under names of this run only.
$id = Split-Path -Leaf $Work
$UninstallRoot = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall'
$AppEntry = "Andruna.App.org.andruna.$($id -replace '-', '')"
$Scheme = $id -replace '-', ''
$Programs = [Environment]::GetFolderPath('Programs')
$Lnk = Join-Path $Programs "$id.lnk"
$LnkOther = Join-Path $Programs "$id other.lnk"
$PolicyKey = 'HKCU:\Software\Policies\Microsoft\Windows\PowerShell'
$script:policySet = $false
$waiter = $null

function Assert([bool]$Condition, [string]$What) {
    if ($Condition) { Write-Host "  ok    $What" }
    else { $script:failed++; Write-Host "  FAIL  $What" -ForegroundColor Red }
}

# A manager that answers --may-update as busy.txt next to it says, and
# otherwise writes how it was started.
$managerSource = @'
using System;
using System.IO;
static class Program {
    static int Main(string[] args) {
        string dir = AppDomain.CurrentDomain.BaseDirectory;
        if (args.Length == 1 && args[0] == "--may-update") return File.Exists(Path.Combine(dir, "busy.txt")) ? 10 : 0;
        File.WriteAllText(Path.Combine(dir, "started.txt"), string.Join(" ", args));
        return 0;
    }
}
'@

function New-TestInstaller([string]$Version, [string[]]$Files, [string[]]$ExtraDefines = @()) {
    $stage = Join-Path $Work "stage-$Version"
    New-Item -ItemType Directory -Force (Join-Path $stage 'art\lib64') | Out-Null
    Copy-Item (Join-Path $Work 'manager.exe') (Join-Path $stage 'Andruna.Manager.exe')
    if ($Sysd) { Copy-Item $Sysd (Join-Path $stage 'andruna-sysd.exe') }
    foreach ($f in @('version.txt', 'art\lib64\libart.so') + $Files) {
        Set-Content -Path (Join-Path $stage $f) -Value $Version -Encoding ASCII
    }
    $out = Join-Path $Downloads "setup-$Version.exe"
    $defines = Join-Path $Work "defines-$Version.nsh"
    @(
        "!define VERSION `"$Version`"",
        '!define VERSION_NUMERIC "0.1.0"',
        "!define OUTFILE `"$out`"",
        "!define ICON `"$Repo\ui\src\Andruna.Manager\Assets\Andruna.ico`"",
        "!define STAGE_X64 `"$stage`"",
        "!define STAGE_ARM64 `"$stage`"",
        '!define UNINST_KEY "Software\AndrunaInstallerTest\Uninstall"',
        '!define CLASSES "Software\AndrunaInstallerTest\Classes"',
        '!define PROGID "AndrunaTest.Package"',
        "!define SHORTCUT `"$Work\Andruna test.lnk`"",
        "!define DATA_DIR `"$Work\data`""
    ) + $ExtraDefines | Set-Content -Path $defines -Encoding UTF8
    & $makensis /V2 /INPUTCHARSET UTF8 "/DDEFINES=$defines" (Join-Path $Repo 'installer\andruna.nsi') | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "makensis failed for $Version" }
    $out
}

function Invoke-Installer([string]$Exe, [string]$Arguments) {
    Remove-Item (Join-Path $Downloads 'result.ini') -ErrorAction SilentlyContinue
    $p = Start-Process $Exe -ArgumentList "$Arguments /D=$Install" -PassThru
    $null = $p.Handle
    if (-not $p.WaitForExit(120000)) { $p.Kill(); throw "the installer did not end: $Arguments" }
    $p.ExitCode
}

function Get-Result {
    $file = Join-Path $Downloads 'result.ini'
    if (Test-Path $file) { (Get-Content $file | Where-Object { $_ -like 'status=*' }) -replace '^status=', '' }
}

function Get-Versions {
    # Every file's version: one value when the folder is not a mix.
    (Get-ChildItem $Install -Recurse -File | Where-Object { $_.Extension -in '.txt', '.so' -and $_.Name -notin 'busy.txt', 'started.txt' } |
        ForEach-Object { (Get-Content $_.FullName).Trim() } | Sort-Object -Unique) -join ','
}

function Test-Leftovers { (Test-Path "$Install.new") -or (Test-Path "$Install.old") }

function Wait-File([string]$Path) {
    for ($i = 0; $i -lt 100 -and -not (Test-Path $Path); $i++) { Start-Sleep -Milliseconds 100 }
    Test-Path $Path
}

try {
    New-Item -ItemType Directory -Force $Work, $Downloads | Out-Null
    Set-Content (Join-Path $Work 'manager.cs') $managerSource -Encoding UTF8
    & "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe "/out:$Work\manager.exe" "$Work\manager.cs" | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'the stand-in manager did not compile' }
    $one = New-TestInstaller '0.1.0-alpha.1' @('only-in-1.txt')
    $two = New-TestInstaller '0.1.0-alpha.2' @('only-in-2.txt')
    $started = Join-Path $Install 'started.txt'

    Write-Host 'A first installation'
    Assert ((Invoke-Installer $one '/S') -eq 0) 'ends with 0'
    Assert ((Get-Versions) -eq '0.1.0-alpha.1') 'installs the files'
    Assert ($null -eq (Get-Result)) 'writes no result without /UPDATE'
    Assert ((Get-ItemProperty "$Key\Uninstall").DisplayVersion -eq '0.1.0-alpha.1') 'registers the version'
    Assert (-not (Test-Path $started)) 'does not start the manager'
    $installerLog = Join-Path $Work 'data\logs\installer.log'
    $logText = if (Test-Path $installerLog) { Get-Content -Raw $installerLog } else { '' }
    Assert ($logText -match 'start: ' -and $logText -match 'unpacked: ' -and $logText -match 'end: ok') 'logs its steps to installer.log'
    Assert ($logText -match 'free=\d+ MB') 'logs the free space'

    Write-Host 'An update when nothing is open (silent)'
    Assert ((Invoke-Installer $two '/UPDATE /S /IFIDLE /LANG=1037') -eq 0) 'ends with 0'
    Assert ((Get-Versions) -eq '0.1.0-alpha.2') 'replaces every file, and removes those of the old version'
    Assert ((Get-Result) -eq 'ok') 'reports ok'
    Assert ((Get-ItemProperty "$Key\Uninstall").DisplayVersion -eq '0.1.0-alpha.2') 'registers the version'
    Assert (-not (Test-Path $started)) 'does not start the manager'
    Assert (-not (Test-Leftovers)) 'leaves no other folder'

    Write-Host 'An app was opened while the update unpacked'
    Set-Content (Join-Path $Install 'busy.txt') 'x'
    $null = Invoke-Installer $one '/UPDATE /S /IFIDLE'
    Assert ((Get-Versions) -eq '0.1.0-alpha.2') 'keeps the installed version'
    Assert ((Get-Result) -eq 'busy') 'reports busy'
    Assert (-not (Test-Leftovers)) 'leaves no other folder'
    Remove-Item (Join-Path $Install 'busy.txt')

    Write-Host 'A file in use'
    $held = [IO.File]::Open((Join-Path $Install 'art\lib64\libart.so'), 'Open', 'Read', 'Read')
    try {
        Assert ((Invoke-Installer $one '/UPDATE /S /RESTART') -eq 2) 'ends with 2'
        Assert ((Get-Versions) -eq '0.1.0-alpha.2') 'keeps the installed version as a whole'
        Assert ((Get-Result) -eq 'in-use') 'reports in-use'
        Assert ((Get-ItemProperty "$Key\Uninstall").DisplayVersion -eq '0.1.0-alpha.2') 'keeps the registered version'
        Assert (Wait-File $started) 'starts the installed version again'
        Assert (-not (Test-Leftovers)) 'leaves no other folder'
        Assert ((Invoke-Installer $one '/S') -eq 2) 'a silent installation by hand ends with 2 too'
        Assert ((Get-Versions) -eq '0.1.0-alpha.2') 'and keeps the installed version'
    }
    finally { $held.Dispose() }
    Remove-Item $started -ErrorAction SilentlyContinue

    Write-Host 'Too little free disk space'
    # No drive has 2,000,000,000 MB free: the check refuses before anything
    # changes.
    $huge = New-TestInstaller '0.1.0-alpha.9' @() @('!define STAGE_X64_MB 2000000000', '!define STAGE_ARM64_MB 2000000000')
    Assert ((Invoke-Installer $huge '/UPDATE /S /RESTART') -eq 3) 'ends with 3'
    Assert ((Get-Versions) -eq '0.1.0-alpha.2') 'keeps the installed version as a whole'
    Assert ((Get-Result) -eq 'no-space') 'reports no-space'
    Assert ((Get-Content -Raw $installerLog) -match 'end: not enough space') 'logs why it ended'
    Assert (Wait-File $started) 'starts the installed version again'
    Assert (-not (Test-Leftovers)) 'leaves no other folder'
    Remove-Item $started -ErrorAction SilentlyContinue

    Write-Host 'A file that cannot be written'
    New-Item -ItemType Directory -Force "$Install.new" | Out-Null
    $held = [IO.File]::Open("$Install.new\version.txt", 'Create', 'Write', 'None')
    try {
        Assert ((Invoke-Installer $one '/UPDATE /S /RESTART') -eq 2) 'ends with 2'
        Assert ((Get-Versions) -eq '0.1.0-alpha.2') 'keeps the installed version as a whole'
        Assert ((Get-Result) -eq 'started') 'does not report ok'
        Assert (Wait-File $started) 'starts the installed version again'
    }
    finally { $held.Dispose() }
    Remove-Item $started -ErrorAction SilentlyContinue

    Write-Host '"Update now", with the progress window'
    Assert ((Invoke-Installer $one '/UPDATE /RESTART /LANG=1037') -eq 0) 'needs no click and ends with 0'
    Assert ((Get-Versions) -eq '0.1.0-alpha.1') 'replaces every file'
    Assert ((Get-Result) -eq 'ok') 'reports ok'
    Assert (Wait-File $started) 'starts the manager'
    Assert (-not (Test-Leftovers)) 'leaves no other folder, also not the one of the failed try'

    if ($Sysd) {
        Write-Host 'Uninstall, with PowerShell scripts blocked by policy'
        if ($BlockScripts) {
            if (Test-Path $PolicyKey) { throw "$PolicyKey exists; this test does not change a policy it did not set" }
            New-Item -Force $PolicyKey | Out-Null
            $script:policySet = $true
            Set-ItemProperty $PolicyKey -Name 'EnableScripts' -Value 0 -Type DWord
            $probe = Join-Path $Work 'probe.ps1'
            Set-Content $probe "'ran'" -Encoding ASCII
            $o = cmd /c "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$probe`" 2>&1"
            Assert (@($o) -notcontains 'ran') 'a script is refused even with -ExecutionPolicy Bypass'
        }
        # What sysd registers for an installed app (ADR 0027, ADR 0199), in
        # the user's real keys and Start menu but under names of this test,
        # pointing into the test's install folder; and the same pointing
        # elsewhere, which must stay.
        $launch = Join-Path $Install 'andruna-launch.exe'
        $elsewhere = Join-Path $Work 'elsewhere\andruna-launch.exe'
        foreach ($t in @(@{ name = $AppEntry; exe = $launch }, @{ name = "$AppEntry.other"; exe = $elsewhere })) {
            New-Item -Force "$UninstallRoot\$($t.name)" | Out-Null
            Set-ItemProperty "$UninstallRoot\$($t.name)" -Name 'UninstallString' -Value "`"$($t.exe)`" --uninstall org.example"
        }
        foreach ($t in @(@{ name = $Scheme; exe = $launch }, @{ name = "$Scheme-other"; exe = $elsewhere })) {
            $command = "`"$($t.exe)`" --view `"%1`""
            New-Item -Force "HKCU:\Software\Classes\$($t.name)\shell\open\command" | Out-Null
            Set-ItemProperty "HKCU:\Software\Classes\$($t.name)\shell\open\command" -Name '(default)' -Value $command
            Set-ItemProperty "HKCU:\Software\Classes\$($t.name)" -Name 'AndrunaCommand' -Value $command
        }
        $shell = New-Object -ComObject WScript.Shell
        foreach ($t in @(@{ path = $Lnk; exe = $launch }, @{ path = $LnkOther; exe = $elsewhere })) {
            $s = $shell.CreateShortcut($t.path)
            $s.TargetPath = $t.exe
            $s.Arguments = 'org.example'
            $s.Save()
        }
        # A program of the install folder that runs (an app's host).
        Copy-Item "$env:SystemRoot\System32\PING.EXE" (Join-Path $Install 'waiter.exe')
        $waiter = Start-Process (Join-Path $Install 'waiter.exe') -ArgumentList '-n 120 127.0.0.1' -WindowStyle Hidden -PassThru

        # A file that another program (a virus scanner) holds until the
        # folder is being removed: the others are gone by then.
        $lib = Join-Path $Install 'art\lib64\libart.so'
        Assert (Test-Path $lib) 'has a file that nobody holds'
        $held = [IO.File]::Open((Join-Path $Install 'version.txt'), 'Open', 'Read', 'Read')
        try {
            $p = Start-Process (Join-Path $Install 'Uninstall Andruna.exe') -ArgumentList '/S' -PassThru
            $null = $p.Handle
            $p.WaitForExit(60000) | Out-Null
            for ($i = 0; $i -lt 600 -and (Test-Path $lib); $i++) { Start-Sleep -Milliseconds 100 }
            Assert (-not (Test-Path $lib)) 'removes the file that nobody holds'
            Start-Sleep -Seconds 1
        }
        finally { $held.Dispose() }
        # The uninstaller runs from a copy in %TEMP%; wait for it to finish.
        for ($i = 0; $i -lt 240 -and (Test-Path $Install); $i++) { Start-Sleep -Milliseconds 500 }
        Assert (-not (Test-Path $Install)) 'removes the install folder, with the file that was held for a moment'
        Assert ($waiter.HasExited) 'ends the program that ran from it'
        Assert (-not (Test-Path "$UninstallRoot\$AppEntry")) "removes the app's Installed apps entry"
        Assert (-not (Test-Path "HKCU:\Software\Classes\$Scheme")) "removes the app's link scheme"
        Assert (-not (Test-Path $Lnk)) "removes the app's Start menu shortcut"
        Assert ((Test-Path "$UninstallRoot\$AppEntry.other") -and (Test-Path "HKCU:\Software\Classes\$Scheme-other") -and (Test-Path $LnkOther)) 'keeps those of another folder'
        Assert (-not (Test-Path "$Key\Uninstall")) 'removes its own Installed apps entry'
        Assert (-not (Test-Path "$Key\Classes\AndrunaTest.Package")) 'removes its file type'
    }
}
finally {
    Start-Sleep -Milliseconds 500
    if ($script:policySet) { Remove-Item $PolicyKey -Recurse -Force -ErrorAction SilentlyContinue }
    if ($waiter -and -not $waiter.HasExited) { $waiter.Kill() }
    foreach ($k in "$UninstallRoot\$AppEntry", "$UninstallRoot\$AppEntry.other", "HKCU:\Software\Classes\$Scheme", "HKCU:\Software\Classes\$Scheme-other") {
        Remove-Item $k -Recurse -Force -ErrorAction SilentlyContinue
    }
    Remove-Item $Lnk, $LnkOther -Force -ErrorAction SilentlyContinue
    Remove-Item $Key -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item $Work -Recurse -Force -ErrorAction SilentlyContinue
}

if ($script:failed) { Write-Host "$($script:failed) checks failed" -ForegroundColor Red; exit 1 }
Write-Host 'All installer checks passed.'
