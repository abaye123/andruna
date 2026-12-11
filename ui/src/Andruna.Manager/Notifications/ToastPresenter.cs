using System.Security;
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
        manager.NotificationInvoked += (_, args) => Invoked?.Invoke(this, args);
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

    /// <summary>
    /// A notification was clicked (<see cref="NotificationBridge.TargetToOpen"/>)
    /// or one of its buttons pressed (<see cref="NotificationBridge.PressedAction"/>).
    /// </summary>
    public event EventHandler<AppNotificationActivatedEventArgs>? Invoked;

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

        var notification = Build(toast, _language, _images.FileOf);
        if (toast.Progress is not null)
        {
            notification.Progress = Progress(toast);
        }

        notification.SuppressDisplay = toast.Quiet;
        AppNotificationManager.Default.Show(notification);
    }

    /// <summary>The Windows notification of <paramref name="toast"/>; <paramref name="fileOf"/> gives an image's file.</summary>
    internal static AppNotification Build(ToastRequest toast, string language, Func<byte[], string?> fileOf)
    {
        var builder = new AppNotificationBuilder()
            .AddText(toast.Title, new AppNotificationTextProperties().SetMaxLines(2))
            .SetAttributionText(toast.Attribution, language)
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

        foreach (var (key, value) in Arguments(toast.Arguments))
        {
            builder.AddArgument(key, value);
        }

        foreach (var action in toast.Actions)
        {
            // The title is the one text the builder puts in the XML as it is
            // (Windows App SDK 1.8): a quote in it would end the attribute
            // and let the app write the button's arguments.
            var button = new AppNotificationButton(SecurityElement.Escape(action.Title));
            foreach (var (key, value) in Arguments(action.Arguments))
            {
                button.AddArgument(key, value);
            }

            if (action.InputId is { } input)
            {
                // Windows puts the button beside the box it belongs to.
                builder.AddTextBox(input, action.Placeholder, string.Empty);
                button.SetInputId(input);
            }

            builder.AddButton(button);
        }

        if (toast.Silent)
        {
            builder.MuteAudio();
        }

        if (toast.Icon is { } icon && fileOf(icon.Bytes) is { } file)
        {
            builder.SetAppLogoOverride(new Uri(file), AppNotificationImageCrop.Default);
        }

        if (toast.Picture is { } picture && fileOf(picture.Bytes) is { } pictureFile)
        {
            builder.SetInlineImage(new Uri(pictureFile));
        }

        var notification = builder.BuildNotification();
        if (toast.Progress is { Value: null })
        {
            // The builder knows no bar of unknown length; Windows does.
            notification = new AppNotification(notification.Payload.Replace("{progressValue}", "indeterminate", StringComparison.Ordinal))
            {
                Tag = toast.Tag,
                Group = toast.Group,
            };
        }

        return notification;
    }

    private static IEnumerable<(string Key, string Value)> Arguments(string arguments) =>
        arguments.Split(';', StringSplitOptions.RemoveEmptyEntries)
            .Select(p => p.Split('=', 2))
            .Where(p => p.Length == 2)
            .Select(p => (p[0], p[1]));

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
