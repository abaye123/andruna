using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Events;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Localization;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.Graphics;

namespace Andruna.Manager.Notifications;

/// <summary>
/// Shows crash dialogs for AppCrashed events, one per crash, at most a few
/// at a time: only for a sysd without the dialog queue (the dialog queue
/// opens them through <see cref="DialogPresenter"/>).
/// </summary>
internal sealed class CrashPresenter(DispatcherQueue dispatcher) : ICrashPresenter
{
    private const int MaxOpen = 3;
    private static int _open;

    /// <summary>True while any crash dialog is open (the process then stays).</summary>
    public static bool AnyShowing => Volatile.Read(ref _open) > 0;

    public bool IsShowing => AnyShowing;

    public void ShowCrash(CrashReport report) => dispatcher.TryEnqueue(() =>
    {
        if (_open >= MaxOpen)
        {
            return;
        }

        Interlocked.Increment(ref _open);
        var window = new CrashWindow(report);
        window.Closed += (_, _) =>
        {
            Interlocked.Decrement(ref _open);
            App.Instance?.ExitIfIdle();
        };
        window.Activate();
    });
}

/// <summary>
/// The crash dialog (P-23): which app stopped, why in plain language, and
/// what the user can do: open it again, send a report (the report page,
/// with that crash), look into it with an AI agent of their own (the same
/// page, ADR 0280), or close. An app that ended itself
/// at once or was not started gets the same window, which then says so (ADR 0190). From sysd's dialog
/// queue it reports its first frame and the choice through its session.
/// </summary>
internal sealed class CrashWindow : Window
{
    private bool _rendered;

    public CrashWindow(CrashReport report, DialogSession? session = null)
    {
        Title = Loc.Get("CrashWindowTitle");
        SystemBackdrop = new MicaBackdrop();
        AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "Andruna.ico"));
        if (App.IsRightToLeft)
        {
            NativeWindow.SetRightToLeftLayout(this);
        }

        var scale = NativeWindow.GetScale(this);
        NativeWindow.CenterOverForeground(this, (int)(560 * scale), (int)((report.GoogleHint is null ? 300 : 440) * scale));
        if (AppWindow.Presenter is OverlappedPresenter p)
        {
            p.IsMaximizable = false;
            p.IsMinimizable = false;
            p.IsResizable = false;
        }

        var reopen = new Button { Content = Loc.Get("CrashReopen"), Style = (Style)Application.Current.Resources["AccentButtonStyle"] };
        reopen.Click += (_, _) =>
        {
            session?.Finish(DialogChoice.CrashOpenAgain);
            App.Launcher.TryOpen(report.Package, null, out _);
            Close();
        };
        // Send report: the report page opens with this crash (ADR 0261), for
        // an agent with the dialog that makes its folder (ADR 0280).
        var sendButton = new Button { Content = Loc.Get("SendReportButton") };
        sendButton.Click += (_, _) => OpenReport(agent: false);
        var agentButton = new Button { Content = Loc.Get("AgentButton") };
        agentButton.Click += (_, _) => OpenReport(agent: true);
        void OpenReport(bool agent)
        {
            session?.Finish(DialogChoice.CrashReport);
            App.Instance?.Show(new LaunchRequest("report", report.Package)
            {
                CrashSummary = $"{report.Title}\n{report.Reason}",
                CrashExitCode = report.ExitCode,
                CrashReason = report.Reason,
                CrashClosed = report.Closed,
                CrashDetails = report.Details,
                Agent = agent,
            });
            Close();
        }

        var close = new Button { Content = Loc.Get("CrashClose") };
        close.Click += (_, _) =>
        {
            session?.Finish(DialogChoice.CrashClose);
            Close();
        };
        if (session is not null)
        {
            Closed += (_, _) => session.Finish(DialogChoice.Dismissed);
            Microsoft.UI.Xaml.Media.CompositionTarget.Rendering += OnRendering;
            void OnRendering(object? sender, object e)
            {
                if (_rendered)
                {
                    return;
                }

                _rendered = true;
                Microsoft.UI.Xaml.Media.CompositionTarget.Rendering -= OnRendering;
                DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, session.ReportShown);
            }
        }

        var root = new Grid
        {
            Padding = new Thickness(24),
            RowSpacing = 12,
            FlowDirection = App.FlowDirection,
            RequestedTheme = DialogTheme.Current,
        };
        root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        root.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
        root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });

        var header = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 12 };
        header.Children.Add(new FontIcon { Glyph = "", FontSize = 28, Foreground = (Brush)Application.Current.Resources[report.Closed ? "SystemFillColorCautionBrush" : "SystemFillColorCriticalBrush"] });
        header.Children.Add(new TextBlock
        {
            Text = report.Title,
            Style = (Style)Application.Current.Resources["SubtitleTextBlockStyle"],
            TextWrapping = TextWrapping.Wrap,
            VerticalAlignment = VerticalAlignment.Center,
        });
        root.Children.Add(header);

        var body = new StackPanel { Spacing = 8 };
        body.Children.Add(new TextBlock { Text = report.Explanation, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true });
        body.Children.Add(new TextBlock
        {
            // A report cannot fix Google's own services: the hint takes its place.
            Text = report.GoogleHint ?? Loc.Get("CrashHint"),
            TextWrapping = TextWrapping.Wrap,
            Opacity = report.GoogleHint is null ? 0.75 : 1,
            Style = (Style)Application.Current.Resources[report.GoogleHint is null ? "CaptionTextBlockStyle" : "BodyTextBlockStyle"],
        });
        if (report.GoogleHint is not null)
        {
            var google = new HyperlinkButton { Content = Loc.Get("GoogleOwnButton") };
            google.Click += (_, _) =>
            {
                session?.Finish(DialogChoice.CrashClose);
                App.Instance?.Show(new LaunchRequest("google"));
                Close();
            };
            Pages.AutomationHelpers.SetId(google, "CrashGoogle");
            body.Children.Add(google);
        }

        Grid.SetRow(body, 1);
        root.Children.Add(body);

        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8, HorizontalAlignment = HorizontalAlignment.Right };
        buttons.Children.Add(reopen);
        buttons.Children.Add(sendButton);
        buttons.Children.Add(agentButton);
        buttons.Children.Add(close);
        Pages.AutomationHelpers.SetId(reopen, "CrashReopen");
        Pages.AutomationHelpers.SetId(sendButton, "CrashSend");
        Pages.AutomationHelpers.SetId(agentButton, "CrashAgent");
        Pages.AutomationHelpers.SetId(close, "CrashClose");
        Grid.SetRow(buttons, 2);
        root.Children.Add(buttons);

        Content = root;
#if DEBUG
        DebugSnapshot.ScheduleIfRequested(root, "ANDRUNA_MANAGER_SNAPSHOT_CRASH");
#endif
    }
}
