using Andruna.Manager.Core.Components;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;

namespace Andruna.Manager.Pages;

/// <summary>
/// The install confirmation (P-12): the app's icon, name, version, signer
/// and permissions as sysd read them from the file, then Install or Update,
/// each step of the install with the fraction sysd reports (a bar without a
/// fraction where it reports none), Cancel while the install can still be
/// stopped, and the result with an Open button. The dialog is the same for a
/// file opened from File Explorer, the Install APK button and drag and drop.
/// </summary>
internal static class InstallDialog
{
    private static volatile bool _open;

    /// <summary>The dialog is open: an app may be being installed. Readable from any thread.</summary>
    public static bool IsOpen => _open;

    /// <summary>Shows the dialog until the user closes it, and says how it ended.</summary>
    public static async Task<InstallEnd> ShowAsync(XamlRoot xamlRoot, IReadOnlyList<string> paths, ElementTheme theme, ExpectedApp? expected = null)
    {
        // One dialog at a time (WinUI allows only one ContentDialog per window).
        if (_open)
        {
            return new InstallEnd(null);
        }

        _open = true;
        try
        {
            var vm = new InstallViewModel(paths, App.Service, Loc.Strings, App.Language) { Expected = expected };
            ContentDialog? shownDialog = null;
            var view = new View(vm, () =>
            {
                shownDialog?.Hide();
                App.MainWindow?.Open(new LaunchRequest("google"));
            });
            var dialog = new ContentDialog
            {
                XamlRoot = xamlRoot,
                Title = Loc.Get("InstallDialogTitle"),
                // Only the permission list scrolls; the header and the buttons stay in place.
                Content = view.Root,
                CloseButtonText = Loc.Get("DialogCancel"),
                DefaultButton = ContentDialogButton.Primary,
                FlowDirection = App.FlowDirection,
                RequestedTheme = theme,
            };
            shownDialog = dialog;
            void Sync()
            {
                view.Update();
                dialog.PrimaryButtonText = vm.Stage switch
                {
                    InstallStage.Done => Loc.Get("InstallOpenApp"),
                    InstallStage.Confirm or InstallStage.Installing => vm.ActionText,
                    _ => string.Empty,
                };
                // Enter deletes nothing.
                dialog.DefaultButton = vm.DeletesData && vm.Stage == InstallStage.Confirm ? ContentDialogButton.Close : ContentDialogButton.Primary;
                dialog.IsPrimaryButtonEnabled = vm.CanInstall || vm.Stage == InstallStage.Done;
                dialog.CloseButtonText = vm.Stage == InstallStage.Installing && !vm.CanCancel
                    ? string.Empty
                    : Loc.Get(vm.Stage is InstallStage.Done or InstallStage.Failed or InstallStage.Unavailable ? "DialogClose" : "DialogCancel");
            }

            vm.PropertyChanged += (_, _) => Sync();

            // A cancelled install has removed what it wrote: the dialog goes.
            vm.PropertyChanged += (_, e) =>
            {
                if (e.PropertyName == nameof(InstallViewModel.Stage) && vm.Stage == InstallStage.Cancelled)
                {
                    dialog.Hide();
                }
            };

            // The primary button is disabled while sysd reads the file, so the
            // dialog cannot give it the first focus; once the details are shown it
            // gets it, as it would have, and not the permission list. When the
            // install deletes data, Cancel gets it: Enter must delete nothing.
            var focusedPrimary = false;
            vm.PropertyChanged += (_, _) =>
            {
                if (!focusedPrimary && vm.Stage == InstallStage.Confirm && vm.CanInstall)
                {
                    focusedPrimary = true;
                    dialog.DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, () =>
                        DialogButton(dialog, vm.DeletesData ? "CloseButton" : "PrimaryButton")?.Focus(FocusState.Programmatic));
                }
            };
            dialog.PrimaryButtonClick += async (sender, args) =>
            {
                if (vm.Stage == InstallStage.Done && vm.Outcome is { } o)
                {
                    App.Launcher.TryOpen(o.Package, null, out _);
                    return;
                }

                // Stay open while installing; the result is shown in the dialog.
                args.Cancel = true;
                var deferral = args.GetDeferral();
                try
                {
                    await vm.InstallAsync();
                }
                finally
                {
                    deferral.Complete();
                }
            };
            dialog.Closing += async (_, args) =>
            {
                // Cancel (or Escape) while installing stops the install; the
                // dialog closes once sysd has removed what it wrote.
                if (vm.Stage == InstallStage.Installing)
                {
                    args.Cancel = true;
                    await vm.CancelAsync();
                }
            };

            Sync();
            var shown = dialog.ShowAsync();
            await vm.InspectAsync();
            await shown;
            return new InstallEnd(vm.Outcome, vm.IsOutcomeUnknown);
        }
        finally
        {
            _open = false;
        }
    }

    /// <summary>
    /// The dialog's button of that name. An open dialog's template lives in a popup
    /// of the window, so the popups are searched when the dialog has no children.
    /// </summary>
    private static Button? DialogButton(ContentDialog dialog, string name)
    {
        if (FindButton(dialog, name) is { } b)
        {
            return b;
        }

        foreach (var popup in VisualTreeHelper.GetOpenPopupsForXamlRoot(dialog.XamlRoot))
        {
            if (popup.Child is { } child && FindButton(child, name) is { } found)
            {
                return found;
            }
        }

        return null;
    }

    /// <summary>A button with the given name below <paramref name="root"/>.</summary>
    private static Button? FindButton(DependencyObject root, string name)
    {
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(root); i++)
        {
            var child = VisualTreeHelper.GetChild(root, i);
            if (child is Button { Name: var n } b && n == name)
            {
                return b;
            }

            if (FindButton(child, name) is { } found)
            {
                return found;
            }
        }

        return null;
    }

    private sealed class View
    {
        private readonly InstallViewModel _vm;
        private readonly Image _icon = new() { Width = 64, Height = 64 };
        private readonly FontIcon _placeholder = new() { Glyph = "", FontSize = 32 };
        // The app's label and the file name are in their own language, not the UI's.
        private readonly TextBlock _label = new() { Style = Style("SubtitleTextBlockStyle"), TextWrapping = TextWrapping.Wrap, TextReadingOrder = TextReadingOrder.DetectFromContent };
        private readonly TextBlock _version = new() { Opacity = 0.8 };
        private readonly TextBlock _file = new() { Style = Style("CaptionTextBlockStyle"), Opacity = 0.6, TextTrimming = TextTrimming.CharacterEllipsis, TextReadingOrder = TextReadingOrder.DetectFromContent };
        private readonly ProgressRing _ring = new() { Width = 20, Height = 20, IsActive = true };
        private readonly TextBlock _status = new() { TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center };
        private readonly InfoBar _problem = new() { IsClosable = false, Severity = InfoBarSeverity.Error };
        private readonly InfoBar _google = new() { IsClosable = false, Severity = InfoBarSeverity.Warning, Title = Loc.Get("GoogleOwnTitle") };
        private readonly InfoBar _newerData = new() { IsClosable = false, Severity = InfoBarSeverity.Warning, Title = Loc.Get("InstallNewerDataTitle") };
        private readonly Button _openGoogle = new() { Content = Loc.Get("GoogleOwnButton") };
        private readonly TextBlock _signer = new() { Style = Style("CaptionTextBlockStyle"), TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true };
        private readonly TextBlock _permissionsHeader = new() { Text = Loc.Get("InstallPermissionsHeader"), Style = Style("BodyStrongTextBlockStyle"), Margin = new Thickness(0, 8, 0, 0) };
        private readonly StackPanel _permissions = new() { Spacing = 6 };
        private readonly ScrollViewer _permissionsScroll = new()
        {
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
            IsTabStop = false,
            UseSystemFocusVisuals = true,
        };
        private readonly TextBlock _trust = new() { Text = Loc.Get("InstallTrustNote"), Style = Style("CaptionTextBlockStyle"), TextWrapping = TextWrapping.Wrap, Opacity = 0.8 };
        private readonly CheckBox _links = new() { IsChecked = true, MinWidth = 0 };
        private readonly TextBlock _linkSchemes = new() { Style = Style("CaptionTextBlockStyle"), TextWrapping = TextWrapping.Wrap, Opacity = 0.6 };
        private readonly CheckBox _desktop = new() { Content = Loc.Get("InstallDesktop"), MinWidth = 0 };
        private readonly StackPanel _busy = new() { Orientation = Orientation.Horizontal, Spacing = 12 };
        private readonly ProgressBar _bar = new() { Minimum = 0, Maximum = 100 };
        private readonly TextBlock _step = new() { Style = Style("CaptionTextBlockStyle"), TextWrapping = TextWrapping.Wrap, Opacity = 0.8 };
        private readonly StackPanel _installing = new() { Spacing = 6 };
        private readonly TextBlock _done = new() { TextWrapping = TextWrapping.Wrap };

        /// <param name="openGooglePage">Leaves the dialog for the Google page, where microG is turned on and off.</param>
        public View(InstallViewModel vm, Action openGooglePage)
        {
            _vm = vm;
            _openGoogle.Click += (_, _) => openGooglePage();
            _google.ActionButton = _openGoogle;
            var iconBox = new Grid { Width = 72, Height = 72, CornerRadius = new CornerRadius(16), Background = Brush("SubtleFillColorSecondaryBrush") };
            iconBox.Children.Add(_placeholder);
            iconBox.Children.Add(_icon);
            var titles = new StackPanel { Spacing = 2, VerticalAlignment = VerticalAlignment.Center };
            titles.Children.Add(_label);
            titles.Children.Add(_version);
            titles.Children.Add(_file);
            var header = new Grid { ColumnSpacing = 16 };
            header.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            header.ColumnDefinitions.Add(new ColumnDefinition());
            header.Children.Add(iconBox);
            Grid.SetColumn(titles, 1);
            header.Children.Add(titles);

            _busy.Children.Add(_ring);
            _busy.Children.Add(_status);

            // While installing: the step and its bar. The bar fills from the
            // start side (the right in Hebrew, with the dialog's flow direction).
            _installing.Children.Add(_step);
            _installing.Children.Add(_bar);
            AutomationProperties.SetName(_bar, Loc.Get("InstallDialogTitle"));

            var top = new StackPanel { Spacing = 12 };
            top.Children.Add(header);
            top.Children.Add(_busy);
            top.Children.Add(_installing);
            top.Children.Add(_done);
            top.Children.Add(_problem);
            top.Children.Add(_newerData);
            top.Children.Add(_google);
            top.Children.Add(_signer);
            top.Children.Add(_permissionsHeader);

            // The list takes the height that is left and scrolls by itself. When
            // it scrolls, the scroll viewer is a tab stop, so arrows and Page Down
            // scroll it from the keyboard; it carries the list's name for Narrator. The end
            // margin keeps the scroll bar off the text (mirrored in Hebrew).
            _permissions.Margin = new Thickness(0, 0, 16, 0);
            _permissionsScroll.Content = _permissions;

            // A tab stop only when there is something to scroll, so a short list
            // adds no empty stop between the header and the buttons.
            void UpdateTabStop(object sender, SizeChangedEventArgs e) =>
                _permissionsScroll.IsTabStop = _permissionsScroll.ScrollableHeight > 0;
            _permissionsScroll.SizeChanged += UpdateTabStop;
            _permissions.SizeChanged += UpdateTabStop;
            AutomationProperties.SetName(_permissionsScroll, Loc.Get("InstallPermissionsHeader"));

            Root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            Root.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
            Root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            Root.Children.Add(top);
            Grid.SetRow(_permissionsScroll, 1);
            Root.Children.Add(_permissionsScroll);
            // Links in the browser that open the app (ADR 0199): part of what
            // the user confirms, beside the buttons and never scrolled away.
            var linksText = new StackPanel();
            linksText.Children.Add(new TextBlock { Text = Loc.Get("InstallLinks"), TextWrapping = TextWrapping.Wrap });
            linksText.Children.Add(_linkSchemes);
            _links.Content = linksText;
            AutomationProperties.SetName(_links, Loc.Get("InstallLinks"));
            _links.Click += (_, _) => _vm.OpensLinks = _links.IsChecked == true;
            var bottom = new StackPanel { Spacing = 8 };
            bottom.Children.Add(_links);
            _desktop.Click += (_, _) => _vm.AddsToDesktop = _desktop.IsChecked == true;
            bottom.Children.Add(_desktop);
            bottom.Children.Add(_trust);
            Grid.SetRow(bottom, 2);
            Root.Children.Add(bottom);
            Update();
        }

        /// <summary>
        /// The dialog content. The dialog's own content area does not scroll, so
        /// the grid gets a finite height (at most <c>MaxHeight</c>, less in a small
        /// window) and the star row gives the permission list what is left.
        /// </summary>
        public Grid Root { get; } = new() { RowSpacing = 12, MinWidth = 420, MaxHeight = 480 };

        public void Update()
        {
            _label.Text = _vm.Label;
            _version.Text = _vm.VersionText;
            _version.Visibility = Show(_vm.VersionText.Length > 0);
            _file.Text = _vm.FileName;
            var hasIcon = _vm.IconPath.Length > 0 && File.Exists(_vm.IconPath);
            _icon.Source = hasIcon ? new BitmapImage(new Uri(_vm.IconPath)) : null;
            _placeholder.Visibility = Show(!hasIcon);
            var installing = _vm.Stage == InstallStage.Installing;
            _busy.Visibility = Show(_vm.IsBusy);
            // The ring only while sysd reads the file; the bar shows the install.
            _ring.Visibility = Show(!installing);
            _ring.IsActive = !installing;
            _status.Text = _vm.StatusText;
            _installing.Visibility = Show(installing);
            _step.Text = _vm.ProgressText;
            _step.Visibility = Show(_vm.ProgressText.Length > 0);
            _bar.IsIndeterminate = _vm.IsProgressIndeterminate;
            _bar.Value = (_vm.ProgressFraction ?? 0) * 100;
            AutomationProperties.SetHelpText(_bar, _vm.ProgressText);
            _done.Text = _vm.Stage == InstallStage.Done ? _vm.StatusText : string.Empty;
            _done.Visibility = Show(_vm.Stage == InstallStage.Done);
            _problem.IsOpen = _vm.HasProblem;
            _problem.Severity = _vm.Stage == InstallStage.Unavailable ? InfoBarSeverity.Informational : InfoBarSeverity.Error;
            _problem.Title = _vm.Problem?.Title ?? string.Empty;
            _problem.Message = _vm.Problem?.Message ?? string.Empty;
            _google.IsOpen = _vm.HasGoogleHint;
            _google.Message = _vm.GoogleHint ?? string.Empty;
            _openGoogle.IsEnabled = !installing;
            // The hint takes lines of its own, not those of the permission list.
            var details = _vm.HasDetails && _vm.Stage is InstallStage.Confirm or InstallStage.Installing;
            _newerData.IsOpen = _vm.DeletesData && _vm.Stage == InstallStage.Confirm;
            _newerData.Message = _vm.NewerDataText;
            Root.MaxHeight = _vm.HasGoogleHint || _newerData.IsOpen ? 600 : 480;
            _signer.Text = _vm.SignerText;
            _signer.Visibility = Show(details && _vm.SignerText.Length > 0);
            _permissionsHeader.Visibility = Show(details);
            _trust.Visibility = Show(details);
            _links.Visibility = Show(details && _vm.AsksLinks);
            _links.IsEnabled = !installing;
            _linkSchemes.Text = _vm.LinksText;
            _desktop.Visibility = Show(details && _vm.AsksDesktop);
            _desktop.IsEnabled = !installing;
            _permissionsScroll.Visibility = Show(details);
            _permissions.Children.Clear();
            if (details)
            {
                if (_vm.PermissionList.Count == 0)
                {
                    _permissions.Children.Add(new TextBlock { Text = Loc.Get("InstallNoPermissions"), Opacity = 0.8 });
                }

                foreach (var p in _vm.PermissionList)
                {
                    _permissions.Children.Add(PermissionRow(p));
                }
            }
        }

        private static StackPanel PermissionRow(PermissionItem p)
        {
            var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 10 };
            row.Children.Add(new FontIcon
            {
                Glyph = p.IsSensitive ? "" : "",
                FontSize = 14,
                VerticalAlignment = VerticalAlignment.Top,
                Margin = new Thickness(0, 3, 0, 0),
            });
            var text = new StackPanel();
            text.Children.Add(new TextBlock { Text = p.Description, TextWrapping = TextWrapping.Wrap });
            text.Children.Add(new TextBlock
            {
                Text = p.Name,
                Style = Style("CaptionTextBlockStyle"),
                Opacity = 0.6,
                FlowDirection = FlowDirection.LeftToRight,
                HorizontalAlignment = App.IsRightToLeft ? HorizontalAlignment.Right : HorizontalAlignment.Left,
            });
            row.Children.Add(text);
            return row;
        }

        private static Visibility Show(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;

        private static Style Style(string key) => (Style)Application.Current.Resources[key];

        private static Brush Brush(string key) => (Brush)Application.Current.Resources[key];
    }
}
