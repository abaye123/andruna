using System.Diagnostics;
using System.Globalization;
using System.IO.Compression;
using System.Runtime.InteropServices;
using Andruna.Manager.Core.Sysd;
using Native = Andruna.Manager.Tests.PasswordWindowTests.Native;

namespace Andruna.Manager.Tests;

/// <summary>
/// The manual location choice as a task window's location indicator opens
/// it (ADR 0145), on a real desktop: sysd starts the manager with
/// <c>--choose-location</c> and passes it the right to the foreground it
/// got with the click. The picker is in front of the app's window, has the
/// foreground and the keyboard, and every part of it is inside the window,
/// in Hebrew and in English, for an app with a long name. Takes the
/// foreground and the mouse, so it runs only with
/// ANDRUNA_TEST_DESKTOP_INPUT=1 (CI), and needs a Debug build of
/// ui/src/Andruna.Manager. With ANDRUNA_SCREENSHOTS set, the window as the
/// screen shows it is saved there.
/// </summary>
public sealed class LocationPickerWindowTests
{
    private const string Instance = "location-picker-window";

    [Theory]
    [InlineData("hebrew", "ניווט ותחבורה ציבורית בזמן אמת לכל הארץ - גרסה מורחבת לנהגים")]
    [InlineData("english", "Real-time Navigation and Public Transport for the Whole Country - Extended Edition")]
    public async Task ThePicker_IsInFrontOfTheApp_Active_AndInsideItsWindow(string language, string label)
    {
        if (Environment.GetEnvironmentVariable("ANDRUNA_TEST_DESKTOP_INPUT") != "1")
        {
            return;
        }

        var work = Path.Combine(Path.GetTempPath(), "andruna-location-picker-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(work);
        var settings = Path.Combine(work, "settings.json");
        File.WriteAllText(settings, $"{{ \"language\": \"{language}\", \"theme\": \"light\" }}");
        var layout = Path.Combine(work, "layout.txt");

        // The app whose indicator was clicked: in the foreground.
        using var app = new PasswordWindowTests.AppWindow(100, 100, 900, 600);
        app.Click(800, 550);
        await PasswordWindowTests.Until(() => Native.GetForegroundWindow() == app.Handle, "the app is not in the foreground");

        // microG serves the app: the reach text is the long one.
        await using var sysd = new FakeSysd((id, req) => req.Kind switch
        {
            SysdWire.Kind.GetLocationSettings => TestWire.Encode(new SysdResponse.Location(
                new LocationSettings(WindowsLocation.Available, false, null, null, LocationUses.Microg)), id),
            SysdWire.Kind.WaitDialog => Delay(() => TestWire.Encode(new SysdResponse.Dialogs(new DialogBatch([], null)), id)),
            SysdWire.Kind.WaitEvents => Delay(() => TestWire.Encode(new SysdResponse.Events(new SysdEventBatch(7, 0, false, [])), id)),
            _ => FakeSysd.Answer(id, req, []),
        }, SysdEndpoint.PipeNameForCurrentUser(Instance));

        var info = new ProcessStartInfo(Screenshots.ManagerExe()) { UseShellExecute = false };
        foreach (var a in new[] { "--choose-location", "com.example.maps", "--label", label })
        {
            info.ArgumentList.Add(a);
        }

        info.Environment["ANDRUNA_MANAGER_INSTANCE"] = Instance;
        info.Environment["ANDRUNA_MANAGER_ROOT"] = work;
        info.Environment["ANDRUNA_MANAGER_SETTINGS"] = settings;
        info.Environment["ANDRUNA_MANAGER_LAYOUT_PICKER"] = layout;
        using var manager = Process.Start(info)!;
        try
        {
            // As sysd does with the click's right to the foreground.
            Assert.True(AllowSetForegroundWindow((uint)manager.Id), "this process could not pass the foreground on");
            using var trace = new PasswordWindowTests.Trace(manager.Id);

            await PasswordWindowTests.Until(() => Native.ProcessOf(Native.WindowAt(550, 400)) == (uint)manager.Id,
                () => "the picker is not in front of the app; " + trace + Native.Windows(manager.Id));
            var picker = Native.WindowAt(550, 400);
            await PasswordWindowTests.Until(() => Native.GetForegroundWindow() == picker,
                () => "the picker is not active; " + trace + Native.Windows(manager.Id));
            await PasswordWindowTests.StaysOnTop(picker, manager.Id);
            Assert.Equal(picker, Native.GetForegroundWindow());

            await PasswordWindowTests.Until(() => File.Exists(layout), "the picker wrote no layout");
            var parts = File.ReadAllLines(layout)
                .Select(l => l.Split(' '))
                .ToDictionary(f => f[0], f => f[1..].Select(v => double.Parse(v, CultureInfo.InvariantCulture)).ToArray());
            var (width, height) = (parts["window"][0], parts["window"][1]);
            var said = string.Join("; ", File.ReadAllLines(layout));
            foreach (var (name, r) in parts.Where(p => p.Key != "window"))
            {
                Assert.True(r[0] >= -0.5 && r[2] <= width + 0.5 && r[2] > r[0], $"{name} is not inside the window's width: {said}");
            }

            foreach (var name in new[] { "use", "cancel" })
            {
                var r = parts[name];
                Assert.True(r[1] >= -0.5 && r[3] <= height + 0.5, $"{name} is not in sight: {said}");
            }

            // The button that uses the place comes first in the reading order.
            var rightToLeft = language == "hebrew";
            Assert.True(rightToLeft ? parts["use"][0] > parts["cancel"][0] : parts["use"][0] < parts["cancel"][0], said);

            if (Environment.GetEnvironmentVariable("ANDRUNA_SCREENSHOTS") is { Length: > 0 } shots)
            {
                Directory.CreateDirectory(shots);
                Capture(Native.RectOf(picker), Path.Combine(shots, $"location-picker-window-{(rightToLeft ? "he" : "en")}.png"));
            }

            Native.PostMessageW(picker, 0x0010, 0, 0);
            // The manager itself stays while it polls sysd for dialogs.
            await PasswordWindowTests.Until(() => !IsWindow(picker), "the picker did not close");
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

    private static byte[] Delay(Func<byte[]> answer)
    {
        Thread.Sleep(200);
        return answer();
    }

    /// <summary>The screen in a rectangle (physical pixels), as a PNG file.</summary>
    private static void Capture((int X, int Y, int Width, int Height) r, string png)
    {
        var screen = GetDC(0);
        var dc = CreateCompatibleDC(screen);
        var bitmap = CreateCompatibleBitmap(screen, r.Width, r.Height);
        var old = SelectObject(dc, bitmap);
        var pixels = new byte[r.Width * r.Height * 4];
        try
        {
            // SRCCOPY | CAPTUREBLT
            Assert.True(BitBlt(dc, 0, 0, r.Width, r.Height, screen, r.X, r.Y, 0x00CC0020 | 0x40000000));
            var header = new int[16];
            header[0] = 40;
            header[1] = r.Width;
            header[2] = -r.Height; // top-down
            header[3] = 1 | (32 << 16); // one plane, 32 bits
            Assert.Equal(r.Height, GetDIBits(dc, bitmap, 0, (uint)r.Height, pixels, header, 0));
        }
        finally
        {
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            ReleaseDC(0, screen);
        }

        WritePng(png, r.Width, r.Height, pixels);
    }

    /// <summary>BGRA rows from the top as an RGB PNG.</summary>
    private static void WritePng(string path, int width, int height, byte[] bgra)
    {
        var raw = new MemoryStream();
        for (var y = 0; y < height; y++)
        {
            raw.WriteByte(0);
            for (var x = 0; x < width; x++)
            {
                var i = ((y * width) + x) * 4;
                raw.WriteByte(bgra[i + 2]);
                raw.WriteByte(bgra[i + 1]);
                raw.WriteByte(bgra[i]);
            }
        }

        var packed = new MemoryStream();
        using (var z = new ZLibStream(packed, CompressionLevel.Optimal, leaveOpen: true))
        {
            raw.Position = 0;
            raw.CopyTo(z);
        }

        using var file = File.Create(path);
        file.Write([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        var ihdr = new byte[13];
        BigEndian(ihdr, 0, (uint)width);
        BigEndian(ihdr, 4, (uint)height);
        ihdr[8] = 8; // bits per channel
        ihdr[9] = 2; // RGB
        Chunk(file, "IHDR", ihdr);
        Chunk(file, "IDAT", packed.ToArray());
        Chunk(file, "IEND", []);
    }

    private static void Chunk(Stream s, string type, byte[] data)
    {
        var head = new byte[8];
        BigEndian(head, 0, (uint)data.Length);
        System.Text.Encoding.ASCII.GetBytes(type, 0, 4, head, 4);
        s.Write(head);
        s.Write(data);
        var crc = Crc32(head.AsSpan(4), 0xFFFFFFFF);
        crc = Crc32(data, crc) ^ 0xFFFFFFFF;
        var tail = new byte[4];
        BigEndian(tail, 0, crc);
        s.Write(tail);
    }

    private static uint Crc32(ReadOnlySpan<byte> data, uint crc)
    {
        foreach (var b in data)
        {
            crc ^= b;
            for (var k = 0; k < 8; k++)
            {
                crc = (crc & 1) != 0 ? 0xEDB88320 ^ (crc >> 1) : crc >> 1;
            }
        }

        return crc;
    }

    private static void BigEndian(byte[] b, int at, uint v)
    {
        b[at] = (byte)(v >> 24);
        b[at + 1] = (byte)(v >> 16);
        b[at + 2] = (byte)(v >> 8);
        b[at + 3] = (byte)v;
    }

    [DllImport("user32.dll")]
    private static extern bool AllowSetForegroundWindow(uint pid);

    [DllImport("user32.dll")]
    private static extern bool IsWindow(nint hwnd);

    [DllImport("user32.dll")]
    private static extern nint GetDC(nint hwnd);

    [DllImport("user32.dll")]
    private static extern int ReleaseDC(nint hwnd, nint dc);

    [DllImport("gdi32.dll")]
    private static extern nint CreateCompatibleDC(nint dc);

    [DllImport("gdi32.dll")]
    private static extern nint CreateCompatibleBitmap(nint dc, int width, int height);

    [DllImport("gdi32.dll")]
    private static extern nint SelectObject(nint dc, nint obj);

    [DllImport("gdi32.dll")]
    private static extern bool DeleteObject(nint obj);

    [DllImport("gdi32.dll")]
    private static extern bool DeleteDC(nint dc);

    [DllImport("gdi32.dll")]
    private static extern bool BitBlt(nint dest, int x, int y, int width, int height, nint source, int sx, int sy, uint rop);

    [DllImport("gdi32.dll")]
    private static extern int GetDIBits(nint dc, nint bitmap, uint start, uint lines, [Out] byte[] bits, int[] info, uint usage);
}
