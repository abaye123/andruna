using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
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

    private void OnPackageClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is PackageTile tile)
        {
            App.MainWindow?.Open(new LaunchRequest("app", tile.PackageName));
        }
    }
}
