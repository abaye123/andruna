using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Navigation;

namespace Andruna.Manager.Pages;

/// <summary>The report center (ADR 0266): the public reports about Andruna, the user's own and the followed ones.</summary>
public sealed partial class ReportCenterPage : Page
{
    private bool _filling = true;
    private bool _shown;

    public ReportCenterPage()
    {
        Vm = new ReportCenterViewModel(App.Reports?.Service, App.Reports!.Store, Loc.Strings);
        InitializeComponent();
        // Back from an issue the list is where it was.
        NavigationCacheMode = NavigationCacheMode.Required;
        (Which.SelectedIndex, State.SelectedIndex) = (0, 0);
        _filling = false;
        Loaded += (_, _) =>
        {
            App.Reports!.Store.Changed += OnKeptChanged;
            Vm.KeptChanged();
        };
        Unloaded += (_, _) => App.Reports!.Store.Changed -= OnKeptChanged;
    }

    public ReportCenterViewModel Vm { get; }

    private IssueFilter Filter => (IssueFilter)Math.Max(0, Which.SelectedIndex);

    private bool? Open => State.SelectedIndex switch { 0 => true, 1 => false, _ => null };

    protected override async void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        if (e.NavigationMode != NavigationMode.Back && e.Parameter is IssueFilter filter)
        {
            // From the message about news, which may be in a closed report.
            _filling = true;
            (Which.SelectedIndex, State.SelectedIndex) = ((int)filter, 2);
            SearchBox.Text = string.Empty;
            _filling = false;
            await ShowAsync();
        }
        else if (!_shown || e.NavigationMode != NavigationMode.Back)
        {
            await ShowAsync();
        }

#if DEBUG
        // Screenshots: ANDRUNA_MANAGER_DEBUG_REPORT_SHOW names the list or the issue to show.
        switch (Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_DEBUG_REPORT_SHOW"))
        {
            case "mine":
                Which.SelectedIndex = (int)IssueFilter.Mine;
                break;
            case "issue" or "reply" when Vm.Rows.Count > 0 && e.NavigationMode != NavigationMode.Back:
                Frame.Navigate(typeof(ReportIssuePage), Vm.Rows[0].Number);
                break;
        }
#endif
    }

    private Task ShowAsync()
    {
        _shown = true;
        return Vm.ShowAsync(Filter, Open, SearchBox.Text);
    }

    private void OnKeptChanged(object? sender, EventArgs e) => DispatcherQueue.TryEnqueue(Vm.KeptChanged);

    private async void OnSearch(AutoSuggestBox sender, AutoSuggestBoxQuerySubmittedEventArgs args) => await ShowAsync();

    private async void OnSearchTextChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args)
    {
        // The box's own X: the whole list again.
        if (args.Reason == AutoSuggestionBoxTextChangeReason.UserInput && sender.Text.Length == 0 && Vm.Search.Length > 0)
        {
            await ShowAsync();
        }
    }

    private async void OnFilterChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!_filling)
        {
            await ShowAsync();
        }
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await ShowAsync();

    private async void OnRefreshAccelerator(KeyboardAccelerator sender, KeyboardAcceleratorInvokedEventArgs args)
    {
        args.Handled = true;
        await ShowAsync();
    }

    private async void OnMoreClick(object sender, RoutedEventArgs e) => await Vm.MoreAsync();

    private void OnNewClick(object sender, RoutedEventArgs e) => Frame.Navigate(typeof(ReportPage));

    private void OnRowClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is IssueRowViewModel row)
        {
            Frame.Navigate(typeof(ReportIssuePage), row.Number);
        }
    }
}
