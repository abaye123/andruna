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
    private const long WsExTopmost = 0x00000008;
    private const long WsExToolWindow = 0x00000080;
    private const long WsExNoActivate = 0x08000000;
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

    /// <summary>Shows a window on top of the others without activating it.</summary>
    public static void ShowInactive(Window window)
    {
        KeepOnTop(window);
        window.AppWindow.IsShownInSwitchers = false;
        MakeToolWindow(Handle(window));
        window.AppWindow.Show(activateWindow: false);
        RaiseInactive(window);

        // Something in the first moments of a window may take it off the
        // top again; behind the app nobody sees it. Not for ever.
        var hwnd = Handle(window);
        var left = 20;
        window.AppWindow.Changed += (_, e) =>
        {
            if (e.DidZOrderChange && !IsTopmost(hwnd) && left-- > 0)
            {
                window.DispatcherQueue.TryEnqueue(() => SetTopmost(hwnd));
            }
        };
    }

    private static bool IsTopmost(nint hwnd) => ((long)GetWindowLongPtrW(hwnd, GwlExStyle) & WsExTopmost) != 0;

    // HWND_TOPMOST; SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE.
    private static void SetTopmost(nint hwnd)
    {
        var before = (long)GetWindowLongPtrW(hwnd, GwlExStyle);
        var ok = SetWindowPos(hwnd, -1, 0, 0, 0, 0, 0x0013);
        var plain = (long)GetWindowLongPtrW(hwnd, GwlExStyle);
        Diagnose($"{hwnd:x} before={before:x} set={ok} after={plain:x}");
        if ((plain & WsExTopmost) != 0)
        {
            return;
        }

        // As the list has it, only while it is raised.
        SetWindowLongPtrW(hwnd, GwlExStyle, (nint)(plain | WsExNoActivate));
        ok = SetWindowPos(hwnd, -1, 0, 0, 0, 0, 0x0013);
        var raised = (long)GetWindowLongPtrW(hwnd, GwlExStyle);
        SetWindowLongPtrW(hwnd, GwlExStyle, (nint)(raised & ~WsExNoActivate));
        Diagnose($"{hwnd:x} not activated: set={ok} after={raised:x} restored={GetWindowLongPtrW(hwnd, GwlExStyle):x}");
    }

    // Temporary: what Windows answers on the CI desktop.
    private static void Diagnose(string line)
    {
        if (System.Environment.GetEnvironmentVariable("ANDRUNA_RAISE_LOG") is { Length: > 0 } path)
        {
            System.IO.File.AppendAllText(path, $"{System.Environment.TickCount64} {line}\n");
        }
    }

    private static void MakeToolWindow(nint hwnd)
    {
        var style = (long)GetWindowLongPtrW(hwnd, GwlExStyle);
        if ((style & WsExToolWindow) == 0)
        {
            SetWindowLongPtrW(hwnd, GwlExStyle, (nint)(style | WsExToolWindow));
        }
    }

    /// <summary>
    /// Puts a window that is shown above all others, without activating it.
    /// What the presenter was told before the first show does not reach the
    /// window reliably, so it is set on the window itself, after the show
    /// and again with the first frame.
    /// </summary>
    public static void RaiseInactive(Window window)
    {
        var hwnd = Handle(window);
        MakeToolWindow(hwnd);
        SetTopmost(hwnd);
    }

    /// <summary>
    /// Marks the list under an app's sign-in field (ADR 0208): a click in it
    /// does not activate it, and while it is in the foreground all the same
    /// sysd counts the app behind it as in front
    /// (crates/andruna-sysd/src/sys.rs, sign_in_list_in_front).
    /// </summary>
    public static void MarkSignInList(Window window)
    {
        var hwnd = Handle(window);
        var style = GetWindowLongPtrW(hwnd, GwlExStyle);
        SetWindowLongPtrW(hwnd, GwlExStyle, (nint)((long)style | WsExToolWindow | WsExNoActivate));
        SetPropW(hwnd, "Andruna.SignInList", 1);
    }

    /// <summary>
    /// Sizes the window and puts it in the upper corner of the window in the
    /// foreground, at the end of its lines, as a browser's question.
    /// </summary>
    public static void PlaceInCorner(Window window, int width, int height, int margin, bool rightToLeft)
    {
        var area = DisplayArea.Primary.WorkArea;
        var box = area;
        var fg = GetForegroundWindow();
        if (fg != 0 && fg != GetShellWindow() && GetWindowRect(fg, out var r) && r.Right - r.Left > 0)
        {
            box = new RectInt32(r.Left, r.Top, r.Right - r.Left, r.Bottom - r.Top);
            area = DisplayArea.GetFromRect(box, DisplayAreaFallback.Primary).WorkArea;
        }

        var x = rightToLeft ? box.X + margin : box.X + box.Width - width - margin;

        // Below the app's caption.
        var y = box.Y + (3 * margin);
        window.AppWindow.MoveAndResize(new RectInt32(
            Math.Clamp(x, area.X, Math.Max(area.X, area.X + area.Width - width)),
            Math.Clamp(y, area.Y, Math.Max(area.Y, area.Y + area.Height - height)),
            width,
            height));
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
    private static extern bool SetWindowPos(nint hwnd, nint after, int x, int y, int width, int height, uint flags);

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
