using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Sysd;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics;
using Windows.System;

namespace Andruna.Manager.Notifications;

/// <summary>
/// An app's request to install, update or uninstall another app, or the
/// message that an install it asked for failed (ADR 0211):
/// the requesting app's icon and the question, then the app it is about
/// with its icon, version and the permissions it requests (new ones marked),
/// what Andruna checked, and the answers. No button is the default, so Enter
/// does not install; Escape and the close button are "Cancel". The first
/// drawn frame is reported to sysd.
/// </summary>
internal sealed class InstallRequestWindow : Window
{
    private const int Width = 460;
    private const int MaxListHeight = 220;
    private const int MaxAppsHeight = 360;
    private readonly DialogSession _session;
    private bool _rendered;

    public InstallRequestWindow(DialogSession session, InstallRequestPrompt prompt)
    {
        _session = session;
        Title = prompt.WindowTitle;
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

        var root = new StackPanel
        {
            Padding = new Thickness(24, 20, 24, 24),
            Spacing = 14,
            FlowDirection = App.FlowDirection,
            RequestedTheme = DialogTheme.Current,
        };

        root.Children.Add(Icon(prompt.RequesterIconPngPath, 40, HorizontalAlignment.Center));
        root.Children.Add(new TextBlock
        {
            Text = prompt.Question,
            Style = (Style)Application.Current.Resources["SubtitleTextBlockStyle"],
            FontSize = 18,
            TextWrapping = TextWrapping.Wrap,
            TextAlignment = TextAlignment.Center,
            HorizontalAlignment = HorizontalAlignment.Center,
        });

        if (prompt.Apps.Count > 0)
        {
            var apps = new StackPanel { Spacing = 14 };
            foreach (var one in prompt.Apps)
            {
                AddApp(apps, one, false);
            }

            root.Children.Add(new ScrollViewer { Content = apps, MaxHeight = MaxAppsHeight, VerticalScrollBarVisibility = ScrollBarVisibility.Auto });
        }
        else
        {
            AddApp(root, prompt, true);
        }

        root.Children.Add(new TextBlock { Text = prompt.Note, TextWrapping = TextWrapping.Wrap, Opacity = 0.8 });

        var buttons = new StackPanel { Spacing = 8 };
        foreach (var b in prompt.Buttons)
        {
            var button = new Button { Content = b.Text, HorizontalAlignment = HorizontalAlignment.Stretch, Padding = new Thickness(12, 8, 12, 8) };
            var choice = b.Choice;
            button.Click += (_, _) => Answer(choice);
            buttons.Children.Add(button);
        }

        root.Children.Add(buttons);

        var escape = new KeyboardAccelerator { Key = VirtualKey.Escape };
        escape.Invoked += (_, e) =>
        {
            e.Handled = true;
            Answer(DialogChoice.Dismissed);
        };
        root.KeyboardAccelerators.Add(escape);

        Content = root;
        var scale = NativeWindow.GetScale(this);
        var height = 260 + (prompt.Buttons.Count * 44) + Math.Min(prompt.Permissions.Count * 22, MaxListHeight)
            + Math.Min(prompt.Apps.Count * 120, MaxAppsHeight);
        NativeWindow.CenterOverForeground(this, (int)(Width * scale), (int)(height * scale));
        root.Loaded += (_, _) => FitHeight(root, scale);
        Closed += (_, _) => _session.Finish(DialogChoice.Dismissed);
        CompositionTarget.Rendering += OnRendering;
#if DEBUG
        DebugSnapshot.ScheduleIfRequested(root, "ANDRUNA_MANAGER_SNAPSHOT_DIALOG");
#endif
    }

    /// <summary>An app with its icon, version and permissions, whose list <paramref name="scrolls"/> by itself or not.</summary>
    private static void AddApp(StackPanel to, InstallRequestPrompt prompt, bool scrolls)
    {
        // The app the request is about (none for an APK that was not read).
        var app = new Grid { ColumnSpacing = 12, Visibility = prompt.AppLabel.Length > 0 ? Visibility.Visible : Visibility.Collapsed };
        app.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        app.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        app.Children.Add(Icon(prompt.AppIconPngPath, 48, HorizontalAlignment.Left));
        var names = new StackPanel { Spacing = 2, VerticalAlignment = VerticalAlignment.Center };
        names.Children.Add(new TextBlock
        {
            Text = prompt.AppLabel,
            Style = (Style)Application.Current.Resources["BodyStrongTextBlockStyle"],
            TextWrapping = TextWrapping.Wrap,
            TextReadingOrder = TextReadingOrder.DetectFromContent,
        });
        if (prompt.VersionLine.Length > 0)
        {
            names.Children.Add(new TextBlock { Text = prompt.VersionLine, Opacity = 0.8, TextWrapping = TextWrapping.Wrap });
        }

        Grid.SetColumn(names, 1);
        app.Children.Add(names);
        to.Children.Add(app);

        if (prompt.PermissionsHeader.Length > 0)
        {
            to.Children.Add(new TextBlock
            {
                Text = prompt.PermissionsHeader,
                Style = (Style)Application.Current.Resources["BodyStrongTextBlockStyle"],
                TextWrapping = TextWrapping.Wrap,
            });
            if (prompt.Permissions.Count > 0)
            {
                var list = new StackPanel { Spacing = 4 };
                foreach (var line in prompt.Permissions)
                {
                    var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
                    row.Children.Add(new TextBlock { Text = line.Description, TextWrapping = TextWrapping.Wrap, MaxWidth = Width - 120 });
                    if (line.IsNew)
                    {
                        row.Children.Add(new Border
                        {
                            Padding = new Thickness(6, 0, 6, 1),
                            CornerRadius = new CornerRadius(4),
                            Background = (Brush)Application.Current.Resources["AccentFillColorDefaultBrush"],
                            VerticalAlignment = VerticalAlignment.Center,
                            Child = new TextBlock
                            {
                                Text = prompt.NewMark,
                                FontSize = 12,
                                Foreground = (Brush)Application.Current.Resources["TextOnAccentFillColorPrimaryBrush"],
                            },
                        });
                    }

                    ToolTipService.SetToolTip(row, line.Name);
                    list.Children.Add(row);
                }

                // Only the list scrolls when an app asks for many permissions;
                // of several apps, all of them together.
                to.Children.Add(scrolls
                    ? new ScrollViewer { Content = list, MaxHeight = MaxListHeight, VerticalScrollBarVisibility = ScrollBarVisibility.Auto }
                    : list);
            }
        }
    }

    private void Answer(ushort choice)
    {
        _session.Finish(choice);
        Close();
    }

    private void OnRendering(object? sender, object e)
    {
        if (_rendered)
        {
            return;
        }

        _rendered = true;
        CompositionTarget.Rendering -= OnRendering;
        DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () => _session.ReportShown());
    }

    private void FitHeight(FrameworkElement root, double scale)
    {
        root.Measure(new Windows.Foundation.Size(Width, double.PositiveInfinity));
        var client = AppWindow.ClientSize;
        var want = (int)Math.Ceiling(root.DesiredSize.Height * scale);
        if (Math.Abs(client.Height - want) > 2)
        {
            var frame = AppWindow.Size.Height - client.Height;
            AppWindow.Resize(new SizeInt32(AppWindow.Size.Width, want + frame));
        }
    }

    private static FrameworkElement Icon(string png, int size, HorizontalAlignment alignment)
    {
        if (!string.IsNullOrEmpty(png) && File.Exists(png))
        {
            return new Image
            {
                Source = new BitmapImage(new Uri(png)) { DecodePixelWidth = size * 2 },
                Width = size,
                Height = size,
                HorizontalAlignment = alignment,
            };
        }

        return new FontIcon { Glyph = "", FontSize = size * 0.8, HorizontalAlignment = alignment };
    }
}
