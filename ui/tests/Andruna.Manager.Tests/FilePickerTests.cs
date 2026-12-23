using System.Buffers.Binary;
using System.Diagnostics;
using System.IO.Compression;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Text;
using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Events;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Tests;

public class FilePickerPromptTests
{
    private static readonly KeyStrings Strings = new();

    private static SysdDialog Dialog(DialogBody.FilePicker p, string label = "Notes") => new(4, "com.example.notes", label, string.Empty, p);

    [Theory]
    [InlineData(PickerMode.Open, false, "PickerTitleOpen", "PickerButtonOpen")]
    [InlineData(PickerMode.Open, true, "PickerTitleOpenMany", "PickerButtonOpen")]
    [InlineData(PickerMode.Create, false, "PickerTitleCreate", "PickerButtonSave")]
    [InlineData(PickerMode.OpenTree, false, "PickerTitleTree", "PickerButtonTree")]
    public void TheTitleNamesTheApp_AndTheButtonTheAction(PickerMode mode, bool multiple, string title, string button)
    {
        var p = FilePickerPrompt.For(Dialog(new(mode, [], [], multiple, string.Empty, string.Empty)), Strings);
        Assert.Equal(title + ":\u2068Notes\u2069", p.Title);
        Assert.Equal(button, p.OkLabel);
        Assert.Equal(mode == PickerMode.Open && multiple, p.Multiple);
    }

    [Theory]
    [InlineData(new[] { "image/*" }, new[] { "*.png" }, "PickerTypeImages")]
    [InlineData(new[] { "video/mp4" }, new[] { "*.mp4" }, "PickerTypeVideos")]
    [InlineData(new[] { "audio/*" }, new[] { "*.mp3" }, "PickerTypeAudio")]
    [InlineData(new[] { "text/plain", "text/csv" }, new[] { "*.txt", "*.csv" }, "PickerTypeText")]
    [InlineData(new[] { "image/*", "application/pdf" }, new[] { "*.png", "*.pdf" }, "PickerTypeSupported")]
    [InlineData(new[] { "*/*" }, new string[0], "PickerTypeAll")]
    public void TheFilterIsNamedByTheKindOfFile(string[] mimes, string[] patterns, string key)
    {
        var p = FilePickerPrompt.For(Dialog(new(PickerMode.Open, mimes, patterns, false, string.Empty, string.Empty)), Strings);
        Assert.Equal(key, p.FilterName);
        Assert.Equal(patterns.Length == 0 ? "*.*" : string.Join(';', patterns), p.FilterSpec);
    }

    [Fact]
    public void ALabelessApp_IsNamedByItsPackage_AndCreateHasADefaultExtension()
    {
        var p = FilePickerPrompt.For(Dialog(new(PickerMode.Create, ["application/pdf"], ["*.pdf"], true, "a.pdf", @"C:\x"), " "), Strings);
        Assert.Equal("PickerTitleCreate:\u2068com.example.notes\u2069", p.Title);
        Assert.Equal("pdf", p.DefaultExtension);
        Assert.False(p.Multiple);
        Assert.Equal((@"C:\x", "a.pdf"), (p.InitialDir, p.SuggestedName));
    }
}

/// <summary>
/// The real Windows file dialog, driven as a user would (the file name box
/// and the default button), and, with ANDRUNA_SCREENSHOTS set to a folder,
/// captured in Hebrew and English. Needs an unlocked desktop: when Windows
/// shows the lock screen the tests do nothing (ANDRUNA_REQUIRE_UI=1 makes
/// that a failure).
/// </summary>
public sealed class WindowsFileDialogTests : IDisposable
{
    private readonly string _dir = Path.Combine(Path.GetTempPath(), "andruna-picker-" + Guid.NewGuid().ToString("N"));

    public WindowsFileDialogTests()
    {
        Directory.CreateDirectory(_dir);
    }

    public void Dispose()
    {
        try
        {
            Directory.Delete(_dir, recursive: true);
        }
        catch (IOException)
        {
        }
    }

    internal static bool DesktopAvailable()
    {
        var d = Win.OpenInputDesktop(0, false, 0x0001);
        if (d == IntPtr.Zero)
        {
            Assert.True(Environment.GetEnvironmentVariable("ANDRUNA_REQUIRE_UI") is null, "the desktop is locked");
            return false;
        }

        Win.CloseDesktop(d);
        return true;
    }

    private static FilePickerPrompt Prompt(PickerMode mode, bool hebrew, string dir, bool multiple = false) => new(
        mode,
        hebrew ? mode switch
        {
            PickerMode.Create => "האפליקציה \u2068פתקים\u2069 מבקשת לשמור קובץ",
            PickerMode.OpenTree => "האפליקציה \u2068פתקים\u2069 מבקשת גישה לתיקייה",
            _ => "האפליקציה \u2068פתקים\u2069 מבקשת לפתוח קובץ",
        }
        : mode switch
        {
            PickerMode.Create => "\u2068Notes\u2069 wants to save a file",
            PickerMode.OpenTree => "\u2068Notes\u2069 wants access to a folder",
            _ => "\u2068Notes\u2069 wants to open a file",
        },
        hebrew ? mode switch { PickerMode.Create => "שמירה", PickerMode.OpenTree => "שימוש בתיקייה הזו", _ => "פתיחה" }
            : mode switch { PickerMode.Create => "Save", PickerMode.OpenTree => "Use this folder", _ => "Open" },
        hebrew ? "שם הקובץ:" : "File name:",
        hebrew ? "מסמכי טקסט" : "Text documents",
        mode == PickerMode.OpenTree ? [] : ["*.txt"],
        multiple,
        mode == PickerMode.Create ? (hebrew ? "רשימה.txt" : "list.txt") : string.Empty,
        dir);

    [Fact]
    public async Task OpenDialog_ReturnsTheTypedFile_WithTheTitleAndButtonOfThePrompt()
    {
        if (!DesktopAvailable())
        {
            return;
        }

        var file = Path.Combine(_dir, "מסמך.txt");
        File.WriteAllText(file, "x");
        var prompt = Prompt(PickerMode.Open, hebrew: true, _dir);
        var dialog = new WindowsFileDialog(prompt);
        dialog.Start();
        var hwnd = await dialog.Shown.WaitAsync(TimeSpan.FromSeconds(20));
        Assert.NotEqual(IntPtr.Zero, hwnd);
        // The window is there before Windows has given it its texts.
        for (var i = 0; i < 100 && Win.Text(hwnd) != prompt.Title; i++)
        {
            await Task.Delay(50);
        }

        Assert.Equal(prompt.Title, Win.Text(hwnd));
        Assert.Equal("פתיחה", Win.Text(Win.Child(hwnd, 1, "Button")));
        Win.Choose(hwnd, file);
        var result = await dialog.Result.WaitAsync(TimeSpan.FromSeconds(20));
        Assert.Equal([file], result!);
    }

    [Fact]
    public async Task SaveDialog_ReturnsTheNewPath_AndClose_DismissesAPicker()
    {
        if (!DesktopAvailable())
        {
            return;
        }

        var save = new WindowsFileDialog(Prompt(PickerMode.Create, hebrew: false, _dir));
        save.Start();
        var hwnd = await save.Shown.WaitAsync(TimeSpan.FromSeconds(20));
        // "list", or "list.txt" when Explorer shows known extensions.
        Assert.StartsWith("list", Win.Text(Win.FileNameBox(hwnd)), StringComparison.Ordinal);
        // Accept the suggested name (typing into the box is checked with the
        // open dialog; the save dialog's box differs between Windows editions).
        Win.Press(hwnd, 1);
        // The folder may come back in another spelling (a short 8.3 name of
        // the temp folder).
        var saved = Assert.Single((await save.Result.WaitAsync(TimeSpan.FromSeconds(20)))!);
        Assert.Equal("list.txt", Path.GetFileName(saved));
        var marker = "marker-" + Guid.NewGuid().ToString("N");
        File.WriteAllText(Path.Combine(_dir, marker), "x");
        Assert.True(File.Exists(Path.Combine(Path.GetDirectoryName(saved)!, marker)), saved);

        var tree = new WindowsFileDialog(Prompt(PickerMode.OpenTree, hebrew: false, _dir));
        tree.Start();
        await tree.Shown.WaitAsync(TimeSpan.FromSeconds(20));
        tree.Close();
        Assert.Null(await tree.Result.WaitAsync(TimeSpan.FromSeconds(20)));
    }

    /// <summary>Not a test of behavior: the three pickers in Hebrew and English, into ANDRUNA_SCREENSHOTS.</summary>
    [Fact]
    public async Task Screenshots()
    {
        var output = Environment.GetEnvironmentVariable("ANDRUNA_SCREENSHOTS");
        if (string.IsNullOrEmpty(output) || !DesktopAvailable())
        {
            return;
        }

        Directory.CreateDirectory(output);
        File.WriteAllText(Path.Combine(_dir, "רשימת קניות.txt"), "x");
        File.WriteAllText(Path.Combine(_dir, "notes.txt"), "x");
        Directory.CreateDirectory(Path.Combine(_dir, "תמונות"));
        foreach (var hebrew in new[] { true, false })
        {
            foreach (var mode in new[] { PickerMode.Open, PickerMode.Create, PickerMode.OpenTree })
            {
                var d = new WindowsFileDialog(Prompt(mode, hebrew, _dir, multiple: false));
                d.Start();
                var hwnd = await d.Shown.WaitAsync(TimeSpan.FromSeconds(20));
                await Task.Delay(1500);
                var name = $"picker-{mode.ToString().ToLowerInvariant()}-{(hebrew ? "he" : "en")}.png";
                Win.Capture(hwnd, Path.Combine(output, name));
                d.Close();
                await d.Result.WaitAsync(TimeSpan.FromSeconds(20));
            }
        }
    }
}

/// <summary>
/// The whole picker path with the real andruna-sysd.exe (<c>--test-dialogs</c>):
/// a file picker requested from sysd reaches this manager's dialog pump,
/// shows the real Windows file dialog, the chosen file goes back with
/// FinishPicker, and sysd answers the requester with a content URI it
/// granted. Skipped without a Rust build or an unlocked desktop.
/// </summary>
public sealed class RealSysdPickerTests : IDisposable
{
    private readonly string _root = Path.Combine(Path.GetTempPath(), "andruna-ui-picker-" + Guid.NewGuid().ToString("N"));
    private Process? _sysd;

    public void Dispose()
    {
        if (_sysd is { HasExited: false })
        {
            _sysd.Kill();
            _sysd.WaitForExit(5000);
        }

        _sysd?.Dispose();
        try
        {
            Directory.Delete(_root, recursive: true);
        }
        catch (IOException)
        {
        }
        catch (UnauthorizedAccessException)
        {
        }
    }

    private sealed class DrivingPresenter(string choose) : IDialogPresenter
    {
        public void ShowSignInOffer(DialogSession session, DialogBody.SignInOffer offer) => throw new InvalidOperationException();

        public void ShowSavePassword(DialogSession session, SavePasswordPrompt prompt) => throw new InvalidOperationException();

        public void ShowInstallRequest(DialogSession session, InstallRequestPrompt prompt) => throw new InvalidOperationException();

        public void ShowTakePicture(DialogSession session, TakePicturePrompt prompt) => throw new InvalidOperationException();

        public void ShowFrameImage(DialogSession session, FrameImagePrompt prompt) => throw new InvalidOperationException();

        public FilePickerPrompt? Prompt { get; private set; }

        public void ShowPermission(DialogSession session, PermissionPrompt prompt) => session.Finish(DialogChoice.Dismissed);

        public void ShowCrash(DialogSession session, CrashReport report) => session.Finish(DialogChoice.Dismissed);

        public void ShowChooser(DialogSession session, ChooserPrompt prompt) => session.Finish(DialogChoice.Dismissed);

        public void ShowFilePicker(DialogSession session, FilePickerPrompt prompt)
        {
            Prompt = prompt;
            var d = new WindowsFileDialog(prompt);
            d.Start();
            _ = Task.Run(async () =>
            {
                var hwnd = await d.Shown;
                session.ReportShown();
                Win.Choose(hwnd, choose);
                session.FinishPicked(await d.Result);
            });
        }

        public void Close(ulong id)
        {
        }
    }

    [Fact]
    public async Task APickerRequestedFromSysd_IsShown_AndTheChosenFileIsGranted()
    {
        var exe = RealSysdTests.FindSysd();
        if (exe is null || !WindowsFileDialogTests.DesktopAvailable())
        {
            return;
        }

        Directory.CreateDirectory(_root);
        var docs = Path.Combine(_root, "docs");
        Directory.CreateDirectory(docs);
        var file = Path.Combine(docs, "קבלה.txt");
        File.WriteAllText(file, "שלום");
        var instance = $"ui-picker-{Environment.ProcessId}";
        _sysd = Process.Start(new ProcessStartInfo(exe)
        {
            ArgumentList = { "--instance", instance, "--root", _root, "--idle-timeout-ms", "60000", "--test-dialogs" },
            UseShellExecute = false,
        })!;
        var pipe = SysdEndpoint.PipeNameForCurrentUser(instance);
        using var requester = new SysdClient(pipe, TimeSpan.FromSeconds(2));
        for (var i = 0; i < 50 && (await requester.PingAsync()).Value == 0; i++)
        {
            await Task.Delay(100);
        }

        using var waiter = new SysdClient(pipe, TimeSpan.FromSeconds(2));
        using var reporter = new SysdClient(pipe, TimeSpan.FromSeconds(2));
        var presenter = new DrivingPresenter(file);
        var pump = new DialogPump(waiter, reporter, presenter, new KeyStrings(), "he-IL", TimeSpan.FromMilliseconds(50), waitMs: 1000);
        using var cts = new CancellationTokenSource();
        var run = pump.RunAsync(() => true, cts.Token);

        var picker = new DialogBody.FilePicker(PickerMode.Open, ["text/plain"], ["*.txt"], false, string.Empty, docs);
        var r = await requester.RequestPickerAsync("com.example.notes", picker, 60_000);
        cts.Cancel();
        await run;

        Assert.True(r.IsOk, $"{r.Outcome} {r.ErrorCode} {r.Detail}");
        var doc = Assert.Single(r.Value!.Documents);
        Assert.StartsWith("content://org.andruna.documents/document/", doc.Uri, StringComparison.Ordinal);
        Assert.Equal(("קבלה.txt", "text/plain", 8ul), (doc.DisplayName, doc.MimeType, doc.Size));
        Assert.True(r.Value.ShownUs > 0);
        Assert.Equal("PickerTitleOpen:\u2068com.example.notes\u2069", presenter.Prompt!.Title);
        // The grant is sysd's: nothing of the Windows path is in the URI.
        Assert.DoesNotContain("docs", doc.Uri, StringComparison.Ordinal);
    }
}

/// <summary>Win32 calls the picker tests drive the dialog with.</summary>
internal static class Win
{
    private const uint WM_SETTEXT = 0x000C;
    private const uint WM_GETTEXT = 0x000D;
    private const uint BM_CLICK = 0x00F5;

    public delegate bool EnumProc(IntPtr hwnd, IntPtr lParam);

    [DllImport("user32.dll")]
    public static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);

    [DllImport("user32.dll")]
    public static extern bool CloseDesktop(IntPtr desktop);

    [DllImport("user32.dll")]
    private static extern bool EnumChildWindows(IntPtr parent, EnumProc proc, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern int GetDlgCtrlID(IntPtr hwnd);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetClassNameW(IntPtr hwnd, StringBuilder name, int max);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")]
    private static extern IntPtr SendText(IntPtr hwnd, uint msg, IntPtr wParam, string text);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")]
    private static extern IntPtr SendGet(IntPtr hwnd, uint msg, IntPtr wParam, StringBuilder text);

    [DllImport("user32.dll", EntryPoint = "SendMessageW")]
    private static extern IntPtr Send(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);

    [DllImport("user32.dll")]
    private static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);

    [DllImport("user32.dll")]
    private static extern int GetWindowLongW(IntPtr hwnd, int index);



    [DllImport("user32.dll")]
    private static extern IntPtr GetDC(IntPtr hwnd);

    [DllImport("user32.dll")]
    private static extern int ReleaseDC(IntPtr hwnd, IntPtr hdc);

    [DllImport("gdi32.dll")]
    private static extern IntPtr CreateCompatibleDC(IntPtr hdc);

    [DllImport("gdi32.dll")]
    private static extern IntPtr CreateDIBSection(IntPtr hdc, ref BitmapInfo bmi, uint usage, out IntPtr bits, IntPtr section, uint offset);

    [DllImport("gdi32.dll")]
    private static extern IntPtr SelectObject(IntPtr hdc, IntPtr obj);

    [DllImport("gdi32.dll")]
    private static extern bool DeleteObject(IntPtr obj);

    [DllImport("gdi32.dll")]
    private static extern bool DeleteDC(IntPtr hdc);

    [StructLayout(LayoutKind.Sequential)]
    private struct Rect
    {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct BitmapInfo
    {
        public uint Size;
        public int Width;
        public int Height;
        public ushort Planes;
        public ushort BitCount;
        public uint Compression;
        public uint SizeImage;
        public int XPelsPerMeter;
        public int YPelsPerMeter;
        public uint ClrUsed;
        public uint ClrImportant;
    }

    public static string Text(IntPtr hwnd)
    {
        var b = new StringBuilder(1024);
        SendGet(hwnd, WM_GETTEXT, 1024, b);
        return b.ToString();
    }

    /// <summary>The first descendant with this control id and window class.</summary>
    public static IntPtr Child(IntPtr dialog, int id, string cls)
    {
        var found = IntPtr.Zero;
        EnumChildWindows(dialog, (h, _) =>
        {
            var n = new StringBuilder(64);
            GetClassNameW(h, n, 64);
            if (GetDlgCtrlID(h) == id && n.ToString() == cls)
            {
                found = h;
                return false;
            }

            return true;
        }, IntPtr.Zero);
        Assert.NotEqual(IntPtr.Zero, found);
        return found;
    }

    /// <summary>
    /// The file name box of the dialog: the first Edit whose parent is the
    /// file name combo box (1148, open) or which is itself 1148, 1152 or
    /// 1001 (save).
    /// The dialog builds it a moment after its window appears.
    /// </summary>
    public static IntPtr FileNameBox(IntPtr dialog)
    {
        var found = IntPtr.Zero;
        var seen = new StringBuilder();
        for (var attempt = 0; attempt < 100 && found == IntPtr.Zero; attempt++)
        {
            seen.Clear();
            EnumChildWindows(dialog, (h, _) =>
            {
                var n = new StringBuilder(64);
                GetClassNameW(h, n, 64);
                var id = GetDlgCtrlID(h);
                var parent = GetDlgCtrlID(GetParent(h));
                seen.Append($"{n}:{id}<{parent} ");
                if (n.ToString() == "Edit" && (id is 1148 or 1152 or 1001 || parent is 1148 or 1152))
                {
                    found = h;
                    return false;
                }

                return true;
            }, IntPtr.Zero);
            if (found == IntPtr.Zero)
            {
                Thread.Sleep(30);
            }
        }

        Assert.True(found != IntPtr.Zero, seen.ToString());
        return found;
    }

    [DllImport("user32.dll")]
    private static extern IntPtr GetParent(IntPtr hwnd);


    /// <summary>Types a path into the file name box and presses the dialog's default button.</summary>
    /// <summary>Presses a button of the dialog by its control id.</summary>
    public static void Press(IntPtr dialog, int id) => Send(Child(dialog, id, "Button"), BM_CLICK, IntPtr.Zero, IntPtr.Zero);

    public static void Choose(IntPtr dialog, string path)
    {
        // The dialog may still fill in its suggested name after its window
        // appears: set the text until it stays.
        var box = FileNameBox(dialog);
        for (var i = 0; i < 20; i++)
        {
            SendText(box, WM_SETTEXT, IntPtr.Zero, path);
            Thread.Sleep(100);
            if (Text(box) == path)
            {
                Thread.Sleep(200);
                if (Text(box) == path)
                {
                    break;
                }
            }
        }

        Send(Child(dialog, 1, "Button"), BM_CLICK, IntPtr.Zero, IntPtr.Zero);
    }

    /// <summary>Writes the window as drawn to a PNG file.</summary>


    public static void Capture(IntPtr hwnd, string path)
    {
        GetWindowRect(hwnd, out var r);
        int w = r.Right - r.Left, h = r.Bottom - r.Top;
        var screen = GetDC(IntPtr.Zero);
        var dc = CreateCompatibleDC(screen);
        var bmi = new BitmapInfo { Size = 40, Width = w, Height = -h, Planes = 1, BitCount = 32 };
        var bmp = CreateDIBSection(dc, ref bmi, 0, out var bits, IntPtr.Zero, 0);
        var old = SelectObject(dc, bmp);
        PrintWindow(hwnd, dc, 2);
        var px = new byte[w * h * 4];
        Marshal.Copy(bits, px, 0, px.Length);
        // A right-to-left window (Windows in Hebrew) is drawn mirrored into
        // the left-to-right bitmap: flip it back.
        if ((GetWindowLongW(hwnd, -20) & 0x00400000) != 0)
        {
            for (var y = 0; y < h; y++)
            {
                for (int a = y * w, b = a + w - 1; a < b; a++, b--)
                {
                    for (var k = 0; k < 4; k++)
                    {
                        (px[(a * 4) + k], px[(b * 4) + k]) = (px[(b * 4) + k], px[(a * 4) + k]);
                    }
                }
            }
        }
        SelectObject(dc, old);
        DeleteObject(bmp);
        DeleteDC(dc);
        ReleaseDC(IntPtr.Zero, screen);
        File.WriteAllBytes(path, Png(w, h, px));
    }

    private static byte[] Png(int w, int h, byte[] bgra)
    {
        var raw = new MemoryStream();
        for (var y = 0; y < h; y++)
        {
            raw.WriteByte(0);
            for (var x = 0; x < w; x++)
            {
                var i = ((y * w) + x) * 4;
                raw.WriteByte(bgra[i + 2]);
                raw.WriteByte(bgra[i + 1]);
                raw.WriteByte(bgra[i]);
            }
        }

        var z = new MemoryStream();
        using (var zs = new ZLibStream(z, CompressionLevel.Optimal, leaveOpen: true))
        {
            raw.Position = 0;
            raw.CopyTo(zs);
        }

        var png = new MemoryStream();
        png.Write([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        var ihdr = new byte[13];
        BinaryPrimitives.WriteInt32BigEndian(ihdr, w);
        BinaryPrimitives.WriteInt32BigEndian(ihdr.AsSpan(4), h);
        ihdr[8] = 8;
        ihdr[9] = 2;
        Chunk(png, "IHDR", ihdr);
        Chunk(png, "IDAT", z.ToArray());
        Chunk(png, "IEND", []);
        return png.ToArray();
    }

    private static void Chunk(Stream s, string type, byte[] data)
    {
        var len = new byte[4];
        BinaryPrimitives.WriteInt32BigEndian(len, data.Length);
        s.Write(len);
        var td = Encoding.ASCII.GetBytes(type).Concat(data).ToArray();
        s.Write(td);
        var crc = new byte[4];
        BinaryPrimitives.WriteUInt32BigEndian(crc, Crc32(td));
        s.Write(crc);
    }

    private static uint Crc32(byte[] data)
    {
        var c = 0xFFFFFFFFu;
        foreach (var b in data)
        {
            c ^= b;
            for (var k = 0; k < 8; k++)
            {
                c = (c & 1) != 0 ? 0xEDB88320u ^ (c >> 1) : c >> 1;
            }
        }

        return ~c;
    }
}
