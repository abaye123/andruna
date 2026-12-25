using System.Collections.Specialized;
using System.Diagnostics;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Navigation;

namespace Andruna.Manager.Pages;

/// <summary>One report of the report center with its replies (ADR 0266).</summary>
public sealed partial class ReportIssuePage : Page
{
    public ReportIssuePage()
    {
        InitializeComponent();
        ReplyBox.MaxLength = IssueViewModel.MaxReply;
    }

    public IssueViewModel? Vm { get; private set; }

    public bool Not(bool value) => !value;

    public string FollowText(bool followed) => Loc.Get(followed ? "ReportCenterUnfollow" : "ReportCenterFollow");

    public string MineText(bool mine) => Loc.Get(mine ? "ReportCenterUnclaim" : "ReportCenterClaim");

    protected override async void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        if (e.Parameter is not int number || App.Reports is not { } reports)
        {
            return;
        }

        var vm = reports.Drafts.Get(number);
        AddPosts(vm.Posts);
        vm.Posts.CollectionChanged += OnPostsChanged;
        Vm = vm;
        Breadcrumb.ItemsSource = new[] { Loc.Get("ReportCenterTitle"), vm.NumberText };
        Bindings.Update();
        await vm.LoadAsync();
#if DEBUG
        // Screenshots: the end of the page, with a reply begun.
        if (Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_DEBUG_REPORT_SHOW") == "reply")
        {
            vm.Reply = Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_DEBUG_REPORT_TEXT") ?? string.Empty;
            await Task.Delay(800);
            Scroller.ChangeView(null, Scroller.ScrollableHeight, null, true);
        }
#endif
    }

    protected override void OnNavigatedFrom(NavigationEventArgs e)
    {
        base.OnNavigatedFrom(e);
        if (Vm is { } vm)
        {
            // It may live on with its reply; this page does not.
            vm.Posts.CollectionChanged -= OnPostsChanged;
            Bindings.StopTracking();
        }
    }

    private void OnPostsChanged(object? sender, NotifyCollectionChangedEventArgs e)
    {
        if (e.Action == NotifyCollectionChangedAction.Reset)
        {
            Posts.Children.Clear();
        }
        else if (e is { Action: NotifyCollectionChangedAction.Replace, NewItems: [IssuePostViewModel post] })
        {
            Posts.Children[e.NewStartingIndex] = MarkdownView.Card(post, OpenLinkAsync);
            return;
        }

        AddPosts(e.NewItems?.OfType<IssuePostViewModel>() ?? Enumerable.Empty<IssuePostViewModel>());
    }

    private void AddPosts(IEnumerable<IssuePostViewModel> posts)
    {
        foreach (var post in posts)
        {
            Posts.Children.Add(MarkdownView.Card(post, OpenLinkAsync));
        }
    }

    /// <summary>A link in a developer's text: the whole address first, then the browser.</summary>
    private async Task OpenLinkAsync(Uri link)
    {
        var address = Ui.Paragraph(Core.Reports.SafeMarkdown.Shown(link));
        address.FlowDirection = FlowDirection.LeftToRight;
        address.IsTextSelectionEnabled = true;
        var content = new StackPanel { Spacing = 12 };
        content.Children.Add(address);
        content.Children.Add(Ui.Paragraph(Loc.Get("ReportCenterLinkNote"), "CaptionTextBlockStyle"));
        var dialog = new ContentDialog
        {
            Title = Loc.Get("ReportCenterLinkTitle"),
            Content = content,
            PrimaryButtonText = Loc.Get("ReportCenterLinkOpen"),
            CloseButtonText = Loc.Get("DialogCancel"),
            DefaultButton = ContentDialogButton.Close,
            FlowDirection = App.FlowDirection,
            RequestedTheme = ActualTheme,
            XamlRoot = XamlRoot,
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            OpenInBrowser(link);
        }
    }

    private static void OpenInBrowser(Uri link)
    {
        // Only a web address ever goes to the shell.
        if (!App.NoShell && (link.Scheme == Uri.UriSchemeHttps || link.Scheme == Uri.UriSchemeHttp))
        {
            Process.Start(new ProcessStartInfo(link.AbsoluteUri) { UseShellExecute = true });
        }
    }

    private void OnGitHubClick(object sender, RoutedEventArgs e)
    {
        if (Vm?.Url is { } url)
        {
            OpenInBrowser(url);
        }
    }

    private void OnFollowClick(object sender, RoutedEventArgs e) => Vm?.SetFollowed(!Vm.IsFollowed);

    private void OnMineClick(object sender, RoutedEventArgs e) => Vm?.SetMine(!Vm.IsMine);

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await RefreshAsync();

    private async void OnRefreshAccelerator(KeyboardAccelerator sender, KeyboardAcceleratorInvokedEventArgs args)
    {
        args.Handled = true;
        await RefreshAsync();
    }

    private Task RefreshAsync() => Vm?.LoadAsync() ?? Task.CompletedTask;

    private async void OnMoreClick(object sender, RoutedEventArgs e) => await (Vm?.MoreAsync() ?? Task.CompletedTask);

    private async void OnSendClick(object sender, RoutedEventArgs e) => await (Vm?.SendReplyAsync() ?? Task.CompletedTask);

    private void GoBack()
    {
        if (Frame.CanGoBack)
        {
            Frame.GoBack();
        }
        else
        {
            Frame.Navigate(typeof(ReportCenterPage));
        }
    }

    private void OnBackAccelerator(KeyboardAccelerator sender, KeyboardAcceleratorInvokedEventArgs args)
    {
        args.Handled = true;
        GoBack();
    }

    private void OnBreadcrumbItemClicked(BreadcrumbBar sender, BreadcrumbBarItemClickedEventArgs args)
    {
        if (args.Index == 0)
        {
            Frame.Navigate(typeof(ReportCenterPage));
        }
    }
}
