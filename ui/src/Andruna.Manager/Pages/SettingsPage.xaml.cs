using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Navigation;

namespace Andruna.Manager.Pages;

public sealed partial class SettingsPage : Page
{
    private CancellationTokenSource? _watch;
    private Window? _watchedWindow;

    public SettingsPage()
    {
        Vm = new SettingsViewModel(
            App.SettingsStore,
            App.SettingsStore.Load(),
            App.StartupSettings.Language,
            App.Identity,
            App.Service,
            Loc.Strings,
            new WindowSizeStore(App.Paths.System),
            new CameraSettingsStore(App.Paths.System),
            new AlarmSettingsStore(App.Paths.System),
            new GraphicsSettingsStore(App.Paths.System));
        Vm.ThemeChanged += (_, theme) => App.MainWindow?.ApplyTheme(theme);
        Vm.UpdatesChanged += (_, settings) => App.Updates?.Follow(settings);
        Vm.FollowedReportsChanged += (_, on) => App.Reports?.SetChecking(on);
        InitializeComponent();

        // The service state stays current while the page is shown, and only then.
        Loaded += (_, _) => StartWatch();
        Unloaded += (_, _) => StopWatch();
    }

    /// <summary>The navigation parameter that scrolls to the updates.</summary>
    public const string UpdatesSection = "updates";

    public SettingsViewModel Vm { get; }

    /// <summary>The updater's state (ADR 0193), or null in a copy that does not update itself.</summary>
    public UpdateViewModel? Updates { get; } = App.Updates?.Vm;

    public bool HasUpdates => Updates is not null;

    /// <summary>Without a report service there is nothing to follow.</summary>
    public bool HasReports => App.Reports is not null;

    protected override void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        if (e.Parameter is UpdatesSection)
        {
            if (IsLoaded)
            {
                ShowUpdates();
            }
            else
            {
                Loaded += (_, _) => ShowUpdates();
            }
        }
    }

    private void ShowUpdates() => UpdatesPanel.StartBringIntoView(new BringIntoViewOptions { VerticalAlignmentRatio = 0, AnimationDesired = false });

    protected override void OnNavigatedFrom(NavigationEventArgs e)
    {
        StopWatch();
        base.OnNavigatedFrom(e);
    }

    private async void StartWatch()
    {
        StopWatch();
        var watch = new CancellationTokenSource();
        _watch = watch;

        // A closed window does not always unload its page; without this the
        // probes would keep sysd running after the window is gone.
        _watchedWindow = App.MainWindow;
        if (_watchedWindow is not null)
        {
            _watchedWindow.Closed += OnWindowClosed;
        }

        try
        {
            await Vm.WatchServiceAsync(SettingsViewModel.ServiceWatchInterval, watch.Token);
        }
        finally
        {
            watch.Dispose();
        }
    }

    private void StopWatch()
    {
        if (_watchedWindow is not null)
        {
            _watchedWindow.Closed -= OnWindowClosed;
            _watchedWindow = null;
        }

        _watch?.Cancel();
        _watch = null;
    }

    private void OnWindowClosed(object sender, WindowEventArgs args) => StopWatch();

    /// <summary>The updater's calls wait for files and the network: never on the window's thread.</summary>
    private static void RunUpdater(Func<Core.Updates.UpdateService, Task> act)
    {
        if (App.Updates?.Service is { } service)
        {
            _ = Task.Run(() => act(service));
        }
    }

    private void OnUpdateCheckClick(object sender, RoutedEventArgs e) => RunUpdater(u => u.CheckNowAsync());

    /// <summary>The question again: agreeing to a download is always given there.</summary>
    private void OnUpdateDetailsClick(object sender, RoutedEventArgs e)
    {
        if (Updates?.Offer is { } release)
        {
            App.Updates?.AskDownload(release);
        }
    }

    private void OnUpdatePauseClick(object sender, RoutedEventArgs e) => RunUpdater(u => u.PauseAsync());

    private void OnUpdateResumeClick(object sender, RoutedEventArgs e) => RunUpdater(u => u.ResumeAsync());

    private void OnUpdateResumeMeteredClick(object sender, RoutedEventArgs e) => RunUpdater(u => u.ResumeAsync(allowMetered: true));

    private void OnUpdateCancelClick(object sender, RoutedEventArgs e) => RunUpdater(u => u.CancelAsync());

    private void OnUpdateNowClick(object sender, RoutedEventArgs e) => App.Updates?.InstallNow();

    private void OnUpdateAtCloseClick(object sender, RoutedEventArgs e) => RunUpdater(u => u.InstallAtCloseAsync(true));

    private void OnUpdateNotAtCloseClick(object sender, RoutedEventArgs e) => RunUpdater(u => u.InstallAtCloseAsync(false));

    private void OnRestartClick(object sender, RoutedEventArgs e) => App.Restart();

    private void OnAccountsClick(object sender, RoutedEventArgs e) => Frame.Navigate(typeof(AccountsPage));

    private void OnSpecialAccessClick(object sender, RoutedEventArgs e) => Frame.Navigate(typeof(SpecialAccessPage));

    private void OnNoticesClick(object sender, RoutedEventArgs e) => Frame.Navigate(typeof(NoticesPage));

    private void OnTermsClick(object sender, RoutedEventArgs e) => Frame.Navigate(
        typeof(NoticesPage),
        new TextDocument(Core.ViewModels.NoticesViewModel.TermsFile(AppContext.BaseDirectory, App.Language), "TermsTitle"));
}
