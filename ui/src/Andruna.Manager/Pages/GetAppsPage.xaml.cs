using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Updates;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Navigation;

namespace Andruna.Manager.Pages;

/// <summary>Where to get apps (ADR 0244), opened from the library.</summary>
public sealed partial class GetAppsPage : Page
{
    // Made at the first download; one for the manager's life, as HttpClient wants.
    private static readonly Lazy<HttpClient> Http = new(UpdateHttp.NewHttpClient);

    public GetAppsPage()
    {
        Vm = new GetAppsViewModel(
            new AuroraStore(Http.Value),
            App.Service,
            Loc.Strings,
            App.Launcher,
            (path, app) => InstallDialog.ShowAsync(XamlRoot, new[] { path }, ActualTheme, app));
        InitializeComponent();
        Breadcrumb.ItemsSource = new[] { Loc.Get("LibraryTitle"), Loc.Get("GetAppsTitle") };
    }

    public GetAppsViewModel Vm { get; }

    protected override async void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        await Vm.LoadAsync();
    }

    protected override void OnNavigatedFrom(NavigationEventArgs e)
    {
        Vm.Cancel();
        base.OnNavigatedFrom(e);
    }

    private async void OnAuroraClick(object sender, RoutedEventArgs e) => await Vm.AuroraAsync();

    private void OnCancelClick(object sender, RoutedEventArgs e) => Vm.Cancel();

    private void GoBack()
    {
        if (Frame.CanGoBack)
        {
            Frame.GoBack();
        }
        else
        {
            Frame.Navigate(typeof(LibraryPage));
        }
    }

    private void OnBreadcrumbItemClicked(BreadcrumbBar sender, BreadcrumbBarItemClickedEventArgs args)
    {
        if (args.Index == 0)
        {
            GoBack();
        }
    }

    private void OnBackAccelerator(KeyboardAccelerator sender, KeyboardAcceleratorInvokedEventArgs args)
    {
        args.Handled = true;
        GoBack();
    }
}
