using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using Microsoft.Win32;
using Microsoft.Win32.SafeHandles;

namespace Andruna.Manager.Core.Updates;

/// <summary>What of Andruna works for the user right now, so that an update would interrupt it.</summary>
/// <param name="Windows">Titles of the open windows (Android apps, sign-in pages).</param>
/// <param name="Background">How many app processes run without a window.</param>
/// <param name="ManagerOpen">Another manager process shows a window.</param>
public sealed record WorkSnapshot(IReadOnlyList<string> Windows, int Background, bool ManagerOpen)
{
    public static WorkSnapshot None { get; } = new([], 0, false);

    /// <summary>Apps that an update would close.</summary>
    public bool AppsOpen => Windows.Count > 0 || Background > 0;

    public bool Any => AppsOpen || ManagerOpen;
}

/// <summary>Finds out what an update would interrupt.</summary>
public interface IRunningWork
{
    WorkSnapshot Look();

    /// <summary>Asks the open windows to close, as their close button does, and waits until they did.</summary>
    Task CloseWindowsAsync(TimeSpan limit, CancellationToken cancel);
}

/// <summary>
/// Looks at the processes that run from the install folder. A process
/// counts when it shows a window, or when it is not one of those that only
/// wait: the manager, sysd, the programs of the system root, and the app
/// processes of the system server and microG (which sysd keeps running for
/// push messages with no app open). Every other process counts also without
/// a window: an app that plays music or syncs, an app's code being
/// compiled, an app being opened. What cannot be identified counts too. An app nobody needs,
/// which sysd only keeps so that it opens fast, does not count: sysd put it
/// behind every other process (ADR 0187).
/// </summary>
public sealed class InstalledWork(string installFolder) : IRunningWork
{
    private const string ManagerName = "Andruna.Manager";

    /// <summary>Programs that only serve the apps (crates/andruna-sysd, installer/README.md "System root").</summary>
    private static readonly HashSet<string> Waiting = new(StringComparer.OrdinalIgnoreCase) { ManagerName, "andruna-sysd", "andruna-elf" };

    /// <summary>Packages whose processes run without any app open.</summary>
    private static readonly HashSet<string> SystemPackages = new(StringComparer.Ordinal) { "android", "com.google.android.gms", "com.android.vending" };

    /// <summary>sysd names each app's AppContainer profile so (crates/andruna-sysd/src/appcontainer).</summary>
    private const string ProfilePrefix = "Andruna: ";

    private readonly string _folder = Path.TrimEndingDirectorySeparator(Path.GetFullPath(installFolder)) + Path.DirectorySeparatorChar;

    public WorkSnapshot Look()
    {
        var processes = Processes();
        var titles = new List<string>();
        var withWindow = new HashSet<int>();
        foreach (var (window, process) in VisibleWindows(processes))
        {
            withWindow.Add(process);
            if (!IsManager(processes[process]))
            {
                titles.Add(Title(window));
            }
        }

        return new WorkSnapshot(
            titles,
            processes.Count(p => !withWindow.Contains(p.Key) && !Waiting.Contains(p.Value) && !IsSystemPackage(PackageOf(p.Key)) && !IsKept(p.Key)),
            withWindow.Any(p => IsManager(processes[p])));
    }

    public async Task CloseWindowsAsync(TimeSpan limit, CancellationToken cancel)
    {
        var clock = Stopwatch.StartNew();
        var processes = Processes();
        var open = VisibleWindows(processes).Where(w => !IsManager(processes[w.Process])).ToList();
        foreach (var (window, _) in open)
        {
            PostMessageW(window, 0x0010 /* WM_CLOSE */, 0, 0);
        }

        while (clock.Elapsed < limit && open.Any(w => IsWindow(w.Window) && IsWindowVisible(w.Window)))
        {
            await Task.Delay(100, cancel).ConfigureAwait(false);
        }
    }

    /// <summary>Whether a process's package is one that runs with no app open; a package that is not known is not.</summary>
    public static bool IsSystemPackage(string? package) => package is not null && SystemPackages.Contains(package);

    /// <summary>Whether sysd put the process into efficiency mode (set_efficiency_mode in crates/andruna-sysd/src/sys.rs).</summary>
    private static bool IsKept(int process)
    {
        using var handle = OpenProcess(0x1000, false, process);
        return !handle.IsInvalid && GetPriorityClass(handle) == 0x40 /* IDLE_PRIORITY_CLASS */;
    }

    private static bool IsManager(string name) => name.Equals(ManagerName, StringComparison.OrdinalIgnoreCase);

    /// <summary>The other processes that run from the install folder, by id, with their program's name.</summary>
    private Dictionary<int, string> Processes()
    {
        var found = new Dictionary<int, string>();
        foreach (var process in Process.GetProcesses())
        {
            using (process)
            {
                if (process.Id != Environment.ProcessId && ImagePath(process.Id) is { } path && path.StartsWith(_folder, StringComparison.OrdinalIgnoreCase))
                {
                    found[process.Id] = process.ProcessName;
                }
            }
        }

        return found;
    }

    private static string? ImagePath(int process)
    {
        using var handle = OpenProcess(0x1000 /* PROCESS_QUERY_LIMITED_INFORMATION */, false, process);
        if (handle.IsInvalid)
        {
            return null;
        }

        var path = new StringBuilder(1024);
        var length = path.Capacity;
        return QueryFullProcessImageNameW(handle, 0, path, ref length) ? path.ToString() : null;
    }

    /// <summary>The Android package a process runs, from the name of its AppContainer profile; null when there is none.</summary>
    private static string? PackageOf(int process)
    {
        using var handle = OpenProcess(0x1000, false, process);
        if (handle.IsInvalid || !OpenProcessToken(handle, 0x0008 /* TOKEN_QUERY */, out var token))
        {
            return null;
        }

        string? sid;
        using (token)
        {
            sid = AppContainerSid(token);
        }

        if (sid is null)
        {
            return null;
        }

        using var key = Registry.CurrentUser.OpenSubKey(
            @"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings\" + sid);
        return key?.GetValue("DisplayName") is string name && name.StartsWith(ProfilePrefix, StringComparison.Ordinal) ? name[ProfilePrefix.Length..] : null;
    }

    private static string? AppContainerSid(SafeAccessTokenHandle token)
    {
        const int TokenAppContainerSid = 31;
        GetTokenInformation(token, TokenAppContainerSid, 0, 0, out var size);
        if (size < IntPtr.Size)
        {
            return null;
        }

        var buffer = Marshal.AllocHGlobal(size);
        try
        {
            // TOKEN_APPCONTAINER_INFORMATION: one PSID, null outside an AppContainer.
            return GetTokenInformation(token, TokenAppContainerSid, buffer, size, out _) && Marshal.ReadIntPtr(buffer) is var sid and not 0
                ? new SecurityIdentifier(sid).Value
                : null;
        }
        finally
        {
            Marshal.FreeHGlobal(buffer);
        }
    }

    private static List<(IntPtr Window, int Process)> VisibleWindows(Dictionary<int, string> processes)
    {
        var found = new List<(IntPtr, int)>();
        if (processes.Count == 0)
        {
            return found;
        }

        if (!EnumWindows(
                (window, parameter) =>
                {
                    _ = GetWindowThreadProcessId(window, out var process);
                    if (processes.ContainsKey((int)process) && IsShown(window))
                    {
                        found.Add((window, (int)process));
                    }

                    return true;
                },
                0))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error());
        }

        return found;
    }

    /// <summary>On screen, minimized or on another virtual desktop; not a window its own program hides.</summary>
    private static bool IsShown(IntPtr window) =>
        IsWindowVisible(window)
        && !(DwmGetWindowAttribute(window, 14 /* DWMWA_CLOAKED */, out var cloaked, sizeof(uint)) == 0 && (cloaked & 1 /* DWM_CLOAKED_APP */) != 0)
        && (IsIconic(window) || (GetWindowRect(window, out var r) && r.Right > r.Left && r.Bottom > r.Top));

    private static string Title(IntPtr window)
    {
        var text = new StringBuilder(256);
        _ = GetWindowTextW(window, text, text.Capacity);
        return text.ToString();
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Rect
    {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    private delegate bool EnumWindowsProc(IntPtr window, IntPtr parameter);

    [DllImport("user32.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool EnumWindows(EnumWindowsProc callback, IntPtr parameter);

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);

    [DllImport("user32.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool IsWindowVisible(IntPtr window);

    [DllImport("user32.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool IsWindow(IntPtr window);

    [DllImport("user32.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool IsIconic(IntPtr window);

    [DllImport("user32.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetWindowRect(IntPtr window, out Rect rect);

    [DllImport("user32.dll", ExactSpelling = true, CharSet = CharSet.Unicode)]
    private static extern int GetWindowTextW(IntPtr window, StringBuilder text, int length);

    [DllImport("user32.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool PostMessageW(IntPtr window, uint message, IntPtr w, IntPtr l);

    [DllImport("dwmapi.dll", ExactSpelling = true)]
    private static extern int DwmGetWindowAttribute(IntPtr window, uint attribute, out uint value, uint size);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern SafeProcessHandle OpenProcess(uint access, [MarshalAs(UnmanagedType.Bool)] bool inherit, int process);

    [DllImport("kernel32.dll", ExactSpelling = true)]
    private static extern uint GetPriorityClass(SafeProcessHandle process);

    [DllImport("kernel32.dll", ExactSpelling = true, CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool QueryFullProcessImageNameW(SafeProcessHandle process, uint flags, StringBuilder path, ref int length);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool OpenProcessToken(SafeProcessHandle process, uint access, out SafeAccessTokenHandle token);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetTokenInformation(SafeAccessTokenHandle token, int infoClass, IntPtr info, int length, out int needed);
}
