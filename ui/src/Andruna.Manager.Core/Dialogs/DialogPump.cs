using Andruna.Manager.Core.Events;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Core.Dialogs;

/// <summary>
/// One system dialog on screen: reports to sysd that it is shown and,
/// exactly once, the user's choice (closing the window without a choice is
/// <see cref="DialogChoice.Dismissed"/>).
/// </summary>
public sealed class DialogSession
{
    private readonly Action<DialogSession> _shown;
    private readonly Action<DialogSession, ushort, IReadOnlyList<string>?> _finished;
    private readonly Action<string, ManualLocation>? _manual;
    private int _shownOnce;
    private int _finishedOnce;

    internal DialogSession(
        SysdDialog dialog,
        Action<DialogSession> shown,
        Action<DialogSession, ushort, IReadOnlyList<string>?> finished,
        Action<string, ManualLocation>? manual = null)
    {
        Dialog = dialog;
        _shown = shown;
        _finished = finished;
        _manual = manual;
    }

    /// <summary>
    /// The location the user chose in the dialog (ADR 0136), for the dialog's
    /// app or for all apps; sent before the dialog's answer.
    /// </summary>
    public void SetManualLocation(bool allApps, ManualLocation location)
    {
        if (!IsFinished)
        {
            _manual?.Invoke(allApps ? string.Empty : Dialog.Package, location);
        }
    }

    public SysdDialog Dialog { get; }

    public ulong Id => Dialog.Id;

    /// <summary>True once the choice was reported (or the dialog was cancelled).</summary>
    public bool IsFinished => Volatile.Read(ref _finishedOnce) != 0;

    /// <summary>The dialog is on screen (its first frame was drawn).</summary>
    public void ReportShown()
    {
        if (Interlocked.Exchange(ref _shownOnce, 1) == 0)
        {
            _shown(this);
        }
    }

    /// <summary>The user's choice; later calls are ignored.</summary>
    public void Finish(ushort choice)
    {
        if (Interlocked.Exchange(ref _finishedOnce, 1) == 0)
        {
            _finished(this, choice, null);
        }
    }

    /// <summary>
    /// The paths the user chose in a file picker (FinishPicker); none is
    /// "closed without a choice". Later calls are ignored.
    /// </summary>
    public void FinishPicked(IReadOnlyList<string>? paths)
    {
        if (Interlocked.Exchange(ref _finishedOnce, 1) == 0)
        {
            _finished(this, paths is { Count: > 0 } ? DialogChoice.Picked : DialogChoice.Dismissed, paths is { Count: > 0 } ? paths : null);
        }
    }

    /// <summary>sysd cancelled the dialog: nothing more is reported.</summary>
    internal void MarkCancelled() => Interlocked.Exchange(ref _finishedOnce, 1);
}

/// <summary>Shows system dialogs (WinUI windows in the app, a recorder in tests).</summary>
public interface IDialogPresenter
{
    /// <summary>A runtime permission request; the session gets the choice.</summary>
    void ShowPermission(DialogSession session, PermissionPrompt prompt);

    /// <summary>The crash dialog; the session gets the choice.</summary>
    void ShowCrash(DialogSession session, CrashReport report);

    /// <summary>A file picker (the Windows file dialog); the session gets the chosen paths.</summary>
    void ShowFilePicker(DialogSession session, FilePickerPrompt prompt);

    /// <summary>Which app takes what an app opens or shares; the session gets the choice.</summary>
    void ShowChooser(DialogSession session, ChooserPrompt prompt);

    /// <summary>The app's saved sign-ins under its field (ADR 0208), without taking the foreground.</summary>
    void ShowSignInOffer(DialogSession session, DialogBody.SignInOffer offer);

    /// <summary>Whether to save a password, without taking the foreground.</summary>
    void ShowSavePassword(DialogSession session, SavePasswordPrompt prompt);

    /// <summary>An app's request to install, update or uninstall another app (ADR 0211); the session gets the choice.</summary>
    void ShowInstallRequest(DialogSession session, InstallRequestPrompt prompt);

    /// <summary>The camera window (ADR 0240); the session gets the picture's path or the choice.</summary>
    void ShowTakePicture(DialogSession session, TakePicturePrompt prompt);

    /// <summary>The framing window (ADR 0252); the session gets the framed part or the choice.</summary>
    void ShowFrameImage(DialogSession session, FrameImagePrompt prompt);

    /// <summary>sysd cancelled the dialog (its requester gave up): close it without a choice.</summary>
    void Close(ulong id);
}

/// <summary>
/// The manager's side of the system dialogs (ADR 0069, ADR 0070): a long
/// poll on WaitDialog (0x0020) on a connection of its own, which hands this
/// process the next dialog sysd queued; the dialog is shown, and its first
/// frame and the user's choice are reported on a second connection, so a
/// report never waits behind the poll. Both connections are passive: they
/// do not keep sysd running.
/// </summary>
/// <param name="packages">When given, asked whether a stopped app is Google's own services (<see cref="GoogleServicesHint"/>).</param>
public sealed class DialogPump(
    IDialogClient waiter,
    IDialogClient reporter,
    IDialogPresenter presenter,
    IStrings strings,
    string locale,
    TimeSpan? retryDelay = null,
    uint waitMs = 25_000,
    ISysdClient? packages = null)
{
    private readonly TimeSpan _retryDelay = retryDelay ?? TimeSpan.FromSeconds(3);
    private readonly Dictionary<ulong, DialogSession> _open = [];
    private readonly Lock _lock = new();
    private Task _reports = Task.CompletedTask;

    /// <summary>Dialogs on screen.</summary>
    public int OpenCount
    {
        get
        {
            lock (_lock)
            {
                return _open.Count;
            }
        }
    }

    /// <summary>The reports sent so far, in order (DialogShown, FinishDialog), for tests and logs.</summary>
    public Task ReportsDone
    {
        get
        {
            lock (_lock)
            {
                return _reports;
            }
        }
    }

    /// <summary>
    /// Runs until cancelled. Ends with <see cref="EventPumpEnd.Unsupported"/>
    /// when sysd does not know WaitDialog, and when sysd is gone and
    /// <paramref name="waitForService"/> says not to wait.
    /// </summary>
    public async Task<EventPumpEnd> RunAsync(Func<bool> waitForService, CancellationToken ct)
    {
        while (!ct.IsCancellationRequested)
        {
            SysdResult<DialogBatch> r;
            try
            {
                r = await waiter.WaitDialogAsync(locale, waitMs, ct).ConfigureAwait(false);
            }
            catch (OperationCanceledException)
            {
                return EventPumpEnd.Cancelled;
            }

            if (r.IsOk)
            {
                try
                {
                    await DeliverAsync(r.Value!, ct).ConfigureAwait(false);
                }
                catch (OperationCanceledException) when (ct.IsCancellationRequested)
                {
                    return EventPumpEnd.Cancelled;
                }

                continue;
            }

            if (r.IsUnsupported)
            {
                return EventPumpEnd.Unsupported;
            }

            if (r.Outcome == SysdOutcome.WrongServerUser)
            {
                return EventPumpEnd.Untrusted;
            }

            if (r.Outcome == SysdOutcome.NotRunning && !waitForService())
            {
                return EventPumpEnd.ServiceGone;
            }

            try
            {
                await Task.Delay(_retryDelay, ct).ConfigureAwait(false);
            }
            catch (OperationCanceledException)
            {
                return EventPumpEnd.Cancelled;
            }
        }

        return EventPumpEnd.Cancelled;
    }

    private async Task DeliverAsync(DialogBatch batch, CancellationToken ct)
    {
        foreach (var id in batch.Cancelled)
        {
            DialogSession? s;
            lock (_lock)
            {
                if (_open.Remove(id, out s))
                {
                    s.MarkCancelled();
                }
            }

            if (s is not null)
            {
                presenter.Close(id);
            }
        }

        if (batch.Dialog is not { } d)
        {
            return;
        }

        var session = new DialogSession(
            d, s => Report(SysdRequestKind.Shown, s.Id, 0, null), Finished, (package, location) => ReportLocation(package, location));
        switch (d.Body)
        {
            case DialogBody.Permission:
                Track(session);
                presenter.ShowPermission(session, PermissionPrompt.For(d, strings));
                break;
            case DialogBody.Crash c:
                Track(session);
                // Asks sysd only for a package with the name of Google's services.
                var hint = packages is null ? null : await GoogleServicesHint.ForStoppedAppAsync(d.Package, packages, strings, ct).ConfigureAwait(false);
                presenter.ShowCrash(session, NotificationBridge.Explain(
                    d.Package, d.Label, c.Pid, c.ExitCode, c.Reason, DateTimeOffset.Now, strings, c.Closed, c.Details, c.NotOpened) with { GoogleHint = hint });
                break;
            case DialogBody.FilePicker:
                Track(session);
                presenter.ShowFilePicker(session, FilePickerPrompt.For(d, strings));
                break;
            case DialogBody.CameraSource:
                // The same window as a permission request (ADR 0175).
                Track(session);
                presenter.ShowPermission(session, PermissionPrompt.ForCameraSource(d, strings));
                break;
            case DialogBody.Chooser:
                Track(session);
                presenter.ShowChooser(session, ChooserPrompt.For(d, strings));
                break;
            case DialogBody.Accounts:
                Track(session);
                presenter.ShowChooser(session, AccountPrompt.For(d, strings));
                break;
            case DialogBody.WifiJoin:
                Track(session);
                presenter.ShowChooser(session, WifiJoinPrompt.For(d, strings));
                break;
            case DialogBody.AccountAccess:
                // The same window as a permission request (ADR 0245).
                Track(session);
                presenter.ShowPermission(session, AccountPrompt.ForAccess(d, strings));
                break;
            case DialogBody.MediaRequest:
                // The same window as a permission request (ADR 0255).
                Track(session);
                presenter.ShowPermission(session, MediaRequestPrompt.For(d, strings));
                break;
            case DialogBody.TakePicture:
                Track(session);
                presenter.ShowTakePicture(session, TakePicturePrompt.For(d, strings));
                break;
            case DialogBody.FrameImage:
                Track(session);
                presenter.ShowFrameImage(session, FrameImagePrompt.For(d, strings));
                break;
            case DialogBody.SignInOffer offer:
                Track(session);
                presenter.ShowSignInOffer(session, offer);
                break;
            case DialogBody.SavePassword:
                Track(session);
                presenter.ShowSavePassword(session, SavePasswordPrompt.For(d, strings));
                break;
            case DialogBody.Install or DialogBody.InstallSet or DialogBody.Uninstall or DialogBody.InstallFailed:
                Track(session);
                presenter.ShowInstallRequest(session, InstallRequestPrompt.For(d, strings));
                break;
            default:
                // A type this manager does not know: closed without a choice.
                Report(SysdRequestKind.Finish, d.Id, DialogChoice.Dismissed, null);
                break;
        }
    }

    private void Track(DialogSession s)
    {
        lock (_lock)
        {
            _open[s.Id] = s;
        }
    }

    private void Finished(DialogSession s, ushort choice, IReadOnlyList<string>? paths)
    {
        lock (_lock)
        {
            _open.Remove(s.Id);
        }

        Report(SysdRequestKind.Finish, s.Id, choice, paths);
    }

    /// <summary>The location chosen in a dialog, in order with the dialog's reports.</summary>
    private void ReportLocation(string package, ManualLocation location)
    {
        lock (_lock)
        {
            _reports = _reports.ContinueWith(
                async _ => await reporter.SetManualLocationAsync(package, location).ConfigureAwait(false),
                CancellationToken.None,
                TaskContinuationOptions.None,
                TaskScheduler.Default).Unwrap();
        }
    }

    /// <summary>Sends reports one after another, off the caller's (UI) thread.</summary>
    private void Report(SysdRequestKind kind, ulong id, ushort choice, IReadOnlyList<string>? paths)
    {
        lock (_lock)
        {
            _reports = _reports.ContinueWith(
                async _ =>
                {
                    if (kind == SysdRequestKind.Shown)
                    {
                        await reporter.DialogShownAsync(id).ConfigureAwait(false);
                    }
                    else if (paths is not null)
                    {
                        await reporter.FinishPickerAsync(id, paths).ConfigureAwait(false);
                    }
                    else
                    {
                        await reporter.FinishDialogAsync(id, choice).ConfigureAwait(false);
                    }
                },
                CancellationToken.None,
                TaskContinuationOptions.None,
                TaskScheduler.Default).Unwrap();
        }
    }

    private enum SysdRequestKind
    {
        Shown,
        Finish,
    }
}
