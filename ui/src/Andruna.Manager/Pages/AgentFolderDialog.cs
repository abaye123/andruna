using System.Diagnostics;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.ApplicationModel.DataTransfer;

namespace Andruna.Manager.Pages;

/// <summary>
/// "Check with an AI agent" (ADR 0280): what the folder is, that the agent
/// sends what it reads to its company, exactly what goes in, and Create;
/// then the text to paste into the agent, and the folder.
/// </summary>
internal sealed class AgentFolderDialog
{
    private readonly AgentFolderViewModel _vm;
    private readonly ContentDialog _dialog;
    private readonly StackPanel _before = new() { Spacing = 12 };
    private readonly StackPanel _after = new() { Spacing = 12 };
    private readonly Expander _expander;
    private readonly TextBox _preview;
    private readonly TextBox _folder;
    private readonly Button _copy;
    private readonly TextBlock _note = Ui.Paragraph(string.Empty, "BodyStrongTextBlockStyle");
    private readonly TextBlock _problem = Ui.Paragraph(string.Empty);

    public AgentFolderDialog(AgentFolderViewModel vm, XamlRoot xamlRoot, ElementTheme theme)
    {
        _vm = vm;
        _preview = ReadOnly("AgentPreview", "AgentPreviewText");
        _preview.FontFamily = new FontFamily("Consolas");
        _preview.FontSize = 12;
        _preview.Height = 240;
        _preview.TextWrapping = TextWrapping.NoWrap;
        _preview.FlowDirection = FlowDirection.LeftToRight;
        ScrollViewer.SetHorizontalScrollBarVisibility(_preview, ScrollBarVisibility.Auto);
        _expander = new Expander
        {
            Header = Loc.Get("AgentPreview"),
            Content = _preview,
            HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
        };
        AutomationHelpers.SetId(_expander, "AgentPreviewExpander");

        _before.Children.Add(Ui.Paragraph(Loc.Get("AgentExplain")));
        _before.Children.Add(new InfoBar
        {
            IsOpen = true,
            IsClosable = false,
            Severity = InfoBarSeverity.Warning,
            Title = Loc.Get("AgentWarningTitle"),
            Message = Loc.Get("AgentWarning"),
        });
        _before.Children.Add(_expander);

        var ready = Ui.Paragraph(Loc.Get("AgentReady"));
        AutomationProperties.SetLiveSetting(ready, AutomationLiveSetting.Polite);
        var opening = ReadOnly("AgentOpeningHeader", "AgentOpeningText");
        opening.Header = Loc.Get("AgentOpeningHeader");
        opening.Text = vm.OpeningText;
        _folder = ReadOnly("AgentFolderHeader", "AgentFolderPath");
        _folder.Header = Loc.Get("AgentFolderHeader");
        AutomationProperties.SetLiveSetting(_note, AutomationLiveSetting.Polite);

        // Not the dialog's own buttons: those are of one width, too narrow for these.
        _copy = new Button { Content = Loc.Get("AgentCopy"), Style = (Style)Application.Current.Resources["AccentButtonStyle"] };
        _copy.Click += async (_, _) => await _vm.CopyAsync();
        AutomationHelpers.SetId(_copy, "AgentCopy");
        var open = new Button { Content = Loc.Get("AgentOpen") };
        open.Click += async (_, _) => await _vm.OpenAsync();
        AutomationHelpers.SetId(open, "AgentOpen");
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        buttons.Children.Add(_copy);
        buttons.Children.Add(open);
        _after.Children.Add(ready);
        _after.Children.Add(opening);
        _after.Children.Add(_folder);
        _after.Children.Add(buttons);
        _after.Children.Add(_note);

        _problem.Foreground = (Brush)Application.Current.Resources["SystemFillColorCriticalBrush"];
        AutomationProperties.SetLiveSetting(_problem, AutomationLiveSetting.Assertive);
        AutomationHelpers.SetId(_problem, "AgentProblem");
        var body = new StackPanel { Spacing = 12 };
        body.Children.Add(_before);
        body.Children.Add(_after);
        body.Children.Add(_problem);
        _dialog = new ContentDialog
        {
            Title = Loc.Get("AgentTitle"),
            Content = new ScrollViewer { Content = body, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled },
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = xamlRoot,
            FlowDirection = App.FlowDirection,
            RequestedTheme = theme,
        };
        AutomationHelpers.SetId(_dialog, "AgentDialog");
        _dialog.PrimaryButtonClick += async (_, args) =>
        {
            // The dialog stays: next it shows the folder, or why there is none.
            args.Cancel = true;
            await _vm.CreateAsync();
            if (_vm.Folder is not null)
            {
                // The button that had the keyboard is gone.
                _copy.Focus(FocusState.Programmatic);
            }
        };
        _vm.PropertyChanged += (_, _) => Update();
        Update();
    }

    public async Task ShowAsync()
    {
        var shown = _dialog.ShowAsync();
        await _vm.PrepareAsync();
        await shown;
    }

    public void Close() => _dialog.Hide();

    /// <summary>For the view model: the text on the clipboard, also after the manager ends.</summary>
    public static void Copy(string text)
    {
        var data = new DataPackage();
        data.SetText(text);
        Clipboard.SetContent(data);
        Clipboard.Flush();
    }

    /// <summary>For the view model: the folder in File Explorer.</summary>
    public static void Open(string folder)
    {
        if (!App.NoShell)
        {
            Process.Start(new ProcessStartInfo("explorer.exe", $"\"{folder}\"") { UseShellExecute = false });
        }
    }

    private void Update()
    {
        var made = _vm.Folder is not null;
        _before.Visibility = Ui.Hide(made);
        _after.Visibility = Ui.Visible(made);
        if (_preview.Text.Length == 0 || !_vm.CanCreate)
        {
            _preview.Text = _vm.Preview;
        }

        _folder.Text = _vm.Folder ?? string.Empty;
        _note.Text = _vm.Note;
        _note.Visibility = Ui.NotEmpty(_vm.Note);
        _problem.Text = _vm.Problem;
        _problem.Visibility = Ui.NotEmpty(_vm.Problem);
        _dialog.PrimaryButtonText = made ? string.Empty : Loc.Get("AgentCreate");
        _dialog.CloseButtonText = Loc.Get(made ? "DialogClose" : "DialogCancel");
        _dialog.IsPrimaryButtonEnabled = _vm.CanCreate;
    }

    private static TextBox ReadOnly(string name, string id)
    {
        var box = new TextBox
        {
            IsReadOnly = true,
            AcceptsReturn = true,
            TextWrapping = TextWrapping.Wrap,
            TextReadingOrder = TextReadingOrder.UseFlowDirection,
        };
        ScrollViewer.SetVerticalScrollBarVisibility(box, ScrollBarVisibility.Auto);
        AutomationProperties.SetName(box, Loc.Get(name));
        AutomationHelpers.SetId(box, id);
        return box;
    }

#if DEBUG
    /// <summary>Debug builds only, for screenshots: the dialog as after a click. The clipboard is not touched.</summary>
    public async Task DebugShowAsync(string show)
    {
        for (var i = 0; i < 100 && !_vm.CanCreate && _vm.Problem.Length == 0; i++)
        {
            await Task.Delay(20);
        }

        _expander.IsExpanded = show == "agent-preview";
        if (show is "agent-ready" or "agent-failed")
        {
            await _vm.CreateAsync();
        }
    }
#endif
}
