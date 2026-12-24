using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Localization;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics;
using Windows.System;

namespace Andruna.Manager.Notifications;

/// <summary>
/// The chooser (ADR 0187): the apps that take what an app opens or shares.
/// A click on one, or Enter, answers with it; Escape and the close button
/// answer "dismissed". The first drawn frame is reported to sysd.
/// </summary>
internal sealed class ChooserWindow : Window
{
    private const int Width = 420;
    private const int MaxListHeight = 420;
    private readonly DialogSession _session;
    private readonly ChooserPrompt _prompt;
    private readonly CheckBox? _always;
    private readonly List<(Button Button, ChooserEntry Entry)> _entries = [];
    private bool _rendered;

    public ChooserWindow(DialogSession session, ChooserPrompt prompt)
    {
        _session = session;
        _prompt = prompt;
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
            Padding = new Thickness(16, 16, 16, 20),
            Spacing = 12,
            FlowDirection = App.FlowDirection,
            RequestedTheme = DialogTheme.Current,
        };
        root.Children.Add(new TextBlock
        {
            Text = prompt.Heading,
            Style = (Style)Application.Current.Resources["SubtitleTextBlockStyle"],
            FontSize = 18,
            TextWrapping = TextWrapping.Wrap,
            MaxLines = 3,
            TextTrimming = TextTrimming.CharacterEllipsis,
            Margin = new Thickness(8, 0, 8, 0),
        });

        if (prompt.Message.Length > 0)
        {
            root.Children.Add(new TextBlock
            {
                Text = prompt.Message,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(8, 0, 8, 0),
            });
        }

        var list = new StackPanel { Spacing = 2 };
        foreach (var entry in prompt.Entries)
        {
            var button = EntryButton(entry);
            button.Click += (_, _) => Choose(entry);
            _entries.Add((button, entry));
            list.Children.Add(button);
        }

        if (prompt.Entries.Count > 0)
        {
            root.Children.Add(new ScrollViewer { Content = list, MaxHeight = MaxListHeight });
        }

        if (prompt.OfferAlways)
        {
            _always = new CheckBox { Content = Loc.Get("ChooserAlways"), IsChecked = false, Margin = new Thickness(8, 0, 8, 0) };
            _always.Checked += (_, _) => Offer();
            _always.Unchecked += (_, _) => Offer();
            root.Children.Add(_always);
        }

        var cancel = new Button
        {
            Content = Loc.Get("ChooserCancel"),
            HorizontalAlignment = HorizontalAlignment.Stretch,
            Padding = new Thickness(12, 8, 12, 8),
            Margin = new Thickness(8, 0, 8, 0),
        };
        cancel.Click += (_, _) => Finish(DialogChoice.Dismissed);
        root.Children.Add(cancel);

        var escape = new KeyboardAccelerator { Key = VirtualKey.Escape };
        escape.Invoked += (_, e) =>
        {
            e.Handled = true;
            Finish(DialogChoice.Dismissed);
        };
        root.KeyboardAccelerators.Add(escape);

        Content = root;
        var scale = NativeWindow.GetScale(this);
        var height = 170 + Math.Min(prompt.Entries.Count * 58, MaxListHeight) + (prompt.OfferAlways ? 44 : 0);
        NativeWindow.CenterOverForeground(this, (int)(Width * scale), (int)(height * scale));
        root.Loaded += (_, _) => FitHeight(root, scale);
        Closed += (_, _) => _session.Finish(DialogChoice.Dismissed);

        // The first frame after activation: the dialog is on screen.
        CompositionTarget.Rendering += OnRendering;
#if DEBUG
        DebugSnapshot.ScheduleIfRequested(root, "ANDRUNA_MANAGER_SNAPSHOT_DIALOG");
#endif
    }

    private void Choose(ChooserEntry entry)
    {
        if (_prompt.Answer(entry, _always?.IsChecked == true) is { } choice)
        {
            NativeWindow.PassForeground();
            Finish(choice);
        }
    }

    /// <summary>"Always" does not go with every app: the others are greyed while it is on.</summary>
    private void Offer()
    {
        foreach (var (button, entry) in _entries)
        {
            button.IsEnabled = _prompt.Answer(entry, _always?.IsChecked == true) is not null;
        }
    }

    private void Finish(ushort choice)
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

        // The next idle turn comes after the frame went to the compositor.
        DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, _session.ReportShown);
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

    private static Button EntryButton(ChooserEntry entry)
    {
        var row = new Grid { ColumnSpacing = 12 };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(32) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        row.Children.Add(Icon(entry));

        var text = new StackPanel { VerticalAlignment = VerticalAlignment.Center };
        text.Children.Add(new TextBlock { Text = entry.Text, TextTrimming = TextTrimming.CharacterEllipsis });
        if (entry.Detail.Length > 0)
        {
            text.Children.Add(new TextBlock
            {
                Text = entry.Detail,
                Style = (Style)Application.Current.Resources["CaptionTextBlockStyle"],
                TextTrimming = TextTrimming.CharacterEllipsis,
                Opacity = 0.7,
            });
        }

        Grid.SetColumn(text, 1);
        row.Children.Add(text);

        var button = new Button
        {
            Content = row,
            HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
            Padding = new Thickness(8, 8, 8, 8),
            MinHeight = 52,
            Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent),
            BorderThickness = new Thickness(0),
        };
        AutomationProperties.SetName(button, entry.Detail.Length > 0 ? entry.Text + ", " + entry.Detail : entry.Text);
        return button;
    }

    private static FrameworkElement Icon(ChooserEntry entry) =>
        !string.IsNullOrEmpty(entry.IconPngPath) && File.Exists(entry.IconPngPath)
            ? new Image { Source = new BitmapImage(new Uri(entry.IconPngPath)) { DecodePixelWidth = 64 }, Width = 32, Height = 32 }
            : new FontIcon { Glyph = entry.Glyph, FontSize = 24 };
}
