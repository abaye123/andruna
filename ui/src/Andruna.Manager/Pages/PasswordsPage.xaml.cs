using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Andruna.Manager.Pages;

/// <summary>The saved passwords (ADR 0208): search, show, copy, edit, delete, the "never" list and the switch.</summary>
public sealed partial class PasswordsPage : Page
{
    // Windows Hello waits for the user; the shared connection must not.
    private SysdClient? _verifying = new(App.PipeName);
    private ContentDialog? _dialog;

    public PasswordsPage()
    {
        Vm = new PasswordsViewModel((IPasswordClient)App.Service.Client, _verifying!, Loc.Strings, App.Language, App.Service);
        InitializeComponent();
        Loaded += async (_, _) => await Vm.LoadAsync();
        Unloaded += (_, _) =>
        {
            // Nothing shown stays behind.
            _dialog?.Hide();
            var client = _verifying;
            _verifying = null;

            // Waits for a verification that still runs.
            _ = Task.Run(() => client?.Dispose());
        };
    }

    public PasswordsViewModel Vm { get; }

    private static PasswordRow Row(object sender) => (PasswordRow)((FrameworkElement)sender).Tag;

    private static nint WindowHandle => App.MainWindow is { } w ? NativeWindow.Handle(w) : 0;

    // Also raised when sysd's answer moves the switch; then there is nothing to change.
    private async void OnEnabledToggled(object sender, RoutedEventArgs e)
    {
        await Vm.SetEnabledAsync(EnabledToggle.IsOn);
        EnabledToggle.IsOn = Vm.IsEnabled;
    }

    private async void OnShowClick(object sender, RoutedEventArgs e)
    {
        var row = Row(sender);
        var password = await Vm.RevealAsync(row, WindowHandle);
        if (password is null || !IsLoaded)
        {
            return;
        }

        var body = new StackPanel { Spacing = 12 };
        body.Children.Add(Value("PasswordsUserLabel", row.UserText));
        body.Children.Add(Value("PasswordsPasswordLabel", password));
        await ShowAsync(Dialog(row.Label, body, null, Loc.Get("DialogClose")));
    }

    /// <summary>A name and its value, as typed: passwords are read from left to right.</summary>
    private static TextBox Value(string label, string value) => new()
    {
        Header = label == "PasswordsUserLabel" ? Loc.Get("PasswordsUserLabel") : Loc.Get("PasswordsPasswordLabel"),
        Text = value,
        IsReadOnly = true,
        IsSpellCheckEnabled = false,
        TextReadingOrder = TextReadingOrder.DetectFromContent,
    };

    private async void OnCopyClick(object sender, RoutedEventArgs e) => await Vm.CopyAsync(Row(sender), WindowHandle);

    private async void OnEditClick(object sender, RoutedEventArgs e)
    {
        var row = Row(sender);
        var user = new TextBox
        {
            Header = Loc.Get("PasswordsUserLabel"),
            Text = row.User,
            IsSpellCheckEnabled = false,
            MaxLength = 256,
            TextReadingOrder = TextReadingOrder.DetectFromContent,
        };
        var password = new PasswordBox
        {
            Header = Loc.Get("PasswordsNewPasswordLabel"),
            PlaceholderText = Loc.Get("PasswordsNewPasswordHint"),
            MaxLength = 1000,
        };
        var error = Ui.Paragraph(string.Empty);
        error.Foreground = (Microsoft.UI.Xaml.Media.Brush)Application.Current.Resources["SystemFillColorCriticalBrush"];
        error.Visibility = Visibility.Collapsed;
        var body = new StackPanel { Spacing = 12 };
        body.Children.Add(Ui.Paragraph(Loc.Get("PasswordsEditNote")));
        body.Children.Add(user);
        body.Children.Add(password);
        body.Children.Add(error);
        var dialog = Dialog(row.Label, body, Loc.Get("PasswordsSaveButton"), Loc.Get("DialogCancel"));
        dialog.DefaultButton = ContentDialogButton.Primary;
        dialog.PrimaryButtonClick += async (_, args) =>
        {
            var deferral = args.GetDeferral();
            var why = await Vm.EditAsync(row, user.Text, password.Password);
            if (why is not null)
            {
                args.Cancel = true;
                error.Text = why;
                error.Visibility = Visibility.Visible;
            }

            deferral.Complete();
        };
        await ShowAsync(dialog);
        password.Password = string.Empty;
    }

    private async void OnDeleteClick(object sender, RoutedEventArgs e)
    {
        var row = Row(sender);
        var dialog = Dialog(
            Loc.Get("PasswordsDeleteConfirmTitle"),
            Ui.Paragraph(Loc.Format("PasswordsDeleteConfirmMessage", row.Label, row.UserText)),
            Loc.Get("PasswordsDelete"),
            Loc.Get("DialogCancel"));
        if (await ShowAsync(dialog) == ContentDialogResult.Primary)
        {
            await Vm.DeleteAsync(row);
        }
    }

    private async void OnAllowClick(object sender, RoutedEventArgs e) =>
        await Vm.AllowSavingAsync((NeverRow)((FrameworkElement)sender).Tag);

    private ContentDialog Dialog(string title, object content, string? primary, string close) => new()
    {
        Title = title,
        Content = content,
        PrimaryButtonText = primary ?? string.Empty,
        CloseButtonText = close,
        DefaultButton = ContentDialogButton.Close,
        XamlRoot = XamlRoot,
        FlowDirection = App.FlowDirection,
        RequestedTheme = ActualTheme,
    };

    private async Task<ContentDialogResult> ShowAsync(ContentDialog dialog)
    {
        // One at a time: a second one would throw.
        if (_dialog is not null)
        {
            return ContentDialogResult.None;
        }

        _dialog = dialog;
        try
        {
            return await dialog.ShowAsync();
        }
        finally
        {
            _dialog = null;
        }
    }
}
