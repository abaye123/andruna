using System.Runtime.InteropServices;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Windows.Graphics;
using WinRT.Interop;

namespace Andruna.Manager;

/// <summary>The few Win32 calls the window needs that WinUI does not expose.</summary>
internal static class NativeWindow
{
    private const int GwlExStyle = -20;
    private const long WsExLayoutRtl = 0x00400000;
    private const uint AnyProcess = 0xFFFFFFFF;

    public static nint Handle(Window window) => WindowNative.GetWindowHandle(window);

    /// <summary>Scale factor of the monitor the window is on (1.0 at 96 DPI).</summary>
    public static double GetScale(Window window)
    {
        var dpi = GetDpiForWindow(Handle(window));
        return dpi == 0 ? 1.0 : dpi / 96.0;
    }

    /// <summary>
    /// Mirrors the window frame for a right-to-left language, so the caption
    /// buttons are on the left as in Hebrew Windows.
    /// </summary>
    public static void SetRightToLeftLayout(Window window)
    {
        var hwnd = Handle(window);
        var style = GetWindowLongPtrW(hwnd, GwlExStyle);
        SetWindowLongPtrW(hwnd, GwlExStyle, (nint)((long)style | WsExLayoutRtl));
    }

    /// <summary>Brings the window to the foreground (allowed when the activation came from the user).</summary>
    public static void SetForeground(Window window) => SetForegroundWindow(Handle(window));

    /// <summary>
    /// Marks the manager's main window: sysd keeps the windows of apps that
    /// open above it (crates/andruna-sysd/src/wm/above_manager.rs).
    /// </summary>
    public static void MarkMainWindow(Window window) => SetPropW(Handle(window), "Andruna.MainWindow", 1);

    /// <summary>
    /// Keeps a question an app waits for above every window, also when
    /// Windows refuses it the foreground: behind the app nobody sees it.
    /// </summary>
    public static void KeepOnTop(Window window)
    {
        if (window.AppWindow.Presenter is OverlappedPresenter p)
        {
            p.IsAlwaysOnTop = true;
        }
    }

    /// <summary>
    /// Lets the window that opens next come to the front: this process has
    /// the user's last click, and what it answered opens another app.
    /// </summary>
    public static void PassForeground() => AllowSetForegroundWindow(AnyProcess);

    /// <summary>
    /// Sizes the window (physical pixels) and centers it over the window in
    /// the foreground (the app that asked), or on the primary display's work
    /// area when there is none.
    /// </summary>
    public static void CenterOverForeground(Window window, int width, int height)
    {
        var area = DisplayArea.Primary.WorkArea;
        var fg = GetForegroundWindow();
        var x = area.X + ((area.Width - width) / 2);
        var y = area.Y + ((area.Height - height) / 2);
        if (fg != 0 && fg != GetShellWindow() && GetWindowRect(fg, out var r) && r.Right - r.Left > 0)
        {
            var display = DisplayArea.GetFromRect(new RectInt32(r.Left, r.Top, r.Right - r.Left, r.Bottom - r.Top), DisplayAreaFallback.Primary).WorkArea;
            x = Math.Clamp(r.Left + ((r.Right - r.Left - width) / 2), display.X, Math.Max(display.X, display.X + display.Width - width));
            y = Math.Clamp(r.Top + ((r.Bottom - r.Top - height) / 2), display.Y, Math.Max(display.Y, display.Y + display.Height - height));
        }

        window.AppWindow.MoveAndResize(new RectInt32(x, y, width, height));
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Rect
    {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern nint GetForegroundWindow();

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern nint GetShellWindow();

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern bool GetWindowRect(nint hwnd, out Rect rect);

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern bool SetForegroundWindow(nint hwnd);

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern bool AllowSetForegroundWindow(uint processId);

    [DllImport("user32.dll", ExactSpelling = true, CharSet = CharSet.Unicode)]
    private static extern bool SetPropW(nint hwnd, string name, nint value);

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern uint GetDpiForWindow(nint hwnd);

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern nint GetWindowLongPtrW(nint hwnd, int index);

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern nint SetWindowLongPtrW(nint hwnd, int index, nint value);
}
