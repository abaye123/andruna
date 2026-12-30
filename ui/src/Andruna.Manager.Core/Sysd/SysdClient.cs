using System.IO.Pipes;
using System.Security.Principal;

namespace Andruna.Manager.Core.Sysd;

/// <summary>The calls the management app makes to andruna-sysd.</summary>
public interface ISysdClient
{
    Task<SysdResult<ushort>> PingAsync(CancellationToken ct = default);

    Task<SysdResult<SysdStatus>> GetStatusAsync(CancellationToken ct = default);

    Task<SysdResult<IReadOnlyList<PackageSummary>>> ListPackagesAsync(CancellationToken ct = default);

    Task<SysdResult<SysdResponse.Started>> StartPackageAsync(string package, CancellationToken ct = default);

    Task<SysdResult<bool>> FocusWindowAsync(string package, CancellationToken ct = default);

    /// <summary>The installed packages with label, version, icon and size (ListPackageInfo, 0x0009).</summary>
    Task<SysdResult<IReadOnlyList<PackageInfo>>> ListPackageInfoAsync(string locale, CancellationToken ct = default);

    /// <summary>Reads and verifies package files without installing them (InspectPackage, 0x0006).</summary>
    Task<SysdResult<PackageDetails>> InspectPackageAsync(IReadOnlyList<string> paths, string locale, CancellationToken ct = default);

    /// <summary>Installs or updates a package (InstallPackage, 0x0007). Can take minutes (compilation).</summary>
    Task<SysdResult<InstallOutcome>> InstallPackageAsync(IReadOnlyList<string> paths, CancellationToken ct = default);

    /// <summary>
    /// Starts an install that reports its progress (BeginInstall, 0x0060); the
    /// handle for <see cref="WaitInstallAsync"/> and <see cref="CancelInstallAsync"/>.
    /// An older sysd answers <see cref="SysdErrorCode.UnknownRequest"/>.
    /// </summary>
    Task<SysdResult<ulong>> BeginInstallAsync(IReadOnlyList<string> paths, CancellationToken ct = default);

    /// <summary>
    /// <see cref="BeginInstallAsync"/> for an app whose kept data is of the newer version
    /// <paramref name="dataVersionCode"/> (<see cref="PackageDetails.NewerDataVersionCode"/>), which the user
    /// agreed to delete (BeginInstallDeletingData, 0x0063).
    /// </summary>
    Task<SysdResult<ulong>> BeginInstallDeletingDataAsync(IReadOnlyList<string> paths, ulong dataVersionCode, CancellationToken ct = default);

    /// <summary>
    /// The install's progress once there is a report after <paramref name="after"/>,
    /// or its result (WaitInstall, 0x0061): <see cref="SysdResponse.Progress"/>,
    /// <see cref="SysdResponse.Installed"/>, or a service error.
    /// </summary>
    Task<SysdResult<SysdResponse>> WaitInstallAsync(ulong install, uint after, uint timeoutMs, CancellationToken ct = default);

    /// <summary>Stops an install (CancelInstall, 0x0062); false when it can no longer be stopped.</summary>
    Task<SysdResult<bool>> CancelInstallAsync(ulong install, CancellationToken ct = default);

    /// <summary>Whether the app has a shortcut on the desktop (GetDesktopShortcut, 0x0072, ADR 0243).</summary>
    Task<SysdResult<DesktopShortcutInfo>> GetDesktopShortcutAsync(string package, CancellationToken ct = default);

    /// <summary>Makes or removes it (SetDesktopShortcut, 0x0073); the state after the change.</summary>
    Task<SysdResult<DesktopShortcutInfo>> SetDesktopShortcutAsync(string package, bool on, CancellationToken ct = default);

    /// <summary>The app's "installed from Google Play" setting (GetInstallerSource, 0x0070, ADR 0174).</summary>
    Task<SysdResult<InstallerSourceInfo>> GetInstallerSourceAsync(string package, CancellationToken ct = default);

    /// <summary>Changes it (SetInstallerSource, 0x0071); the setting after the change.</summary>
    Task<SysdResult<InstallerSourceInfo>> SetInstallerSourceAsync(string package, InstallerChoice choice, CancellationToken ct = default);

    /// <summary>Whether links in the browser open the app, and which (GetAppLinks, 0x0090, ADR 0199).</summary>
    Task<SysdResult<AppLinksInfo>> GetAppLinksAsync(string package, CancellationToken ct = default);

    /// <summary>Which links of the web open the app, as their sites say (GetSiteLinks, 0x0093, ADR 0249).</summary>
    Task<SysdResult<SiteLinksInfo>> GetSiteLinksAsync(string package, CancellationToken ct = default);

    /// <summary>Whether they may (SetSiteLinks, 0x0094); the state after the change.</summary>
    Task<SysdResult<SiteLinksInfo>> SetSiteLinksAsync(string package, bool on, CancellationToken ct = default);

    /// <summary>Reads the sites again (CheckSiteLinks, 0x0095); answered while they are read.</summary>
    Task<SysdResult<SiteLinksInfo>> CheckSiteLinksAsync(string package, CancellationToken ct = default);

    /// <summary>The app's proxy and network adapter (GetAppNetwork, 0x00F0, ADR 0250).</summary>
    Task<SysdResult<AppNetworkInfo>> GetAppNetworkAsync(string package, CancellationToken ct = default);

    /// <summary>Sets its proxy (SetAppProxy, 0x00F1); a null password keeps the one there is.</summary>
    Task<SysdResult<AppNetworkInfo>> SetAppProxyAsync(string package, AppProxy proxy, CancellationToken ct = default);

    /// <summary>Sets its adapter (SetAppAdapter, 0x00F2); an empty id is the one Windows chooses.</summary>
    Task<SysdResult<AppNetworkInfo>> SetAppAdapterAsync(string package, string id, bool fallBack, CancellationToken ct = default);

    /// <summary>Changes it (SetAppLinks, 0x0091); the state after the change.</summary>
    Task<SysdResult<AppLinksInfo>> SetAppLinksAsync(string package, LinkChoice choice, CancellationToken ct = default);

    /// <summary>What the user allowed the app (GetPermissions, 0x00B0, ADR 0203).</summary>
    Task<SysdResult<IReadOnlyList<PermissionSetting>>> GetPermissionsAsync(string package, CancellationToken ct = default);

    /// <summary>Allows one of them or takes it back (SetPermission, 0x00B1); all of them after the change.</summary>
    Task<SysdResult<IReadOnlyList<PermissionSetting>>> SetPermissionAsync(string package, string name, bool allowed, CancellationToken ct = default);

    /// <summary>The apps that run, with or without a window (ListRunningApps, 0x00C0, ADR 0187).</summary>
    Task<SysdResult<IReadOnlyList<RunningApp>>> ListRunningAppsAsync(CancellationToken ct = default);

    /// <summary>Ends an app's process (StopApp, 0x00C1); the apps that run then.</summary>
    Task<SysdResult<IReadOnlyList<RunningApp>>> StopAppAsync(string package, CancellationToken ct = default);

    /// <summary>Removes a package (UninstallPackage, 0x0008).</summary>
    Task<SysdResult<bool>> UninstallPackageAsync(string package, bool keepData, CancellationToken ct = default);

    /// <summary>
    /// Clears a package's cache (<paramref name="cacheOnly"/>) or all of its
    /// data (ClearPackageData, 0x000B; sysd stops the app first). The bytes
    /// deleted.
    /// </summary>
    Task<SysdResult<ulong>> ClearPackageDataAsync(string package, bool cacheOnly, CancellationToken ct = default);

    /// <summary>The missing-function counters of a package (GetMissingFunctions, 0x0011).</summary>
    Task<SysdResult<MissingFunctionReport>> GetMissingFunctionsAsync(string package, CancellationToken ct = default);

    /// <summary>
    /// Long poll on the event stream (WaitEvents, 0x0010). The connection that
    /// sends it no longer keeps sysd running, so it is meant for a client of
    /// its own.
    /// </summary>
    Task<SysdResult<SysdEventBatch>> WaitEventsAsync(ulong epoch, ulong after, uint timeoutMs, CancellationToken ct = default);

    /// <summary>
    /// What Windows can tell about the PC's position, and the locations chosen
    /// by hand for <paramref name="package"/> and for all apps
    /// (GetLocationSettings, 0x0040, ADR 0136). Can take a few seconds:
    /// sysd asks Windows for a position.
    /// </summary>
    Task<SysdResult<LocationSettings>> GetLocationSettingsAsync(string package, CancellationToken ct = default);

    /// <summary>Serves <paramref name="location"/> to the package (all apps when empty), or removes the choice (SetManualLocation, 0x0041).</summary>
    Task<SysdResult<bool>> SetManualLocationAsync(string package, ManualLocation? location, CancellationToken ct = default);
}

/// <summary>The calls of the system dialog host (ADR 0069): the manager's dialog connection.</summary>
public interface IDialogClient
{
    /// <summary>
    /// Long poll for the next system dialog (WaitDialog, 0x0020); the dialog
    /// is this process's from then on. Like WaitEvents, the connection no
    /// longer keeps sysd running.
    /// </summary>
    Task<SysdResult<DialogBatch>> WaitDialogAsync(string locale, uint timeoutMs, CancellationToken ct = default);

    /// <summary>The dialog is on screen (DialogShown, 0x0021).</summary>
    Task<SysdResult<bool>> DialogShownAsync(ulong id, CancellationToken ct = default);

    /// <summary>The user's choice (FinishDialog, 0x0022; see <see cref="DialogChoice"/>).</summary>
    Task<SysdResult<bool>> FinishDialogAsync(ulong id, ushort choice, CancellationToken ct = default);

    /// <summary>The paths the user chose in a file picker (FinishPicker, 0x0024).</summary>
    Task<SysdResult<bool>> FinishPickerAsync(ulong id, IReadOnlyList<string> paths, CancellationToken ct = default);

    /// <summary>The location the user chose in a permission dialog (SetManualLocation, 0x0041), before its answer.</summary>
    Task<SysdResult<bool>> SetManualLocationAsync(string package, ManualLocation? location, CancellationToken ct = default);
}

/// <summary>
/// Client for the sysd pipe protocol (crates/andruna-ipc). One connection is
/// opened on the first call and kept open while the client lives: an open
/// connection keeps sysd from exiting on idle. Calls are serialized on it.
/// When the connection breaks, the next call opens a new one.
/// </summary>
/// <remarks>
/// Security, as the protocol requires: the pipe is opened with
/// identification-level impersonation (sysd cannot act as this user), and
/// before anything is sent the pipe must be owned by this user (its SID, or
/// the token's default owner) and the server process is checked to run as
/// the same user (<c>GetNamedPipeServerProcessId</c>).
/// <see cref="PipeOptions.CurrentUserOnly"/> is not used: it accepts only the
/// token's default owner, which in an elevated process is
/// BUILTIN\Administrators, while sysd names the user SID as the owner, so an
/// elevated manager would reject its own sysd.
/// </remarks>
public sealed class SysdClient : ISysdClient, IDialogClient, IGoogleAccountClient, IPasswordClient, IAccountClient, IBackupClient, IDisposable
{
    private readonly string _pipeName;
    private readonly TimeSpan _connectTimeout;
    private readonly TimeSpan _callTimeout;
    private readonly SemaphoreSlim _lock = new(1, 1);
    private readonly SecurityIdentifier _user = SysdEndpoint.CurrentUserSid();
    private readonly SecurityIdentifier? _defaultOwner = SysdEndpoint.CurrentDefaultOwner();
    private NamedPipeClientStream? _pipe;
    private uint _nextId;

    /// <param name="pipeName">Pipe name without <c>\\.\pipe\</c>; see <see cref="SysdEndpoint"/>.</param>
    public SysdClient(string pipeName, TimeSpan? connectTimeout = null, TimeSpan? callTimeout = null)
    {
        _pipeName = pipeName;
        _connectTimeout = connectTimeout ?? TimeSpan.FromMilliseconds(500);
        _callTimeout = callTimeout ?? TimeSpan.FromSeconds(5);
    }

    /// <summary>The client of the product sysd of this user and session.</summary>
    public static SysdClient ForCurrentUser() => new(SysdEndpoint.PipeNameForCurrentUser());

    public string PipeName => _pipeName;

    /// <summary>True while a connection is open.</summary>
    public bool IsConnected => _pipe?.IsConnected == true;

    /// <summary>Process id of the sysd serving the open connection, or 0.</summary>
    public uint ServerPid { get; private set; }

    public async Task<SysdResult<ushort>> PingAsync(CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.Ping, ct).ConfigureAwait(false);
        return r.Value is SysdResponse.Pong pong ? SysdResult<ushort>.Ok(pong.Protocol) : Unexpected<ushort>(r);
    }

    public async Task<SysdResult<SysdStatus>> GetStatusAsync(CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.Status, ct).ConfigureAwait(false);
        return r.Value is SysdResponse.StatusReply s ? SysdResult<SysdStatus>.Ok(s.Status) : Unexpected<SysdStatus>(r);
    }

    public async Task<SysdResult<IReadOnlyList<PackageSummary>>> ListPackagesAsync(CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.ListPackages, ct).ConfigureAwait(false);
        return r.Value is SysdResponse.Packages p
            ? SysdResult<IReadOnlyList<PackageSummary>>.Ok(p.Names.Select(n => new PackageSummary(n)).ToList())
            : Unexpected<IReadOnlyList<PackageSummary>>(r);
    }

    public async Task<SysdResult<SysdResponse.Started>> StartPackageAsync(string package, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.StartPackage(package), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.Started s ? SysdResult<SysdResponse.Started>.Ok(s) : Unexpected<SysdResponse.Started>(r);
    }

    public async Task<SysdResult<bool>> FocusWindowAsync(string package, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.FocusWindow(package), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.Focused ? SysdResult<bool>.Ok(true) : Unexpected<bool>(r);
    }

    public async Task<SysdResult<IReadOnlyList<PackageInfo>>> ListPackageInfoAsync(string locale, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.ListPackageInfo(locale), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.PackageInfos p
            ? SysdResult<IReadOnlyList<PackageInfo>>.Ok(p.Value)
            : Unexpected<IReadOnlyList<PackageInfo>>(r);
    }

    public async Task<SysdResult<PackageDetails>> InspectPackageAsync(IReadOnlyList<string> paths, string locale, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.InspectPackage(paths, locale), ct, InstallTimeout).ConfigureAwait(false);
        return r.Value is SysdResponse.Details d ? SysdResult<PackageDetails>.Ok(d.Value) : Unexpected<PackageDetails>(r);
    }

    public async Task<SysdResult<InstallOutcome>> InstallPackageAsync(IReadOnlyList<string> paths, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.InstallPackage(paths), ct, InstallTimeout).ConfigureAwait(false);
        return r.Value is SysdResponse.Installed i ? SysdResult<InstallOutcome>.Ok(i.Value) : Unexpected<InstallOutcome>(r);
    }

    public async Task<SysdResult<ulong>> BeginInstallAsync(IReadOnlyList<string> paths, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.BeginInstall(paths), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.InstallBegun b ? SysdResult<ulong>.Ok(b.Install) : Unexpected<ulong>(r);
    }

    public async Task<SysdResult<ulong>> BeginInstallDeletingDataAsync(IReadOnlyList<string> paths, ulong dataVersionCode, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.BeginInstallDeletingData(paths, dataVersionCode), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.InstallBegun b ? SysdResult<ulong>.Ok(b.Install) : Unexpected<ulong>(r);
    }

    public async Task<SysdResult<SysdResponse>> WaitInstallAsync(ulong install, uint after, uint timeoutMs, CancellationToken ct = default)
    {
        // The answer may take the whole wait; the call timeout comes on top.
        var r = await RequestAsync(SysdRequest.WaitInstall(install, after, timeoutMs), ct, TimeSpan.FromMilliseconds(timeoutMs) + _callTimeout)
            .ConfigureAwait(false);
        return r.Value is SysdResponse.Progress or SysdResponse.Installed ? r : Unexpected<SysdResponse>(r);
    }

    public async Task<SysdResult<bool>> CancelInstallAsync(ulong install, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.CancelInstall(install), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.InstallCancelNoted c ? SysdResult<bool>.Ok(c.Cancelling) : Unexpected<bool>(r);
    }

    public async Task<SysdResult<IReadOnlyList<PermissionSetting>>> GetPermissionsAsync(string package, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.GetPermissions(package), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.Permissions s ? SysdResult<IReadOnlyList<PermissionSetting>>.Ok(s.Value) : Unexpected<IReadOnlyList<PermissionSetting>>(r);
    }

    public async Task<SysdResult<IReadOnlyList<PermissionSetting>>> SetPermissionAsync(string package, string name, bool allowed, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.SetPermission(package, name, allowed), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.Permissions s ? SysdResult<IReadOnlyList<PermissionSetting>>.Ok(s.Value) : Unexpected<IReadOnlyList<PermissionSetting>>(r);
    }

    public async Task<SysdResult<AppLinksInfo>> GetAppLinksAsync(string package, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.GetAppLinks(package), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.AppLinks s ? SysdResult<AppLinksInfo>.Ok(s.Value) : Unexpected<AppLinksInfo>(r);
    }

    public Task<SysdResult<SiteLinksInfo>> GetSiteLinksAsync(string package, CancellationToken ct = default) =>
        SiteLinksAsync(SysdRequest.GetSiteLinks(package), ct);

    public Task<SysdResult<SiteLinksInfo>> SetSiteLinksAsync(string package, bool on, CancellationToken ct = default) =>
        SiteLinksAsync(SysdRequest.SetSiteLinks(package, on), ct);

    public Task<SysdResult<SiteLinksInfo>> CheckSiteLinksAsync(string package, CancellationToken ct = default) =>
        SiteLinksAsync(SysdRequest.CheckSiteLinks(package), ct);

    public Task<SysdResult<AppNetworkInfo>> GetAppNetworkAsync(string package, CancellationToken ct = default) =>
        AppNetworkAsync(SysdRequest.GetAppNetwork(package), ct);

    public Task<SysdResult<AppNetworkInfo>> SetAppProxyAsync(string package, AppProxy proxy, CancellationToken ct = default) =>
        AppNetworkAsync(SysdRequest.SetAppProxy(package, proxy), ct, AppEndTimeout);

    public Task<SysdResult<AppNetworkInfo>> SetAppAdapterAsync(string package, string id, bool fallBack, CancellationToken ct = default) =>
        AppNetworkAsync(SysdRequest.SetAppAdapter(package, id, fallBack), ct);

    private async Task<SysdResult<AppNetworkInfo>> AppNetworkAsync(SysdRequest request, CancellationToken ct, TimeSpan? timeout = null)
    {
        var r = await RequestAsync(request, ct, timeout).ConfigureAwait(false);
        return r.Value is SysdResponse.AppNetwork s ? SysdResult<AppNetworkInfo>.Ok(s.Value) : Unexpected<AppNetworkInfo>(r);
    }

    private async Task<SysdResult<SiteLinksInfo>> SiteLinksAsync(SysdRequest request, CancellationToken ct)
    {
        var r = await RequestAsync(request, ct).ConfigureAwait(false);
        return r.Value is SysdResponse.SiteLinks s ? SysdResult<SiteLinksInfo>.Ok(s.Value) : Unexpected<SiteLinksInfo>(r);
    }

    public async Task<SysdResult<AppLinksInfo>> SetAppLinksAsync(string package, LinkChoice choice, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.SetAppLinks(package, choice), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.AppLinks s ? SysdResult<AppLinksInfo>.Ok(s.Value) : Unexpected<AppLinksInfo>(r);
    }

    public Task<SysdResult<IReadOnlyList<RunningApp>>> ListRunningAppsAsync(CancellationToken ct = default) =>
        RunningAsync(SysdRequest.ListRunningApps(), ct);

    public Task<SysdResult<IReadOnlyList<RunningApp>>> StopAppAsync(string package, CancellationToken ct = default) =>
        RunningAsync(SysdRequest.StopApp(package), ct);

    private async Task<SysdResult<IReadOnlyList<RunningApp>>> RunningAsync(SysdRequest request, CancellationToken ct)
    {
        var r = await RequestAsync(request, ct).ConfigureAwait(false);
        return r.Value is SysdResponse.RunningApps s
            ? SysdResult<IReadOnlyList<RunningApp>>.Ok(s.Apps)
            : Unexpected<IReadOnlyList<RunningApp>>(r);
    }

    public Task<SysdResult<DesktopShortcutInfo>> GetDesktopShortcutAsync(string package, CancellationToken ct = default) =>
        DesktopShortcutAsync(SysdRequest.GetDesktopShortcut(package), ct);

    public Task<SysdResult<DesktopShortcutInfo>> SetDesktopShortcutAsync(string package, bool on, CancellationToken ct = default) =>
        DesktopShortcutAsync(SysdRequest.SetDesktopShortcut(package, on), ct);

    private async Task<SysdResult<DesktopShortcutInfo>> DesktopShortcutAsync(SysdRequest request, CancellationToken ct)
    {
        var r = await RequestAsync(request, ct).ConfigureAwait(false);
        return r.Value is SysdResponse.DesktopShortcut s ? SysdResult<DesktopShortcutInfo>.Ok(s.Value) : Unexpected<DesktopShortcutInfo>(r);
    }

    public async Task<SysdResult<InstallerSourceInfo>> GetInstallerSourceAsync(string package, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.GetInstallerSource(package), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.InstallerSource s ? SysdResult<InstallerSourceInfo>.Ok(s.Value) : Unexpected<InstallerSourceInfo>(r);
    }

    public async Task<SysdResult<InstallerSourceInfo>> SetInstallerSourceAsync(string package, InstallerChoice choice, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.SetInstallerSource(package, choice), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.InstallerSource s ? SysdResult<InstallerSourceInfo>.Ok(s.Value) : Unexpected<InstallerSourceInfo>(r);
    }

    public async Task<SysdResult<bool>> UninstallPackageAsync(string package, bool keepData, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.UninstallPackage(package, keepData), ct, InstallTimeout).ConfigureAwait(false);
        return r.Value is SysdResponse.Uninstalled ? SysdResult<bool>.Ok(true) : Unexpected<bool>(r);
    }

    public async Task<SysdResult<ulong>> ClearPackageDataAsync(string package, bool cacheOnly, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.ClearPackageData(package, cacheOnly), ct, InstallTimeout).ConfigureAwait(false);
        return r.Value is SysdResponse.DataCleared d ? SysdResult<ulong>.Ok(d.FreedBytes) : Unexpected<ulong>(r);
    }

    public async Task<SysdResult<LocationSettings>> GetLocationSettingsAsync(string package, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.GetLocationSettings(package), ct, LocationTimeout).ConfigureAwait(false);
        return r.Value is SysdResponse.Location l ? SysdResult<LocationSettings>.Ok(l.Value) : Unexpected<LocationSettings>(r);
    }

    public async Task<SysdResult<bool>> SetManualLocationAsync(string package, ManualLocation? location, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.SetManualLocation(package, location), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.ManualLocationSet ? SysdResult<bool>.Ok(true) : Unexpected<bool>(r);
    }

    public async Task<SysdResult<IReadOnlyList<AccountEntry>>> ListAccountsAsync(string locale, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.ListAccounts(locale), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.Accounts a ? SysdResult<IReadOnlyList<AccountEntry>>.Ok(a.Entries) : Unexpected<IReadOnlyList<AccountEntry>>(r);
    }

    public Task<SysdResult<bool>> RemoveAccountAsync(UserAccount account, CancellationToken ct = default) =>
        AccountChangeAsync(SysdRequest.RemoveAccount(account), ct);

    public Task<SysdResult<bool>> HideAccountAsync(UserAccount account, string package, CancellationToken ct = default) =>
        AccountChangeAsync(SysdRequest.HideAccount(account, package), ct);

    private async Task<SysdResult<bool>> AccountChangeAsync(SysdRequest request, CancellationToken ct)
    {
        var r = await RequestAsync(request, ct).ConfigureAwait(false);
        return r.Value is SysdResponse.AccountsChanged ? SysdResult<bool>.Ok(true) : Unexpected<bool>(r);
    }

    public async Task<SysdResult<bool>> CheckBackupAsync(string package, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.CheckBackup(package), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.BackupPossible ? SysdResult<bool>.Ok(true) : Unexpected<bool>(r);
    }

    public Task<SysdResult<ulong>> SaveAppDataAsync(string package, string path, byte[] password, CancellationToken ct = default) =>
        BeginBackupAsync(SysdRequest.SaveAppData(package, path, password), ct);

    public Task<SysdResult<ulong>> RestoreAppDataAsync(string package, string path, byte[] password, CancellationToken ct = default) =>
        BeginBackupAsync(SysdRequest.RestoreAppData(package, path, password), ct);

    private async Task<SysdResult<ulong>> BeginBackupAsync(SysdRequest request, CancellationToken ct)
    {
        var r = await RequestAsync(request, ct).ConfigureAwait(false);
        return r.Value is SysdResponse.BackupBegun b ? SysdResult<ulong>.Ok(b.Job) : Unexpected<ulong>(r);
    }

    public async Task<SysdResult<SysdResponse>> WaitBackupAsync(ulong job, uint after, uint timeoutMs, CancellationToken ct = default)
    {
        // The answer may take the whole wait; the call timeout comes on top.
        var r = await RequestAsync(SysdRequest.WaitBackup(job, after, timeoutMs), ct, TimeSpan.FromMilliseconds(timeoutMs) + _callTimeout)
            .ConfigureAwait(false);
        return r.Value is SysdResponse.BackupProgressed or SysdResponse.AppDataSaved or SysdResponse.AppDataRestored
            ? r
            : Unexpected<SysdResponse>(r);
    }

    public async Task<SysdResult<bool>> CancelBackupAsync(ulong job, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.CancelBackup(job), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.BackupCancelNoted c ? SysdResult<bool>.Ok(c.Cancelling) : Unexpected<bool>(r);
    }

    public async Task<SysdResult<PasswordList>> ListPasswordsAsync(string locale, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.ListPasswords(locale), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.Passwords p ? SysdResult<PasswordList>.Ok(p.Value) : Unexpected<PasswordList>(r);
    }

    public Task<SysdResult<bool>> SetPasswordsEnabledAsync(bool enabled, CancellationToken ct = default) =>
        PasswordChangeAsync(SysdRequest.SetPasswordsEnabled(enabled), ct);

    public Task<SysdResult<PasswordAnswer>> RevealPasswordAsync(ulong id, nint window, CancellationToken ct = default) =>
        PasswordAnswerAsync(SysdRequest.RevealPassword(id, (ulong)window), ct);

    public Task<SysdResult<PasswordAnswer>> CopyPasswordAsync(ulong id, nint window, CancellationToken ct = default) =>
        PasswordAnswerAsync(SysdRequest.CopyPassword(id, (ulong)window), ct);

    public Task<SysdResult<bool>> EditPasswordAsync(ulong id, string user, string? password, CancellationToken ct = default) =>
        PasswordChangeAsync(SysdRequest.EditPassword(id, user, password), ct);

    public Task<SysdResult<bool>> DeletePasswordsAsync(IReadOnlyList<ulong> ids, CancellationToken ct = default) =>
        PasswordChangeAsync(SysdRequest.DeletePasswords(ids), ct);

    public Task<SysdResult<bool>> AllowSavingAsync(ulong id, CancellationToken ct = default) =>
        PasswordChangeAsync(SysdRequest.AllowSavingPasswords(id), ct);

    private async Task<SysdResult<bool>> PasswordChangeAsync(SysdRequest request, CancellationToken ct)
    {
        var r = await RequestAsync(request, ct).ConfigureAwait(false);
        return r.Value is SysdResponse.PasswordsChanged ? SysdResult<bool>.Ok(true) : Unexpected<bool>(r);
    }

    private async Task<SysdResult<PasswordAnswer>> PasswordAnswerAsync(SysdRequest request, CancellationToken ct)
    {
        var r = await RequestAsync(request, ct, VerificationTimeout).ConfigureAwait(false);
        return r.Value switch
        {
            SysdResponse.PasswordRevealed p => SysdResult<PasswordAnswer>.Ok(new PasswordAnswer(p.Password, 0)),
            SysdResponse.PasswordsChanged => SysdResult<PasswordAnswer>.Ok(new PasswordAnswer(string.Empty, 0)),
            SysdResponse.PasswordNotVerified n => SysdResult<PasswordAnswer>.Ok(new PasswordAnswer(null, n.Outcome)),
            _ => Unexpected<PasswordAnswer>(r),
        };
    }

    /// <summary>For a change that ends the app's processes before it is answered.</summary>
    public static readonly TimeSpan AppEndTimeout = TimeSpan.FromSeconds(30);

    /// <summary>How long the user may take with Windows Hello's dialog.</summary>
    public static readonly TimeSpan VerificationTimeout = TimeSpan.FromMinutes(10);

    public Task<SysdResult<GoogleAccountState>> GetGoogleAccountAsync(CancellationToken ct = default) =>
        GoogleAsync(SysdRequest.GetGoogleAccount, null, ct);

    public Task<SysdResult<GoogleAccountState>> BeginGoogleSignInAsync(CancellationToken ct = default) =>
        GoogleAsync(SysdRequest.BeginGoogleSignIn, null, ct);

    public Task<SysdResult<GoogleAccountState>> CancelGoogleSignInAsync(CancellationToken ct = default) =>
        GoogleAsync(SysdRequest.CancelGoogleSignIn, null, ct);

    public Task<SysdResult<GoogleAccountState>> GoogleSignOutAsync(CancellationToken ct = default) =>
        GoogleAsync(SysdRequest.GoogleSignOut, null, ct);

    public Task<SysdResult<GoogleAccountState>> SetGoogleTierAsync(GoogleTier tier, CancellationToken ct = default) =>
        GoogleAsync(SysdRequest.SetGoogleTier(tier), null, ct);

    public Task<SysdResult<GoogleAccountState>> WaitGoogleAccountAsync(uint after, uint timeoutMs, CancellationToken ct = default)
    {
        // The answer may take the whole wait; the call timeout comes on top.
        timeoutMs = Math.Min(timeoutMs, IGoogleAccountClient.MaxWaitMs);
        return GoogleAsync(SysdRequest.WaitGoogleAccount(after, timeoutMs), TimeSpan.FromMilliseconds(timeoutMs) + _callTimeout, ct);
    }

    private async Task<SysdResult<GoogleAccountState>> GoogleAsync(SysdRequest request, TimeSpan? timeout, CancellationToken ct)
    {
        var r = await RequestAsync(request, ct, timeout).ConfigureAwait(false);
        return r.Value is SysdResponse.GoogleAccount g ? SysdResult<GoogleAccountState>.Ok(g.Value) : Unexpected<GoogleAccountState>(r);
    }

    public async Task<SysdResult<MissingFunctionReport>> GetMissingFunctionsAsync(string package, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.GetMissingFunctions(package), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.MissingFunctions m ? SysdResult<MissingFunctionReport>.Ok(m.Value) : Unexpected<MissingFunctionReport>(r);
    }

    public async Task<SysdResult<SysdEventBatch>> WaitEventsAsync(ulong epoch, ulong after, uint timeoutMs, CancellationToken ct = default)
    {
        // The answer may take the whole wait; the call timeout comes on top.
        var r = await RequestAsync(SysdRequest.WaitEvents(epoch, after, timeoutMs), ct, TimeSpan.FromMilliseconds(timeoutMs) + _callTimeout)
            .ConfigureAwait(false);
        return r.Value is SysdResponse.Events e ? SysdResult<SysdEventBatch>.Ok(e.Value) : Unexpected<SysdEventBatch>(r);
    }

    public async Task<SysdResult<DialogBatch>> WaitDialogAsync(string locale, uint timeoutMs, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.WaitDialog(locale, timeoutMs), ct, TimeSpan.FromMilliseconds(timeoutMs) + _callTimeout)
            .ConfigureAwait(false);
        return r.Value is SysdResponse.Dialogs d ? SysdResult<DialogBatch>.Ok(d.Value) : Unexpected<DialogBatch>(r);
    }

    public async Task<SysdResult<bool>> DialogShownAsync(ulong id, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.DialogShown(id), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.DialogShownNoted ? SysdResult<bool>.Ok(true) : Unexpected<bool>(r);
    }

    public async Task<SysdResult<bool>> FinishDialogAsync(ulong id, ushort choice, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.FinishDialog(id, choice), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.DialogFinished ? SysdResult<bool>.Ok(true) : Unexpected<bool>(r);
    }

    public async Task<SysdResult<bool>> FinishPickerAsync(ulong id, IReadOnlyList<string> paths, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.FinishPicker(id, paths), ct).ConfigureAwait(false);
        return r.Value is SysdResponse.DialogFinished ? SysdResult<bool>.Ok(true) : Unexpected<bool>(r);
    }

    /// <summary>
    /// Test trigger (sysd with <c>--test-dialogs</c> only): queues a file
    /// picker and waits for the documents sysd granted (RequestDialog with a
    /// picker, answered with PickResult, 0x8024).
    /// </summary>
    public async Task<SysdResult<PickOutcome>> RequestPickerAsync(string package, DialogBody.FilePicker picker, uint timeoutMs, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.RequestDialog(package, picker, timeoutMs), ct, TimeSpan.FromMilliseconds(timeoutMs) + _callTimeout)
            .ConfigureAwait(false);
        return r.Value is SysdResponse.PickResult p ? SysdResult<PickOutcome>.Ok(p.Value) : Unexpected<PickOutcome>(r);
    }

    /// <summary>
    /// Test trigger (sysd with <c>--test-dialogs</c> only): queues a dialog
    /// and waits for the choice (RequestDialog, 0x0023).
    /// </summary>

    public async Task<SysdResult<DialogOutcome>> RequestDialogAsync(string package, DialogBody dialog, uint timeoutMs, CancellationToken ct = default)
    {
        var r = await RequestAsync(SysdRequest.RequestDialog(package, dialog, timeoutMs), ct, TimeSpan.FromMilliseconds(timeoutMs) + _callTimeout)
            .ConfigureAwait(false);
        return r.Value is SysdResponse.DialogResult d ? SysdResult<DialogOutcome>.Ok(d.Value) : Unexpected<DialogOutcome>(r);
    }

    /// <summary>How long install, inspect and uninstall may take (dex2oat runs during the call).</summary>
    public static readonly TimeSpan InstallTimeout = TimeSpan.FromMinutes(10);

    /// <summary>How long GetLocationSettings may take (sysd asks Windows for a position, at most a few seconds).</summary>
    public static readonly TimeSpan LocationTimeout = TimeSpan.FromSeconds(15);

    /// <summary>
    /// Sends one request and returns the decoded response. An Error response
    /// becomes <see cref="SysdOutcome.ServiceError"/> with its code.
    /// </summary>
    public async Task<SysdResult<SysdResponse>> RequestAsync(SysdRequest request, CancellationToken ct = default, TimeSpan? timeout = null)
    {
        await _lock.WaitAsync(ct).ConfigureAwait(false);
        try
        {
            // A kept connection may have been closed by sysd (idle exit,
            // restart); then one fresh connection is tried, as the launcher does.
            var reused = _pipe is not null;
            var (result, closed) = await RequestOnceAsync(request, timeout ?? _callTimeout, ct).ConfigureAwait(false);
            if (reused && closed)
            {
                (result, _) = await RequestOnceAsync(request, timeout ?? _callTimeout, ct).ConfigureAwait(false);
            }

            return result;
        }
        finally
        {
            _lock.Release();
        }
    }

    /// <summary>Closes the connection. The next call opens a new one.</summary>
    public void Disconnect()
    {
        _lock.Wait();
        try
        {
            Drop();
        }
        finally
        {
            _lock.Release();
        }
    }

    public void Dispose()
    {
        Disconnect();
        _lock.Dispose();
    }

    /// <summary>One attempt; <c>Closed</c> is true when the connection closed without an answer.</summary>
    private async Task<(SysdResult<SysdResponse> Result, bool Closed)> RequestOnceAsync(SysdRequest request, TimeSpan callTimeout, CancellationToken ct)
    {
        if (_pipe is null)
        {
            var failure = await ConnectAsync(ct).ConfigureAwait(false);
            if (failure is not null)
            {
                return (failure, false);
            }
        }

        var pipe = _pipe!;
        var id = unchecked(++_nextId);
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(callTimeout);
        try
        {
            byte[] payload;
            try
            {
                var sent = SysdWire.EncodeRequest(request, id);
                try
                {
                    await SysdWire.WriteFrameAsync(pipe, sent, timeout.Token).ConfigureAwait(false);
                }
                finally
                {
                    if (request.Backup is not null)
                    {
                        // It has a password.
                        System.Security.Cryptography.CryptographicOperations.ZeroMemory(sent);
                    }
                }

                payload = await SysdWire.ReadFrameAsync(pipe, timeout.Token).ConfigureAwait(false);
            }
            catch (Exception e) when (e is IOException or ObjectDisposedException or SysdConnectionClosedException { BeforeFrame: true })
            {
                Drop();
                return (SysdResult<SysdResponse>.Fail(SysdOutcome.ProtocolError, $"the connection to the service closed: {e.Message}"), true);
            }

            var (gotId, response) = SysdWire.DecodeResponse(payload);
            if (gotId != id)
            {
                Drop();
                return (SysdResult<SysdResponse>.Fail(SysdOutcome.ProtocolError, $"answer for request {gotId} received while waiting for {id}"), false);
            }

            if (response is SysdResponse.Error error)
            {
                // After these the server closes the connection.
                if (error.Code is SysdErrorCode.UnsupportedVersion or SysdErrorCode.Malformed)
                {
                    Drop();
                }

                return (SysdResult<SysdResponse>.Fail(SysdOutcome.ServiceError, $"{error.Code}: {error.Message}", error.Code), false);
            }

            return (SysdResult<SysdResponse>.Ok(response), false);
        }
        catch (SysdProtocolException e)
        {
            Drop();
            return (SysdResult<SysdResponse>.Fail(SysdOutcome.ProtocolError, e.Message), false);
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested)
        {
            Drop();
            return (SysdResult<SysdResponse>.Fail(SysdOutcome.ProtocolError, "the service did not answer in time"), false);
        }
        catch (OperationCanceledException)
        {
            // The caller cancelled mid-request: the answer may still arrive on
            // this connection and would be read as the answer to the next
            // request, so the connection is dropped before cancelling.
            Drop();
            throw;
        }
    }

    /// <summary>Opens and checks a connection; returns null on success, else the failure.</summary>
    private async Task<SysdResult<SysdResponse>?> ConnectAsync(CancellationToken ct)
    {
        var pipe = new NamedPipeClientStream(
            ".",
            _pipeName,
            PipeDirection.InOut,
            PipeOptions.Asynchronous,
            TokenImpersonationLevel.Identification);
        try
        {
            await pipe.ConnectAsync(_connectTimeout, ct).ConfigureAwait(false);
        }
        catch (TimeoutException)
        {
            pipe.Dispose();
            return SysdResult<SysdResponse>.Fail(SysdOutcome.NotRunning, "no service is listening on the pipe");
        }
        catch (IOException e)
        {
            pipe.Dispose();
            return SysdResult<SysdResponse>.Fail(SysdOutcome.NotRunning, e.Message);
        }
        catch (UnauthorizedAccessException e)
        {
            // The pipe exists but is not owned by this user: not our service.
            pipe.Dispose();
            return SysdResult<SysdResponse>.Fail(SysdOutcome.WrongServerUser, e.Message);
        }

        IdentityReference? owner;
        try
        {
            owner = pipe.GetAccessControl().GetOwner(typeof(SecurityIdentifier));
        }
        catch (Exception e) when (e is UnauthorizedAccessException or InvalidOperationException or IOException)
        {
            pipe.Dispose();
            return SysdResult<SysdResponse>.Fail(SysdOutcome.WrongServerUser, $"the owner of the pipe cannot be read: {e.Message}");
        }

        if (owner is not SecurityIdentifier ownerSid || (ownerSid != _user && ownerSid != _defaultOwner))
        {
            pipe.Dispose();
            return SysdResult<SysdResponse>.Fail(SysdOutcome.WrongServerUser, "the pipe is not owned by the current user");
        }

        uint serverPid;
        SecurityIdentifier? serverUser;
        try
        {
            serverPid = SysdEndpoint.ServerProcessId(pipe.SafePipeHandle);
            serverUser = SysdEndpoint.ProcessUser(serverPid);
        }
        catch (System.ComponentModel.Win32Exception e)
        {
            pipe.Dispose();
            return SysdResult<SysdResponse>.Fail(SysdOutcome.WrongServerUser, $"the server process cannot be identified: {e.Message}");
        }

        if (serverUser != _user)
        {
            pipe.Dispose();
            return SysdResult<SysdResponse>.Fail(
                SysdOutcome.WrongServerUser,
                $"the pipe is served by process {serverPid}, which runs as another user");
        }

        _pipe = pipe;
        ServerPid = serverPid;
        return null;
    }

    private void Drop()
    {
        _pipe?.Dispose();
        _pipe = null;
        ServerPid = 0;
    }

    private static SysdResult<T> Unexpected<T>(SysdResult<SysdResponse> r) => r.IsOk
        ? SysdResult<T>.Fail(SysdOutcome.ProtocolError, $"unexpected response {r.Value!.GetType().Name}")
        : r.Cast<T>();
}
