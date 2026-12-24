using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;

namespace Andruna.Manager.Pages;

/// <summary>
/// "Back up data..." and "Restore data..." on the app's page (ADR 0263): the
/// file, the password (typed twice for a new backup), then the progress with
/// Cancel. A wrong password asks again.
/// </summary>
internal static class BackupDialog
{
    /// <summary>What to tell the user at the end, or null when they closed a dialog or cancelled.</summary>
    public static async Task<UserMessage?> ShowAsync(BackupViewModel vm, XamlRoot xamlRoot, ElementTheme theme)
    {
        if (await vm.CheckAsync() is { } problem)
        {
            return problem;
        }

        if (await ChooseFileAsync(vm) is not { } path)
        {
            return null;
        }

        string? wrong = null;
        while (true)
        {
            if (await AskPasswordAsync(vm, xamlRoot, theme, wrong) is not { } password)
            {
                return null;
            }

            var end = await RunAsync(vm, path, password, xamlRoot, theme);
            if (!vm.WasWrongPassword)
            {
                return end;
            }

            wrong = Loc.Get("SysdErrorWrongPassword");
        }
    }

    private static async Task<string?> ChooseFileAsync(BackupViewModel vm)
    {
        // CsWinRT1032: no collection expression for an interface type.
        var patterns = new List<string> { "*." + BackupViewModel.Extension };
        var dialog = new WindowsFileDialog(new FilePickerPrompt(
            vm.IsRestore ? PickerMode.Open : PickerMode.Create,
            Loc.Get(vm.IsRestore ? "AppRestoreFileTitle" : "AppBackupFileTitle"),
            Loc.Get(vm.IsRestore ? "PickerButtonOpen" : "PickerButtonSave"),
            Loc.Get("PickerFileNameLabel"),
            Loc.Get("AppBackupFileType"),
            patterns,
            false,
            vm.IsRestore ? string.Empty : vm.SuggestedFileName(DateTime.Now),
            Environment.GetFolderPath(Environment.SpecialFolder.MyDocuments)));
        dialog.Start();
        var chosen = await dialog.Result;
        return chosen is { Count: > 0 } ? chosen[0] : null;
    }

    private static async Task<string?> AskPasswordAsync(BackupViewModel vm, XamlRoot xamlRoot, ElementTheme theme, string? problem)
    {
        var password = Box(Loc.Get("AppBackupPasswordLabel"));
        var repeated = Box(Loc.Get("AppBackupPasswordAgainLabel"));
        var error = Ui.Paragraph(problem ?? string.Empty);
        error.Foreground = (Brush)Application.Current.Resources["SystemFillColorCriticalBrush"];
        error.Visibility = Ui.Visible(problem is not null);
        AutomationProperties.SetLiveSetting(error, Microsoft.UI.Xaml.Automation.Peers.AutomationLiveSetting.Assertive);

        var body = new StackPanel { Spacing = 12 };
        body.Children.Add(Ui.Paragraph(Loc.Get(vm.IsRestore ? "AppRestoreExplanation" : "AppBackupExplanation")));
        body.Children.Add(Ui.Paragraph(Loc.Get(vm.IsRestore ? "AppRestoreKeysNote" : "AppBackupNotIncluded"), "CaptionTextBlockStyle"));
        body.Children.Add(password);
        if (!vm.IsRestore)
        {
            body.Children.Add(repeated);
            body.Children.Add(new InfoBar
            {
                IsOpen = true,
                IsClosable = false,
                Severity = InfoBarSeverity.Warning,
                Message = Loc.Get("AppBackupNoRecovery"),
            });
        }

        body.Children.Add(error);
        var dialog = new ContentDialog
        {
            Title = Loc.Get(vm.IsRestore ? "AppRestoreTitle" : "AppBackupTitle"),
            Content = new ScrollViewer { Content = body, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled },
            PrimaryButtonText = Loc.Get(vm.IsRestore ? "AppRestoreStart" : "AppBackupStart"),
            CloseButtonText = Loc.Get("DialogCancel"),
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = xamlRoot,
            FlowDirection = App.FlowDirection,
            RequestedTheme = theme,
        };
        dialog.PrimaryButtonClick += (_, args) =>
        {
            if (vm.PasswordProblem(password.Password, repeated.Password) is { } why)
            {
                args.Cancel = true;
                error.Text = why;
                error.Visibility = Visibility.Visible;
            }
        };
        var answer = await dialog.ShowAsync() == ContentDialogResult.Primary ? password.Password : null;
        password.Password = string.Empty;
        repeated.Password = string.Empty;
        return answer;
    }

    private static PasswordBox Box(string label) => new()
    {
        Header = label,
        MaxLength = BackupViewModel.MaxPasswordLength,
    };

    private static async Task<UserMessage?> RunAsync(BackupViewModel vm, string path, string password, XamlRoot xamlRoot, ElementTheme theme)
    {
        var step = Ui.Paragraph(vm.ProgressText);
        var bar = new ProgressBar { Minimum = 0, Maximum = 100, IsIndeterminate = true };
        var title = Loc.Get(vm.IsRestore ? "AppRestoreTitle" : "AppBackupTitle");
        AutomationProperties.SetName(bar, title);
        var body = new StackPanel { Spacing = 12, MinWidth = 360 };
        body.Children.Add(step);
        body.Children.Add(bar);
        var dialog = new ContentDialog
        {
            Title = title,
            Content = body,
            CloseButtonText = Loc.Get("DialogCancel"),
            XamlRoot = xamlRoot,
            FlowDirection = App.FlowDirection,
            RequestedTheme = theme,
        };
        var ended = false;
        void Sync(object? sender, System.ComponentModel.PropertyChangedEventArgs e)
        {
            step.Text = vm.ProgressText;
            bar.IsIndeterminate = vm.ProgressFraction is null;
            bar.Value = (vm.ProgressFraction ?? 0) * 100;
            AutomationProperties.SetHelpText(bar, vm.ProgressText);
            dialog.CloseButtonText = vm.CanCancel ? Loc.Get("DialogCancel") : string.Empty;
        }

        vm.PropertyChanged += Sync;
        dialog.Closing += async (_, args) =>
        {
            // Cancel (or Escape) stops the work; the dialog closes once sysd
            // has ended it.
            if (!ended)
            {
                args.Cancel = true;
                await vm.CancelAsync();
            }
        };
        var opened = new TaskCompletionSource();
        dialog.Opened += (_, _) => opened.TrySetResult();
        var shown = dialog.ShowAsync();
        try
        {
            // Hide does nothing to a dialog that is still opening.
            await opened.Task;
            return await vm.RunAsync(path, password);
        }
        finally
        {
            vm.PropertyChanged -= Sync;
            ended = true;
            dialog.Hide();
            await shown;
        }
    }
}
