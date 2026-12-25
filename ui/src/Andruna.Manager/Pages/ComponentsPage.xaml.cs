using Andruna.Manager.Core.Components;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.Updates;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Navigation;

namespace Andruna.Manager.Pages;

/// <summary>Extra components (ADR 0286). The list is asked for when the page is opened, and not before.</summary>
public sealed partial class ComponentsPage : Page
{
    // One for the manager's life: it holds the components' folder.
    private static readonly Lazy<ComponentsViewModel> Shared = new(NewViewModel);

    public ComponentsPage()
    {
        InitializeComponent();
    }

    public ComponentsViewModel Vm => Shared.Value;

    private static ComponentsViewModel NewViewModel()
    {
        var source = DebugOverrides.ComponentSource;
        var options = new ComponentOptions(source, new ComponentFolder(Path.Combine(App.Paths.Root, "components")), App.Identity.Version)
        {
            InstalledApks = App.Paths.InstalledApks,
        };
        var service = new ComponentService(options, new UpdateHttp(UpdateHttp.NewHttpClient()), App.Service.Client, InstallAppAsync);
        return new ComponentsViewModel(service, App.Service, Loc.Strings, App.Language, source.Catalogue is not null);
    }

    /// <summary>The usual install dialog, over the window; without a window nothing is installed.</summary>
    private static async Task<InstallOutcome?> InstallAppAsync(IReadOnlyList<string> files, ExpectedApp app) =>
        App.MainWindow?.Content is FrameworkElement { XamlRoot: { } root } content
            ? await InstallDialog.ShowAsync(root, files, content.ActualTheme, app)
            : null;

    protected override async void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        await Vm.LoadAsync();
    }

    protected override void OnNavigatedFrom(NavigationEventArgs e)
    {
        Vm.Stop();
        base.OnNavigatedFrom(e);
    }

    private static ComponentItem Item(object sender) => (ComponentItem)((FrameworkElement)sender).Tag;

    private async void OnRetryClick(object sender, RoutedEventArgs e) => await Vm.LoadAsync();

    private async void OnInstallClick(object sender, RoutedEventArgs e) => await Vm.InstallAsync(Item(sender));

    private void OnCancelClick(object sender, RoutedEventArgs e) => Vm.Stop();

    private async void OnDiscardClick(object sender, RoutedEventArgs e) => await Vm.DiscardAsync(Item(sender));

    private async void OnRemoveClick(object sender, RoutedEventArgs e)
    {
        var item = Item(sender);
        var dialog = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Title = Loc.Format("ComponentsRemoveTitle", item.Name),
            Content = Ui.Paragraph(Vm.RemovalText(item)),
            PrimaryButtonText = Loc.Get("ComponentsRemove"),
            CloseButtonText = Loc.Get("DialogCancel"),
            DefaultButton = ContentDialogButton.Close,
            FlowDirection = App.FlowDirection,
            RequestedTheme = ActualTheme,
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            await Vm.RemoveAsync(item);
        }
    }

    private void OnGetAppsClick(object sender, RoutedEventArgs e) => Frame.Navigate(typeof(GetAppsPage));
}
