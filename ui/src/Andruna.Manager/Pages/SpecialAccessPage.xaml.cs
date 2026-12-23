using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Navigation;

namespace Andruna.Manager.Pages;

/// <summary>The special accesses of all apps, opened from Settings.</summary>
public sealed partial class SpecialAccessPage : Page
{
    public SpecialAccessPage()
    {
        Vm = new SpecialAccessViewModel(App.Service, Loc.Strings, App.Language);
        InitializeComponent();
        Breadcrumb.ItemsSource = new[] { Loc.Get("SettingsTitle"), Loc.Get("SpecialAccessTitle") };
    }

    public SpecialAccessViewModel Vm { get; }

    protected override async void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        await Vm.LoadAsync();
    }

    private async void OnToggled(object sender, RoutedEventArgs e)
    {
        // The binding sets IsOn too; the view model ignores what is already so.
        if (sender is ToggleSwitch { Tag: SpecialAccessApp app } t)
        {
            await Vm.SetAsync(app, t.IsOn);
        }
    }

    private void GoBack()
    {
        if (Frame.CanGoBack)
        {
            Frame.GoBack();
        }
        else
        {
            Frame.Navigate(typeof(SettingsPage));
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
