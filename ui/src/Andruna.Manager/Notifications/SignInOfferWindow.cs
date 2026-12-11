using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Localization;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.Graphics;

namespace Andruna.Manager.Notifications;

/// <summary>
/// The saved sign-ins of an app under its sign-in field (ADR 0208): user
/// names only, at the place sysd found for it. The app keeps the foreground
/// and the keyboard; the list goes when the user types, leaves the field or
/// closes it. The app does not draw it and does not learn what is in it.
/// </summary>
internal sealed class SignInOfferWindow : Window
{
    private readonly DialogSession _session;
    private bool _rendered;

    public SignInOfferWindow(DialogSession session, DialogBody.SignInOffer offer)
    {
        _session = session;
        Title = Loc.Get("SignInOfferTitle");
        SystemBackdrop = new DesktopAcrylicBackdrop();
        if (AppWindow.Presenter is OverlappedPresenter p)
        {
            p.IsMaximizable = false;
            p.IsMinimizable = false;
            p.IsResizable = false;
            p.SetBorderAndTitleBar(hasBorder: true, hasTitleBar: false);
        }

        NativeWindow.MarkSignInList(this);

        var root = new Grid
        {
            Padding = new Thickness(4, 2, 4, 4),
            FlowDirection = offer.RightToLeft ? FlowDirection.RightToLeft : FlowDirection.LeftToRight,
            RequestedTheme = DialogTheme.Current,
        };
        root.RowDefinitions.Add(new RowDefinition { Height = new GridLength(36) });
        root.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });

        // Whose list this is: an app could draw one like it.
        var heading = new Grid { Padding = new Thickness(12, 0, 0, 0) };
        heading.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        heading.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        heading.Children.Add(new TextBlock
        {
            Text = Title,
            Style = (Style)Application.Current.Resources["CaptionTextBlockStyle"],
            Opacity = 0.8,
            VerticalAlignment = VerticalAlignment.Center,
            TextTrimming = TextTrimming.CharacterEllipsis,
        });
        var close = new Button
        {
            Content = new FontIcon { Glyph = "", FontSize = 10 },
            Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent),
            BorderThickness = new Thickness(0),
            Width = 32,
            Height = 28,
            Padding = new Thickness(0),
            AllowFocusOnInteraction = false,
        };
        AutomationProperties.SetName(close, Loc.Get("SignInOfferClose"));
        close.Click += (_, _) => Finish(DialogChoice.Dismissed);
        Grid.SetColumn(close, 1);
        heading.Children.Add(close);
        root.Children.Add(heading);

        var rows = new StackPanel();
        for (var i = 0; i < offer.Users.Count; i++)
        {
            var choice = DialogChoice.SignIn(i);
            var row = Row(offer.Users[i]);
            row.Click += (_, _) => Finish(choice);
            rows.Children.Add(row);
        }

        var list = new ScrollViewer { Content = rows };
        Grid.SetRow(list, 1);
        root.Children.Add(list);
        Content = root;

        AppWindow.MoveAndResize(new RectInt32(offer.Left, offer.Top, (int)offer.Width, (int)offer.Height));
        Closed += (_, _) => _session.Finish(DialogChoice.Dismissed);
        CompositionTarget.Rendering += OnRendering;
#if DEBUG
        DebugSnapshot.ScheduleIfRequested(root, "ANDRUNA_MANAGER_SNAPSHOT_DIALOG");
#endif
    }

    private static Button Row(string user)
    {
        var line = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 12 };
        line.Children.Add(new FontIcon { Glyph = "", FontSize = 16 });
        line.Children.Add(new TextBlock
        {
            Text = user.Length > 0 ? user : Loc.Get("PasswordsNoUser"),
            TextTrimming = TextTrimming.CharacterEllipsis,
            TextReadingOrder = TextReadingOrder.DetectFromContent,
            VerticalAlignment = VerticalAlignment.Center,
        });
        return new Button
        {
            Content = line,
            Height = 48,
            HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Left,
            Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent),
            BorderThickness = new Thickness(0),
            Padding = new Thickness(12, 0, 12, 0),

            // The app's field keeps the keyboard.
            AllowFocusOnInteraction = false,
        };
    }

    private void Finish(ushort choice)
    {
        // Windows Hello's dialog, or the app again, comes to the front.
        NativeWindow.PassForeground();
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
