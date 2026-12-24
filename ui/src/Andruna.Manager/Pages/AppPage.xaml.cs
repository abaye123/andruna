using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Navigation;

namespace Andruna.Manager.Pages;

/// <summary>The page of one installed app; the navigation parameter is the <see cref="LaunchRequest"/> that names it.</summary>
public sealed partial class AppPage : Page
{
    public AppPage()
    {
        InitializeComponent();
    }

    public AppPageViewModel Vm { get; private set; } = null!;

    protected override async void OnNavigatedTo(NavigationEventArgs e)
    {
        var request = e.Parameter as LaunchRequest;
        Vm = new AppPageViewModel(request?.Package ?? string.Empty, App.Service, Loc.Strings, App.AppPageServices);
        // The result of an action (cleared, uninstalled) shows at the top of
        // the page: bring it into view, as the button may be far below it.
        Vm.PropertyChanged += (_, a) =>
        {
            if (a.PropertyName == nameof(AppPageViewModel.Notice) && Vm.HasNotice)
            {
                // After the bar opened and was laid out (it may have been closed).
                DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
                {
                    UpdateLayout();
                    NoticeBar.StartBringIntoView(new BringIntoViewOptions { VerticalAlignmentRatio = 0, AnimationDesired = false });
                });
            }
        };
        Bindings.Update();
        base.OnNavigatedTo(e);
        await Vm.LoadAsync();
        // Not again when the user comes back to this page.
        if (request is not { AskUninstall: true } || e.NavigationMode != NavigationMode.New || !Vm.CanUninstall)
        {
            return;
        }

        // The dialog needs the loaded page.
        if (!IsLoaded)
        {
            var loaded = new TaskCompletionSource();
            Loaded += (_, _) => loaded.TrySetResult();
            await loaded.Task;
        }

        if (ReferenceEquals(Frame?.Content, this))
        {
            await AskUninstallAsync();
        }
    }

    private void OnOpenClick(object sender, RoutedEventArgs e) => Vm.Open();

    private void OnPinClick(object sender, RoutedEventArgs e) => Vm.PinToStart();

    private async void OnDesktopClick(object sender, RoutedEventArgs e) => await Vm.ToggleDesktopShortcutAsync();

    private void OnResetWindowSizeClick(object sender, RoutedEventArgs e) => Vm.ResetWindowSize();

    private void OnResetJoystickClick(object sender, RoutedEventArgs e) => Vm.ResetJoystickAnchor();

    private async void OnStopClick(object sender, RoutedEventArgs e) => await Vm.StopAsync();

    private void OnClearDefaultsClick(object sender, RoutedEventArgs e) => Vm.ClearDefaults();

    private async void OnInstallerToggled(object sender, RoutedEventArgs e)
    {
        // The binding sets IsOn too: only the user's change goes to sysd.
        if (sender is ToggleSwitch t && t.IsOn != Vm.IsInstalledFromPlay)
        {
            await Vm.SetInstalledFromPlayAsync(t.IsOn);
        }
    }

    private async void OnPermissionToggled(object sender, RoutedEventArgs e)
    {
        // As above: the binding sets IsOn too.
        if (sender is ToggleSwitch { Tag: string name } t && Vm.PermissionToggles.Any(p => p.Name == name && p.IsOn != t.IsOn))
        {
            await Vm.SetPermissionAsync(name, t.IsOn);
        }
    }

    private async void OnProxyChosen(object sender, SelectionChangedEventArgs e)
    {
        // Only the user's choice differs from the state it is bound to.
        if (sender is ComboBox { SelectedIndex: >= 0 } c && c.SelectedIndex != Vm.ProxyIndex)
        {
            await Vm.SetProxyIndexAsync(c.SelectedIndex);
            c.SelectedIndex = Vm.ProxyIndex;
        }
    }

    private async void OnSaveProxyClick(object sender, RoutedEventArgs e) => await Vm.SaveProxyAsync();

    private async void OnAdapterChosen(object sender, SelectionChangedEventArgs e)
    {
        // A new list of adapters clears the choice for a moment.
        if (sender is ComboBox { SelectedIndex: >= 0 } c && c.SelectedIndex != Vm.AdapterIndex)
        {
            await Vm.SetAdapterIndexAsync(c.SelectedIndex);
            c.SelectedIndex = Vm.AdapterIndex;
        }
    }

    private async void OnFallBackClick(object sender, RoutedEventArgs e)
    {
        if (sender is CheckBox c)
        {
            await Vm.SetFallsBackAsync(c.IsChecked == true);
            c.IsChecked = Vm.FallsBack;
        }
    }

    private async void OnCheckSites(object sender, RoutedEventArgs e) => await Vm.CheckSitesAsync();

    private async void OnSitesToggled(object sender, RoutedEventArgs e)
    {
        // Only the user's flip differs from the state it is bound to.
        if (sender is ToggleSwitch t && t.IsOn != Vm.OpensSites)
        {
            await Vm.SetOpensSitesAsync(t.IsOn);
            t.IsOn = Vm.OpensSites;
        }
    }

    private async void OnLinksToggled(object sender, RoutedEventArgs e)
    {
        // As above: the binding sets IsOn too.
        if (sender is ToggleSwitch t && t.IsOn != Vm.OpensLinks)
        {
            await Vm.SetOpensLinksAsync(t.IsOn);
        }
    }

    private async void OnClearCacheClick(object sender, RoutedEventArgs e) => await Vm.ClearAsync(cacheOnly: true);

    private async void OnClearDataClick(object sender, RoutedEventArgs e)
    {
        var dialog = new ContentDialog
        {
            Title = Loc.Format("AppClearDataConfirmTitle", Vm.Title),
            Content = Ui.Paragraph(Loc.Get("AppClearDataConfirmMessage")),
            PrimaryButtonText = Loc.Get("AppClearData"),
            CloseButtonText = Loc.Get("DialogCancel"),
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = XamlRoot,
            FlowDirection = App.FlowDirection,
            RequestedTheme = ActualTheme,
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            await Vm.ClearAsync(cacheOnly: false);
        }
    }

    private async void OnBackUpClick(object sender, RoutedEventArgs e) => await BackUpAsync(restore: false);

    private async void OnRestoreClick(object sender, RoutedEventArgs e) => await BackUpAsync(restore: true);

    private Task BackUpAsync(bool restore) =>
        Vm.BackUpAsync(() => BackupDialog.ShowAsync(Vm.Backup(restore), XamlRoot, ActualTheme));

    private void OnChooseLocationClick(object sender, RoutedEventArgs e)
    {
        var button = (Button)sender;
        button.IsEnabled = false;
        var picker = new Notifications.LocationPickerWindow(Vm.Title, Vm.ReadLocationAsync(), async (location, allApps) =>
        {
            button.IsEnabled = true;
            if (location is not null)
            {
                await Vm.SetLocationAsync(allApps, location);
            }
        });
        picker.Activate();
    }

    private async void OnRemoveAppLocationClick(object sender, RoutedEventArgs e) => await Vm.SetLocationAsync(false, null);

    private async void OnRemoveAllLocationClick(object sender, RoutedEventArgs e) => await Vm.SetLocationAsync(true, null);

    private void OnReportClick(object sender, RoutedEventArgs e) =>
        App.MainWindow?.Open(new LaunchRequest("report", Vm.PackageName));

    private void OnDiagnosticsClick(object sender, RoutedEventArgs e) =>
        App.MainWindow?.Open(new LaunchRequest("diagnostics", Vm.PackageName));

    private async void OnUninstallClick(object sender, RoutedEventArgs e) => await AskUninstallAsync();

    private async Task AskUninstallAsync()
    {
        var keep = new CheckBox { Content = Loc.Get("AppUninstallKeepData"), IsChecked = false };
        var body = new StackPanel { Spacing = 12 };
        body.Children.Add(Ui.Paragraph(Loc.Get("AppUninstallConfirmMessage")));
        body.Children.Add(keep);

        // They stay otherwise, so that installing the app again finds them.
        var saved = await Vm.SavedPasswordsAsync();
        var passwords = new CheckBox { Content = Loc.Get("AppUninstallDeletePasswords"), IsChecked = false };
        if (saved.Count > 0)
        {
            body.Children.Add(passwords);
        }

        var dialog = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Title = Loc.Format("AppUninstallConfirmTitle", Vm.Title),
            Content = body,
            PrimaryButtonText = Loc.Get("AppUninstallButton"),
            CloseButtonText = Loc.Get("DialogCancel"),
            DefaultButton = ContentDialogButton.Close,
            FlowDirection = App.FlowDirection,
            RequestedTheme = ActualTheme,
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            await Vm.UninstallAsync(keep.IsChecked == true, passwords.IsChecked == true ? saved : null);
        }
    }
}
