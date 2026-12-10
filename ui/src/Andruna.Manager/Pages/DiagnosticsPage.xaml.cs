using System.Diagnostics;
using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Navigation;

namespace Andruna.Manager.Pages;

/// <summary>
/// From the crash dialog's "Send report" (ADR 0161): the app and the crash to report.
/// </summary>
internal sealed record CrashToReport(string Package, string Summary, uint ExitCode = 0, string? Reason = null, bool Closed = false, string? Details = null);

/// <summary>
/// Diagnostics (M-3); the navigation parameter may name the app to show
/// first, or a crash to report (<see cref="CrashToReport"/>). Reports go
/// through the report worker only ("Send report", ADR 0161); saving the
/// report to a file is the fallback when sending fails.
/// </summary>
public sealed partial class DiagnosticsPage : Page
{
    private bool _syncing;

    public DiagnosticsPage()
    {
        Vm = new DiagnosticsViewModel(App.Service, App.NewEventsClient, App.Paths, Loc.Strings, App.Language, App.Identity.Version)
        {
            SendEndpoint = App.ReportEndpoint,
        };
        InitializeComponent();
        LogChoice.Items.Add(Loc.Get("DiagLogSysd"));
        LogChoice.Items.Add(Loc.Get("DiagLogHost"));
        LogChoice.SelectedIndex = 0;
    }

    public DiagnosticsViewModel Vm { get; }

    protected override async void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        // An async void handler: whatever goes wrong becomes an error on the
        // page, never an exception that ends the manager.
        await GuardAsync(async () =>
        {
            if (e.Parameter is CrashToReport crash)
            {
                await LoadAsync(crash.Package);
                await SendReportAsync(SendKind.Crash, crash.Package, crash);
                return;
            }

            await LoadAsync(e.Parameter as string);
#if DEBUG
            await DebugReviewAsync();
#endif
        });
    }

    private async Task LoadAsync(string? package)
    {
        await Vm.LoadAsync(string.IsNullOrEmpty(package) ? Vm.SelectedApp?.Package : package);
        _syncing = true;
        AppChoice.SelectedItem = Vm.SelectedApp;
        _syncing = false;
    }

    private void OnAppChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!_syncing && AppChoice.SelectedItem is DiagnosticsApp app)
        {
            Vm.SelectedApp = app;
        }
    }

    private void OnLogChanged(object sender, SelectionChangedEventArgs e) => Vm.SelectedLog = LogChoice.SelectedIndex;

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await LoadAsync(null);

    private void OnOpenLogsClick(object sender, RoutedEventArgs e)
    {
        Directory.CreateDirectory(Vm.LogsDirectory);
        Process.Start(new ProcessStartInfo(Vm.LogsDirectory) { UseShellExecute = true });
    }

    /// <summary>
    /// The fallback when a report cannot be sent (ADR 0161): saves the
    /// problem report (.zip, redacted) under the diagnostics folder and
    /// shows it in File Explorer.
    /// </summary>
    private async Task SaveToFileAsync()
    {
        var (ok, message) = await SaveReportFileAsync();
        ShowBar(ok ? InfoBarSeverity.Success : InfoBarSeverity.Error, Loc.Get(ok ? "DiagReportSavedTitle" : "DiagReportFailedTitle"), message);
    }

    /// <summary>Saves the report .zip and shows it in File Explorer; whether it worked, and what to tell the user.</summary>
    private async Task<(bool Ok, string Message)> SaveReportFileAsync()
    {
        var zip = Path.Combine(Vm.ReportsDirectory, $"{Loc.Get("DiagReportFileName")} {DateTime.Now:yyyy-MM-dd HHmmss}.zip");
        try
        {
            await Vm.SaveReportAsync(zip);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            return (false, ex.Message);
        }

        if (!App.NoShell)
        {
            Process.Start(new ProcessStartInfo("explorer.exe", $"/select,\"{zip}\"") { UseShellExecute = false });
        }

        return (true, Loc.Format("DiagReportSavedMessage", zip));
    }

    /// <summary>The fallback as an action of an error bar.</summary>
    private Button SaveToFileButton()
    {
        var button = new Button { Content = Loc.Get("SendFallbackButton") };
        AutomationHelpers.SetId(button, "SaveReportToFile");
        button.Click += async (_, _) =>
        {
            ReportBar.IsOpen = false;
            await GuardAsync(SaveToFileAsync);
        };
        return button;
    }

    /// <summary>
    /// Runs a report flow from an event handler. An exception in it (a
    /// dialog that cannot be shown, a log that cannot be read, a bug) is
    /// shown as an error with the save-to-file fallback; it never reaches
    /// the dispatcher, where it would end the manager.
    /// </summary>
    private async Task GuardAsync(Func<Task> flow)
    {
        try
        {
            await flow();
        }
        catch (Exception ex)
        {
            Debug.WriteLine($"Andruna: the report flow failed: {ex}");
            try
            {
                ShowBar(InfoBarSeverity.Error, Loc.Get("SendErrorTitle"), Loc.Format("SendErrorMessage", ex.Message), SaveToFileButton());
            }
            catch (Exception inner)
            {
                // The page itself is gone (its window closed): nothing to show it on.
                Debug.WriteLine($"Andruna: the report error could not be shown: {inner.Message}");
            }
        }
    }

    /// <summary>
    /// Shows <paramref name="dialog"/> on this page once the page is in its
    /// window. A dialog needs the page's XamlRoot, which a page navigated to
    /// with a new window (a crash dialog's Send report while the main window
    /// was closed) gets only when it is loaded; shown before that,
    /// ContentDialog.ShowAsync throws E_INVALIDARG ("This element does not
    /// have a XamlRoot").
    /// </summary>
    private async Task<ContentDialogResult> ShowDialogAsync(ContentDialog dialog)
    {
        await WhenLoadedAsync();
        dialog.XamlRoot = XamlRoot;
        return await dialog.ShowAsync();
    }

    /// <summary>Completes once the page is loaded and has a XamlRoot.</summary>
    private Task WhenLoadedAsync()
    {
        if (IsLoaded && XamlRoot is not null)
        {
            return Task.CompletedTask;
        }

        var loaded = new TaskCompletionSource();
        RoutedEventHandler? handler = null;
        handler = (_, _) =>
        {
            Loaded -= handler;
            loaded.TrySetResult();
        };
        Loaded += handler;
        return loaded.Task;
    }

    private void ShowBar(InfoBarSeverity severity, string title, string message, ButtonBase? action = null)
    {
        ReportBar.ActionButton = action;
        ReportBar.Severity = severity;
        ReportBar.Title = title;
        ReportBar.Message = message;
        ReportBar.IsOpen = true;
    }

}
