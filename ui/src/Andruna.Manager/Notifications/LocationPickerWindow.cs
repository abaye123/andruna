using System.Text.Json;
using Andruna.Manager.Core.Location;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Localization;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.Web.WebView2.Core;
using Windows.Graphics;
using Windows.System;

namespace Andruna.Manager.Notifications;

/// <summary>
/// Choosing a location by hand (ADR 0136), for the location permission
/// dialog and the app page: a search of the offline city list
/// (Assets/places.tsv) and, only when the user opens it, a detailed map
/// (Leaflet in a WebView2, OpenStreetMap's tiles) where a click picks a
/// point. The result is the location and whether it is for all apps. It says
/// which of the two reaches the app (ADR 0145); for an app microG serves it
/// chooses neither for the user.
/// </summary>
internal sealed class LocationPickerWindow : Window
{
    private const int Width = 520;
    private static readonly Lazy<PlaceIndex> Places = new(() =>
        PlaceIndex.Load(Path.Combine(AppContext.BaseDirectory, "Assets", "places.tsv")));

    private readonly Action<ManualLocation?, bool> _done;
    private readonly ListView _results = new() { Height = 180, SelectionMode = ListViewSelectionMode.Single };
    private readonly TextBlock _chosen = new() { TextWrapping = TextWrapping.Wrap };
    private readonly Button _use;
    private readonly RadioButton _thisApp;
    private readonly RadioButton _allApps = new() { Content = Wrapped(Loc.Get("LocationPickerForAllApps")), GroupName = "scope" };
    private readonly TextBlock _reach = new() { TextWrapping = TextWrapping.Wrap };
    private bool _reachKnown;
    private readonly Grid _mapArea = new() { Height = 320, Visibility = Visibility.Collapsed };
    private ManualLocation? _choice;
    private bool _answered;

    /// <param name="appLabel">The app the location is for.</param>
    /// <param name="settings">What sysd knows of the app's location; null when it did not answer.</param>
    /// <param name="done">The chosen location (null: cancelled) and whether it is for all apps.</param>
    public LocationPickerWindow(string appLabel, Task<LocationSettings?> settings, Action<ManualLocation?, bool> done)
    {
        _done = done;
        Title = Loc.Get("LocationPickerTitle");
        SystemBackdrop = new MicaBackdrop();
        AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "Andruna.ico"));
        if (App.IsRightToLeft)
        {
            NativeWindow.SetRightToLeftLayout(this);
        }

        if (AppWindow.Presenter is OverlappedPresenter p)
        {
            p.IsMaximizable = false;
            p.IsMinimizable = false;
        }

        // The window's content is a grid with the language's direction, as in
        // the other dialogs: everything in it, the scroller included, takes
        // the direction from it. A scroller of the other direction around
        // the panel drew the panel wider than the window and cut it off in
        // Hebrew. The scroller scrolls up and down only, so the panel has
        // the window's width and its texts wrap.
        var root = new Grid
        {
            FlowDirection = App.FlowDirection,
            RequestedTheme = DialogTheme.Current,
        };
        root.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
        root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        var body = new StackPanel { Padding = new Thickness(24, 20, 24, 12), Spacing = 12 };
        var title = new TextBlock
        {
            Text = Loc.Get("LocationPickerTitle"),
            TextWrapping = TextWrapping.Wrap,
            Style = (Style)Application.Current.Resources["SubtitleTextBlockStyle"],
        };
        body.Children.Add(title);
        body.Children.Add(new TextBlock { Text = Loc.Get("LocationPickerIntro"), TextWrapping = TextWrapping.Wrap, Opacity = 0.8 });

        var search = new TextBox { PlaceholderText = Loc.Get("LocationPickerSearch") };
        AutomationName(search, Loc.Get("LocationPickerSearch"));
        search.TextChanged += (_, _) => Search(search.Text);
        body.Children.Add(search);
        _results.SelectionChanged += (_, _) =>
        {
            if (_results.SelectedItem is ListViewItem { Tag: Place place })
            {
                Choose(place.ToLocation(App.IsRightToLeft));
            }
        };
        body.Children.Add(_results);

        var mapButton = new Button { Content = Loc.Get("LocationPickerMap") };
        var mapNote = new TextBlock
        {
            Text = Loc.Get("LocationPickerMapNote"),
            TextWrapping = TextWrapping.Wrap,
            Style = (Style)Application.Current.Resources["CaptionTextBlockStyle"],
            Opacity = 0.8,
        };
        mapButton.Click += async (_, _) =>
        {
            mapButton.IsEnabled = false;
            await OpenMapAsync();
        };
        body.Children.Add(mapButton);
        body.Children.Add(mapNote);
        body.Children.Add(_mapArea);
        body.Children.Add(_chosen);

        // An app's name can be long: the choice's text wraps.
        _thisApp = new RadioButton { Content = Wrapped(Loc.Format("LocationPickerForThisApp", appLabel)), GroupName = "scope" };
        _thisApp.Checked += (_, _) => UpdateUse();
        _allApps.Checked += (_, _) => UpdateUse();
        body.Children.Add(_thisApp);
        body.Children.Add(_allApps);
        body.Children.Add(_reach);

        var scroller = new ScrollViewer
        {
            Content = body,
            HorizontalScrollMode = ScrollMode.Disabled,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
        };
        root.Children.Add(scroller);

        // Below the scroller, always in sight: the two buttons share the
        // width, the one that uses the place first, as in the other dialogs.
        var buttons = new Grid { ColumnSpacing = 8, Margin = new Thickness(24, 8, 24, 24) };
        buttons.ColumnDefinitions.Add(new ColumnDefinition());
        buttons.ColumnDefinitions.Add(new ColumnDefinition());
        _use = new Button
        {
            Content = Loc.Get("LocationPickerUse"),
            IsEnabled = false,
            HorizontalAlignment = HorizontalAlignment.Stretch,
            Style = (Style)Application.Current.Resources["AccentButtonStyle"],
        };
        _use.Click += (_, _) => Answer(_choice, _allApps.IsChecked == true);
        var cancel = new Button { Content = Loc.Get("DialogCancel"), HorizontalAlignment = HorizontalAlignment.Stretch };
        cancel.Click += (_, _) => Answer(null, false);
        Grid.SetColumn(cancel, 1);
        buttons.Children.Add(_use);
        buttons.Children.Add(cancel);
        Grid.SetRow(buttons, 1);
        root.Children.Add(buttons);

        var escape = new KeyboardAccelerator { Key = VirtualKey.Escape };
        escape.Invoked += (_, e) =>
        {
            e.Handled = true;
            Answer(null, false);
        };
        root.KeyboardAccelerators.Add(escape);

        Content = root;
        Closed += (_, _) => Answer(null, false);
        var scale = NativeWindow.GetScale(this);
        NativeWindow.CenterOverForeground(this, (int)(Width * scale), (int)(690 * scale));
        Activated += (_, _) => search.Focus(FocusState.Programmatic);
        _ = ShowReachAsync(appLabel, settings);
#if DEBUG
        var layout = Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_LAYOUT_PICKER");
        if (!string.IsNullOrEmpty(Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_SNAPSHOT_PICKER")) || !string.IsNullOrEmpty(layout))
        {
            search.Text = App.IsRightToLeft ? "חיפה" : "Haifa";
            Search(search.Text);
            if (_results.Items.Count > 0)
            {
                _results.SelectedIndex = 0;
            }

            DebugSnapshot.ScheduleIfRequested(root, "ANDRUNA_MANAGER_SNAPSHOT_PICKER");
            if (!string.IsNullOrEmpty(layout))
            {
                _ = WriteLayoutAsync(layout, root, [("title", title), ("search", search), ("results", _results), ("map", mapButton),
                    ("this-app", _thisApp), ("all-apps", _allApps), ("reach", _reach), ("use", _use), ("cancel", cancel)]);
            }
        }
#endif
    }

    private static TextBlock Wrapped(string text) => new() { Text = text, TextWrapping = TextWrapping.Wrap };

#if DEBUG
    /// <summary>
    /// Debug builds only (ANDRUNA_MANAGER_LAYOUT_PICKER): once the reach is
    /// shown, where the parts are in the window as it is seen (from its
    /// top left, whatever the language), for a test on a real desktop. The
    /// first line is the content's size; each other line a part's name and
    /// its left, top, right and bottom edges.
    /// </summary>
    private async Task WriteLayoutAsync(string path, FrameworkElement root, (string Name, FrameworkElement Element)[] parts)
    {
        while (!_reachKnown)
        {
            await Task.Delay(100);
        }

        await Task.Delay(1000);
        var lines = new List<string> { FormattableString.Invariant($"window {root.ActualWidth} {root.ActualHeight}") };
        foreach (var (name, e) in parts)
        {
            var r = e.TransformToVisual(null).TransformBounds(new Windows.Foundation.Rect(0, 0, e.ActualWidth, e.ActualHeight));
            lines.Add(FormattableString.Invariant($"{name} {r.Left} {r.Top} {r.Right} {r.Bottom}"));
        }

        await File.WriteAllLinesAsync(path + ".tmp", lines);
        File.Move(path + ".tmp", path, overwrite: true);
    }
#endif

    private static void AutomationName(DependencyObject o, string name) =>
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(o, name);

    private void Search(string query)
    {
        _results.Items.Clear();
        var found = Places.Value.Search(query);
        foreach (var p in found)
        {
            var text = new StackPanel();
            text.Children.Add(new TextBlock { Text = p.Label(App.IsRightToLeft) });
            if (p.Region.Length > 0)
            {
                text.Children.Add(new TextBlock
                {
                    Text = p.Region,
                    Opacity = 0.7,
                    Style = (Style)Application.Current.Resources["CaptionTextBlockStyle"],
                });
            }

            _results.Items.Add(new ListViewItem { Content = text, Tag = p });
        }

        if (found.Count == 0 && query.Trim().Length > 0)
        {
            _results.Items.Add(new ListViewItem { Content = Loc.Get("LocationPickerNoResults"), IsEnabled = false });
        }
    }

    private void Choose(ManualLocation l)
    {
        _choice = l;
        _chosen.Text = LocationText.Describe(l, Loc.Strings);
        UpdateUse();
    }

    /// <summary>A place, for whom, and the text on whom it reaches: then it can be used.</summary>
    private void UpdateUse() =>
        _use.IsEnabled = _choice is not null && _reachKnown && (_thisApp.IsChecked == true || _allApps.IsChecked == true);

    /// <summary>Says which choice reaches the app, once sysd answered (a few seconds at most).</summary>
    private async Task ShowReachAsync(string appLabel, Task<LocationSettings?> settings)
    {
        LocationSettings? s = null;
        try
        {
            s = await settings;
        }
        catch (Exception e)
        {
            // Without an answer the text is the one for any app.
            System.Diagnostics.Debug.WriteLine($"Andruna: the location settings were not read: {e.Message}");
        }

        _reach.Text = LocationText.Reach(appLabel, s, Loc.Strings);
        if (LocationText.StartsWithThisApp(s) && _allApps.IsChecked != true)
        {
            _thisApp.IsChecked = true;
        }

        _reachKnown = true;
        UpdateUse();
    }

    /// <summary>
    /// The detailed map: Leaflet from the manager's own files (a virtual host
    /// in the WebView2), OpenStreetMap's tiles from the network, with
    /// Andruna's user agent. Links in the map open in the default browser.
    /// </summary>
    private async Task OpenMapAsync()
    {
        _mapArea.Visibility = Visibility.Visible;
        AppWindow.Resize(new SizeInt32(AppWindow.Size.Width, (int)(AppWindow.Size.Height + (320 * NativeWindow.GetScale(this)))));
        var web = new WebView2();
        _mapArea.Children.Add(web);
        try
        {
            var data = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Andruna", "cache", "map-webview");
            var env = await CoreWebView2Environment.CreateWithOptionsAsync(null, data, new CoreWebView2EnvironmentOptions());
            await web.EnsureCoreWebView2Async(env);
            var core = web.CoreWebView2;
            core.Settings.UserAgent = $"Andruna/{typeof(App).Assembly.GetName().Version} (location picker)";
            core.Settings.AreDevToolsEnabled = false;
            core.Settings.AreDefaultContextMenusEnabled = false;
            core.Settings.IsStatusBarEnabled = false;
            core.SetVirtualHostNameToFolderMapping(
                "andruna-map.invalid", Path.Combine(AppContext.BaseDirectory, "Assets", "map"), CoreWebView2HostResourceAccessKind.Deny);
            core.NewWindowRequested += (_, e) =>
            {
                e.Handled = true;
                OpenExternal(e.Uri);
            };
            core.NavigationStarting += (_, e) =>
            {
                if (!e.Uri.StartsWith("https://andruna-map.invalid/", StringComparison.Ordinal))
                {
                    e.Cancel = true;
                    OpenExternal(e.Uri);
                }
            };
            core.WebMessageReceived += (_, e) => OnMapClick(e.WebMessageAsJson);
            var start = _choice;
            var query = start is null
                ? "z=2"
                : FormattableString.Invariant($"lat={start.Latitude}&lon={start.Longitude}&z=11");
            core.Navigate("https://andruna-map.invalid/map.html?" + query);
        }
        catch (Exception e) when (e is System.Runtime.InteropServices.COMException or FileNotFoundException or InvalidOperationException)
        {
            _mapArea.Children.Clear();
            _mapArea.Children.Add(new TextBlock { Text = Loc.Format("LocationPickerMapUnavailable", e.Message), TextWrapping = TextWrapping.Wrap });
        }
    }

    private static void OpenExternal(string uri)
    {
        if (Uri.TryCreate(uri, UriKind.Absolute, out var u) && u.Scheme == Uri.UriSchemeHttps)
        {
            _ = Launcher.LaunchUriAsync(u);
        }
    }

    private void OnMapClick(string json)
    {
        try
        {
            using var doc = JsonDocument.Parse(json);
            var r = doc.RootElement;
            var lat = r.GetProperty("lat").GetDouble();
            var lon = r.GetProperty("lon").GetDouble();
            var acc = (uint)Math.Clamp(r.GetProperty("accuracy").GetDouble(), 1, ManualLocation.MaxAccuracyM);
            if (ManualLocation.FromDegrees(lat, lon, acc, LocationText.MapPoint(lat, lon, Loc.Strings)) is { } l)
            {
                Choose(l);
            }
        }
        catch (Exception e) when (e is JsonException or KeyNotFoundException or InvalidOperationException or FormatException)
        {
            // Not a click of the map page: ignored.
        }
    }

    private void Answer(ManualLocation? l, bool allApps)
    {
        if (_answered)
        {
            return;
        }

        _answered = true;
        _done(l, allApps);
        Close();
    }
}
