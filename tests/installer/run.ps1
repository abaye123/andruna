<#
.SYNOPSIS
Tests what installer\andruna.nsi does over an installed Andruna (ADR 0193).

.DESCRIPTION
Compiles the real installer script with small stand-in programs, and with
registry keys, a shortcut and a data folder of its own, so it never touches
an installed Andruna. Then it installs, updates, updates with a file in use,
with an app open and with a file that cannot be written, and checks that the
installed version is always either the old or the new one, as a whole.

Everything is in a temporary folder and in
HKCU\Software\AndrunaInstallerTest, and is removed at the end.

NSIS is taken from ANDRUNA_NSIS (a folder containing makensis.exe) or from
.cache\nsis-3.11, where installer\build.ps1 puts it.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$Repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$makensis = if ($env:ANDRUNA_NSIS) { Join-Path $env:ANDRUNA_NSIS 'makensis.exe' } else { Join-Path $Repo '.cache\nsis-3.11\nsis-3.11\makensis.exe' }
if (-not (Test-Path $makensis)) { throw "no makensis.exe at $makensis (run installer\build.ps1 once, or set ANDRUNA_NSIS)" }

$Work = Join-Path ([IO.Path]::GetTempPath()) ('andruna-installer-test-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$Key = 'HKCU:\Software\AndrunaInstallerTest'
$Install = Join-Path $Work 'programs\Andruna test'
$Downloads = Join-Path $Work 'downloads'
$script:failed = 0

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

function New-TestInstaller([string]$Version, [string[]]$Files) {
    $stage = Join-Path $Work "stage-$Version"
    New-Item -ItemType Directory -Force (Join-Path $stage 'art\lib64') | Out-Null
    Copy-Item (Join-Path $Work 'manager.exe') (Join-Path $stage 'Andruna.Manager.exe')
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
    ) | Set-Content -Path $defines -Encoding UTF8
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
}
finally {
    Start-Sleep -Milliseconds 500
    Remove-Item $Key -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item $Work -Recurse -Force -ErrorAction SilentlyContinue
}

if ($script:failed) { Write-Host "$($script:failed) checks failed" -ForegroundColor Red; exit 1 }
Write-Host 'All installer checks passed.'
