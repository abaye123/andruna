using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>Version and architecture of the running app, for the About section.</summary>
public sealed record AppIdentity(string Version, string Architecture);

/// <summary>
/// Settings (M-5) and About (M-6). Changes are saved at once. A theme change
/// applies at once; a language change applies after a restart, because the
/// whole window, including its reading direction, is built for one language.
/// </summary>
public sealed class SettingsViewModel : ObservableObject
{
    private readonly SettingsStore _store;
    private readonly WindowSizeStore _windows;
    private WindowSizeChoices _windowChoices;
    private readonly CameraSettingsStore? _camera;
    private bool _imageInPlace;
    private readonly AlarmSettingsStore? _alarms;
    private bool _alarmsWakePc;
    private readonly GraphicsSettingsStore? _graphics;
    private bool _vulkanForApps;
    private readonly string _productVersion;
    private readonly IStrings _strings;
    private readonly ServiceConnection _service;
    private readonly AppLanguage _startupLanguage;
    private ManagerSettings _settings;
    private string? _saveError;
    private string _serviceText;
    private string _serviceDetail = string.Empty;

    /// <summary>How often About asks sysd for its state while the page is visible.</summary>
    public static readonly TimeSpan ServiceWatchInterval = TimeSpan.FromSeconds(1);

    public SettingsViewModel(SettingsStore store, ManagerSettings current, AppLanguage startupLanguage, AppIdentity identity, ServiceConnection service, IStrings strings, WindowSizeStore windows, CameraSettingsStore? camera = null, AlarmSettingsStore? alarms = null, GraphicsSettingsStore? graphics = null)
    {
        _store = store;
        _windows = windows;
        _windowChoices = windows.Load();
        _camera = camera;
        _imageInPlace = camera?.LoadImageInPlace() ?? false;
        _alarms = alarms;
        _alarmsWakePc = alarms?.LoadWake() ?? false;
        _graphics = graphics;
        _vulkanForApps = graphics?.LoadVulkan() ?? true;
        _settings = current;
        _startupLanguage = startupLanguage;
        _service = service;
        _strings = strings;
        VersionText = strings.Format("AboutVersionFormat", Unbroken(identity.Version), identity.Architecture);
        _productVersion = identity.Version;
        _serviceText = strings.Get("AboutServiceChecking");
    }

    /// <summary>
    /// The version to show for sysd: what it reports, or the manager's full
    /// product version (0.1.0-alpha.2) when sysd reports only its numeric
    /// part (0.1.0) of the same release, so the service is not shown as a
    /// different, final release.
    /// </summary>
    public static string ServiceVersion(string reported, string product) =>
        !string.IsNullOrEmpty(reported) && product.StartsWith(reported + "-", StringComparison.Ordinal) ? product : reported;

    /// <summary>
    /// A version for a sentence: left to right as a whole, and its hyphens do
    /// not break the line (0.1.0-alpha.2 stays whole; U+2011, the
    /// non-breaking hyphen). Left-to-right marks (U+200E) around it, not an
    /// isolate: WinUI's text layout ignores the isolates, and in a Hebrew
    /// sentence the version was shown as "alpha.2-0.1.0".
    /// </summary>
    public static string Unbroken(string version) => "\u200e" + version.Replace('-', '\u2011') + "\u200e";

    /// <summary>Raised after the theme setting changed, so the window can apply it.</summary>
    public event EventHandler<AppTheme>? ThemeChanged;

    public string VersionText { get; }

    public string ServiceText
    {
        get => _serviceText;
        private set => SetProperty(ref _serviceText, value);
    }

    /// <summary>Uptime, running app processes and process id; or what to do when the service is not available.</summary>
    public string ServiceDetail
    {
        get => _serviceDetail;
        private set
        {
            if (SetProperty(ref _serviceDetail, value))
            {
                OnPropertyChanged(nameof(HasServiceDetail));
            }
        }
    }

    public bool HasServiceDetail => !string.IsNullOrEmpty(ServiceDetail);

    /// <summary>Index into System, Hebrew, English (the order of <see cref="AppLanguage"/>).</summary>
    public int LanguageIndex
    {
        get => (int)_settings.Language;
        set
        {
            if (value < 0 || value == (int)_settings.Language)
            {
                return;
            }

            Update(_settings with { Language = (AppLanguage)value });
            OnPropertyChanged();
            OnPropertyChanged(nameof(RestartRequired));
        }
    }

    /// <summary>Index into System, Light, Dark (the order of <see cref="AppTheme"/>).</summary>
    public int ThemeIndex
    {
        get => (int)_settings.Theme;
        set
        {
            if (value < 0 || value == (int)_settings.Theme)
            {
                return;
            }

            Update(_settings with { Theme = (AppTheme)value });
            OnPropertyChanged();
            ThemeChanged?.Invoke(this, _settings.Theme);
        }
    }

    /// <summary>Look for a newer version of Andruna by itself (ADR 0193).</summary>
    public bool AutoCheckUpdates
    {
        get => _settings.AutoCheckUpdates;
        set
        {
            if (value == _settings.AutoCheckUpdates)
            {
                return;
            }

            Update(_settings with { AutoCheckUpdates = value });
            OnPropertyChanged();
            UpdatesChanged?.Invoke(this, _settings);
        }
    }

    /// <summary>Install a waiting update once Andruna and its apps are closed (ADR 0193).</summary>
    public bool AutoInstallUpdates
    {
        get => _settings.AutoInstallUpdates;
        set
        {
            if (value == _settings.AutoInstallUpdates)
            {
                return;
            }

            Update(_settings with { AutoInstallUpdates = value });
            OnPropertyChanged();
            UpdatesChanged?.Invoke(this, _settings);
        }
    }

    /// <summary>Tell about answers to followed reports (ADR 0266).</summary>
    public bool CheckFollowedReports
    {
        get => _settings.CheckFollowedReports;
        set
        {
            if (value == _settings.CheckFollowedReports)
            {
                return;
            }

            Update(_settings with { CheckFollowedReports = value });
            OnPropertyChanged();
            FollowedReportsChanged?.Invoke(this, value);
        }
    }

    /// <summary>Raised after <see cref="CheckFollowedReports"/> changed, so the check follows at once.</summary>
    public event EventHandler<bool>? FollowedReportsChanged;

    /// <summary>Raised after one of the update switches changed, so the updater follows at once.</summary>
    public event EventHandler<ManagerSettings>? UpdatesChanged;

    public bool RestartRequired => _settings.Language != _startupLanguage;

    /// <summary>
    /// The size every app's window opens at unless the app has its own: an
    /// index into Phone portrait, Phone landscape, Tablet portrait, Tablet
    /// landscape, Large (the order of <see cref="WindowSizePreset"/>). sysd reads
    /// it when it opens a window.
    /// </summary>
    public int WindowSizeIndex
    {
        get => (int)_windowChoices.Default;
        set
        {
            if (value < 0 || value > (int)WindowSizePreset.Large || value == (int)_windowChoices.Default)
            {
                return;
            }

            UpdateWindows(_windowChoices with { Default = (WindowSizePreset)value });
            OnPropertyChanged();
        }
    }

    /// <summary>Apps open at the size and place the user last left their window.</summary>
    public bool RememberWindowSize
    {
        get => _windowChoices.Remember;
        set
        {
            if (value == _windowChoices.Remember)
            {
                return;
            }

            UpdateWindows(_windowChoices with { Remember = value });
            OnPropertyChanged();
        }
    }

    /// <summary>
    /// The title bar of an app's window takes the app's color (ADR 0166);
    /// off: the Windows style. Open windows change at once.
    /// </summary>
    public bool AppColoredTitleBar
    {
        get => _windowChoices.AppTitleBar;
        set
        {
            if (value == _windowChoices.AppTitleBar)
            {
                return;
            }

            UpdateWindows(_windowChoices with { AppTitleBar = value });
            OnPropertyChanged();
        }
    }

    /// <summary>
    /// The two-finger touchpad swipe that goes back, as an index of
    /// <see cref="SwipeBack"/> (ADR 0290). Open windows change at once.
    /// </summary>
    public int SwipeBackIndex
    {
        get => (int)_windowChoices.SwipeBack;
        set
        {
            if (value < 0 || value > (int)SwipeBack.Right || value == (int)_windowChoices.SwipeBack)
            {
                return;
            }

            UpdateWindows(_windowChoices with { SwipeBack = (SwipeBack)value });
            OnPropertyChanged();
        }
    }

    /// <summary>
    /// Closing an app's last window with X ends the app (ADR 0291). Off by
    /// default; applies from the next window closed.
    /// </summary>
    public bool CloseEndsApp
    {
        get => _windowChoices.CloseEndsApp;
        set
        {
            if (value == _windowChoices.CloseEndsApp)
            {
                return;
            }

            UpdateWindows(_windowChoices with { CloseEndsApp = value });
            OnPropertyChanged();
        }
    }

    /// <summary>
    /// Camera: an app that takes a photo may get an image file the user chooses
    /// instead (ADR 0175). Off by default; sysd reads it at the next camera use.
    /// </summary>
    public bool ImageInPlaceOfCamera
    {
        get => _imageInPlace;
        set
        {
            if (value == _imageInPlace || _camera is null)
            {
                return;
            }

            try
            {
                _camera.SaveImageInPlace(value);
                _imageInPlace = value;
                SaveError = null;
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                SaveError = _strings.Get("SettingsSaveFailed");
            }

            OnPropertyChanged();
        }
    }

    /// <summary>
    /// An app's alarm that must be on time wakes the sleeping PC (ADR 0234).
    /// Off by default; sysd reads it within a minute, and when it ends.
    /// </summary>
    public bool AlarmsWakePc
    {
        get => _alarmsWakePc;
        set
        {
            if (value == _alarmsWakePc || _alarms is null)
            {
                return;
            }

            try
            {
                _alarms.SaveWake(value);
                _alarmsWakePc = value;
                SaveError = null;
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                SaveError = _strings.Get("SettingsSaveFailed");
            }

            OnPropertyChanged();
        }
    }

    /// <summary>
    /// Apps may use Vulkan where the graphics driver has it (ADR 0265). On by
    /// default; sysd reads it at each start of an app.
    /// </summary>
    public bool VulkanForApps
    {
        get => _vulkanForApps;
        set
        {
            if (value == _vulkanForApps || _graphics is null)
            {
                return;
            }

            try
            {
                _graphics.SaveVulkan(value);
                _vulkanForApps = value;
                SaveError = null;
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                SaveError = _strings.Get("SettingsSaveFailed");
            }

            OnPropertyChanged();
        }
    }

    /// <summary>Why the last change could not be saved, or null.</summary>
    public string? SaveError
    {
        get => _saveError;
        private set
        {
            if (SetProperty(ref _saveError, value))
            {
                OnPropertyChanged(nameof(HasSaveError));
            }
        }
    }

    public bool HasSaveError => SaveError is not null;

    public async Task LoadServiceInfoAsync(CancellationToken ct = default) => Show(await _service.CheckAsync(ct));

    /// <summary>
    /// Keeps the service state current while About is visible: one check (which
    /// starts sysd if needed, as the other pages do), then a probe every
    /// <paramref name="interval"/> that does not start sysd, so a stopped,
    /// restarted or faulted sysd shows as such. Runs until <paramref name="ct"/>
    /// is cancelled; the properties change on the caller's context.
    /// </summary>
    public async Task WatchServiceAsync(TimeSpan interval, CancellationToken ct)
    {
        try
        {
            await LoadServiceInfoAsync(ct);
            using var timer = new PeriodicTimer(interval);
            while (await timer.WaitForNextTickAsync(ct))
            {
                Show(await _service.ProbeAsync(ct));
            }
        }
        catch (OperationCanceledException) when (ct.IsCancellationRequested)
        {
        }
    }

    private void Show(ServiceSnapshot snapshot)
    {
        if (snapshot.State == ServiceState.Running)
        {
            var status = snapshot.Status!;
            ServiceText = _strings.Format("AboutServiceRunningFormat", Unbroken(ServiceVersion(status.Version, _productVersion)));
            ServiceDetail = _strings.Format("AboutServiceStatusFormat", FormatUptime(status.UptimeMs), status.Hosts, status.Pid);
        }
        else
        {
            var problem = ServiceMessages.For(snapshot, _strings)!;
            ServiceText = problem.Title;
            ServiceDetail = problem.Message;
        }
    }

    /// <summary>Uptime as h:mm:ss; days are counted in the hours.</summary>
    public static string FormatUptime(ulong ms)
    {
        var t = TimeSpan.FromMilliseconds(Math.Min(ms, (ulong)TimeSpan.MaxValue.TotalMilliseconds - 1));
        return $"{(long)t.TotalHours}:{t.Minutes:00}:{t.Seconds:00}";
    }

    private void UpdateWindows(WindowSizeChoices next)
    {
        // Per-app choices made on app pages since this page opened are kept.
        _windowChoices = _windows.Load() with { Default = next.Default, Remember = next.Remember, AppTitleBar = next.AppTitleBar, SwipeBack = next.SwipeBack, CloseEndsApp = next.CloseEndsApp };
        try
        {
            _windows.Save(_windowChoices);
            SaveError = null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            SaveError = _strings.Get("SettingsSaveFailed");
        }
    }

    private void Update(ManagerSettings next)
    {
        _settings = next;
        try
        {
            _store.Save(next);
            SaveError = null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            SaveError = _strings.Get("SettingsSaveFailed");
        }
    }
}
