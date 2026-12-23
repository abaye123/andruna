using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Events;
using Andruna.Manager.Core.Sysd;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;

namespace Andruna.Manager.Notifications;

/// <summary>
/// Shows the system dialogs sysd queues (ADR 0070) as windows of their own
/// on the UI thread: permission requests, choosers and crash dialogs. Each window
/// reports its first frame and the user's choice through its session.
/// Install and uninstall requests of apps (ADR 0211) are windows of their own too. File
/// pickers are the Windows file dialog, on threads of their own.

/// </summary>
internal sealed class DialogPresenter(DispatcherQueue dispatcher) : IDialogPresenter
{
    private const int MaxCrashDialogs = 3;
    private static int _open;
    private readonly Dictionary<ulong, Window> _windows = [];
    private readonly Dictionary<ulong, WindowsFileDialog> _pickers = [];
    private int _crashes;

    /// <summary>True while any system dialog is open (the process then stays).</summary>
    public static bool AnyShowing => Volatile.Read(ref _open) > 0;

    public void ShowPermission(DialogSession session, PermissionPrompt prompt) => dispatcher.TryEnqueue(() =>
        Open(session, new PermissionWindow(session, prompt)));

    public void ShowChooser(DialogSession session, ChooserPrompt prompt) => dispatcher.TryEnqueue(() =>
        Open(session, new ChooserWindow(session, prompt)));

    public void ShowSignInOffer(DialogSession session, DialogBody.SignInOffer offer) => dispatcher.TryEnqueue(() =>
        Open(session, new SignInOfferWindow(session, offer)));

    public void ShowSavePassword(DialogSession session, SavePasswordPrompt prompt) => dispatcher.TryEnqueue(() =>
        Open(session, new SavePasswordWindow(session, prompt)));

    public void ShowTakePicture(DialogSession session, TakePicturePrompt prompt) => dispatcher.TryEnqueue(() =>
        Open(session, new TakePictureWindow(session, prompt)));

    public void ShowFrameImage(DialogSession session, FrameImagePrompt prompt) => dispatcher.TryEnqueue(() =>
        Open(session, new FrameImageWindow(session, prompt)));

    public void ShowInstallRequest(DialogSession session, InstallRequestPrompt prompt) => dispatcher.TryEnqueue(() =>
        Open(session, new InstallRequestWindow(session, prompt)));

    public void ShowCrash(DialogSession session, CrashReport report) => dispatcher.TryEnqueue(() =>
    {
        if (_crashes >= MaxCrashDialogs)
        {
            session.Finish(DialogChoice.Dismissed);
            return;
        }

        _crashes++;
        var window = new CrashWindow(report, session);
        window.Closed += (_, _) => _crashes--;
        Open(session, window);
    });

    /// <summary>
    /// The Windows file dialog on a thread of its own (not the UI thread),
    /// reported shown when its window appears.
    /// </summary>
    public void ShowFilePicker(DialogSession session, FilePickerPrompt prompt)
    {
        var dialog = new WindowsFileDialog(prompt);
        lock (_pickers)
        {
            _pickers[session.Id] = dialog;
        }

        Interlocked.Increment(ref _open);
        dialog.Start();
        _ = dialog.Shown.ContinueWith(t =>
        {
            if (t.Result != IntPtr.Zero)
            {
                session.ReportShown();
            }
        }, TaskScheduler.Default);
        _ = dialog.Result.ContinueWith(t =>
        {
            lock (_pickers)
            {
                _pickers.Remove(session.Id);
            }

            session.FinishPicked(t.Result);
            Interlocked.Decrement(ref _open);
            dispatcher.TryEnqueue(() => App.Instance?.ExitIfIdle());
        }, TaskScheduler.Default);
    }

    public void Close(ulong id)
    {
        lock (_pickers)
        {
            if (_pickers.TryGetValue(id, out var picker))
            {
                picker.Close();
                return;
            }
        }

        dispatcher.TryEnqueue(() =>
        {
            if (_windows.TryGetValue(id, out var w))
            {
                w.Close();
            }
        });
    }

    private void Open(DialogSession session, Window window)
    {
        Interlocked.Increment(ref _open);
        _windows[session.Id] = window;
        window.Closed += (_, _) =>
        {
            _windows.Remove(session.Id);
            Interlocked.Decrement(ref _open);
            App.Instance?.ExitIfIdle();
        };
        if (window is SignInOfferWindow or SavePasswordWindow)
        {
            // In front of the app, which keeps the foreground: the user goes
            // on typing there.
            NativeWindow.ShowInactive(window);
            return;
        }

        if (window is PermissionWindow or ChooserWindow or InstallRequestWindow or TakePictureWindow or FrameImageWindow)
        {
            NativeWindow.KeepOnTop(window);
        }

        window.Activate();

        // sysd let this process take the foreground for its dialog.
        NativeWindow.SetForeground(window);
    }
}
