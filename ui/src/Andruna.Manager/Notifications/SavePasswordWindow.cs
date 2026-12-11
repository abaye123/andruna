using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Sysd;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.Graphics;
using Windows.System;

namespace Andruna.Manager.Notifications;

/// <summary>
/// The question to save a password (ADR 0208), in a corner of the app's
/// window and on top of it, without taking the foreground: the app goes on
/// after the sign-in. Closing it is "not now"; the password is not shown.
/// </summary>
internal sealed class SavePasswordWindow : Window
{
    private const int Width = 360;
    private const int Margin = 16;
    private readonly DialogSession _session;
    private bool _rendered;

    public SavePasswordWindow(DialogSession session, SavePasswordPrompt prompt)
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
            Padding = new Thickness(20, 12, 20, 20),
            Spacing = 12,
            FlowDirection = App.FlowDirection,
            RequestedTheme = DialogTheme.Current,
        };
        root.Children.Add(new TextBlock
        {
            Text = prompt.Question,
            Style = (Style)Application.Current.Resources["BodyStrongTextBlockStyle"],
            TextWrapping = TextWrapping.Wrap,
        });
        if (prompt.User.Length > 0)
        {
            var user = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
            user.Children.Add(new FontIcon { Glyph = "", FontSize = 14 });
            user.Children.Add(new TextBlock
            {
                Text = prompt.User,
                TextTrimming = TextTrimming.CharacterEllipsis,
                TextReadingOrder = TextReadingOrder.DetectFromContent,
                MaxWidth = Width - 70,
            });
            root.Children.Add(user);
        }

        root.Children.Add(new TextBlock { Text = prompt.Note, TextWrapping = TextWrapping.Wrap, Opacity = 0.8 });
        var buttons = new StackPanel { Spacing = 8 };
        foreach (var b in prompt.Buttons)
        {
            var button = new Button { Content = b.Text, HorizontalAlignment = HorizontalAlignment.Stretch, Padding = new Thickness(12, 7, 12, 7) };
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
        NativeWindow.PlaceInCorner(this, (int)(Width * scale), (int)(330 * scale), (int)(Margin * scale), App.IsRightToLeft);
        root.Loaded += (_, _) => FitHeight(root, scale);
        Closed += (_, _) => _session.Finish(DialogChoice.Dismissed);
        CompositionTarget.Rendering += OnRendering;
#if DEBUG
        DebugSnapshot.ScheduleIfRequested(root, "ANDRUNA_MANAGER_SNAPSHOT_DIALOG");
#endif
    }

    private void Answer(ushort choice)
    {
        NativeWindow.PassForeground();
        _session.Finish(choice);
        Close();
    }

    private void FitHeight(FrameworkElement root, double scale)
    {
        root.Measure(new Windows.Foundation.Size(AppWindow.ClientSize.Width / scale, double.PositiveInfinity));
        var want = (int)Math.Ceiling(root.DesiredSize.Height * scale);
        var frame = AppWindow.Size.Height - AppWindow.ClientSize.Height;
        AppWindow.Resize(new SizeInt32(AppWindow.Size.Width, want + frame));
    }

    private void OnRendering(object? sender, object e)
    {
        if (_rendered)
        {
            return;
        }

        _rendered = true;
        CompositionTarget.Rendering -= OnRendering;
        DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
        {
            // Closed already: there is no window to raise.
            if (!_session.IsFinished)
            {
                NativeWindow.RaiseInactive(this);
            }

            _session.ReportShown();
        });
    }
}
