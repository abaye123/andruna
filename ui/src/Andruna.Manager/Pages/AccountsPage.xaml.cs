using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Navigation;

namespace Andruna.Manager.Pages;

/// <summary>The accounts of the user's apps and the Google account, opened from Settings.</summary>
public sealed partial class AccountsPage : Page
{
    public AccountsPage()
    {
        Vm = new AccountsViewModel((IAccountClient)App.Service.Client, Loc.Strings, App.Language, () => App.Service.Host.IsInstalled);
        InitializeComponent();
        Breadcrumb.ItemsSource = new[] { Loc.Get("SettingsTitle"), Loc.Get("AccountsTitle") };
    }

    public AccountsViewModel Vm { get; }

    protected override async void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        await Vm.LoadAsync();
    }

    private async void OnRemoveClick(object sender, RoutedEventArgs e)
    {
        if (sender is not FrameworkElement { Tag: AccountRow row })
        {
            return;
        }

        var dialog = new ContentDialog
        {
            XamlRoot = XamlRoot,
            FlowDirection = FlowDirection,
            RequestedTheme = ActualTheme,
            Title = Loc.Get("AccountsRemoveTitle"),
            Content = Ui.Paragraph(Vm.RemovalText(row)),
            PrimaryButtonText = Loc.Get("AccountsRemove"),
            CloseButtonText = Loc.Get("DialogCancel"),
            DefaultButton = ContentDialogButton.Close,
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            await Vm.RemoveAsync(row);
        }
    }

    private async void OnHideClick(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { Tag: AccountViewer viewer })
        {
            await Vm.HideAsync(viewer);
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
