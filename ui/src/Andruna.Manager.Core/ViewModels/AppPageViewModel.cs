using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>
/// The page of one installed app (M-2): what sysd reports for the package
/// (label, icon, version, size), its data size on disk, the permissions its
/// APK requests (read by sysd), the size its window opens at (ADR 0109), and
/// the actions Open, Pin to Start, Clear cache, Clear data and Uninstall.
/// For an app that requests location, what Windows can tell about the PC's
/// position and the locations chosen by hand for it and for all apps
/// (ADR 0136), which the page changes.
/// Clearing goes through sysd (ClearPackageData), which stops the app before
/// it clears all of its data; an older sysd without the request makes both
/// buttons say "not available".
/// </summary>
public sealed class AppPageViewModel : ObservableObject
{
    private readonly ServiceConnection _service;
    private readonly IStrings _strings;
    private readonly AppPageServices _services;
    private bool _isLoading;
    private UserMessage? _problem;
    private UserMessage? _notice;
    private PackageSummary? _package;
    private IReadOnlyList<PermissionItem> _permissions = [];
    private string _permissionsNote = string.Empty;
    private string _dataSizeText = string.Empty;
    private bool _uninstalled;
    private bool _uninstallAvailable = true;
    private bool _clearAvailable = true;
    private bool _clearing;
    private readonly WindowSizeStore _windows;
    private readonly JoystickStore _joystick;
    private readonly TaskWindowsStore _taskWindows;
    private readonly OpenByDefaultStore _defaults;
    private LocationSettings? _location;
    private bool _requestsLocation;
    private InstallerSourceInfo? _installer;
    private DesktopShortcutInfo? _desktop;
    private bool _changingDesktop;
    private AppLinksInfo? _links;
    private bool _changingLinks;
    private SiteLinksInfo? _sites;
    private bool _changingSites;
    private AppNetworkInfo? _network;
    private bool _changingNetwork;
    private bool _enteringProxy;
    private bool _runsInBackground;
    private bool _stopping;
    private IReadOnlyList<PermissionToggle> _toggles = [];
    private IReadOnlyList<string> _requested = [];
    private bool _changingPermission;
    private bool _changingInstaller;

    public AppPageViewModel(string packageName, ServiceConnection service, IStrings strings, AppPageServices services)
    {
        PackageName = packageName;
        _service = service;
        _strings = strings;
        _services = services;
        _permissionsNote = strings.Get("AppPermissionsLoading");
        _windows = new WindowSizeStore(services.Paths.System);
        _joystick = new JoystickStore(services.Paths.System);
        _taskWindows = new TaskWindowsStore(services.Paths.System);
        _defaults = new OpenByDefaultStore(services.Paths.System);
    }

    public string PackageName { get; }

    public bool IsLoading
    {
        get => _isLoading;
        private set => SetProperty(ref _isLoading, value);
    }

    public UserMessage? Problem
    {
        get => _problem;
        private set
        {
            if (SetProperty(ref _problem, value))
            {
                OnPropertyChanged(nameof(HasProblem));
            }
        }
    }

    public bool HasProblem => Problem is not null;

    /// <summary>The result of the last action (opened, shortcut created, uninstalled), or null.</summary>
    public UserMessage? Notice
    {
        get => _notice;
        private set
        {
            if (SetProperty(ref _notice, value))
            {
                OnPropertyChanged(nameof(HasNotice));
            }
        }
    }

    public bool HasNotice => Notice is not null;

    private PackageInfo? Info => _package?.Info;

    public string Title => Info is { Label.Length: > 0 } i ? i.Label : PackageName;

    public string VersionText => Info is { } i ? _strings.Format("AppVersionFormat", PackageList.FormatVersion(i)) : _strings.Get("AppVersionUnknown");

    public string SizeText => Info is { } i ? PackageList.FormatSize(i.SizeBytes) : _strings.Get("AppNotAvailableYet");

    public string InstalledText => Info is { InstalledMs: > 0 } i
        ? DateTimeOffset.FromUnixTimeMilliseconds((long)i.InstalledMs).ToLocalTime().ToString("d", System.Globalization.CultureInfo.CurrentCulture)
        : string.Empty;

    public string DataSizeText
    {
        get => _dataSizeText;
        private set => SetProperty(ref _dataSizeText, value);
    }

    public string IconPath => Info?.IconPngPath ?? string.Empty;

    public bool HasIcon => IconPath.Length > 0 && File.Exists(IconPath);

    /// <summary>True once sysd reported the package as installed.</summary>
    public bool IsInstalled => _package is not null && !_uninstalled;

    /// <summary>Installed, with a launcher activity (or an older sysd that does not say).</summary>
    public bool CanOpen => IsInstalled && AppOpening.CanOpen(Info);

    /// <summary>Pinning needs the package's AppUserModelID, which comes with ListPackageInfo.</summary>
    public bool CanPin => IsInstalled && Info is not null;

    public bool CanUninstall => IsInstalled && _uninstallAvailable;

    /// <summary>Clear cache and Clear data: installed, a sysd that has the request, no clearing under way.</summary>
    public bool CanClearData => IsInstalled && _clearAvailable && !_clearing;

    /// <summary>The note under the clear buttons when sysd cannot clear (an older version).</summary>
    public bool ClearUnavailable => !_clearAvailable;

    public IReadOnlyList<PermissionItem> PermissionList
    {
        get => _permissions;
        private set
        {
            if (SetProperty(ref _permissions, value))
            {
                OnPropertyChanged(nameof(HasPermissions));
            }
        }
    }

    public bool HasPermissions => PermissionList.Count > 0;

    /// <summary>Why no permissions are listed (loading, none requested, not available), or empty when they are.</summary>
    public string PermissionsNote
    {
        get => _permissionsNote;
        private set => SetProperty(ref _permissionsNote, value);
    }

    public async Task LoadAsync()
    {
        IsLoading = true;
        try
        {
            var snapshot = await _service.CheckAsync();
            if (snapshot.State != ServiceState.Running)
            {
                Problem = ServiceMessages.For(snapshot, _strings);
                PermissionsNote = string.Empty;
                return;
            }

            var (list, _) = await PackageList.LoadAsync(_service.Client, _services.Locale);
            if (!list.IsOk)
            {
                Problem = ServiceMessages.ForResult(list, _service.Host.IsInstalled, _strings);
                PermissionsNote = string.Empty;
                return;
            }

            _package = list.Value!.FirstOrDefault(p => p.Name == PackageName);
            Problem = _package is null
                ? new UserMessage(_strings.Get("AppNotFoundTitle"), _strings.Format("AppNotFoundMessage", PackageName))
                : null;
            RaiseHeader();
            if (_package is null)
            {
                PermissionsNote = string.Empty;
                return;
            }

            DataSizeText = PackageList.FormatSize(await Task.Run(() => AndrunaPaths.DirectorySize(_services.Paths.DataDir(PackageName))));
            await LoadRunningAsync();
            await LoadDesktopShortcutAsync();
            await LoadInstallerSourceAsync();
            await LoadLinksAsync();
            await LoadSitesAsync();
            await LoadNetworkAsync();
            await LoadPermissionsAsync();
        }
        finally
        {
            IsLoading = false;
        }
    }

    /// <summary>Opens the app through andruna-launch, as its Start menu shortcut does.</summary>
    public void Open() => Notice = AppOpening.Open(_services.Launcher, _strings, PackageName, Title);

    /// <summary>
    /// Makes sure the app has its Start menu shortcut (andruna-launch with
    /// the package's AppUserModelID) and tells the user how to pin it:
    /// Windows lets only the user pin desktop apps to Start.
    /// </summary>
    public void PinToStart()
    {
        if (Info is not { } info)
        {
            return;
        }

        var shortcut = new AppShortcut(Title, PackageName, null, info.AppUserModelId, info.IconIcoPath);
        try
        {
            var existed = _services.StartMenu.Exists(shortcut);
            if (!existed)
            {
                _services.StartMenu.Create(shortcut);
            }

            Notice = new UserMessage(_strings.Get("AppPinTitle"), _strings.Format("AppPinMessage", Title));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or System.Runtime.InteropServices.COMException)
        {
            Notice = new UserMessage(_strings.Get("AppPinFailedTitle"), _strings.Format("AppPinFailedMessage", e.Message));
        }
    }

    /// <summary>
    /// Clears the app's cache, or all of its data (sysd stops the app first;
    /// its files, settings, sign-ins and keystore keys are deleted), then
    /// measures the data size again.
    /// </summary>
    public async Task ClearAsync(bool cacheOnly)
    {
        _clearing = true;
        OnPropertyChanged(nameof(CanClearData));
        try
        {
            var r = await _service.Client.ClearPackageDataAsync(PackageName, cacheOnly);
            if (r.IsOk)
            {
                var freed = PackageList.FormatSize(r.Value);
                Notice = cacheOnly
                    ? new UserMessage(_strings.Get("AppCacheClearedTitle"), _strings.Format("AppCacheClearedMessage", Title, freed))
                    : new UserMessage(_strings.Get("AppDataClearedTitle"), _strings.Format("AppDataClearedMessage", Title, freed));
            }
            else if (r.IsUnsupported)
            {
                _clearAvailable = false;
                OnPropertyChanged(nameof(ClearUnavailable));
                Notice = new UserMessage(_strings.Get("AppClearUnavailableTitle"), _strings.Get("AppClearUnavailableMessage"));
            }
            else
            {
                Notice = new UserMessage(
                    _strings.Get(cacheOnly ? "AppClearCacheFailedTitle" : "AppClearDataFailedTitle"),
                    r.ErrorCode is { } code ? ServiceMessages.ForError(code, _strings) : ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings).Message);
            }

            DataSizeText = PackageList.FormatSize(await Task.Run(() => AndrunaPaths.DirectorySize(_services.Paths.DataDir(PackageName))));
        }
        finally
        {
            _clearing = false;
            OnPropertyChanged(nameof(CanClearData));
        }
    }

    /// <summary>Saving the app's data to a file, or restoring it (ADR 0263).</summary>
    public BackupViewModel Backup(bool restore) => new(PackageName, Title, _service, _strings, restore);

    /// <summary>
    /// While <paramref name="work"/> saves or restores the app's data, the
    /// buttons that change it are off; then the page shows what it ended with
    /// (null: the user cancelled).
    /// </summary>
    public async Task BackUpAsync(Func<Task<UserMessage?>> work)
    {
        if (!CanClearData)
        {
            return;
        }

        _clearing = true;
        OnPropertyChanged(nameof(CanClearData));
        try
        {
            if (await work() is { } end)
            {
                Notice = end;
            }

            DataSizeText = PackageList.FormatSize(await Task.Run(() => AndrunaPaths.DirectorySize(_services.Paths.DataDir(PackageName))));
        }
        finally
        {
            _clearing = false;
            OnPropertyChanged(nameof(CanClearData));
        }
    }

    /// <summary>
    /// The sign-ins saved for the app (ADR 0208), which the uninstall dialog
    /// offers to delete; none when sysd does not answer.
    /// </summary>
    public async Task<IReadOnlyList<ulong>> SavedPasswordsAsync()
    {
        if (_service.Client is not IPasswordClient passwords)
        {
            return [];
        }

        var r = await passwords.ListPasswordsAsync(string.Empty);
        return r.IsOk
            ? r.Value!.Entries.Where(e => e.Owner.Package == PackageName && e.Owner.App == PasswordApp.Installed).Select(e => e.Owner.Id).ToList()
            : [];
    }

    /// <summary>
    /// Removes the app; its data is kept when <paramref name="keepData"/>.
    /// Its saved sign-ins stay, except <paramref name="deletePasswords"/>.
    /// </summary>
    public async Task UninstallAsync(bool keepData, IReadOnlyList<ulong>? deletePasswords = null)
    {
        var r = await _service.Client.UninstallPackageAsync(PackageName, keepData);
        if (r.IsOk)
        {
            _uninstalled = true;
            Notice = new UserMessage(_strings.Get("AppUninstalledTitle"), _strings.Format("AppUninstalledMessage", Title));
            if (deletePasswords is { Count: > 0 } && _service.Client is IPasswordClient passwords
                && !(await passwords.DeletePasswordsAsync(deletePasswords)).IsOk)
            {
                Notice = new UserMessage(_strings.Get("AppUninstalledTitle"), _strings.Get("AppUninstallPasswordsStay"));
            }
        }
        else if (r.IsUnsupported)
        {
            _uninstallAvailable = false;
            Notice = new UserMessage(_strings.Get("AppUninstallUnavailableTitle"), _strings.Get("AppUninstallUnavailableMessage"));
        }
        else
        {
            Notice = new UserMessage(
                _strings.Get("AppUninstallFailedTitle"),
                r.ErrorCode is { } code ? ServiceMessages.ForError(code, _strings) : ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings).Message);
        }

        RaiseHeader();
    }

    /// <summary>
    /// The app's window size: 0 is the default from Settings, then Phone
    /// portrait, Phone landscape, Tablet portrait, Tablet landscape, Large. A
    /// change also forgets the size sysd saved for the app, so the next window
    /// opens at the new choice.
    /// </summary>
    public int WindowSizeIndex
    {
        get => _windows.Load().For(PackageName) is { } p ? (int)p + 1 : 0;
        set
        {
            if (value < 0 || value > (int)WindowSizePreset.Large + 1 || value == WindowSizeIndex)
            {
                return;
            }

            Try(() => _windows.SetApp(PackageName, value == 0 ? null : (WindowSizePreset)(value - 1)));
            OnPropertyChanged();
            RaiseSavedSize();
        }
    }

    /// <summary>sysd saved where the user last left the app's window, and the next one opens there.</summary>
    public bool HasSavedWindowSize => _windows.HasSaved(PackageName);

    public string SavedWindowSizeText => _strings.Get(HasSavedWindowSize ? "AppWindowSizeSaved" : "AppWindowSizeNotSaved");

    /// <summary>Forgets the saved size: the next window opens at the app's preset.</summary>
    public void ResetWindowSize()
    {
        Try(() => _windows.ResetSaved(PackageName));
        RaiseSavedSize();
    }

    /// <summary>
    /// The app's documents open in windows of their own (ADR 0270), as they do by default; false:
    /// in the app's one window. The app takes a change when it starts next.
    /// </summary>
    public bool SeveralWindows
    {
        get => _taskWindows.Several(PackageName);
        set
        {
            if (value == SeveralWindows)
            {
                return;
            }

            Try(() => _taskWindows.Save(PackageName, value), "AppSeveralWindowsFailedTitle");
            OnPropertyChanged();
        }
    }

    /// <summary>
    /// The arrow keys steer a virtual touch stick in the app's window (ADR 0228); off by
    /// default. sysd applies a change to an open window.
    /// </summary>
    public bool JoystickOn
    {
        get => _joystick.Load(PackageName).On;
        set => SetJoystick(c => c with { On = value });
    }

    /// <summary>W, A, S and D steer too.</summary>
    public bool JoystickWasd
    {
        get => _joystick.Load(PackageName).Wasd;
        set => SetJoystick(c => c with { Wasd = value });
    }

    /// <summary>The stick's radius, percent of the window's shorter side (2 to 50).</summary>
    public double JoystickRadius
    {
        get => _joystick.Load(PackageName).RadiusPercent;
        set => SetJoystick(c => c with
        {
            RadiusPercent = Math.Clamp((int)Math.Round(value), JoystickChoice.MinRadius, JoystickChoice.MaxRadius),
        });
    }

    /// <summary>The user chose the stick's center in the app's window ("Set stick position").</summary>
    public bool HasJoystickAnchor => _joystick.HasAnchor(PackageName);

    public string JoystickAnchorText => _strings.Get(HasJoystickAnchor ? "AppJoystickAnchorSet" : "AppJoystickAnchorDefault");

    /// <summary>The stick goes back to its default place.</summary>
    public void ResetJoystickAnchor()
    {
        Try(() => _joystick.ResetAnchor(PackageName), "AppJoystickFailedTitle");
        RaiseJoystick();
    }

    private void SetJoystick(Func<JoystickChoice, JoystickChoice> change)
    {
        var current = _joystick.Load(PackageName);
        var next = change(current);
        if (next == current)
        {
            return;
        }

        Try(() => _joystick.Save(PackageName, next), "AppJoystickFailedTitle");
        RaiseJoystick();
    }

    private void RaiseJoystick()
    {
        OnPropertyChanged(nameof(JoystickOn));
        OnPropertyChanged(nameof(JoystickWasd));
        OnPropertyChanged(nameof(JoystickRadius));
        OnPropertyChanged(nameof(HasJoystickAnchor));
        OnPropertyChanged(nameof(JoystickAnchorText));
    }

    /// <summary>The user chose to always open something with the app.</summary>
    public bool HasDefaults => _defaults.HasAny(PackageName);

    public string DefaultsText => _strings.Get(HasDefaults ? "AppDefaultsSet" : "AppDefaultsNone");

    /// <summary>Asks again which app opens what opened with this one.</summary>
    public void ClearDefaults()
    {
        Try(() => _defaults.Clear(PackageName), "AppDefaultsFailedTitle");
        OnPropertyChanged(nameof(HasDefaults));
        OnPropertyChanged(nameof(DefaultsText));
    }

    private void Try(Action change, string failedTitle = "AppWindowSizeFailedTitle")
    {
        try
        {
            change();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            Notice = new UserMessage(_strings.Get(failedTitle), e.Message);
        }
    }

    private void RaiseSavedSize()
    {
        OnPropertyChanged(nameof(HasSavedWindowSize));
        OnPropertyChanged(nameof(SavedWindowSizeText));
    }

    /// <summary>The app requests location: the page shows the location card.</summary>
    public bool ShowsLocation
    {
        get => _requestsLocation;
        private set => SetProperty(ref _requestsLocation, value);
    }

    public string LocationWindowsText => _strings.Format(
        "AppLocationWindows", Location.LocationText.State(_location?.Windows ?? WindowsLocation.Unknown, _strings));

    public string LocationAppText => _strings.Format(
        "AppLocationForApp", _location?.App is { } l ? Location.LocationText.Describe(l, _strings) : _strings.Get("AppLocationNone"));

    public string LocationAllText => _strings.Format(
        "AppLocationForAll", _location?.All is { } l ? Location.LocationText.Describe(l, _strings) : _strings.Get("AppLocationNone"));

    /// <summary>Which chosen places reach this app.</summary>
    public string LocationReachText => Location.LocationText.Reach(Title, _location, _strings);

    public bool HasAppLocation => _location?.App is not null;

    public bool HasAllLocation => _location?.All is not null;

    /// <summary>Reads what Windows can tell and the chosen locations from sysd.</summary>
    public async Task LoadLocationAsync()
    {
        if (!ShowsLocation)
        {
            return;
        }

        await ReadLocationAsync();
    }

    /// <summary>Reads the location settings again (the app may have asked for its location since) and returns them; null when sysd did not answer.</summary>
    public async Task<LocationSettings?> ReadLocationAsync()
    {
        var r = await _service.Client.GetLocationSettingsAsync(PackageName);
        _location = r.IsOk ? r.Value : null;
        RaiseLocation();
        return _location;
    }

    /// <summary>Saves (or with null removes) the location chosen for this app, or for all apps.</summary>
    public async Task SetLocationAsync(bool allApps, ManualLocation? location)
    {
        var r = await _service.Client.SetManualLocationAsync(allApps ? string.Empty : PackageName, location);
        if (!r.IsOk)
        {
            Notice = new UserMessage(
                _strings.Get("AppLocationFailedTitle"),
                r.ErrorCode is { } code ? ServiceMessages.ForError(code, _strings) : ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings).Message);
        }

        await LoadLocationAsync();
    }

    private void RaiseLocation()
    {
        foreach (var name in new[] { nameof(LocationWindowsText), nameof(LocationAppText), nameof(LocationAllText), nameof(LocationReachText), nameof(HasAppLocation), nameof(HasAllLocation) })
        {
            OnPropertyChanged(name);
        }
    }

    /// <summary>
    /// The desktop shortcut button (ADR 0243): shown when sysd answers
    /// GetDesktopShortcut and the app has a window to open.
    /// </summary>
    public bool ShowsDesktopShortcut => _desktop is { Available: true };

    /// <summary>What the button does now: add the shortcut or remove it.</summary>
    public string DesktopShortcutText => _strings.Get(_desktop is { Present: true } ? "AppDesktopRemove" : "AppDesktopAdd");

    /// <summary>The button's icon: a screen, or a minus when there is a shortcut to remove.</summary>
    public string DesktopShortcutGlyph => _desktop is { Present: true } ? "\uE738" : "\uE7F4";

    public bool CanChangeDesktopShortcut => ShowsDesktopShortcut && !_changingDesktop && IsInstalled;

    /// <summary>Reads from sysd whether the app has a shortcut on the desktop.</summary>
    public async Task LoadDesktopShortcutAsync()
    {
        var r = await _service.Client.GetDesktopShortcutAsync(PackageName);
        _desktop = r.IsOk ? r.Value : null;
        RaiseDesktop();
    }

    /// <summary>Adds the shortcut, or removes it when there is one.</summary>
    public async Task ToggleDesktopShortcutAsync()
    {
        if (_desktop is not { } before || !CanChangeDesktopShortcut)
        {
            return;
        }

        _changingDesktop = true;
        RaiseDesktop();
        try
        {
            var r = await _service.Client.SetDesktopShortcutAsync(PackageName, !before.Present);
            if (r.IsOk)
            {
                _desktop = r.Value;
            }
            else
            {
                Notice = new UserMessage(
                    _strings.Get("AppDesktopFailedTitle"),
                    r.ErrorCode is { } code ? ServiceMessages.ForError(code, _strings) : ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings).Message);
            }
        }
        finally
        {
            _changingDesktop = false;
            RaiseDesktop();
        }
    }

    private void RaiseDesktop()
    {
        OnPropertyChanged(nameof(ShowsDesktopShortcut));
        OnPropertyChanged(nameof(DesktopShortcutText));
        OnPropertyChanged(nameof(DesktopShortcutGlyph));
        OnPropertyChanged(nameof(CanChangeDesktopShortcut));
    }

    /// <summary>
    /// The "installed from Google Play" card (ADR 0174): shown when sysd
    /// answers GetInstallerSource (an older sysd hides it).
    /// </summary>
    public bool ShowsInstallerSource => _installer is not null;

    /// <summary>Whether the app is reported as installed from Google Play now.</summary>
    public bool IsInstalledFromPlay => _installer?.Applies ?? false;

    /// <summary>Andruna's curated list names this app: the line under the setting.</summary>
    public bool IsOnInstallerList => _installer?.Listed ?? false;

    public bool CanChangeInstallerSource => _installer is not null && !_changingInstaller && IsInstalled;

    /// <summary>Reads the app's setting from sysd.</summary>
    public async Task LoadInstallerSourceAsync()
    {
        var r = await _service.Client.GetInstallerSourceAsync(PackageName);
        _installer = r.IsOk ? r.Value : null;
        RaiseInstaller();
    }

    /// <summary>
    /// Turns the setting on or off. On an app of Andruna's list, on means
    /// "follow the list" and off is kept as the user's choice. A change
    /// sends the automatic report the terms describe (trigger "setting").
    /// </summary>
    public async Task SetInstalledFromPlayAsync(bool on)
    {
        if (_installer is not { } before || before.Applies == on || _changingInstaller)
        {
            RaiseInstaller();
            return;
        }

        var choice = on
            ? before.Listed ? InstallerChoice.Default : InstallerChoice.On
            : before.Listed ? InstallerChoice.Off : InstallerChoice.Default;
        _changingInstaller = true;
        RaiseInstaller();
        try
        {
            var r = await _service.Client.SetInstallerSourceAsync(PackageName, choice);
            if (!r.IsOk)
            {
                Notice = new UserMessage(
                    _strings.Get("AppInstallerFailedTitle"),
                    r.ErrorCode is { } code ? ServiceMessages.ForError(code, _strings) : ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings).Message);
                return;
            }

            _installer = r.Value;
            // The page shows the new state now, not after the report (which
            // can wait for the network up to its timeout).
            _changingInstaller = false;
            RaiseInstaller();
            if (_services.InstallerReports is { } reports && r.Value!.Applies != before.Applies)
            {
                var payload = Diagnostics.InstallerReportPayload.Build(
                    PackageName,
                    (long)r.Value.VersionCode,
                    r.Value.FirstSigner,
                    _services.AndrunaVersion,
                    Diagnostics.InstallerTrigger.Setting,
                    null,
                    Diagnostics.InstallerHelped.Unknown);
                await reports.SubmitAsync(payload);
            }
        }
        finally
        {
            _changingInstaller = false;
            RaiseInstaller();
        }
    }

    private void RaiseInstaller()
    {
        foreach (var name in new[] { nameof(ShowsInstallerSource), nameof(IsInstalledFromPlay), nameof(IsOnInstallerList), nameof(CanChangeInstallerSource) })
        {
            OnPropertyChanged(name);
        }
    }

    /// <summary>The app works on without a window (ADR 0187); one that is only kept to open fast is not shown.</summary>
    public bool RunsInBackground
    {
        get => _runsInBackground;
        private set => SetProperty(ref _runsInBackground, value);
    }

    /// <summary>Whether the Stop button works: not while a stop is on its way.</summary>
    public bool CanStop
    {
        get => !_stopping;
        private set => SetProperty(ref _stopping, !value);
    }

    /// <summary>Reads from sysd whether the app runs without a window; an older sysd does not tell.</summary>
    public async Task LoadRunningAsync() => SetRunning(await _service.Client.ListRunningAppsAsync());

    /// <summary>Ends the app, with what it does in the background.</summary>
    public async Task StopAsync()
    {
        if (!CanStop)
        {
            return;
        }

        CanStop = false;
        try
        {
            var r = await _service.Client.StopAppAsync(PackageName);
            if (r.IsOk)
            {
                SetRunning(r);
                return;
            }

            Notice = new UserMessage(
                _strings.Get("AppStopFailedTitle"),
                r.ErrorCode is { } code ? ServiceMessages.ForError(code, _strings) : ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings).Message);
            await LoadRunningAsync();
        }
        finally
        {
            CanStop = true;
        }
    }

    private void SetRunning(SysdResult<IReadOnlyList<RunningApp>> r) =>
        RunsInBackground = r.IsOk && r.Value!.Any(a => a.Package == PackageName && a.State == RunState.Background);

    /// <summary>The card about links in the browser (ADR 0199): shown for an app that takes any.</summary>
    public bool ShowsLinks => _links is { Links.Count: > 0 };

    /// <summary>Whether the user lets links in the browser open the app.</summary>
    public bool OpensLinks => _links?.Choice == LinkChoice.On;

    public bool CanChangeLinks => ShowsLinks && !_changingLinks && IsInstalled;

    /// <summary>The app's schemes.</summary>
    public string LinksText => _links is { } l
        ? _strings.Format("AppLinksSchemes", InstallViewModel.FormatSchemes([.. l.Links.Select(x => x.Scheme)]))
        : string.Empty;

    /// <summary>The schemes another program has, or an empty string.</summary>
    public string LinksTakenText => _links?.Links.Where(x => x.State == LinkState.Taken).Select(x => x.Scheme).ToList() is { Count: > 0 } taken
        ? _strings.Format("AppLinksTaken", InstallViewModel.FormatSchemes(taken))
        : string.Empty;

    /// <summary>Reads the app's links from sysd; an older sysd has none.</summary>
    public async Task LoadLinksAsync()
    {
        var r = await _service.Client.GetAppLinksAsync(PackageName);
        _links = r.IsOk ? r.Value : null;
        RaiseLinks();
    }

    /// <summary>Turns links in the browser on or off for the app.</summary>
    public async Task SetOpensLinksAsync(bool on)
    {
        if (_links is null || OpensLinks == on || _changingLinks)
        {
            RaiseLinks();
            return;
        }

        _changingLinks = true;
        RaiseLinks();
        try
        {
            var r = await _service.Client.SetAppLinksAsync(PackageName, on ? LinkChoice.On : LinkChoice.Off);
            if (r.IsOk)
            {
                _links = r.Value;
            }
            else
            {
                Notice = new UserMessage(
                    _strings.Get("AppInstallerFailedTitle"),
                    r.ErrorCode is { } code ? ServiceMessages.ForError(code, _strings) : ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings).Message);
            }
        }
        finally
        {
            _changingLinks = false;
            RaiseLinks();
        }
    }

    private void RaiseLinks()
    {
        foreach (var name in new[] { nameof(ShowsLinks), nameof(OpensLinks), nameof(CanChangeLinks), nameof(LinksText), nameof(LinksTakenText) })
        {
            OnPropertyChanged(name);
        }
    }

    /// <summary>The card about links to websites (ADR 0249): shown for an app that wants any.</summary>
    public bool ShowsSites => _sites is { Links.Count: > 0 };

    /// <summary>Whether links to the websites that confirmed the app may open it.</summary>
    public bool OpensSites => _sites?.On == true;

    public bool CanChangeSites => ShowsSites && !_changingSites && IsInstalled;

    public bool CanCheckSites => CanChangeSites && !IsCheckingSites;

    public bool IsCheckingSites => _sites?.Checking == true;

    /// <summary>The websites that confirmed the app, or an empty string.</summary>
    public string SitesVerifiedText => SitesText("AppSitesVerified", SiteState.Verified);

    /// <summary>Those that do not name it.</summary>
    public string SitesRefusedText => SitesText("AppSitesRefused", SiteState.Refused);

    /// <summary>Those that were not read, while none is being read.</summary>
    public string SitesUnreadText => IsCheckingSites
        ? _strings.Get("AppSitesChecking")
        : SitesText("AppSitesUnread", SiteState.Unread, SiteState.Unchecked);

    private string SitesText(string key, params SiteState[] states) =>
        _sites?.Links.Where(x => states.Contains(x.State)).Select(x => x.Host).ToList() is { Count: > 0 } hosts
            ? _strings.Format(key, InstallViewModel.FormatSchemes(hosts))
            : string.Empty;

    /// <summary>Reads what the websites said from sysd; an older sysd has nothing.</summary>
    public async Task LoadSitesAsync()
    {
        var r = await _service.Client.GetSiteLinksAsync(PackageName);
        _sites = r.IsOk ? r.Value : null;
        RaiseSites();
    }

    /// <summary>Lets links to confirmed websites open the app, or not.</summary>
    public Task SetOpensSitesAsync(bool on)
    {
        if (OpensSites == on)
        {
            RaiseSites();
            return Task.CompletedTask;
        }

        return ChangeSitesAsync(() => _service.Client.SetSiteLinksAsync(PackageName, on));
    }

    /// <summary>Has the websites read again and follows it to the end.</summary>
    public async Task CheckSitesAsync()
    {
        await ChangeSitesAsync(() => _service.Client.CheckSiteLinksAsync(PackageName));
        for (var i = 0; i < SitePolls && IsCheckingSites; i++)
        {
            await Task.Delay(SitePoll);
            await LoadSitesAsync();
        }
    }

    /// <summary>How often a running check is looked at, and how many times.</summary>
    internal TimeSpan SitePoll { get; init; } = TimeSpan.FromSeconds(1);

    private const int SitePolls = 300;

    private async Task ChangeSitesAsync(Func<Task<SysdResult<SiteLinksInfo>>> change)
    {
        if (_sites is null || _changingSites)
        {
            RaiseSites();
            return;
        }

        _changingSites = true;
        RaiseSites();
        try
        {
            var r = await change();
            if (r.IsOk)
            {
                _sites = r.Value;
            }
            else
            {
                Notice = new UserMessage(
                    _strings.Get("AppInstallerFailedTitle"),
                    r.ErrorCode is { } code ? ServiceMessages.ForError(code, _strings) : ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings).Message);
            }
        }
        finally
        {
            _changingSites = false;
            RaiseSites();
        }
    }

    private void RaiseSites()
    {
        foreach (var name in new[]
        {
            nameof(ShowsSites), nameof(OpensSites), nameof(CanChangeSites), nameof(CanCheckSites), nameof(IsCheckingSites),
            nameof(SitesVerifiedText), nameof(SitesRefusedText), nameof(SitesUnreadText),
        })
        {
            OnPropertyChanged(name);
        }
    }

    /// <summary>The cards about the app's proxy and adapter (ADR 0250); an older sysd has none.</summary>
    public bool ShowsNetwork => _network is not null;

    public bool CanChangeNetwork => ShowsNetwork && !_changingNetwork && IsInstalled;

    /// <summary>Windows', none, or the app's own; -1 when the choice cannot be read.</summary>
    public int ProxyIndex => _enteringProxy ? 2 : _network?.Mode switch
    {
        ProxyMode.Windows => 0,
        ProxyMode.None => 1,
        ProxyMode.Own => 2,
        _ => -1,
    };

    public bool ShowsProxyFields => ProxyIndex == 2;

    /// <summary>HTTP or SOCKS5 (ADR 0289), as chosen, until it is saved.</summary>
    public int ProxyKindIndex { get; set; }

    /// <summary>Whether all connections of the app go through its proxy, as switched, until it is saved.</summary>
    public bool ProxyAll { get; set; }

    /// <summary>What the user types, until it is saved.</summary>
    public string ProxyHost { get; set; } = string.Empty;

    public string ProxyPort { get; set; } = string.Empty;

    public string ProxyUser { get; set; } = string.Empty;

    /// <summary>Typed by the user; the saved one is never shown.</summary>
    public string ProxyPassword { get; set; } = string.Empty;

    public string ProxyPasswordHint => _network?.HasPassword == true ? _strings.Get("AppProxyPasswordKept") : string.Empty;

    /// <summary>What the user has to know about the proxy, or an empty string.</summary>
    public string ProxyProblemText => _enteringProxy && _network?.Mode != ProxyMode.Own
        ? _strings.Get("AppProxyNotSaved")
        : _network?.Mode == ProxyMode.Unreadable ? _strings.Get("AppProxyUnreadable") : string.Empty;

    /// <summary>The adapters to choose from: the one Windows chooses, those there are, and the chosen one if it is gone.</summary>
    public IReadOnlyList<string> AdapterNames { get; private set; } = [];

    private List<string> _adapterIds = [];

    public int AdapterIndex => _network is { } n ? _adapterIds.IndexOf(n.Adapter) : -1;

    public bool ShowsFallBack => _network is { Adapter.Length: > 0 };

    public bool FallsBack => _network?.FallBack == true;

    /// <summary>What the app does while its adapter is gone, or an empty string.</summary>
    public string AdapterProblemText => _network is { Adapter.Length: > 0, Connected: false }
        ? _strings.Get(FallsBack ? "AppAdapterGoneFallsBack" : "AppAdapterGone")
        : string.Empty;

    public async Task LoadNetworkAsync()
    {
        var r = await _service.Client.GetAppNetworkAsync(PackageName);
        TakeNetwork(r.IsOk ? r.Value : null);
    }

    /// <summary>Windows' proxy or none at once; the app's own once its fields are saved.</summary>
    public Task SetProxyIndexAsync(int index)
    {
        if (index == ProxyIndex || index is < 0 or > 2)
        {
            return Task.CompletedTask;
        }

        if (index == 2)
        {
            _enteringProxy = true;
            RaiseNetwork();
            return Task.CompletedTask;
        }

        return ChangeNetworkAsync(() => _service.Client.SetAppProxyAsync(
            PackageName, new AppProxy(index == 0 ? ProxyMode.Windows : ProxyMode.None, string.Empty, 0, string.Empty, null)));
    }

    /// <summary>Saves the app's own proxy as typed.</summary>
    public async Task SaveProxyAsync()
    {
        var host = ProxyHost.Trim();
        if (host.Length == 0 || !ushort.TryParse(ProxyPort.Trim(), System.Globalization.NumberStyles.None, System.Globalization.CultureInfo.InvariantCulture, out var port) || port == 0)
        {
            Notice = new UserMessage(_strings.Get("AppNetworkFailedTitle"), _strings.Get("AppProxyInvalid"));
            return;
        }

        var user = ProxyUser.Trim();
        var had = _network?.HasPassword == true;
        var typed = ProxyPassword;
        var saved = await ChangeNetworkAsync(() => _service.Client.SetAppProxyAsync(
            PackageName, new AppProxy(ProxyMode.Own, host, port, user, typed.Length > 0 ? typed : null, (ProxyKind)Math.Max(ProxyKindIndex, 0), ProxyAll)));
        if (saved && had && user.Length > 0 && _network?.HasPassword == false)
        {
            // The password belonged to another proxy or user.
            Notice = new UserMessage(_strings.Get("AppProxySavedTitle"), _strings.Get("AppProxyPasswordAgain"));
        }
        else if (saved)
        {
            Notice = new UserMessage(_strings.Get("AppProxySavedTitle"), string.Empty);
        }
    }

    public Task SetAdapterIndexAsync(int index) =>
        index == AdapterIndex || index < 0 || index >= _adapterIds.Count
            ? Task.CompletedTask
            : ChangeNetworkAsync(() => _service.Client.SetAppAdapterAsync(PackageName, _adapterIds[index], false));

    public Task SetFallsBackAsync(bool on) =>
        on == FallsBack || _network is not { Adapter: { Length: > 0 } id }
            ? Task.CompletedTask
            : ChangeNetworkAsync(() => _service.Client.SetAppAdapterAsync(PackageName, id, on));

    private async Task<bool> ChangeNetworkAsync(Func<Task<SysdResult<AppNetworkInfo>>> change)
    {
        if (!CanChangeNetwork)
        {
            RaiseNetwork();
            return false;
        }

        _changingNetwork = true;
        RaiseNetwork();
        try
        {
            var r = await change();
            if (r.IsOk)
            {
                TakeNetwork(r.Value);
                return true;
            }

            Notice = new UserMessage(
                _strings.Get("AppNetworkFailedTitle"),
                r.ErrorCode is { } code ? ServiceMessages.ForError(code, _strings) : ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings).Message);
            return false;
        }
        finally
        {
            _changingNetwork = false;
            RaiseNetwork();
        }
    }

    private void TakeNetwork(AppNetworkInfo? n)
    {
        var before = _network;
        _network = n;
        _enteringProxy = false;
        // What is typed stays while something else is changed.
        if (n is not null && (before is null || (before.Mode, before.Host, before.Port, before.User, before.Kind, before.All) != (n.Mode, n.Host, n.Port, n.User, n.Kind, n.All)))
        {
            ProxyKindIndex = (int)n.Kind;
            ProxyAll = n.All;
            ProxyHost = n.Host;
            ProxyPort = n.Port == 0 ? string.Empty : n.Port.ToString(System.Globalization.CultureInfo.InvariantCulture);
            ProxyUser = n.User;
        }

        ProxyPassword = string.Empty;
        var ids = new List<string> { string.Empty };
        var names = new List<string> { _strings.Get("AppAdapterAutomatic") };
        foreach (var a in n?.Adapters ?? [])
        {
            ids.Add(a.Id);
            names.Add(a.Name);
        }

        if (n is { Adapter.Length: > 0 } && !ids.Contains(n.Adapter))
        {
            ids.Add(n.Adapter);
            names.Add(_strings.Format("AppAdapterNotConnected", n.AdapterName));
        }

        _adapterIds = ids;
        if (!names.SequenceEqual(AdapterNames))
        {
            AdapterNames = names;
            OnPropertyChanged(nameof(AdapterNames));
        }

        RaiseNetwork();
    }

    private void RaiseNetwork()
    {
        foreach (var name in new[]
        {
            nameof(ShowsNetwork), nameof(CanChangeNetwork), nameof(ProxyIndex), nameof(ShowsProxyFields), nameof(ProxyKindIndex), nameof(ProxyAll), nameof(ProxyHost),
            nameof(ProxyPort), nameof(ProxyUser), nameof(ProxyPassword), nameof(ProxyPasswordHint), nameof(ProxyProblemText),
            nameof(AdapterIndex), nameof(ShowsFallBack), nameof(FallsBack), nameof(AdapterProblemText),
        })
        {
            OnPropertyChanged(name);
        }
    }

    /// <summary>The permissions the user turns on and off (ADR 0203); empty with an older sysd.</summary>
    public IReadOnlyList<PermissionToggle> PermissionToggles
    {
        get => _toggles;
        private set
        {
            _toggles = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(HasPermissionToggles));
        }
    }

    public bool HasPermissionToggles => PermissionToggles.Count > 0;

    /// <summary>Allows a permission or takes it back; taking back what the app may be using ends it.</summary>
    public async Task SetPermissionAsync(string name, bool allowed)
    {
        if (_changingPermission || PermissionToggles.All(t => t.Name != name || t.IsOn == allowed))
        {
            PermissionToggles = [.. PermissionToggles];
            return;
        }

        _changingPermission = true;
        try
        {
            var r = await _service.Client.SetPermissionAsync(PackageName, name, allowed);
            if (r.IsOk)
            {
                ShowPermissions(r.Value!);
            }
            else
            {
                // The switch goes back to what is.
                PermissionToggles = [.. PermissionToggles];
                Notice = new UserMessage(
                    _strings.Get("AppInstallerFailedTitle"),
                    r.ErrorCode is { } code ? ServiceMessages.ForError(code, _strings) : ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings).Message);
            }
        }
        finally
        {
            _changingPermission = false;
        }
    }

    private void ShowPermissions(IReadOnlyList<PermissionSetting> settings)
    {
        PermissionToggles = Permissions.Toggles(settings, _strings);
        PermissionList = Permissions.Describe(_requested.Where(p => !Permissions.IsToggled(p, PermissionToggles)), _strings, PackageName);
    }

    private async Task LoadPermissionsAsync()
    {
        var apks = _services.Paths.InstalledApks(PackageName);
        if (apks.Count == 0)
        {
            PermissionsNote = _strings.Get("AppPermissionsNoApk");
            return;
        }

        var r = await _service.Client.InspectPackageAsync(apks, _services.Locale);
        if (r.IsOk)
        {
            _requested = r.Value!.Permissions;
            var set = await _service.Client.GetPermissionsAsync(PackageName);
            ShowPermissions(set.IsOk ? set.Value! : []);
            PermissionsNote = PermissionList.Count == 0 && !HasPermissionToggles ? _strings.Get("AppPermissionsNone") : string.Empty;
            ShowsLocation = r.Value!.Permissions.Any(p => p is "android.permission.ACCESS_FINE_LOCATION" or "android.permission.ACCESS_COARSE_LOCATION");
            await LoadLocationAsync();
        }
        else
        {
            PermissionsNote = r.IsUnsupported ? _strings.Get("AppNotAvailableYet") : _strings.Get("AppPermissionsFailed");
        }
    }

    private void RaiseHeader()
    {
        foreach (var name in new[]
                 {
                     nameof(Title), nameof(VersionText), nameof(SizeText), nameof(InstalledText), nameof(IconPath), nameof(HasIcon),
                     nameof(IsInstalled), nameof(CanOpen), nameof(CanPin), nameof(CanUninstall), nameof(CanClearData),
                     nameof(WindowSizeIndex), nameof(HasSavedWindowSize), nameof(SavedWindowSizeText),
                     nameof(SeveralWindows), nameof(HasDefaults), nameof(DefaultsText),
                     nameof(JoystickOn), nameof(JoystickWasd), nameof(JoystickRadius), nameof(HasJoystickAnchor),
                     nameof(JoystickAnchorText),
                 })
        {
            OnPropertyChanged(name);
        }
    }
}

/// <summary>What the app page works with besides sysd.</summary>
public sealed record AppPageServices(
    AndrunaPaths Paths,
    IAppLauncher Launcher,
    StartMenu StartMenu,
    string Locale,
    Diagnostics.InstallerReportQueue? InstallerReports = null,
    string AndrunaVersion = "0.0.0");
