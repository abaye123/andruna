using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Tests;

/// <summary>
/// The two windows of the saved passwords (ADR 0208) on a real desktop,
/// shown by the real manager over another program's window: the list is
/// where sysd puts it, in front of that window, which keeps the foreground
/// and the keyboard, and a click in it answers; the question to save is in
/// front and does not take the foreground either. Takes the foreground,
/// the mouse and the keyboard, so it runs only with
/// ANDRUNA_TEST_DESKTOP_INPUT=1 (CI), and needs a Debug build of
/// ui/src/Andruna.Manager.
/// </summary>
public sealed class PasswordWindowTests
{
    private const string Instance = "password-windows";

    [Fact]
    public async Task TheWindows_AreInFrontOfTheApp_AndLeaveItTheKeyboard()
    {
        if (Environment.GetEnvironmentVariable("ANDRUNA_TEST_DESKTOP_INPUT") != "1")
        {
            return;
        }

        var work = Path.Combine(Path.GetTempPath(), "andruna-password-windows-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(work);
        var settings = Path.Combine(work, "settings.json");
        File.WriteAllText(settings, "{ \"language\": \"english\", \"theme\": \"light\" }");

        // The app: a window of this process with a text box's keyboard.
        using var app = new AppWindow(100, 100, 900, 600);
        app.Click(800, 550);
        await Until(() => Native.GetForegroundWindow() == app.Handle, "the app is not in the foreground");

        var gate = new object();
        var queue = new Queue<SysdDialog>();
        var shown = new List<ulong>();
        var answers = new List<(ulong, ushort)>();
        var granted = new List<bool>();
        var managerId = 0;
        await using var sysd = new FakeSysd((id, req) =>
        {
            switch (req.Kind)
            {
                case SysdWire.Kind.WaitDialog:
                    Thread.Sleep(50);
                    lock (gate)
                    {
                        if (queue.TryDequeue(out var d))
                        {
                            // As sysd does with the app's right to the
                            // foreground (server.rs, wait_dialog).
                            granted.Add(Native.AllowSetForegroundWindow(Volatile.Read(ref managerId)));
                        }

                        return TestWire.Encode(new SysdResponse.Dialogs(new DialogBatch([], d)), id);
                    }

                case SysdWire.Kind.DialogShown:
                    lock (gate)
                    {
                        shown.Add(req.DialogId);
                    }

                    return TestWire.Encode(new SysdResponse.DialogShownNoted(), id);
                case SysdWire.Kind.FinishDialog:
                    lock (gate)
                    {
                        answers.Add((req.DialogId, req.Choice));
                    }

                    return TestWire.Encode(new SysdResponse.DialogFinished(), id);
                case SysdWire.Kind.WaitEvents:
                    Thread.Sleep(200);
                    return TestWire.Encode(new SysdResponse.Events(new SysdEventBatch(7, 0, false, [])), id);
                default:
                    return FakeSysd.Answer(id, req, []);
            }
        }, SysdEndpoint.PipeNameForCurrentUser(Instance));

        void Queue(ulong id, DialogBody body)
        {
            lock (gate)
            {
                queue.Enqueue(new SysdDialog(id, "com.example.bank", "Bank", string.Empty, body));
            }
        }

        bool Shown(ulong id)
        {
            lock (gate)
            {
                return shown.Contains(id);
            }
        }

        bool Answered(ulong id, ushort choice)
        {
            lock (gate)
            {
                return answers.Contains((id, choice));
            }
        }

        var info = new ProcessStartInfo(Screenshots.ManagerExe(), "--background") { UseShellExecute = false };
        info.Environment["ANDRUNA_MANAGER_INSTANCE"] = Instance;
        info.Environment["ANDRUNA_MANAGER_ROOT"] = work;
        info.Environment["ANDRUNA_MANAGER_SETTINGS"] = settings;
        using var manager = Process.Start(info)!;
        Volatile.Write(ref managerId, manager.Id);
        try
        {
            using var trace = new Trace(manager.Id);
            Queue(1, new DialogBody.SignInOffer(200, 220, 420, 188, false, ["first@example.org", "second", "third"]));
            await Until(() => Shown(1), "the list was not shown");
            await Until(() => Native.ProcessOf(Native.WindowAt(400, 300)) == (uint)manager.Id,
                () => "the list is not in front; " + trace + Native.Windows(manager.Id));
            var list = Native.WindowAt(400, 300);
            await StaysOnTop(list, manager.Id);
            Assert.Equal((200, 220, 420, 188), Native.RectOf(list));
            Assert.NotEqual(0, Native.GetPropW(list, "Andruna.SignInList"));
            Assert.Equal(app.Handle, Native.GetForegroundWindow());
            Native.Type('a');
            Native.Type('b');
            await Until(() => app.Text() == "ab", "the app's field lost the keyboard");

            // The second row: below the heading of 36 and one row of 48 (at 96 dpi).
            var scale = Native.GetDpiForWindow(list) / 96.0;
            Native.Click(400, 220 + (int)((2 + 36 + 48 + 24) * scale));
            await Until(() => Answered(1, 2), "the click did not choose the second user name");
            await Until(() => Native.ProcessOf(Native.WindowAt(400, 300)) != (uint)manager.Id, "the list stayed");

            app.Click(800, 550);
            await Until(() => Native.GetForegroundWindow() == app.Handle, "the app is not in the foreground again");
            Queue(2, new DialogBody.SavePassword("first@example.org", false));
            await Until(() => Shown(2), "the question was not shown");
            await Until(() => Native.ProcessOf(Native.WindowAt(1000 - 16 - 180, 100 + 48 + 60)) == (uint)manager.Id,
                () => $"the question is not in front; the right given: {string.Join(", ", granted)}; " + trace + Native.Windows(manager.Id));
            var question = Native.WindowAt(1000 - 16 - 180, 100 + 48 + 60);
            await StaysOnTop(question, manager.Id);
            Assert.Equal(app.Handle, Native.GetForegroundWindow());
            Native.PostMessageW(question, 0x0010, 0, 0);
            await Until(() => Answered(2, DialogChoice.Dismissed), "closing the question is not \"not now\"");
        }
        finally
        {
            if (!manager.HasExited)
            {
                manager.Kill();
                await manager.WaitForExitAsync();
            }

            Directory.Delete(work, recursive: true);
        }
    }

    // Temporary: which sequence of windows Windows keeps on top.
    [Fact]
    public async Task Probe()
    {
        if (Environment.GetEnvironmentVariable("ANDRUNA_TEST_DESKTOP_INPUT") != "1")
        {
            return;
        }

        var log = new StringBuilder();
        foreach (var steps in new[] { "Q", "QQ", "QcQ", "LL", "LcL", "LQ", "LcQ", "LkcQ", "LkcL", "LkQ", "QL", "cQ" })
        {
            log.Append($"\nprobe {steps}:");
            var work = Path.Combine(Path.GetTempPath(), "andruna-probe-" + Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(work);
            File.WriteAllText(Path.Combine(work, "settings.json"), "{ \"language\": \"english\", \"theme\": \"light\" }");
            using var app = new AppWindow(100, 100, 900, 600);
            app.Click(800, 550);
            var gate = new object();
            var queue = new Queue<SysdDialog>();
            var shown = new List<ulong>();
            var managerId = 0;
            var instance = "probe-" + Guid.NewGuid().ToString("N")[..8];
            await using var sysd = new FakeSysd((id, req) =>
            {
                switch (req.Kind)
                {
                    case SysdWire.Kind.WaitDialog:
                        Thread.Sleep(50);
                        lock (gate)
                        {
                            if (queue.TryDequeue(out var d))
                            {
                                Native.AllowSetForegroundWindow(Volatile.Read(ref managerId));
                            }

                            return TestWire.Encode(new SysdResponse.Dialogs(new DialogBatch([], d)), id);
                        }

                    case SysdWire.Kind.DialogShown:
                        lock (gate)
                        {
                            shown.Add(req.DialogId);
                        }

                        return TestWire.Encode(new SysdResponse.DialogShownNoted(), id);
                    case SysdWire.Kind.FinishDialog:
                        return TestWire.Encode(new SysdResponse.DialogFinished(), id);
                    case SysdWire.Kind.WaitEvents:
                        Thread.Sleep(200);
                        return TestWire.Encode(new SysdResponse.Events(new SysdEventBatch(7, 0, false, [])), id);
                    default:
                        return FakeSysd.Answer(id, req, []);
                }
            }, SysdEndpoint.PipeNameForCurrentUser(instance));
            var info = new ProcessStartInfo(Screenshots.ManagerExe(), "--background") { UseShellExecute = false };
            info.Environment["ANDRUNA_MANAGER_INSTANCE"] = instance;
            info.Environment["ANDRUNA_MANAGER_ROOT"] = work;
            info.Environment["ANDRUNA_MANAGER_SETTINGS"] = Path.Combine(work, "settings.json");
            using var manager = Process.Start(info)!;
            Volatile.Write(ref managerId, manager.Id);
            try
            {
                ulong next = 0;
                for (var i = 0; i < steps.Length; i++)
                {
                    if (steps[i] == 'c')
                    {
                        app.Click(800, 550);
                        continue;
                    }

                    if (steps[i] == 'k')
                    {
                        continue;
                    }

                    var dialog = ++next;
                    DialogBody body = steps[i] == 'L'
                        ? new DialogBody.SignInOffer(200, 220, 420, 188, false, ["first@example.org", "second", "third"])
                        : new DialogBody.SavePassword("first@example.org", false);
                    lock (gate)
                    {
                        queue.Enqueue(new SysdDialog(dialog, "com.example.bank", "Bank", string.Empty, body));
                    }

                    bool IsShown()
                    {
                        lock (gate)
                        {
                            return shown.Contains(dialog);
                        }
                    }

                    await Until(IsShown, "probe: not shown");
                    await Task.Delay(500);
                    var open = Native.FirstOf(manager.Id);
                    var fg = Native.GetForegroundWindow();
                    log.Append($"\n  {steps[i]} top={Native.IsTopmost(open)} app in front={fg == app.Handle} {Native.StatesOf(manager.Id)}");
                    if (!Native.IsTopmost(open))
                    {
                        Native.SetWindowPos(open, 0, 0, 0, 0, 0, 0x13);
                        log.Append($" | HWND_TOP from the app: above={Native.ProcessOf(Native.WindowAt(800, 250)) == (uint)manager.Id}");
                        var ok = Native.SetWindowPos(open, -1, 0, 0, 0, 0, 0x13);
                        log.Append($" | HWND_TOPMOST from the app: {ok} top={Native.IsTopmost(open)}");
                    }

                    if (i + 1 < steps.Length && steps[i + 1] == 'k')
                    {
                        Native.Click(400, 220 + 110);
                    }
                    else
                    {
                        Native.PostMessageW(open, 0x0010, 0, 0);
                    }

                    await Until(() => !Native.IsWindow(open), "probe: not closed");
                    await Task.Delay(300);
                }
            }
            catch (Exception e)
            {
                log.Append($"\n  {e.Message}");
            }
            finally
            {
                manager.Kill();
                await manager.WaitForExitAsync();
            }
        }

        Assert.Fail(log.ToString());
    }

    /// <summary>Above the others by its own style (WS_EX_TOPMOST), not by chance, and still after a second.</summary>
    private static async Task StaysOnTop(nint window, int manager)
    {
        await Task.Delay(1000);
        Assert.True(Native.IsTopmost(window), "not kept on top; " + Native.Windows(manager));
    }

    private static Task Until(Func<bool> condition, string what) => Until(condition, () => what);

    private static async Task Until(Func<bool> condition, Func<string> what)
    {
        var start = DateTime.UtcNow;
        while (!condition())
        {
            if (DateTime.UtcNow - start > TimeSpan.FromSeconds(15))
            {
                Assert.Fail($"{what()}; in the foreground: {Native.Describe(Native.GetForegroundWindow())}; this process: {Environment.ProcessId}");
            }

            await Task.Delay(50);
        }
    }

    /// <summary>What the manager's windows were, whenever it changed: said when the test fails.</summary>
    private sealed class Trace : IDisposable
    {
        private readonly CancellationTokenSource _stop = new();
        private readonly StringBuilder _said = new();
        private readonly Thread _thread;

        public Trace(int manager)
        {
            _thread = new Thread(() =>
            {
                var clock = Stopwatch.StartNew();
                var last = string.Empty;
                while (!_stop.IsCancellationRequested)
                {
                    var now = Native.StatesOf(manager);
                    if (now != last)
                    {
                        last = now;
                        lock (_said)
                        {
                            _said.Append($"\n  {clock.ElapsedMilliseconds} ms: {now}");
                        }
                    }

                    Thread.Sleep(5);
                }
            })
            { IsBackground = true };
            _thread.Start();
        }

        public override string ToString()
        {
            lock (_said)
            {
                return $"history:{_said}\nwindows:";
            }
        }

        public void Dispose()
        {
            _stop.Cancel();
            _thread.Join();
            _stop.Dispose();
        }
    }

    /// <summary>A top-level edit control with a thread of its own.</summary>
    private sealed class AppWindow : IDisposable
    {
        private readonly Thread _thread;
        private readonly int _x;
        private readonly int _y;

        public AppWindow(int x, int y, int width, int height)
        {
            (_x, _y) = (x, y);
            var made = new ManualResetEventSlim();
            _thread = new Thread(() =>
            {
                Native.SetThreadDpiAwarenessContext(-4);

                // WS_OVERLAPPEDWINDOW | WS_VISIBLE; topmost until clicked, to be under the mouse.
                Handle = Native.CreateWindowExW(8, "EDIT", string.Empty, 0x10CF0000, x, y, width, height, 0, 0, 0, 0);
                made.Set();
                while (Native.GetMessageW(out var m, 0, 0, 0) > 0)
                {
                    Native.TranslateMessage(ref m);
                    Native.DispatchMessageW(ref m);
                    if (!Native.IsWindow(Handle))
                    {
                        return;
                    }
                }
            })
            { IsBackground = true };
            _thread.Start();
            made.Wait();
            Assert.NotEqual(0, Handle);
        }

        public nint Handle { get; private set; }

        /// <summary>Clicks in the window, which then is an ordinary one again.</summary>
        public void Click(int x, int y)
        {
            Native.SetWindowPos(Handle, -1, 0, 0, 0, 0, 0x13);
            Native.Click(_x + x, _y + y);
            Thread.Sleep(300);
            Native.SetWindowPos(Handle, -2, 0, 0, 0, 0, 0x13);
        }

        public string Text() => Win.Text(Handle);

        public void Dispose()
        {
            Native.PostMessageW(Handle, 0x0010, 0, 0);
            _thread.Join(TimeSpan.FromSeconds(5));
        }
    }

    private static class Native
    {
        [StructLayout(LayoutKind.Sequential)]
        public struct Msg
        {
            public nint Hwnd;
            public uint Message;
            public nint WParam;
            public nint LParam;
            public uint Time;
            public int X;
            public int Y;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct Input
        {
            public uint Type;
            public uint Pad;

            // MOUSEINPUT, the largest member; a key is in its first fields.
            public int Dx;
            public int Dy;
            public uint Data;
            public uint Flags;
            public uint Time;
            public uint Pad2;
            public nint Extra;
        }

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern nint CreateWindowExW(uint ex, string cls, string title, uint style, int x, int y, int w, int h, nint parent, nint menu, nint instance, nint param);

        [DllImport("user32.dll")]
        public static extern int GetMessageW(out Msg m, nint hwnd, uint min, uint max);

        [DllImport("user32.dll")]
        public static extern bool TranslateMessage(ref Msg m);

        [DllImport("user32.dll")]
        public static extern nint DispatchMessageW(ref Msg m);

        [DllImport("user32.dll")]
        public static extern bool IsWindow(nint hwnd);

        [DllImport("user32.dll")]
        public static extern bool PostMessageW(nint hwnd, uint msg, nint w, nint l);

        [DllImport("user32.dll")]
        public static extern bool SetWindowPos(nint hwnd, nint after, int x, int y, int w, int h, uint flags);

        [DllImport("user32.dll")]
        public static extern nint SetThreadDpiAwarenessContext(nint context);

        [DllImport("user32.dll")]
        public static extern nint GetForegroundWindow();

        [DllImport("user32.dll")]
        public static extern bool AllowSetForegroundWindow(int pid);

        [DllImport("user32.dll")]
        public static extern uint GetDpiForWindow(nint hwnd);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern nint GetPropW(nint hwnd, string name);

        [DllImport("user32.dll")]
        private static extern nint WindowFromPoint(long point);

        [DllImport("user32.dll")]
        private static extern nint GetAncestor(nint hwnd, uint flags);

        [DllImport("user32.dll")]
        private static extern uint GetWindowThreadProcessId(nint hwnd, out uint pid);

        [DllImport("user32.dll")]
        private static extern bool GetWindowRect(nint hwnd, [Out] int[] rect);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        private static extern int GetClassNameW(nint hwnd, StringBuilder name, int max);

        [DllImport("user32.dll")]
        private static extern bool SetCursorPos(int x, int y);

        [DllImport("user32.dll", SetLastError = true)]
        private static extern uint SendInput(uint count, Input[] inputs, int size);

        /// <summary>The top-level window on the screen at a point, in physical pixels.</summary>
        public static nint WindowAt(int x, int y)
        {
            SetThreadDpiAwarenessContext(-4);
            return GetAncestor(WindowFromPoint(((long)y << 32) | (uint)x), 2);
        }

        public static uint ProcessOf(nint hwnd)
        {
            GetWindowThreadProcessId(hwnd, out var pid);
            return pid;
        }

        public static (int X, int Y, int Width, int Height) RectOf(nint hwnd)
        {
            SetThreadDpiAwarenessContext(-4);
            var r = new int[4];
            GetWindowRect(hwnd, r);
            return (r[0], r[1], r[2] - r[0], r[3] - r[1]);
        }

        public static string Describe(nint hwnd)
        {
            var name = new StringBuilder(128);
            GetClassNameW(hwnd, name, 128);
            return $"{hwnd:x} {name} of process {ProcessOf(hwnd)}";
        }

        private delegate bool EnumProc(nint hwnd, nint param);

        [DllImport("user32.dll")]
        private static extern bool EnumWindows(EnumProc proc, nint param);

        [DllImport("user32.dll")]
        private static extern bool IsWindowVisible(nint hwnd);

        [DllImport("user32.dll")]
        private static extern nint GetWindowLongPtrW(nint hwnd, int index);

        [DllImport("dwmapi.dll")]
        private static extern int DwmGetWindowAttribute(nint hwnd, uint attribute, out uint value, uint size);

        /// <summary>The visible windows of a process: handle, extended style, place.</summary>
        public static string StatesOf(int pid)
        {
            var s = new StringBuilder();
            EnumWindows(
                (h, _) =>
                {
                    if (ProcessOf(h) == (uint)pid && IsWindowVisible(h))
                    {
                        s.Append($"{h:x} ex={GetWindowLongPtrW(h, -20):x} {RectOf(h)}; ");
                    }

                    return true;
                },
                0);
            return s.ToString();
        }

        public static nint FirstOf(int pid)
        {
            nint found = 0;
            EnumWindows(
                (h, _) =>
                {
                    if (found == 0 && ProcessOf(h) == (uint)pid && IsWindowVisible(h))
                    {
                        found = h;
                    }

                    return true;
                },
                0);
            return found;
        }

        public static bool IsTopmost(nint hwnd) => (GetWindowLongPtrW(hwnd, -20) & 8) != 0;

        /// <summary>The visible windows from the front to the back, those of <paramref name="pid"/> also when hidden.</summary>
        public static string Windows(int pid)
        {
            var all = new StringBuilder("windows:");
            EnumWindows((h, _) =>
            {
                if (IsWindowVisible(h) || ProcessOf(h) == (uint)pid)
                {
                    DwmGetWindowAttribute(h, 14, out var cloaked, 4);
                    all.Append($"\n  {Describe(h)} at {RectOf(h)} visible={IsWindowVisible(h)} cloaked={cloaked} ex={GetWindowLongPtrW(h, -20):x}");
                }

                return true;
            }, 0);
            return all.ToString();
        }

        public static void Click(int x, int y)
        {
            SetThreadDpiAwarenessContext(-4);
            SetCursorPos(x, y);
            Thread.Sleep(100);
            Send(new Input { Flags = 0x0002 });
            Thread.Sleep(50);
            Send(new Input { Flags = 0x0004 });
        }

        /// <summary>A character as keyboard input (KEYEVENTF_UNICODE).</summary>
        public static void Type(char c)
        {
            // KEYBDINPUT: vk and scan share the first field, the flags are the second.
            Send(new Input { Type = 1, Dx = c << 16, Dy = 4 });
            Send(new Input { Type = 1, Dx = c << 16, Dy = 4 | 2 });
            Thread.Sleep(50);
        }

        private static void Send(Input input)
        {
            Assert.Equal(40, Marshal.SizeOf<Input>());
            Assert.Equal(1u, SendInput(1, [input], 40));
        }
    }
}
