# One mouse click on an HTML overlay's close button in four hosts, back to
# back (issue #2):
#   plain                 a WebView2 view in a plain top-level window;
#   adopted               the same view adopted into a plain Win32 window;
#   adopted-appcontainer  the same adopted, with its host in a package's
#                         AppContainer (low integrity, as andruna-app runs)
#                         and its parent in the test process (-Manual only);
#   owned-appcontainer    the host in a package's AppContainer, adopted into
#                         a plain top-level window that the contained
#                         process creates itself (spike S9 part A;
#                         -Manual only);
#   owned-appcontainer-dcomp
#                         the same with a top-level window styled like the
#                         task window (WS_EX_NOREDIRECTIONBITMAP and
#                         DirectComposition content; -Manual only);
#   task                  an app's WebView in a task window;
#   task-mip              the same with ANDRUNA_MOUSE_IN_POINTER=1 (the
#                         WebView host calls EnableMouseInPointer;
#                         -Manual only).
# -Manual runs them in this order: plain, adopted, adopted-appcontainer,
# task, task-mip, owned-appcontainer, owned-appcontainer-dcomp. Each result
# line names the pointer type of the press (mouse, touch, pen).
#
# Default: the tests make one real click each (SendInput), only when the
# variant's top-level window took the foreground and is the window under
# the button; otherwise that click is skipped.
#
# -Manual: no input from the tests at all. Each variant opens its window,
# the console asks the person at the PC to click the button, and the test
# waits up to 30 s for the page to report a click or a release, logs the
# events and moves on. At the end, one line per variant: whether the press
# and the click reached the page.
#
# usage (from the repository root; build first so the run is short):
#   cargo build -p andruna-app
#   cargo test -p andruna-webview --no-run
#   cargo test -p andruna-sysd --test webview_activity --no-run
#   powershell -ExecutionPolicy Bypass -File tests\webview-activity\real-click.ps1 [-Manual] [-TaskTree <dir>]
#
# -TaskTree: the checkout the task variant runs in (default: this one), for
# a checkout whose guest is staged and whose andruna-app is built when this
# one has none; the other variants need no guest.

param([switch]$Manual, [string]$TaskTree = "")

$ErrorActionPreference = "Continue"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$env:ANDRUNA_DEBUG_POINTER = "1"
if ($Manual) {
    $env:ANDRUNA_TEST_MANUAL_CLICK = "1"
    Remove-Item Env:ANDRUNA_TEST_REAL_INPUT -ErrorAction SilentlyContinue
} else {
    $env:ANDRUNA_TEST_REAL_INPUT = "1"
}
$out = Join-Path (Get-Location) "out\real-click"
New-Item -ItemType Directory -Force $out | Out-Null

# Before the run: no test of an earlier run may still be running, and no
# WebView2 browser process of an earlier test package may be left (they
# hold a package's profile). Leftover package folders are removed.
$running = Get-Process -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -match '^(appcontainer|click_control|webview_activity)-[0-9a-f]+$' -or $_.Name -eq 'andruna-webview-probe' }
if ($running) {
    Write-Host ("A click test of an earlier run is still running: " +
        (($running | ForEach-Object { "$($_.Name) ($($_.Id))" }) -join ", ") +
        ". Close it, then run this script again.") -ForegroundColor Red
    exit 2
}
$stale = Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" |
    Where-Object { "$($_.CommandLine)" -match 'andruna-webview-[a-z]+-\d+' }
foreach ($p in $stale) {
    Write-Host "stopping a WebView2 process left by an earlier test: $($p.ProcessId)" -ForegroundColor DarkYellow
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
}
$tmp = Join-Path (Get-Location) "target\tmp"
if (Test-Path $tmp) {
    Get-ChildItem $tmp -Directory -Filter "andruna-webview-*" | ForEach-Object {
        Remove-Item $_.FullName -Recurse -Force -ErrorAction SilentlyContinue
        if (Test-Path $_.FullName) {
            Write-Host "could not remove $($_.FullName)" -ForegroundColor DarkYellow
        }
    }
}

# The prompt shown to the person at the PC when a window waits for a click.
$prompt = "לחץ על כפתור ה-X בחלון שנפתח (עד 30 שניות)"
$mouse = "השתמש בעכבר, לא במסך המגע"
$names = @{
    "plain" = "חלון ביקורת רגיל";
    "adopted" = "חלון ביקורת מאומץ";
    "adopted-appcontainer" = "חלון ביקורת מאומץ, המארח ב-AppContainer";
    "owned-appcontainer" = "חלון רגיל של התהליך שב-AppContainer";
    "owned-appcontainer-dcomp" = "חלון DirectComposition של התהליך שב-AppContainer";
    "task" = "חלון האפליקציה";
    "task-mip" = "חלון האפליקציה, עם EnableMouseInPointer במארח"
}

# Runs a test, streaming its output to a log; shows the prompt when a
# variant waits for the click. With $rename, the test's variant name
# ("task") is logged under another ("task-mip").
function Invoke-ClickTest([string]$log, [string[]]$cargoArgs, [string]$rename = "") {
    & cargo @cargoArgs 2>&1 | ForEach-Object {
        $line = "$_"
        if ($rename) {
            $line = $line -replace "^(manual(-result)?|manual: click now) task\b", "`$1 $rename"
        }
        Add-Content -Path $log -Value $line -Encoding utf8
        if ($line -match "^manual: click now (\S+)") {
            Write-Host ""
            Write-Host ("== " + $names[$Matches[1]] + ": " + $prompt) -ForegroundColor Yellow
            Write-Host ("== " + $mouse) -ForegroundColor Yellow
        } elseif ($line -match "^retry |not created|panicked|^leftover: ") {
            Write-Host $line -ForegroundColor Red
        }
    }
    return $LASTEXITCODE
}

$control = "$out\control.log"
$contained = "$out\contained.log"
$task = "$out\task.log"
$taskMip = "$out\task-mip.log"
$owned = "$out\owned.log"
Remove-Item $control, $contained, $task, $taskMip, $owned -ErrorAction SilentlyContinue
$ac = @("test", "-p", "andruna-webview", "--test", "appcontainer")
$taskArgs = @("test", "-p", "andruna-sysd", "--test", "webview_activity", "an_html_button", "--", "--nocapture")

# Order: plain, adopted, adopted-appcontainer, task, task-mip,
# owned-appcontainer, owned-appcontainer-dcomp.
$c1 = Invoke-ClickTest $control @("test", "-p", "andruna-webview", "--test", "click_control", "--", "--nocapture")
$c2 = 0
$c4 = 0
if ($Manual) {
    $c2 = Invoke-ClickTest $contained ($ac + @("--", "--exact", "a_click_reaches_a_contained_view_adopted_into_another_process_window", "--nocapture"))
}
if ($TaskTree) { Push-Location $TaskTree }
$c3 = Invoke-ClickTest $task $taskArgs
$cm = 0
if ($Manual) {
    # The task test again, its WebView host calling EnableMouseInPointer.
    $env:ANDRUNA_MOUSE_IN_POINTER = "1"
    $cm = Invoke-ClickTest $taskMip $taskArgs "task-mip"
    Remove-Item Env:ANDRUNA_MOUSE_IN_POINTER -ErrorAction SilentlyContinue
}
if ($TaskTree) { Pop-Location }
if ($Manual) {
    $o1 = Invoke-ClickTest $owned ($ac + @("--", "--exact", "a_click_reaches_a_contained_view_in_a_window_of_its_own_container", "--nocapture"))
    $o2 = Invoke-ClickTest $owned ($ac + @("--", "--exact", "a_click_reaches_a_contained_view_in_a_dcomp_window_of_its_own_container", "--nocapture"))
    $c4 = [Math]::Max([int]$o1, [int]$o2)
    $c3 = [Math]::Max([int]$c3, [int]$cm)
}

Remove-Item Env:ANDRUNA_TEST_REAL_INPUT -ErrorAction SilentlyContinue
Remove-Item Env:ANDRUNA_TEST_MANUAL_CLICK -ErrorAction SilentlyContinue
Write-Host ""
$logs = @($control, $task)
if ($Manual) { $logs = @($control, $contained, $task, $taskMip, $owned) | Where-Object { Test-Path $_ } }
if ($Manual) {
    Select-String $logs -Pattern "^manual-result " | ForEach-Object { $_.Line }
    # Every variant must have its result line; a missing one is a failed
    # window (for example a view that was not created), not a "no".
    $missing = @()
    foreach ($v in "plain", "adopted", "adopted-appcontainer", "task", "task-mip", "owned-appcontainer", "owned-appcontainer-dcomp") {
        if (-not (Select-String $logs -Pattern "^manual-result ${v}:" -Quiet)) { $missing += $v }
    }
    if ($missing) {
        Write-Host ("NO RESULT for: " + ($missing -join ", ") + " (see the logs; the window did not get ready)") -ForegroundColor Red
    }
    if (Select-String $logs -Pattern "^manual-result .*pointer=none" -Quiet) {
        Write-Host "pointer=none: no press reached the page, or its page does not report the pointer type." -ForegroundColor DarkGray
    }
} else {
    Select-String $control -Pattern "^control |panicked" | ForEach-Object { $_.Line }
    Select-String $task -Pattern "click:|skipped|panicked" | ForEach-Object { $_.Line }
}
"exit codes: control $c1, adopted-appcontainer $c2, task window $c3, owned $c4; logs in $out"
if ($c1 -ne 0 -or $c2 -ne 0 -or $c3 -ne 0 -or $c4 -ne 0 -or ($Manual -and $missing)) { exit 1 }
