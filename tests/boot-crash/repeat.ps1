# Temporary: runs andruna-app --compile-boot again and again, in parallel,
# and keeps the output of every run that fails.
param([string]$Variant, [int]$Minutes = 20, [int]$Workers = 4)
$ErrorActionPreference = 'Stop'
$out = Join-Path $PWD 'out\boot-crash'
New-Item -ItemType Directory -Force $out | Out-Null
$dir = Join-Path $env:RUNNER_TEMP 'bc\Andruna'
$setup = (Get-ChildItem out/installer -Filter 'Andruna-*-setup-*.exe' -Recurse | Select-Object -First 1).FullName
$p = Start-Process $setup -ArgumentList '/S', "/D=$dir" -Wait -PassThru
"installer exit $($p.ExitCode)"
Get-Process andruna-sysd -ErrorAction SilentlyContinue | Stop-Process -Force
$lib = Join-Path $dir 'art\javalib\arm64'
if (Test-Path $lib) { Remove-Item -Recurse -Force $lib }

$fixed = (Get-ChildItem fixed -Recurse -Filter libc.so | Select-Object -First 1).FullName
"fixed libc: $fixed $((Get-FileHash $fixed).Hash), installed $((Get-FileHash (Join-Path $dir 'art\lib64\libc.so')).Hash)"
Copy-Item $fixed (Join-Path $dir 'art\lib64\libc.so') -Force

if ($Variant -like 'low*') {
    # MemMap::Init: the random start of ART's scan of the low 4 GB, from
    # 1 GB down to 2 MB: and x8, x8, #0x3fffffff becomes #0x1fffff.
    $f = Join-Path $dir 'art\lib64\libartbase.so'
    $b = [IO.File]::ReadAllBytes($f)
    $old = [byte[]](0x08, 0x75, 0x40, 0x92, 0x08, 0x41, 0x40, 0x91)
    $hits = @()
    for ($i = 0; $i -le $b.Length - 8; $i += 4) {
        if ($b[$i] -eq 0x08 -and $b[$i + 1] -eq 0x75) {
            $same = $true
            for ($j = 2; $j -lt 8; $j++) { if ($b[$i + $j] -ne $old[$j]) { $same = $false; break } }
            if ($same) { $hits += $i }
        }
    }
    if ($hits.Count -ne 1) { throw "pattern found $($hits.Count) times" }
    $b[$hits[0] + 1] = 0x51
    [IO.File]::WriteAllBytes($f, $b)
    "patched at $($hits[0])"
}

1..$Workers | ForEach-Object {
    Copy-Item -Recurse (Join-Path $dir 'art') (Join-Path $env:RUNNER_TEMP "bc\art$_")
}
$until = (Get-Date).AddMinutes($Minutes)
$trace = $Variant -like '*trace'
$results = 1..$Workers | ForEach-Object -ThrottleLimit $Workers -Parallel {
    $w = $_
    $root = Join-Path $env:RUNNER_TEMP "bc\art$w"
    $n = 0; $bad = 0; $keep = 2
    if ($using:trace) {
        $env:ANDRUNA_STRACE = '1'
        $env:ANDRUNA_STRACE_ONLY = '215,222'
    }
    while ((Get-Date) -lt $using:until) {
        $n++
        $log = Join-Path $env:RUNNER_TEMP "bc\run$w.log"
        $data = Join-Path $env:RUNNER_TEMP "bc\data$w"
        & (Join-Path $using:dir 'andruna-app.exe') --art-root $root --data $data --compile-boot *> $log
        $code = $LASTEXITCODE
        $image = Join-Path $root 'javalib\arm64'
        $ok = $code -eq 0 -and (Test-Path (Join-Path $image 'boot.art'))
        if (-not $ok) {
            $bad++
            if ($bad -le 40) { Copy-Item $log (Join-Path $using:out "fail-$w-$n.log") }
        } elseif ($using:trace -and $keep -gt 0) {
            $keep--
            Copy-Item $log (Join-Path $using:out "ok-$w-$n.log")
        }
        if (Test-Path $image) { Remove-Item -Recurse -Force $image }
        if (Test-Path $data) { Remove-Item -Recurse -Force $data }
    }
    "worker ${w}: $n runs, $bad failed"
}
$results
$results | Out-File (Join-Path $out 'summary.txt')
Get-ChildItem $out -Filter 'fail-*' | ForEach-Object {
    "== $($_.Name)"
    Select-String -Path $_.FullName -Pattern 'fault|read from|write to|#0|#1|memory|terminated|Check failed|F ' | Select-Object -First 30 | ForEach-Object { $_.Line }
}

# What an ordinary run (JIT) maps below 16 MB: the calls of Hello, 40 times.
$dex = (Get-ChildItem java -Recurse -Filter hello.dex | Select-Object -First 1).FullName
$env:ANDRUNA_STRACE = '1'
$env:ANDRUNA_STRACE_ONLY = '215,222'
$low = 0; $good = 0
foreach ($n in 1..40) {
    $log = Join-Path $out "hello-$n.log"
    & (Join-Path $dir 'andruna-app.exe') --art-root (Join-Path $dir 'art') --data (Join-Path $env:RUNNER_TEMP 'bc\hello') --mode jit --no-boot-image --classpath $dex Hello *> $log
    if ($LASTEXITCODE -eq 0) { $good++ }
    $hit = Select-String -Path $log -Pattern 'syscall 222\(.*\) = (\d+)' | Where-Object { [int64]$_.Matches[0].Groups[1].Value -lt 16MB }
    if ($hit) { $low++; $hit | Select-Object -First 3 | ForEach-Object { $_.Line } }
    if ($n -gt 2) { Remove-Item $log }
}
"hello: 40 runs, $good exited 0, $low mapped memory below 16 MB"
exit 0
