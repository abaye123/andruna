using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Navigation;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage;
using Windows.Storage.Pickers;
using WinRT.Interop;

namespace Andruna.Manager.Pages;

public sealed partial class LibraryPage : Page
{
    public LibraryPage()
    {
        Vm = new LibraryViewModel(App.Service, Loc.Strings, App.Launcher, App.SettingsStore, App.Language);
        InitializeComponent();
        NavigationCacheMode = NavigationCacheMode.Required;
    }

    public LibraryViewModel Vm { get; }

    protected override async void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        await Vm.RefreshCommand.ExecuteAsync();
    }

    private async void OnInstallClick(object sender, RoutedEventArgs e)
    {
        var picker = new FileOpenPicker
        {
            SuggestedStartLocation = PickerLocationId.Downloads,
            ViewMode = PickerViewMode.List,
        };
        foreach (var type in LibraryViewModel.PackageFileTypes)
        {
            picker.FileTypeFilter.Add(type);
        }

        InitializeWithWindow.Initialize(picker, NativeWindow.Handle(App.MainWindow!));
        // Several files are one app (a base APK and its splits).
        var files = await picker.PickMultipleFilesAsync();
        if (files is { Count: > 0 })
        {
            App.MainWindow?.ShowInstall(files.Select(f => f.Path).ToList());
        }
    }

    private void OnDragOver(object sender, DragEventArgs e)
    {
        if (e.DataView.Contains(StandardDataFormats.StorageItems))
        {
            e.AcceptedOperation = DataPackageOperation.Copy;
            e.DragUIOverride.Caption = Loc.Get("InstallApkButton");
        }
    }

    private async void OnDrop(object sender, DragEventArgs e)
    {
        if (!e.DataView.Contains(StandardDataFormats.StorageItems))
        {
            return;
        }

        var items = await e.DataView.GetStorageItemsAsync();
        // Files dropped together are one install, as one Android install
        // session: a base APK and its splits (sysd refuses files of
        // different apps with a clear message).
        var files = items.OfType<StorageFile>()
            .Where(f => LaunchRequest.IsInstallableFile(f.Path))
            .Select(f => f.Path)
            .ToList();
        if (files.Count > 0)
        {
            App.MainWindow?.ShowInstall(files);
        }
    }

    private void OnGetAppsClick(object sender, RoutedEventArgs e) => Frame.Navigate(typeof(GetAppsPage));

    private void OnGridViewClick(object sender, RoutedEventArgs e) => ShowView(LibraryView.Grid);

    private void OnListViewClick(object sender, RoutedEventArgs e) => ShowView(LibraryView.List);

    // A toggle button flips itself on click; the view model decides, so a
    // click on the view already shown leaves it checked.
    private void ShowView(LibraryView view)
    {
        Vm.View = view;
        GridViewToggle.IsChecked = Vm.IsGridView;
        ListViewToggle.IsChecked = Vm.IsListView;
    }

    private void OnNoticeClosed(InfoBar sender, InfoBarClosedEventArgs args) => Vm.DismissNotice();

    /// <summary>Right click, a long press, or the keyboard's menu key on an app.</summary>
    private void OnPackageContextRequested(UIElement sender, ContextRequestedEventArgs e)
    {
        // From the keyboard the source is the focused item's container.
        var item = e.OriginalSource is SelectorItem container
            ? ((ListViewBase)sender).ItemFromContainer(container)
            : (e.OriginalSource as FrameworkElement)?.DataContext;
        if (item is not PackageTile tile)
        {
            return;
        }

        var menu = new MenuFlyout();
        menu.Items.Add(new MenuFlyoutItem { Text = Loc.Get("AppOpenButton"), Icon = new FontIcon { Glyph = "\uE8A7" }, Command = tile.OpenCommand });
        var report = new MenuFlyoutItem { Text = Loc.Get("ReportProblemButton"), Icon = new FontIcon { Glyph = "\uEBE8" } };
        report.Click += (_, _) => App.MainWindow?.Open(new LaunchRequest("report", tile.PackageName));
        menu.Items.Add(report);
        if (e.TryGetPosition(sender, out var at))
        {
            menu.ShowAt(sender, new FlyoutShowOptions { Position = at });
        }
        else
        {
            menu.ShowAt((FrameworkElement)e.OriginalSource);
        }

        e.Handled = true;
    }

    private void OnPackageClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is PackageTile tile)
        {
            App.MainWindow?.Open(new LaunchRequest("app", tile.PackageName));
        }
    }

    private void OnMoreClick(object sender, RoutedEventArgs e)
    {
        var button = (FrameworkElement)sender;
        if (TileOf(button) is { } tile)
        {
            MenuFor(tile).ShowAt(button);
        }
    }

    // A right click or a long press (at the pointer), or the menu key (at the focused tile).
    private void OnPackageContextRequested(UIElement sender, ContextRequestedEventArgs e)
    {
        if (e.OriginalSource is not FrameworkElement source || TileOf(source) is not { } tile)
        {
            return;
        }

        var at = new FlyoutShowOptions();
        if (e.TryGetPosition(source, out var position))
        {
            at.Position = position;
        }

        MenuFor(tile).ShowAt(source, at);
        e.Handled = true;
    }

    // The list's item containers have the tile as their content, what is in them as their data.
    private static PackageTile? TileOf(FrameworkElement element) =>
        element.DataContext as PackageTile ?? (element as ContentControl)?.Content as PackageTile;

    private static MenuFlyout MenuFor(PackageTile tile)
    {
        var open = new MenuFlyoutItem { Text = Loc.Get("AppOpenButton"), Icon = new FontIcon { Glyph = "\uE8A7" }, Command = tile.OpenCommand };
        var uninstall = new MenuFlyoutItem { Text = Loc.Get("AppUninstallButton"), Icon = new FontIcon { Glyph = "\uE74D" } };
        // The app's page asks, as its own button does, and shows the result.
        uninstall.Click += (_, _) => App.MainWindow?.Open(new LaunchRequest("app", tile.PackageName) { AskUninstall = true });
        return new MenuFlyout { Items = { open, uninstall } };
    }
}
