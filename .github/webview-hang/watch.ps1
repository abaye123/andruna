# Watches for a WebView2 probe that lives longer than it should and records
# what its processes do, before anything ends them. Runs beside the tests.
param([string]$Out, [int]$Limit = 14, [string]$Stop, [switch]$Rescue)
$ErrorActionPreference = 'Continue'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class Dump {
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern IntPtr OpenThread(uint access, bool inherit, uint tid);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern bool CancelSynchronousIo(IntPtr thread);
  public static string Cancel(uint tid) {
    IntPtr h = OpenThread(0x1, false, tid);
    if (h == IntPtr.Zero) return "OpenThread " + Marshal.GetLastWin32Error();
    try { return CancelSynchronousIo(h) ? "cancelled" : "CancelSynchronousIo " + Marshal.GetLastWin32Error(); }
    finally { CloseHandle(h); }
  }
  [DllImport("dbghelp.dll", SetLastError = true)]
  static extern bool MiniDumpWriteDump(IntPtr p, uint pid, SafeFileHandle f, uint type, IntPtr a, IntPtr b, IntPtr c);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
  [DllImport("kernel32.dll")]
  static extern bool CloseHandle(IntPtr h);
  public static string Write(uint pid, string path) {
    IntPtr h = OpenProcess(0x1FFFFF, false, pid);
    if (h == IntPtr.Zero) return "OpenProcess " + Marshal.GetLastWin32Error();
    try {
      using (var f = System.IO.File.Create(path)) {
        // Full memory, handle data, unloaded modules, memory info, thread info.
        bool ok = MiniDumpWriteDump(h, pid, f.SafeFileHandle, 0x2 | 0x4 | 0x20 | 0x800 | 0x1000, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero);
        return ok ? "ok " + f.Length : "MiniDumpWriteDump 0x" + Marshal.GetLastWin32Error().ToString("x");
      }
    } finally { CloseHandle(h); }
  }
}
'@
[Diagnostics.Process]::EnterDebugMode()
$names = "Name='msedgewebview2.exe' or Name='andruna-webview-probe.exe'"

function Write-State([string]$file) {
    "=== $([DateTime]::UtcNow.ToString('o'))"
    $cpu = (Get-CimInstance Win32_Processor | Measure-Object LoadPercentage -Average).Average
    $os = Get-CimInstance Win32_OperatingSystem
    "cpu $cpu % free $([int]($os.FreePhysicalMemory/1024)) MB commit free $([int]($os.FreeVirtualMemory/1024)) MB processes $($os.NumberOfProcesses)"
    "--- busiest"
    Get-Process | Sort-Object CPU -Descending | Select-Object -First 15 | ForEach-Object { "$($_.Id) $($_.ProcessName) cpu $([math]::Round($_.CPU,2)) ws $([int]($_.WorkingSet64/1MB))" }
    foreach ($p in Get-CimInstance Win32_Process -Filter $names) {
        "--- $($p.ProcessId) parent $($p.ParentProcessId) $($p.Name) created $($p.CreationDate.ToUniversalTime().ToString('o')) user $($p.UserModeTime/1e7) kernel $($p.KernelModeTime/1e7) handles $($p.HandleCount) ws $([int]($p.WorkingSetSize/1MB))"
        $p.CommandLine
        try {
            foreach ($t in (Get-Process -Id $p.ProcessId -ErrorAction Stop).Threads) {
                "  t $($t.Id) $($t.ThreadState) $(if ($t.ThreadState -eq 'Wait') { $t.WaitReason }) cpu $($t.TotalProcessorTime.TotalMilliseconds) start $($t.StartTime.ToUniversalTime().ToString('HH:mm:ss.fff'))"
            }
        } catch { "  threads: $_" }
    }
}

$seen = @{}
while (-not (Test-Path $Stop)) {
    $now = Get-Date
    $old = Get-CimInstance Win32_Process -Filter "Name='andruna-webview-probe.exe'" | Where-Object { ($now - $_.CreationDate).TotalSeconds -gt $Limit -and -not $seen[[int]$_.ProcessId] }
    foreach ($probe in $old) {
        $seen[[int]$probe.ProcessId] = $true
        if ($Rescue) {
            # Ends the wait of the first thread of each browser process that never got past its start.
            "HANG probe $($probe.ProcessId) $($probe.CommandLine)" | Tee-Object -Append (Join-Path $Out 'hangs.txt')
            foreach ($p in Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" | Where-Object { ($now - $_.CreationDate).TotalSeconds -gt 8 -and $_.CommandLine -match '--type=(\S+)' }) {
                $kind = [regex]::Match($p.CommandLine, '--type=(\S+)').Groups[1].Value
                $t = @((Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue).Threads | Sort-Object StartTime)
                if ($t.Count -eq 0 -or $t.Count -gt 4 -or $t[0].ThreadState -ne 'Wait' -or $t[0].WaitReason -ne 'Executive') { continue }
                $r = [Dump]::Cancel([uint32]$t[0].Id)
                Start-Sleep -Milliseconds 1500
                $after = @((Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue).Threads).Count
                "RESCUE $kind $($p.ProcessId) $r threads $($t.Count) then $after" | Tee-Object -Append (Join-Path $Out 'hangs.txt')
            }
            continue
        }
        $dir = Join-Path $Out "hang-$($probe.ProcessId)-$($now.ToString('HHmmss'))"
        New-Item -ItemType Directory $dir | Out-Null
        "HANG probe $($probe.ProcessId) $($probe.CommandLine)" | Tee-Object -Append (Join-Path $Out 'hangs.txt')
        Write-State | Out-File (Join-Path $dir 'state1.txt')
        Start-Sleep -Seconds 2
        Write-State | Out-File (Join-Path $dir 'state2.txt')
        if ($seen.Count -gt 2) { continue }
        # The probe's own browser and its children, by the profile folder.
        $tree = @([int]$probe.ProcessId)
        $all = Get-CimInstance Win32_Process
        for ($i = 0; $i -lt $tree.Count; $i++) {
            $all | Where-Object { $_.ParentProcessId -eq $tree[$i] -and $_.ProcessId -ne $tree[$i] } | ForEach-Object { $tree += [int]$_.ProcessId }
        }
        foreach ($id in $tree) {
            $p = $all | Where-Object ProcessId -eq $id
            $kind = if ($p.CommandLine -match '--type=(\S+)') { $Matches[1] } elseif ($p.Name -like 'msedge*') { 'browser' } else { 'probe' }
            if ($p.CommandLine -match '--utility-sub-type=(\S+)') { $kind += "-$($Matches[1])" }
            $r = [Dump]::Write([uint32]$id, (Join-Path $dir "$kind-$id.dmp"))
            "$id $kind dump $r $([DateTime]::UtcNow.ToString('o'))" | Out-File -Append (Join-Path $dir 'dumps.txt')
        }
        Write-State | Out-File (Join-Path $dir 'state3.txt')
        Get-WinEvent -FilterHashtable @{ LogName = 'System', 'Application'; StartTime = $now.AddMinutes(-3) } -ErrorAction SilentlyContinue |
            Format-List TimeCreated, ProviderName, Id, Message | Out-File (Join-Path $dir 'events.txt')
    }
    Start-Sleep -Milliseconds 700
}
