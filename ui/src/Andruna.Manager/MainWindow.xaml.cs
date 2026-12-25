using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Localization;
using Andruna.Manager.Pages;
using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Navigation;
using Windows.Graphics;
using Windows.UI;

namespace Andruna.Manager;

public sealed partial class MainWindow : Window
{
    private bool _syncingSelection;

    public MainWindow(LaunchRequest start)
    {
        InitializeComponent();

        Title = Loc.Get("AppTitle");
        Root.FlowDirection = App.FlowDirection;
        if (App.IsRightToLeft)
        {
            NativeWindow.SetRightToLeftLayout(this);
        }

        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);
        AppWindow.TitleBar.PreferredHeightOption = TitleBarHeightOption.Tall;
        AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "Andruna.ico"));

        var scale = NativeWindow.GetScale(this);
        var width = 1080;
        var height = 720;
#if DEBUG
        // Screenshots of a narrow window (tests/Andruna.Manager.Tests/Screenshots.cs).
        if (int.TryParse(Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_DEBUG_WIDTH"), out var w) && w >= 640)
        {
            width = w;
        }

        if (int.TryParse(Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_DEBUG_HEIGHT"), out var h) && h >= 480)
        {
            height = h;
        }
#endif
        AppWindow.Resize(new SizeInt32((int)(width * scale), (int)(height * scale)));
        if (AppWindow.Presenter is OverlappedPresenter presenter)
        {
            presenter.PreferredMinimumWidth = (int)(640 * scale);
            presenter.PreferredMinimumHeight = (int)(480 * scale);
        }

        NativeWindow.MarkMainWindow(this);
        ApplyTheme(App.StartupSettings.Theme);
        Root.ActualThemeChanged += (_, _) => UpdateCaptionButtonColors();

        Open(start);

#if DEBUG
        DebugSnapshot.ScheduleIfRequested(Root);
        DebugSnapshot.WatchIfRequested(Root);
#endif
    }

    /// <summary>The updater's state, or null in a copy that does not update itself.</summary>
    public Core.ViewModels.UpdateViewModel? Updates => App.Updates?.Vm;

    /// <summary>What changed in the followed reports (ADR 0266), or null without a report worker.</summary>
    public Core.ViewModels.ReportNewsViewModel? News => App.Reports?.News;

    public bool HasReports => App.Reports is not null;

    private void OnReportNoticeClosed(InfoBar sender, object args) => News?.Dismiss();

    private void OnReportNoticeOpen(object sender, RoutedEventArgs e)
    {
        var target = News?.Target;
        News?.Dismiss();
        if (target is { } number)
        {
            OpenReport(number);
        }
        else
        {
            Navigate(typeof(ReportCenterPage), Core.ViewModels.IssueFilter.Followed);
        }
    }

    /// <summary>Opens one report in the report center.</summary>
    public void OpenReport(int number) => Navigate(typeof(ReportIssuePage), number);

    public InfoBarSeverity NoticeSeverity(bool failed) => failed ? InfoBarSeverity.Error : InfoBarSeverity.Success;

    private void OnUpdateNoticeClosed(InfoBar sender, InfoBarClosedEventArgs args)
    {
        if (args.Reason == InfoBarCloseReason.CloseButton && App.Updates is { } updates)
        {
            _ = Task.Run(updates.Service.DismissNoticeAsync);
        }
    }

    /// <summary>Shows the page a launch request names.</summary>
    public void Open(LaunchRequest request)
    {
        switch (request.Page)
        {
            case "settings":
                Nav.SelectedItem = SettingsItem;
                break;
            case "updates":
                Navigate(typeof(SettingsPage), SettingsPage.UpdatesSection);
                break;
            case "google":
                Nav.SelectedItem = GoogleItem;
                break;
            case "passwords":
                Nav.SelectedItem = PasswordsItem;
                break;
            case "components":
                Nav.SelectedItem = ComponentsItem;
                break;
            case "get-apps":
                Nav.SelectedItem = LibraryItem;
                Navigate(typeof(GetAppsPage), null);
                break;
            case "special-access":
                Nav.SelectedItem = SettingsItem;
                Navigate(typeof(SpecialAccessPage), null);
                break;
            case "accounts":
                Nav.SelectedItem = SettingsItem;
                Navigate(typeof(AccountsPage), null);
                break;
            case "notices":
                Nav.SelectedItem = SettingsItem;
                Navigate(typeof(NoticesPage), null);
                break;
            case "diagnostics":
                Navigate(typeof(DiagnosticsPage), request.Package ?? string.Empty);
                break;
            case "report":
                Navigate(
                    typeof(ReportPage),
                    new ReportRequest(
                        request.Package,
                        request.CrashSummary is { } crash
                            ? new CrashToReport(crash, request.CrashExitCode, request.CrashReason, request.CrashClosed, request.CrashDetails)
                            : null,
                        request.Capture,
                        request.Suggestion,
                        request.Agent));
                break;
            case "reports" when HasReports:
                Navigate(typeof(ReportCenterPage), null);
                break;
            case "app" when request.Package is not null:
                if (ContentFrame.Content is null)
                {
                    Navigate(typeof(LibraryPage), null);
                }

                Navigate(typeof(AppPage), request);
                break;
            default:
                if (ContentFrame.Content is null || request.InstallFile is null)
                {
                    Nav.SelectedItem = LibraryItem;
                }

                break;
        }
    }

    /// <summary>Restores and activates the window (a second start of the manager, a crash dialog).</summary>
    public void BringToFront()
    {
        if (AppWindow.Presenter is OverlappedPresenter { State: OverlappedPresenterState.Minimized } p)
        {
            p.Restore();
        }

        Activate();
        NativeWindow.SetForeground(this);
    }

    /// <summary>Opens the install dialog for a package file (file association, drag and drop, picker).</summary>
    public void ShowInstall(string path) => ShowInstall(new[] { path });

    /// <summary>Opens the install dialog for files that make one app (a base APK and its splits).</summary>
    public async void ShowInstall(IReadOnlyList<string> paths)
    {
        if (ContentFrame.Content is null)
        {
            Nav.SelectedItem = LibraryItem;
        }

        // Started with a file (the file association): the dialog needs the loaded window.
        if (Root.XamlRoot is null || !Root.IsLoaded)
        {
            var loaded = new TaskCompletionSource();
            Root.Loaded += (_, _) => loaded.TrySetResult();
            await loaded.Task;
        }

        await InstallDialog.ShowAsync(Root.XamlRoot!, paths, Root.ActualTheme);
        if (ContentFrame.Content is LibraryPage library)
        {
            await library.Vm.RefreshCommand.ExecuteAsync();
        }
    }

    public void ApplyTheme(AppTheme theme)
    {
        Root.RequestedTheme = theme switch
        {
            AppTheme.Light => ElementTheme.Light,
            AppTheme.Dark => ElementTheme.Dark,
            _ => ElementTheme.Default,
        };
        UpdateCaptionButtonColors();
    }

    /// <summary>Opens the page of one installed app.</summary>
    public void OpenApp(string packageName) => Navigate(typeof(AppPage), new LaunchRequest("app", packageName));

    private void Navigate(Type page, object? parameter)
    {
        if (ContentFrame.CurrentSourcePageType != page || parameter is not null)
        {
            ContentFrame.Navigate(page, parameter);
        }
    }

    private void OnNavSelectionChanged(NavigationView sender, NavigationViewSelectionChangedEventArgs args)
    {
        if (_syncingSelection)
        {
            return;
        }

        switch ((args.SelectedItem as NavigationViewItem)?.Tag as string)
        {
            case "library":
                Navigate(typeof(LibraryPage), null);
                break;
            case "settings":
                Navigate(typeof(SettingsPage), null);
                break;
            case "google":
                Navigate(typeof(GooglePage), null);
                break;
            case "passwords":
                Navigate(typeof(PasswordsPage), null);
                break;
            case "components":
                Navigate(typeof(ComponentsPage), null);
                break;
            case "report":
                Navigate(typeof(ReportPage), null);
                break;
            case "reports":
                Navigate(typeof(ReportCenterPage), null);
                break;
            case "diagnostics":
                Navigate(typeof(DiagnosticsPage), null);
                break;
        }
    }

    private async void OnNavItemInvoked(NavigationView sender, NavigationViewItemInvokedEventArgs args)
    {
        if (args.InvokedItemContainer == UpdateItem)
        {
            Navigate(typeof(SettingsPage), SettingsPage.UpdatesSection);
        }
        else if (args.InvokedItemContainer == StarItem)
        {
            // Only the browser is opened; Andruna itself connects to nothing.
            await Windows.System.Launcher.LaunchUriAsync(new Uri(ProjectLinks.RepositoryUrl));
        }
    }

    private void OnNavBackRequested(NavigationView sender, NavigationViewBackRequestedEventArgs args)
    {
        if (ContentFrame.CanGoBack)
        {
            ContentFrame.GoBack();
        }
    }

    private void OnFrameNavigated(object sender, NavigationEventArgs e)
    {
        // Keep the selected menu item in step with the page shown (also after Back).
        _syncingSelection = true;
        Nav.SelectedItem = e.SourcePageType == typeof(SettingsPage) || e.SourcePageType == typeof(NoticesPage) || e.SourcePageType == typeof(SpecialAccessPage) || e.SourcePageType == typeof(AccountsPage) ? SettingsItem
            : e.SourcePageType == typeof(LibraryPage) || e.SourcePageType == typeof(GetAppsPage) ? LibraryItem
            : e.SourcePageType == typeof(DiagnosticsPage) ? DiagnosticsItem
            : e.SourcePageType == typeof(ReportPage) ? ReportItem
            : e.SourcePageType == typeof(ReportCenterPage) || e.SourcePageType == typeof(ReportIssuePage) ? ReportCenterItem
            : e.SourcePageType == typeof(GooglePage) ? GoogleItem
            : e.SourcePageType == typeof(PasswordsPage) ? PasswordsItem
            : e.SourcePageType == typeof(ComponentsPage) ? ComponentsItem
            : null;
        _syncingSelection = false;
    }

    private void UpdateCaptionButtonColors()
    {
        var dark = Root.ActualTheme == ElementTheme.Dark;
        var bar = AppWindow.TitleBar;
        bar.ButtonBackgroundColor = Colors.Transparent;
        bar.ButtonInactiveBackgroundColor = Colors.Transparent;
        bar.ButtonForegroundColor = dark ? Colors.White : Colors.Black;
        bar.ButtonHoverBackgroundColor = dark ? Color.FromArgb(0x15, 0xFF, 0xFF, 0xFF) : Color.FromArgb(0x0F, 0, 0, 0);
        bar.ButtonHoverForegroundColor = dark ? Colors.White : Colors.Black;
        bar.ButtonPressedBackgroundColor = dark ? Color.FromArgb(0x0B, 0xFF, 0xFF, 0xFF) : Color.FromArgb(0x0A, 0, 0, 0);
    }
}
