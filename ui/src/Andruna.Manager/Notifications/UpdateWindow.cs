using Andruna.Manager.Core.Updates;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Andruna.Manager.Pages;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.Graphics;
using Windows.System;

namespace Andruna.Manager.Notifications;

/// <summary>
/// The updater's questions (ADR 0193), each in a window of its own, since
/// the manager may run without its main window: whether to download a
/// version, when to install it, and whether apps may be closed for it.
/// Closing the window changes nothing: "Later" for the first question, "not
/// now" for the others.
/// </summary>
internal sealed class UpdateWindow : Window
{
    private const double ContentWidth = 560;
    private const double NotesHeight = 220;

    private readonly UpdatePresenter _updates;
    private readonly double _scale;

    private UpdateWindow(UpdatePresenter updates)
    {
        _updates = updates;
        Title = Loc.Get("UpdateWindowTitle");
        SystemBackdrop = new MicaBackdrop();
        AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "Andruna.ico"));
        if (App.IsRightToLeft)
        {
            NativeWindow.SetRightToLeftLayout(this);
        }

        if (AppWindow.Presenter is OverlappedPresenter p)
        {
            p.IsMaximizable = false;
            p.IsMinimizable = false;
            p.IsResizable = false;
        }

        _scale = NativeWindow.GetScale(this);
        NativeWindow.CenterOverForeground(this, (int)(ContentWidth * _scale), (int)(480 * _scale));
    }

    /// <summary>"Version x is available": Download, Later, Skip this version. Nothing is downloaded before "Download".</summary>
    public static UpdateWindow Offer(UpdatePresenter updates, UpdateRelease release)
    {
        var w = new UpdateWindow(updates);
        var metered = updates.IsMetered;
        var body = w.Body(
            Loc.Format("UpdateOfferTitle", SettingsViewModel.Unbroken(release.Version)),
            UpdateViewModel.OfferDetails(Loc.Strings, App.Identity.Version, release));
        if (metered)
        {
            body.Children.Add(new InfoBar { IsOpen = true, IsClosable = false, Severity = InfoBarSeverity.Warning, Message = Loc.Get("UpdateOfferMetered") });
        }

        AddNotes(body, release);
        body.Children.Add(Hint(Loc.Get("UpdateOfferHint")));
        w.Show(
            body,
            "ANDRUNA_MANAGER_SNAPSHOT_UPDATE_OFFER",
            w.Button("UpdateDownload", Loc.Get("UpdateDownloadButton"), () => updates.Service.DownloadAsync(release, metered), accent: true),
            w.Button("UpdateLater", Loc.Get("UpdateLaterButton"), () => updates.Service.LaterAsync(release)),
            w.Button("UpdateSkip", Loc.Get("UpdateSkipButton"), () => updates.Service.SkipAsync(release)));
        return w;
    }

    /// <summary>"Version x is ready": Update now, or when Andruna closes (with automatic installation off: not now).</summary>
    public static UpdateWindow Ready(UpdatePresenter updates, UpdateRelease release)
    {
        var w = new UpdateWindow(updates);
        var body = w.Body(
            Loc.Format("UpdateReady", SettingsViewModel.Unbroken(release.Version)),
            UpdateViewModel.ReadyDetails(Loc.Strings, App.Identity.Version, release));
        AddNotes(body, release);
        body.Children.Add(Hint(Loc.Get("UpdateReadyHint")));
        w.Show(
            body,
            "ANDRUNA_MANAGER_SNAPSHOT_UPDATE_READY",
            w.NowButton("UpdateNow", Loc.Get("UpdateNowButton"), closeApps: false),
            updates.AutoInstall
                ? w.Button("UpdateAtClose", Loc.Get("UpdateAtCloseButton"), () => updates.Service.InstallAtCloseAsync(true))
                : w.Button("UpdateNotNow", Loc.Get("UpdateNotNowButton"), () => Task.CompletedTask));
        return w;
    }

    /// <summary>"Update now" while apps are open: which ones, and the consent to close them.</summary>
    public static UpdateWindow CloseApps(UpdatePresenter updates, WorkSnapshot work)
    {
        var w = new UpdateWindow(updates);
        w.ShowCloseApps(work);
        return w;
    }

    public static UpdateWindow InstallingApp(UpdatePresenter updates)
    {
        var w = new UpdateWindow(updates);
        w.ShowInstallingApp();
        return w;
    }

    private void ShowCloseApps(WorkSnapshot work) => Show(
        Body(Loc.Get("UpdateCloseAppsTitle"), UpdateViewModel.CloseAppsText(Loc.Strings, work)),
        "ANDRUNA_MANAGER_SNAPSHOT_UPDATE_CLOSE",
        NowButton("UpdateCloseApps", Loc.Get("UpdateCloseAppsButton"), closeApps: true),
        Button("UpdateNotNow", Loc.Get("UpdateNotNowButton"), () => Task.CompletedTask));

    private void ShowInstallingApp() => Show(
        Body(Loc.Get("UpdateWindowTitle"), Loc.Get("UpdateInstallingApp")),
        null,
        Button("UpdateNotNow", Loc.Get("DialogClose"), () => Task.CompletedTask));

    private StackPanel Body(string title, string details)
    {
        var body = new StackPanel { Spacing = 12 };
        var header = new Grid { ColumnSpacing = 12 };
        header.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        header.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        header.Children.Add(new FontIcon { Glyph = "", FontSize = 24, VerticalAlignment = VerticalAlignment.Center });
        var text = Ui.Paragraph(title, "SubtitleTextBlockStyle");
        text.TextWrapping = TextWrapping.Wrap;
        Grid.SetColumn(text, 1);
        header.Children.Add(text);
        body.Children.Add(header);
        body.Children.Add(Ui.Paragraph(details));
        return body;
    }

    private static TextBlock Hint(string text)
    {
        var hint = Ui.Paragraph(text, "CaptionTextBlockStyle");
        hint.TextWrapping = TextWrapping.Wrap;
        hint.Opacity = 0.75;
        return hint;
    }

    /// <summary>
    /// What is new, from GitHub: text from outside, shown as plain text (no
    /// markup, no links), in the direction of its own language.
    /// </summary>
    private static void AddNotes(StackPanel body, UpdateRelease release)
    {
        body.Children.Add(Ui.Paragraph(Loc.Get("UpdateNotesTitle"), "BodyStrongTextBlockStyle"));
        var notes = Ui.Paragraph(release.Notes.Length > 0 ? release.Notes : Loc.Get("UpdateNoNotes"));
        notes.IsTextSelectionEnabled = true;
        if (release.Notes.Length > 0)
        {
            notes.TextReadingOrder = TextReadingOrder.DetectFromContent;
            notes.TextAlignment = TextAlignment.DetectFromContent;
        }

        body.Children.Add(new Border
        {
            // Its brushes follow the window's theme, which may differ from the program's.
            Style = (Style)Application.Current.Resources["CardStyle"],
            Padding = new Thickness(0),
            Child = new ScrollViewer { Content = notes, MaxHeight = NotesHeight, Padding = new Thickness(12, 10, 16, 10) },
        });
    }

    private Button Button(string id, string text, Func<Task> act, bool accent = false)
    {
        var button = new Button { Content = text };
        if (accent)
        {
            button.Style = (Style)Application.Current.Resources["AccentButtonStyle"];
        }

        AutomationHelpers.SetId(button, id);
        button.Click += (_, _) =>
        {
            _ = Task.Run(act);
            Close();
        };
        return button;
    }

    /// <summary>"Update now": the file is verified once more, then the installer starts and the manager ends.</summary>
    private Button NowButton(string id, string text, bool closeApps)
    {
        var button = new Button { Content = text, Style = (Style)Application.Current.Resources["AccentButtonStyle"] };
        AutomationHelpers.SetId(button, id);
        button.Click += async (_, _) =>
        {
            button.IsEnabled = false;
            switch (await Task.Run(() => _updates.Service.InstallNowAsync(closeApps)))
            {
                case InstallNowResult.AppsOpen:
                    ShowCloseApps(await Task.Run(_updates.Service.OpenWork));
                    break;
                case InstallNowResult.InstallingApp:
                    ShowInstallingApp();
                    break;
                case InstallNowResult.Failed:
                    // Why is in Settings, with what can be done.
                    Close();
                    App.Instance?.Show(new Core.Platform.LaunchRequest("updates", null));
                    break;
            }
        };
        return button;
    }

    private void Show(StackPanel body, string? snapshot, params Button[] buttons)
    {
        var root = new StackPanel
        {
            Padding = new Thickness(24),
            Spacing = 20,
            Width = ContentWidth,
            FlowDirection = App.FlowDirection,
            RequestedTheme = DialogTheme.Current,
        };
        root.Children.Add(body);
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8, HorizontalAlignment = HorizontalAlignment.Right };
        foreach (var b in buttons)
        {
            row.Children.Add(b);
        }

        root.Children.Add(row);

        var escape = new KeyboardAccelerator { Key = VirtualKey.Escape };
        escape.Invoked += (_, e) =>
        {
            e.Handled = true;
            Close();
        };
        root.KeyboardAccelerators.Add(escape);
        root.Loaded += (_, _) => Fit(root);
        Content = root;
#if DEBUG
        if (snapshot is not null)
        {
            DebugSnapshot.ScheduleIfRequested(root, snapshot);
        }
#endif
    }

    private void Fit(FrameworkElement root)
    {
        root.Measure(new Windows.Foundation.Size(ContentWidth, double.PositiveInfinity));
        var client = AppWindow.ClientSize;
        var frame = new SizeInt32(AppWindow.Size.Width - client.Width, AppWindow.Size.Height - client.Height);
        AppWindow.Resize(new SizeInt32(
            (int)Math.Ceiling(ContentWidth * _scale) + frame.Width,
            (int)Math.Ceiling(root.DesiredSize.Height * _scale) + frame.Height));
    }
}
