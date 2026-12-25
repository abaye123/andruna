# Repeats test binaries in cargo's order until the time is up.
# Mode: suite (the whole workspace once, then sysd and webview), pair (the
# webview binaries up to appcontainer). Load: busy processes beside them.
param([string]$Mode, [int]$Load, [int]$Minutes, [string]$Out, [string]$Target, [string]$Rescue)
$ErrorActionPreference = 'Continue'
$PSNativeCommandUseErrorActionPreference = $false
New-Item -ItemType Directory -Force $Out | Out-Null
"cores $env:NUMBER_OF_PROCESSORS arch $env:PROCESSOR_ARCHITECTURE"
Get-ChildItem 'C:\Program Files (x86)\Microsoft\EdgeWebView\Application' -Directory | ForEach-Object { "runtime $($_.Name)" }
Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\Debuggers' -Directory -ErrorAction SilentlyContinue | ForEach-Object { "debuggers $($_.Name)" }
Get-MpComputerStatus -ErrorAction SilentlyContinue | Format-List AMRunningMode, RealTimeProtectionEnabled, OnAccessProtectionEnabled | Out-String

$dirOf = @{}
cargo test --workspace --no-run --target $Target --message-format=json 2>$null | ForEach-Object {
    if ($_.StartsWith('{')) {
        $m = $_ | ConvertFrom-Json
        if ($m.executable -and $m.profile.test) { $dirOf[(Split-Path $m.executable -Leaf)] = Split-Path $m.manifest_path }
    }
}
$bins = cargo test --workspace --no-run --target $Target 2>&1 | ForEach-Object {
    if ("$_" -match 'Executable .*\((.+\.exe)\)') { (Resolve-Path $Matches[1]).Path }
}
"$($bins.Count) test binaries, $($dirOf.Count) with a directory"
$last = [array]::FindIndex([string[]]$bins, [Predicate[string]] { param($b) $b -match '\\appcontainer-' -and $dirOf[(Split-Path $b -Leaf)] -like '*andruna-webview' })
if ($last -lt 0) { throw 'appcontainer is not in the list' }
$bins = $bins[0..$last]
$sysd = $bins | Where-Object { $dirOf[(Split-Path $_ -Leaf)] -match 'andruna-(sysd|vulkan|webview)$' }
$pair = $bins | Where-Object { $dirOf[(Split-Path $_ -Leaf)] -like '*andruna-webview' }

$bins2 = Get-ChildItem "target\$Target\debug\deps\pipe_wait-*.exe"
1..3 | ForEach-Object { & $bins2[0].FullName --nocapture 2>&1 | Select-String 'PIPEWAIT|panicked|result' | ForEach-Object { "$_" } }

$stop = Join-Path $Out 'stop'
$extra = @(if ($Rescue) { '-Rescue' })
$watch = Start-Process pwsh -PassThru -NoNewWindow -ArgumentList (@('-NoProfile', '-File', "$PSScriptRoot\watch.ps1", '-Out', $Out, '-Stop', $stop, '-Limit', $(if ($Load) { 20 } else { 14 })) + $extra)
$busy = @(for ($i = 0; $i -lt $Load; $i++) { Start-Process pwsh -PassThru -NoNewWindow -ArgumentList '-NoProfile', '-Command', 'while ($true) {}' })

function Invoke-Bin([string]$exe) {
    $name = Split-Path $exe -Leaf
    $dir = $dirOf[$name]
    $env:CARGO_MANIFEST_DIR = $dir
    $log = Join-Path $Out 'last.txt'
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Push-Location $dir
    if ($dir -like '*andruna-webview') { & $exe --show-output *> $log } else { & $exe *> $log }
    $code = $LASTEXITCODE
    Pop-Location
    $freed = @(Select-String -Path $log -Pattern 'its wait was ended' -SimpleMatch)
    if ($name -notlike 'start_wait-*') { $script:freed += $freed.Count; $freed | ForEach-Object { "FREED $name $($_.Line)" } }
    $script:times += "$name=$([math]::Round($sw.Elapsed.TotalSeconds,1)) "
    if ($code -ne 0) {
        "FAIL $name exit $code after $([int]$sw.Elapsed.TotalSeconds) s"
        if ($dir -like '*andruna-webview') {
            $script:bad++
            Get-Content $log -Tail 60
            Copy-Item $log (Join-Path $Out "fail-$script:round-$name.txt")
        }
    }
}

$end = (Get-Date).AddMinutes($Minutes)
$bad = 0; $round = 0; $freed = 0
while ((Get-Date) -lt $end) {
    $round++
    $times = ''
    $list = if ($Mode -eq 'pair') { $pair } elseif ($round -eq 1) { $bins } else { $sysd }
    foreach ($b in $list) { Invoke-Bin $b }
    $w = ($times -split ' ' | Where-Object { $_ -match '^(app_window|appcontainer)-' }) -join ' '
    "ROUND $round $([DateTime]::UtcNow.ToString('HH:mm:ss')) $w webview processes left $(@(Get-Process msedgewebview2 -ErrorAction SilentlyContinue).Count)"
}
New-Item $stop | Out-Null
$busy | ForEach-Object { Stop-Process -Id $_.Id }
$watch.WaitForExit(120000) | Out-Null
"TOTAL $Mode load $Load rounds $round bad $bad freed $freed"
if (Test-Path (Join-Path $Out 'hangs.txt')) { Get-Content (Join-Path $Out 'hangs.txt') }
exit 0
