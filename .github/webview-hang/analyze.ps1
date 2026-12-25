# Prints the thread stacks of the dumps watch.ps1 took.
param([string]$In, [string]$Out, [int]$Hangs = 3)
$ErrorActionPreference = 'Continue'
New-Item -ItemType Directory -Force $Out | Out-Null
$cdb = 'C:\Program Files (x86)\Windows Kits\10\Debuggers\arm64\cdb.exe'
if (-not (Test-Path $cdb)) { Get-ChildItem (Split-Path $cdb); throw 'no cdb' }
$sym = Join-Path $env:RUNNER_TEMP 'sym'
$env:_NT_SYMBOL_PATH = "srv*$sym*https://msdl.microsoft.com/download/symbols"
$dirs = Get-ChildItem $In -Directory -Filter 'hang-*' | Sort-Object Name | Select-Object -First $Hangs
foreach ($d in $dirs) {
    $to = New-Item -ItemType Directory (Join-Path $Out $d.Name)
    Copy-Item (Join-Path $d.FullName '*.txt') $to
    foreach ($f in Get-ChildItem $d.FullName -Filter *.dmp) {
        $sw = [Diagnostics.Stopwatch]::StartNew()
        & $cdb -z $f.FullName -lines -c '.ecxr;.time;lmvm msedge;~*k 60;!peb;!handle 0 0;q' *> (Join-Path $to "$($f.BaseName).txt")
        "$($d.Name) $($f.Name) $([int]$sw.Elapsed.TotalSeconds) s"
    }
}
exit 0
