using System.Collections.ObjectModel;
using System.Diagnostics;
using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Navigation;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage;
using Windows.Storage.Pickers;
using Windows.Storage.Streams;
using WinRT.Interop;

namespace Andruna.Manager.Pages;

/// <summary>From the crash dialog's "Send report" (ADR 0161): the crash to report.</summary>
internal sealed record CrashToReport(string Summary, uint ExitCode = 0, string? Reason = null, bool Closed = false, string? Details = null);

/// <summary>What the report page is opened for: an app, a crash of it, the picture of its window, or an idea.</summary>
internal sealed record ReportRequest(string? Package = null, CrashToReport? Crash = null, string? Capture = null, bool Suggestion = false);

/// <summary>
/// "Report a problem" (ADR 0261): the one page every report starts from.
/// What it is about, what happened, pictures, the logs, exactly what is
/// sent, and Send, which files a public GitHub issue through the report
/// worker (ADR 0161). Nothing is sent before that. The page keeps a report
/// that was begun while the user looks at other pages.
/// </summary>
public sealed partial class ReportPage : Page
{
    private static readonly string[] PictureTypes = [".png", ".jpg", ".jpeg", ".bmp", ".gif", ".webp"];

    private readonly DispatcherTimer _previewTimer = new() { Interval = TimeSpan.FromMilliseconds(400) };
    private string? _package;
    private CrashToReport? _crash;
    private bool _filling;
    private bool _busy;
    private int _previewRun;

    /// <summary>What the preview shows, while the form is as it was then.</summary>
    private ReportPayload? _previewed;

    /// <summary>Pictures being read or blacked out: nothing is sent or saved meanwhile.</summary>
    private int _working;

    public ReportPage()
    {
        Vm = new DiagnosticsViewModel(App.Service, App.NewEventsClient, App.Paths, Loc.Strings, App.Language, App.Identity.Version)
        {
            SendEndpoint = App.ReportEndpoint,
        };
        InitializeComponent();
        NavigationCacheMode = NavigationCacheMode.Required;
        Description.MaxLength = ReportPayloadBuilder.MaxDescription;
        Pictures.CollectionChanged += (_, _) => Update();
        _previewTimer.Tick += async (_, _) =>
        {
            _previewTimer.Stop();
            await GuardAsync(ShowPreviewAsync);
        };
        FillApps();
        Update();
    }

    internal DiagnosticsViewModel Vm { get; }

    public ObservableCollection<ReportPictureItem> Pictures { get; } = [];

    private SendKind Kind => _crash is not null ? SendKind.Crash : Kinds.SelectedIndex == 1 ? SendKind.Suggestion : SendKind.Problem;

    private bool HasDraft => Description.Text.Trim().Length > 0 || Pictures.Count > 0 || _crash is not null;

    protected override async void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        await GuardAsync(async () =>
        {
            // At once, also when the report is then not begun: the file goes.
            var request = e.NavigationMode == NavigationMode.Back ? null : e.Parameter as ReportRequest;
            var capture = request?.Capture is { } id ? await Task.Run(() => ReportCapture.Take(App.Paths, id)) : null;
            await WhenLoadedAsync();
            if (request is not null && await MayBeginAsync(request))
            {
                await BeginAsync(request, capture);
            }

            // The names of the apps; the page is of use before they are here.
            await Vm.LoadAsync(_package);
            FillApps();
#if DEBUG
            await DebugShowAsync();
#endif
        });
    }

    /// <summary>A report about something else was begun and not sent: the user says whether it goes.</summary>
    private async Task<bool> MayBeginAsync(ReportRequest request)
    {
        if (_busy || _working > 0)
        {
            return false;
        }

        if (!HasDraft || (request.Crash is null && _crash is null && (request.Package is null || request.Package == _package)))
        {
            return true;
        }

        var dialog = new ContentDialog
        {
            Title = Loc.Get("ReportReplaceTitle"),
            Content = Ui.Paragraph(Loc.Get("ReportReplaceMessage")),
            PrimaryButtonText = Loc.Get("ReportReplaceNew"),
            CloseButtonText = Loc.Get("ReportReplaceKeep"),
            DefaultButton = ContentDialogButton.Close,
            FlowDirection = App.FlowDirection,
            RequestedTheme = ActualTheme,
            XamlRoot = XamlRoot,
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary)
        {
            return false;
        }

        Reset();
        return true;
    }

    private async Task BeginAsync(ReportRequest request, byte[]? capture)
    {
        ResultBar.IsOpen = false;
        _crash = request.Crash;
        _package = string.IsNullOrEmpty(request.Package) ? _package : request.Package;
        Kinds.SelectedIndex = request.Suggestion ? 1 : 0;
        if (request.Crash is { } crash)
        {
            var lines = crash.Summary.Split('\n', 2);
            CrashBar.Title = lines[0];
            CrashBar.Message = lines.Length > 1 ? lines[1].Trim() : string.Empty;
        }

        CrashBar.IsOpen = _crash is not null;
        CrashBar.Visibility = Ui.Visible(_crash is not null);
        Subject.Visibility = Ui.Hide(_crash is not null);
        FillApps();
        Update();
        if (request.Capture == ReportCapture.Protected)
        {
            Note("ReportPictureProtected");
        }
        else if (capture is not null)
        {
            using var stream = new MemoryStream(capture).AsRandomAccessStream();
            await WhileWorkingAsync(() => AddAsync(stream, "ReportPictureWindow"));
        }
        else if (request.Capture is not null)
        {
            Note("ReportPictureNone");
        }
    }

    /// <summary>The app list: Andruna itself, then the installed apps; an app sysd did not list stays by its package name.</summary>
    private void FillApps()
    {
        _filling = true;
        AppChoice.Items.Clear();
        AppChoice.Items.Add(Loc.Get("SendAppNone"));
        foreach (var app in Vm.Apps)
        {
            AppChoice.Items.Add(app);
        }

        var chosen = Vm.Apps.FirstOrDefault(a => a.Package == _package);
        if (chosen is null && !string.IsNullOrEmpty(_package))
        {
            chosen = new DiagnosticsApp(_package, _package);
            AppChoice.Items.Add(chosen);
        }

        AppChoice.SelectedItem = chosen ?? AppChoice.Items[0];
        _filling = false;
    }

    /// <summary>Brings the page in step with what is chosen.</summary>
    private void Update()
    {
        var kind = Kind;
        var idea = kind == SendKind.Suggestion;
        Description.PlaceholderText = Loc.Get(idea ? "SendDescriptionSuggestionPlaceholder" : "SendDescriptionProblemPlaceholder");
        DescriptionHint.Text = Loc.Format(kind == SendKind.Crash ? "SendDescriptionOptional" : "SendDescriptionRequired", ReportPayloadBuilder.MinDescription);
        Logs.Visibility = Ui.Hide(idea);
        AppLog.Visibility = Ui.Visible(!string.IsNullOrEmpty(_package));
        SaveToFile.Visibility = Ui.Hide(idea);
        PublicBar.Message = Loc.Get(idea && Pictures.Count == 0 ? "SendPublicMessageSuggestion" : Pictures.Count > 0 ? "ReportPublicMessagePictures" : "SendPublicMessage");
        AddPicture.IsEnabled = PastePicture.IsEnabled = Pictures.Count < ReportPictures.MaxCount;
        PictureList.Visibility = Ui.Visible(Pictures.Count > 0);
        // Without a report worker (a development build) the file is the only way.
        Send.IsEnabled = !_busy && _working == 0 && Vm.CanSend && ReportPayloadBuilder.DescriptionOk(kind, Description.Text);
        SaveToFile.IsEnabled = Clear.IsEnabled = !_busy && _working == 0;
        Clear.Visibility = Ui.Visible(HasDraft);
        // A preview of the form as it was, also one still being made, is void.
        _previewed = null;
        _previewRun++;
        if (PreviewExpander.IsExpanded)
        {
            _previewTimer.Stop();
            _previewTimer.Start();
        }
    }

    private void OnKindChanged(object sender, SelectionChangedEventArgs e)
    {
        if (Send is not null)
        {
            Update();
        }
    }

    private void OnAppChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!_filling)
        {
            _package = (AppChoice.SelectedItem as DiagnosticsApp)?.Package;
            Update();
        }
    }

    private void OnDescriptionChanged(object sender, TextChangedEventArgs e) => Update();

    private void OnLogsClick(object sender, RoutedEventArgs e) => Update();

    private void OnPreviewExpanding(Expander sender, ExpanderExpandingEventArgs args)
    {
        _previewTimer.Stop();
        _previewTimer.Start();
    }

    /// <summary>What is sent for the page as it is now.</summary>
    private Task<ReportPayload> PayloadAsync()
    {
        var (kind, package, text, crash, pictures) = (Kind, _package, Description.Text, _crash, Pictures.Count);
        var (appLog, systemLog) = (AppLog.IsChecked == true, SystemLog.IsChecked == true);
        return Task.Run(() => Vm.BuildSendPayload(
            kind, package, text, crash?.ExitCode ?? 0, crash?.Reason, appLog, systemLog, crash?.Closed ?? false, crash?.Details, pictures));
    }

    private async Task ShowPreviewAsync()
    {
        var run = ++_previewRun;
        var payload = await PayloadAsync();
        if (run == _previewRun)
        {
            _previewed = payload;
            Preview.Text = payload.Preview();
        }
    }

    /// <summary>Keeps the report from being sent or saved while <paramref name="work"/> changes its pictures.</summary>
    private async Task WhileWorkingAsync(Func<Task> work)
    {
        _working++;
        Update();
        try
        {
            await work();
        }
        finally
        {
            _working--;
            Update();
        }
    }

    private void Note(string? key)
    {
        PicturesNote.Text = key is null ? string.Empty : Loc.Get(key);
        PicturesNote.Visibility = Ui.Visible(key is not null);
    }

    private async Task AddAsync(IRandomAccessStream source, string? note = null)
    {
        if (Pictures.Count >= ReportPictures.MaxCount)
        {
            Note("ReportPictureTooMany");
            return;
        }

        var item = await ReportPictureItem.LoadAsync(source);
        // Again: another one may have come while this one was read.
        if (item is null || Pictures.Count >= ReportPictures.MaxCount)
        {
            Note(item is null ? "ReportPictureBad" : "ReportPictureTooMany");
            return;
        }

        item.HideRequested += async i => await GuardAsync(() => HideAsync(i));
        item.RemoveRequested += i =>
        {
            Pictures.Remove(i);
            Note(null);
        };
        Pictures.Add(item);
        Note(note);
    }

    private async Task HideAsync(ReportPictureItem item)
    {
        var editor = new PictureEditor(item, XamlRoot.Size);
        var dialog = new ContentDialog
        {
            Title = Loc.Get("ReportHideTitle"),
            Content = editor.Root,
            PrimaryButtonText = Loc.Get("ReportHideDone"),
            CloseButtonText = Loc.Get("DialogCancel"),
            DefaultButton = ContentDialogButton.Primary,
            FlowDirection = App.FlowDirection,
            RequestedTheme = ActualTheme,
            XamlRoot = XamlRoot,
        };
        dialog.Resources["ContentDialogMaxWidth"] = 1400.0;
        dialog.Resources["ContentDialogMaxHeight"] = 1400.0;
        if (await dialog.ShowAsync() != ContentDialogResult.Primary || editor.Rects.Count == 0)
        {
            return;
        }

        await WhileWorkingAsync(async () =>
        {
            var hidden = false;
            try
            {
                hidden = await item.BlackOutAsync(editor.Rects);
            }
            finally
            {
                if (!hidden)
                {
                    // What would be sent still shows the hidden part: rather no picture.
                    Pictures.Remove(item);
                    Note("ReportPictureBad");
                }
            }
        });
    }

    private async void OnAddPictureClick(object sender, RoutedEventArgs e) => await GuardAsync(async () =>
    {
        var picker = new FileOpenPicker { SuggestedStartLocation = PickerLocationId.PicturesLibrary, ViewMode = PickerViewMode.Thumbnail };
        foreach (var type in PictureTypes)
        {
            picker.FileTypeFilter.Add(type);
        }

        InitializeWithWindow.Initialize(picker, NativeWindow.Handle(App.MainWindow!));
        var files = await picker.PickMultipleFilesAsync();
        await WhileWorkingAsync(async () =>
        {
            foreach (var file in files)
            {
                await AddFileAsync(file);
            }
        });
    });

    private async Task AddFileAsync(StorageFile file)
    {
        using var stream = await file.OpenReadAsync();
        await AddAsync(stream);
    }

    private async void OnPastePictureClick(object sender, RoutedEventArgs e) => await GuardAsync(async () =>
    {
        await WhileWorkingAsync(async () =>
        {
            if (!await PasteAsync(Clipboard.GetContent()))
            {
                Note("ReportPicturePasteNone");
            }
        });
    });

    /// <summary>Ctrl+V in the description with a picture in the clipboard adds the picture.</summary>
    private async void OnDescriptionPaste(object sender, TextControlPasteEventArgs e)
    {
        var content = Clipboard.GetContent();
        if (!content.Contains(StandardDataFormats.Text) && (content.Contains(StandardDataFormats.Bitmap) || content.Contains(StandardDataFormats.StorageItems)))
        {
            e.Handled = true;
            await GuardAsync(() => WhileWorkingAsync(() => PasteAsync(content)));
        }
    }

    private async Task<bool> PasteAsync(DataPackageView content)
    {
        if (content.Contains(StandardDataFormats.Bitmap))
        {
            using var stream = await (await content.GetBitmapAsync()).OpenReadAsync();
            await AddAsync(stream);
            return true;
        }

        var files = content.Contains(StandardDataFormats.StorageItems)
            ? (await content.GetStorageItemsAsync()).OfType<StorageFile>().Where(f => PictureTypes.Contains(f.FileType, StringComparer.OrdinalIgnoreCase)).ToList()
            : new List<StorageFile>();
        foreach (var file in files)
        {
            await AddFileAsync(file);
        }

        return files.Count > 0;
    }

    private void OnClearClick(object sender, RoutedEventArgs e) => Reset();

    /// <summary>Forgets the report: its text, its pictures and its crash.</summary>
    private void Reset()
    {
        (_package, _crash) = (null, null);
        Description.Text = string.Empty;
        Pictures.Clear();
        Note(null);
        Kinds.SelectedIndex = 0;
        AppLog.IsChecked = SystemLog.IsChecked = true;
        PreviewExpander.IsExpanded = false;
        Preview.Text = string.Empty;
        CrashBar.Visibility = Visibility.Collapsed;
        Subject.Visibility = Visibility.Visible;
        FillApps();
        Update();
    }

    private async void OnSendClick(object sender, RoutedEventArgs e) => await GuardAsync(async () =>
    {
        if (_busy || _working > 0)
        {
            return;
        }

        ResultBar.IsOpen = false;
        // What the user read, not the logs as they are by now.
        var previewed = _previewed;
        SetBusy(true);
        SendResult result;
        try
        {
            var pictures = Pictures.Select(p => p.Sent).ToList();
            result = await Vm.SendAsync(previewed ?? await PayloadAsync(), pictures, App.ReportHttp);
        }
        finally
        {
            SetBusy(false);
        }

        if (result.Ok)
        {
            var pictures = Pictures.Select(p => p.Sent).ToList();
            Reset();
            ShowSent(result, pictures);
        }
        else
        {
            ShowFailure(result);
        }
    });

    private void SetBusy(bool busy)
    {
        _busy = busy;
        // The form cannot change under a report that is on its way.
        foreach (var control in new Control[] { Kinds, AppChoice, Description, PictureList, AppLog, SystemLog })
        {
            control.IsEnabled = !busy;
        }

        Sending.Visibility = Ui.Visible(busy);
        Update();
        if (busy)
        {
            AddPicture.IsEnabled = PastePicture.IsEnabled = false;
        }
    }

    private void ShowSent(SendResult result, IReadOnlyList<ReportPicture> pictures)
    {
        var link = new HyperlinkButton { Content = Loc.Format(result.Duplicate ? "SendDoneDuplicateLink" : "SendDoneLink", result.Issue!.Value) };
        var url = result.IssueUrl!;
        AutomationHelpers.SetId(link, "SentIssueLink");
        link.Click += (_, _) => Process.Start(new ProcessStartInfo(url.AbsoluteUri) { UseShellExecute = true });
        var message = Loc.Get(result.Duplicate ? "SendDoneDuplicateMessage" : "SendDoneMessage");
        var missing = result.Pictures switch
        {
            PicturesResult.NotSupported => Loc.Get("ReportPicturesNotSupported"),
            PicturesResult.Failed => Loc.Get("ReportPicturesFailed"),
            _ => null,
        };
        ShowBar(
            missing is null ? InfoBarSeverity.Success : InfoBarSeverity.Warning,
            Loc.Get(missing is null ? "SendDoneTitle" : "ReportSentWithoutPicturesTitle"),
            missing ?? message,
            link);
        if (missing is not null)
        {
            // The page let go of them: this is the user's last chance to have them.
            var save = new Button { Content = Loc.Get("ReportPicturesSave"), Margin = new Thickness(0, 0, 0, 12) };
            AutomationHelpers.SetId(save, "ReportPicturesSave");
            save.Click += async (_, _) => await GuardAsync(async () =>
            {
                var files = await Task.Run(() => Vm.SavePictures(pictures, DateTime.Now));
                ShowInExplorer(files[0]);
            });
            ResultBar.Content = save;
        }
    }

    private static void ShowInExplorer(string file)
    {
        if (!App.NoShell)
        {
            Process.Start(new ProcessStartInfo("explorer.exe", $"/select,\"{file}\"") { UseShellExecute = false });
        }
    }

    private void ShowFailure(SendResult result) => ShowBar(
        InfoBarSeverity.Error,
        Loc.Get("SendFailedTitle"),
        result.Failure switch
        {
            SendFailure.Blocked => Loc.Get("SendFailedBlocked"),
            SendFailure.TooMany => Loc.Get("SendFailedTooMany"),
            SendFailure.Timeout => Loc.Get("SendFailedTimeout"),
            SendFailure.Network => Loc.Get("SendFailedNetwork"),
            SendFailure.Refused => Loc.Get("SendFailedRefused"),
            SendFailure.Invalid => Loc.Format("SendFailedInvalid", result.Error ?? string.Empty),
            _ => Loc.Get("SendFailedServer"),
        },
        SaveButton());

    private Button SaveButton()
    {
        var button = new Button { Content = Loc.Get("SendFallbackButton") };
        button.Click += OnSaveClick;
        return button;
    }

    /// <summary>
    /// The report as a file, for when it cannot be sent (ADR 0161): the .zip
    /// with the description, the pictures and the full logs, redacted, shown
    /// in File Explorer.
    /// </summary>
    private async void OnSaveClick(object sender, RoutedEventArgs e) => await GuardAsync(async () =>
    {
        if (_working > 0)
        {
            return;
        }

        var zip = Path.Combine(Vm.ReportsDirectory, $"{Loc.Get("DiagReportFileName")} {DateTime.Now:yyyy-MM-dd HHmmss}.zip");
        try
        {
            await Vm.SaveReportAsync(zip, description: Description.Text, pictures: Pictures.Select(p => p.Sent).ToList());
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            ShowBar(InfoBarSeverity.Error, Loc.Get("DiagReportFailedTitle"), ex.Message);
            return;
        }

        ShowInExplorer(zip);
        ShowBar(InfoBarSeverity.Success, Loc.Get("DiagReportSavedTitle"), Loc.Format("DiagReportSavedMessage", "\u202A" + zip + "\u202C"));
    });

    /// <summary>
    /// Runs what an event handler starts. An exception in it (a log that
    /// cannot be read, a bug) is shown with the save-to-file fallback; it
    /// never reaches the dispatcher, where it would end the manager.
    /// </summary>
    private async Task GuardAsync(Func<Task> flow)
    {
        try
        {
            await flow();
        }
        catch (Exception ex)
        {
            Debug.WriteLine($"Andruna: the report page failed: {ex}");
            try
            {
                ShowBar(InfoBarSeverity.Error, Loc.Get("SendErrorTitle"), Loc.Format("SendErrorMessage", ex.Message), SaveButton());
            }
            catch (Exception inner)
            {
                // The page itself is gone (its window closed): nothing to show it on.
                Debug.WriteLine($"Andruna: the report error could not be shown: {inner.Message}");
            }
        }
    }

    /// <summary>
    /// Completes once the page is in its window: a page navigated to with a
    /// new window has no XamlRoot, which a dialog needs, before that.
    /// </summary>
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
        ResultBar.ActionButton = action;
        ResultBar.Content = null;
        ResultBar.Severity = severity;
        ResultBar.Title = title;
        ResultBar.Message = message;
        ResultBar.IsOpen = true;
        Scroller.ChangeView(null, 0, null);
    }

#if DEBUG
    /// <summary>
    /// Debug builds only, for screenshots: ANDRUNA_MANAGER_DEBUG_REPORT_TEXT
    /// is the description; ANDRUNA_MANAGER_DEBUG_REPORT_SHOW opens a part of
    /// the page: preview, hide (with a rectangle drawn), end (scrolled down)
    /// or sent-without-pictures.
    /// </summary>
    private async Task DebugShowAsync()
    {
        if (Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_DEBUG_REPORT_TEXT") is { Length: > 0 } text)
        {
            Description.Text = text;
        }

        switch (Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_DEBUG_REPORT_SHOW"))
        {
            case "preview":
                PreviewExpander.IsExpanded = true;
                await Task.Delay(1500);
                Scroller.ChangeView(null, Scroller.ScrollableHeight, null, true);
                break;
            case "end":
                await Task.Delay(500);
                Scroller.ChangeView(null, Scroller.ScrollableHeight, null, true);
                break;
            case "hide" when Pictures.Count > 0:
                PictureEditor.DebugRect = new PixelRect(40, 60, 200, 60);
                _ = HideAsync(Pictures[0]);
                break;
            case "sent-without-pictures":
                ShowSent(new SendResult(SendFailure.None, 42, new Uri("https://github.com/")) { Pictures = PicturesResult.NotSupported }, Pictures.Select(p => p.Sent).ToList());
                break;
        }
    }
#endif
}
