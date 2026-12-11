using Andruna.Manager.Core.Events;
using Microsoft.Windows.AppNotifications;
using Microsoft.Windows.AppNotifications.Builder;

namespace Andruna.Manager.Notifications;

/// <summary>
/// Android notifications as Windows app notifications (D-14), through the
/// Windows App SDK. The manager registers as the notification source
/// "Andruna"; the app's label is the attribution line. A click runs the app
/// through andruna-launch (<see cref="Invoked"/>); when the manager is not
/// running, Windows starts it with the click as its activation.
/// </summary>
internal sealed class ToastPresenter : IToastPresenter
{
    private readonly bool _supported;
    private readonly string _language;
    private readonly NotificationImages _images = new(Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Andruna", "notification-icons"));
    private uint _sequence;

    public ToastPresenter(string language)
    {
        _language = language;
        _supported = AppNotificationManager.IsSupported();
        if (!_supported)
        {
            return;
        }

        var manager = AppNotificationManager.Default;
        manager.NotificationInvoked += (_, args) => Invoked?.Invoke(this, args.Argument);
        try
        {
            manager.Register("Andruna", new Uri(Path.Combine(AppContext.BaseDirectory, "Assets", "Andruna.ico")));
        }
        catch (Exception e) when (e is System.Runtime.InteropServices.COMException or ArgumentException)
        {
            _supported = false;
        }

        _ = Task.Run(() => _images.DeleteOld(DateTime.UtcNow));
    }

    /// <summary>A notification was clicked; its arguments (<see cref="NotificationBridge.TargetToOpen"/>).</summary>
    public event EventHandler<string>? Invoked;

    /// <summary>Removes the registration (the uninstaller runs <c>--unregister</c>).</summary>
    public static void Unregister()
    {
        if (AppNotificationManager.IsSupported())
        {
            try
            {
                AppNotificationManager.Default.UnregisterAll();
            }
            catch (System.Runtime.InteropServices.COMException)
            {
            }
        }
    }

    public void Show(ToastRequest toast)
    {
        if (!_supported)
        {
            return;
        }

        var builder = new AppNotificationBuilder()
            .AddText(toast.Title, new AppNotificationTextProperties().SetMaxLines(2))
            .SetAttributionText(toast.Attribution, _language)
            .SetTag(toast.Tag)
            .SetGroup(toast.Group);
        if (toast.Progress is not null)
        {
            // The text is the bar's status line, so that both change in place.
            builder.AddProgressBar(new AppNotificationProgressBar().BindValue().BindStatus());
        }
        else if (!string.IsNullOrWhiteSpace(toast.Text))
        {
            builder.AddText(toast.Text);
        }

        foreach (var part in toast.Arguments.Split(';', StringSplitOptions.RemoveEmptyEntries).Select(p => p.Split('=', 2)).Where(p => p.Length == 2))
        {
            builder.AddArgument(part[0], part[1]);
        }

        if (toast.Silent)
        {
            builder.MuteAudio();
        }

        if (toast.Icon is { } icon && _images.FileOf(icon.Bytes) is { } file)
        {
            builder.SetAppLogoOverride(new Uri(file), AppNotificationImageCrop.Default);
        }

        if (toast.Picture is { } picture && _images.FileOf(picture.Bytes) is { } pictureFile)
        {
            builder.SetInlineImage(new Uri(pictureFile));
        }

        var notification = builder.BuildNotification();
        if (toast.Progress is { } progress)
        {
            if (progress.Value is null)
            {
                // The builder knows no bar of unknown length; Windows does.
                notification = new AppNotification(notification.Payload.Replace("{progressValue}", "indeterminate", StringComparison.Ordinal))
                {
                    Tag = toast.Tag,
                    Group = toast.Group,
                };
            }

            notification.Progress = Progress(toast);
        }

        notification.SuppressDisplay = toast.Quiet;
        AppNotificationManager.Default.Show(notification);
    }

    private AppNotificationProgressData Progress(ToastRequest toast) => new(Interlocked.Increment(ref _sequence))
    {
        Value = toast.Progress?.Value ?? 0,
        Status = toast.Text,
    };

    public async void UpdateProgress(ToastRequest toast)
    {
        if (!_supported)
        {
            return;
        }

        try
        {
            var result = await AppNotificationManager.Default.UpdateAsync(Progress(toast), toast.Tag, toast.Group);
            if (result == AppNotificationProgressResult.AppNotificationNotFound)
            {
                // The user dismissed it; as on Android, the update brings
                // it back, here without popping up.
                Show(toast with { Quiet = true });
            }
        }
        catch (System.Runtime.InteropServices.COMException)
        {
            // Windows' notification platform does not answer; the next
            // update is tried again.
        }
    }

    public void Remove(string tag, string group)
    {
        if (_supported)
        {
            _ = AppNotificationManager.Default.RemoveByTagAndGroupAsync(tag, group);
        }
    }
}
