using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Navigation;

namespace Andruna.Manager.Pages;

/// <summary>The Google page (M-4): what runs (the user's choice), the account, and what no tier offers.</summary>
public sealed partial class GooglePage : Page
{
    private CancellationTokenSource? _watch;
    private Window? _watchedWindow;

    public GooglePage()
    {
        // Commands go over the manager's kept connection; the long poll has a
        // connection of its own, dropped when the watch is cancelled.
        Vm = new GoogleViewModel(
            (IGoogleAccountClient)App.Service.Client,
            new SysdClient(App.PipeName),
            Loc.Strings,
            App.Launcher,
            App.Service,
            App.Service.Client);
        InitializeComponent();

        // The page stays current while it is shown, and only then.
        Loaded += (_, _) => StartWatch();
        Unloaded += (_, _) => StopWatch();
    }

    public GoogleViewModel Vm { get; }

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
        // long poll would keep a connection to sysd after the window is gone.
        _watchedWindow = App.MainWindow;
        if (_watchedWindow is not null)
        {
            _watchedWindow.Closed += OnWindowClosed;
        }

        try
        {
            await Vm.WatchAsync(watch.Token);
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

    private async void OnSignInClick(object sender, RoutedEventArgs e) => await Vm.SignInAsync();

    private async void OnCancelSignInClick(object sender, RoutedEventArgs e) => await Vm.CancelSignInAsync();

    private void OnOtherServicesClick(object sender, RoutedEventArgs e)
    {
        if (Vm.OtherServicesPackage is { } package)
        {
            App.MainWindow?.OpenApp(package);
        }
    }

    private void OnOpenMicroGClick(object sender, RoutedEventArgs e) => Vm.OpenMicroGSettings();

    // Also raised when sysd's answer checks the button; the view model then
    // has nothing to change.
    private async void OnMicroGChecked(object sender, RoutedEventArgs e) => await Vm.SetTierAsync(GoogleTier.MicroG);

    private async void OnNoneChecked(object sender, RoutedEventArgs e) => await Vm.SetTierAsync(GoogleTier.None);

    private async void OnSignOutClick(object sender, RoutedEventArgs e)
    {
        var dialog = new ContentDialog
        {
            Title = Loc.Get("GoogleSignOutConfirmTitle"),
            Content = Ui.Paragraph(Loc.Get("GoogleSignOutConfirmMessage")),
            PrimaryButtonText = Loc.Get("GoogleSignOutButton"),
            CloseButtonText = Loc.Get("DialogCancel"),
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = XamlRoot,
            FlowDirection = App.FlowDirection,
            RequestedTheme = ActualTheme,
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            await Vm.SignOutAsync();
        }
    }
}
