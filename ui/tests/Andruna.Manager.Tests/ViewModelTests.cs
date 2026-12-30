using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

public class ServiceConnectionTests
{
    private static SysdClient Absent() =>
        new("andruna-test-absent-" + Guid.NewGuid().ToString("N"), TimeSpan.FromMilliseconds(100));

    [Fact]
    public async Task NotInstalled_WhenExecutableMissing()
    {
        var host = new FakeHost(installed: false);
        var snapshot = await new ServiceConnection(Absent(), host).CheckAsync();

        Assert.Equal(ServiceState.NotInstalled, snapshot.State);
        Assert.Equal(0, host.StartCalls);
    }

    [Fact]
    public async Task NotRunning_WhenStartFails_AndStartIsTriedOnce()
    {
        var host = new FakeHost(installed: true, start: () => false);
        var connection = new ServiceConnection(Absent(), host, TimeSpan.FromMilliseconds(200));

        Assert.Equal(ServiceState.NotRunning, (await connection.CheckAsync()).State);
        Assert.Equal(ServiceState.NotRunning, (await connection.CheckAsync()).State);
        Assert.Equal(1, host.StartCalls);
    }

    [Fact]
    public async Task Running_AfterStartingTheService()
    {
        FakeSysd? sysd = null;
        var host = new FakeHost(installed: true, start: () =>
        {
            sysd = FakeSysd.Running();
            return true;
        });

        // The client looks for the pipe the started service creates.
        var connection = new ServiceConnection(new LateClient(() => sysd?.Client()), host, TimeSpan.FromSeconds(3));
        var snapshot = await connection.CheckAsync();
        await sysd!.DisposeAsync();

        Assert.Equal(ServiceState.Running, snapshot.State);
        Assert.Equal("0.1.0", snapshot.Status!.Version);
    }

    [Fact]
    public async Task Start_IsTriedAgain_AfterTheCooldown()
    {
        var host = new FakeHost(installed: true, start: () => false);
        var connection = new ServiceConnection(Absent(), host, TimeSpan.FromMilliseconds(50), TimeSpan.Zero);

        await connection.CheckAsync();
        await connection.CheckAsync();

        Assert.Equal(2, host.StartCalls);
    }

    [Fact]
    public async Task Faulted_OnProtocolError()
    {
        await using var sysd = new FakeSysd((_, _) => "garbage!garbage"u8.ToArray());
        var snapshot = await new ServiceConnection(sysd.Client(), new FakeHost(true)).CheckAsync();

        Assert.Equal(ServiceState.Faulted, snapshot.State);
        Assert.Null(snapshot.ErrorCode);
    }

    [Fact]
    public async Task Faulted_WithCode_OnServiceError()
    {
        await using var sysd = new FakeSysd((id, _) => TestWire.Encode(new SysdResponse.Error(SysdErrorCode.Busy, "busy"), id));
        var snapshot = await new ServiceConnection(sysd.Client(), new FakeHost(true)).CheckAsync();

        Assert.Equal(ServiceState.Faulted, snapshot.State);
        Assert.Equal(SysdErrorCode.Busy, snapshot.ErrorCode);
        Assert.Equal(
            new UserMessage("ServiceErrorTitle", "SysdErrorBusy"),
            ServiceMessages.For(snapshot, new KeyStrings()));
    }

    [Fact]
    public async Task KeepAlive_ReopensTheConnection_AfterSysdRestarts()
    {
        var first = FakeSysd.Running();
        var client = new SysdClient(first.PipeName, TimeSpan.FromMilliseconds(200), TimeSpan.FromSeconds(1));
        var connection = new ServiceConnection(client, new FakeHost(true, () => false), TimeSpan.FromMilliseconds(50));
        Assert.Equal(ServiceState.Running, (await connection.CheckAsync()).State);
        Assert.True(client.IsConnected);

        // sysd exits: the kept connection breaks; a new sysd appears on the same pipe.
        await first.DisposeAsync();
        await using var second = new FakeSysdOnPipe(first.PipeName);
        connection.StartKeepAlive(TimeSpan.FromMilliseconds(50));
        try
        {
            var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(5);
            while (second.Sysd.Connections == 0 && DateTime.UtcNow < deadline)
            {
                await Task.Delay(20);
            }
        }
        finally
        {
            connection.StopKeepAlive();
        }

        Assert.Equal(1, second.Sysd.Connections);
        Assert.Equal(ServiceState.Running, (await connection.CheckAsync()).State);
    }

    [Theory]
    [InlineData(SysdErrorCode.UnsupportedVersion, "SysdErrorUnsupportedVersion")]
    [InlineData(SysdErrorCode.Malformed, "SysdErrorMalformed")]
    [InlineData(SysdErrorCode.UnknownRequest, "SysdErrorUnknownRequest")]
    [InlineData(SysdErrorCode.InvalidPackageName, "SysdErrorInvalidPackageName")]
    [InlineData(SysdErrorCode.NotInstalled, "SysdErrorNotInstalled")]
    [InlineData(SysdErrorCode.NotRunning, "SysdErrorNotRunning")]
    [InlineData(SysdErrorCode.NoWindow, "SysdErrorNoWindow")]
    [InlineData(SysdErrorCode.HostStartFailed, "SysdErrorHostStartFailed")]
    [InlineData(SysdErrorCode.Busy, "SysdErrorBusy")]
    [InlineData(SysdErrorCode.Internal, "SysdErrorInternal")]
    [InlineData((SysdErrorCode)999, "SysdErrorOther:999")]
    public void EveryErrorCode_HasAMessage(SysdErrorCode code, string expected) =>
        Assert.Equal(expected, ServiceMessages.ForError(code, new KeyStrings()));

    /// <summary>A FakeSysd whose pipe name is chosen by the test.</summary>
    private sealed class FakeSysdOnPipe(string pipeName) : IAsyncDisposable
    {
        public FakeSysd Sysd { get; } = FakeSysd.RunningOn(pipeName);

        public ValueTask DisposeAsync() => Sysd.DisposeAsync();
    }

    /// <summary>A client whose pipe only exists once the fake service started.</summary>
    private sealed class LateClient(Func<SysdClient?> current) : ISysdClient
    {
        private static readonly SysdClient Nothing = Absent();

        public Task<SysdResult<ushort>> PingAsync(CancellationToken ct = default) => (current() ?? Nothing).PingAsync(ct);

        public Task<SysdResult<SysdStatus>> GetStatusAsync(CancellationToken ct = default) => (current() ?? Nothing).GetStatusAsync(ct);

        public Task<SysdResult<IReadOnlyList<PackageSummary>>> ListPackagesAsync(CancellationToken ct = default) =>
            (current() ?? Nothing).ListPackagesAsync(ct);

        public Task<SysdResult<SysdResponse.Started>> StartPackageAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).StartPackageAsync(package, ct);

        public Task<SysdResult<bool>> FocusWindowAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).FocusWindowAsync(package, ct);

        public Task<SysdResult<IReadOnlyList<PackageInfo>>> ListPackageInfoAsync(string locale, CancellationToken ct = default) =>
            (current() ?? Nothing).ListPackageInfoAsync(locale, ct);

        public Task<SysdResult<PackageDetails>> InspectPackageAsync(IReadOnlyList<string> paths, string locale, CancellationToken ct = default) =>
            (current() ?? Nothing).InspectPackageAsync(paths, locale, ct);

        public Task<SysdResult<InstallOutcome>> InstallPackageAsync(IReadOnlyList<string> paths, CancellationToken ct = default) =>
            (current() ?? Nothing).InstallPackageAsync(paths, ct);

        public Task<SysdResult<bool>> UninstallPackageAsync(string package, bool keepData, CancellationToken ct = default) =>
            (current() ?? Nothing).UninstallPackageAsync(package, keepData, ct);

        public Task<SysdResult<ulong>> BeginInstallAsync(IReadOnlyList<string> paths, CancellationToken ct = default) =>
            (current() ?? Nothing).BeginInstallAsync(paths, ct);

        public Task<SysdResult<ulong>> BeginInstallDeletingDataAsync(IReadOnlyList<string> paths, ulong dataVersionCode, CancellationToken ct = default) =>
            (current() ?? Nothing).BeginInstallDeletingDataAsync(paths, dataVersionCode, ct);

        public Task<SysdResult<SysdResponse>> WaitInstallAsync(ulong install, uint after, uint timeoutMs, CancellationToken ct = default) =>
            (current() ?? Nothing).WaitInstallAsync(install, after, timeoutMs, ct);

        public Task<SysdResult<bool>> CancelInstallAsync(ulong install, CancellationToken ct = default) =>
            (current() ?? Nothing).CancelInstallAsync(install, ct);

        public Task<SysdResult<ulong>> ClearPackageDataAsync(string package, bool cacheOnly, CancellationToken ct = default) =>
            (current() ?? Nothing).ClearPackageDataAsync(package, cacheOnly, ct);

        public Task<SysdResult<IReadOnlyList<PermissionSetting>>> GetPermissionsAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).GetPermissionsAsync(package, ct);

        public Task<SysdResult<IReadOnlyList<PermissionSetting>>> SetPermissionAsync(string package, string name, bool allowed, CancellationToken ct = default) =>
            (current() ?? Nothing).SetPermissionAsync(package, name, allowed, ct);

        public Task<SysdResult<AppLinksInfo>> GetAppLinksAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).GetAppLinksAsync(package, ct);

        public Task<SysdResult<AppNetworkInfo>> GetAppNetworkAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).GetAppNetworkAsync(package, ct);

        public Task<SysdResult<AppNetworkInfo>> SetAppProxyAsync(string package, AppProxy proxy, CancellationToken ct = default) =>
            (current() ?? Nothing).SetAppProxyAsync(package, proxy, ct);

        public Task<SysdResult<AppNetworkInfo>> SetAppAdapterAsync(string package, string id, bool fallBack, CancellationToken ct = default) =>
            (current() ?? Nothing).SetAppAdapterAsync(package, id, fallBack, ct);

        public Task<SysdResult<SiteLinksInfo>> GetSiteLinksAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).GetSiteLinksAsync(package, ct);

        public Task<SysdResult<SiteLinksInfo>> SetSiteLinksAsync(string package, bool on, CancellationToken ct = default) =>
            (current() ?? Nothing).SetSiteLinksAsync(package, on, ct);

        public Task<SysdResult<SiteLinksInfo>> CheckSiteLinksAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).CheckSiteLinksAsync(package, ct);

        public Task<SysdResult<AppLinksInfo>> SetAppLinksAsync(string package, LinkChoice choice, CancellationToken ct = default) =>
            (current() ?? Nothing).SetAppLinksAsync(package, choice, ct);

        public Task<SysdResult<IReadOnlyList<RunningApp>>> ListRunningAppsAsync(CancellationToken ct = default) =>
            (current() ?? Nothing).ListRunningAppsAsync(ct);

        public Task<SysdResult<IReadOnlyList<RunningApp>>> StopAppAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).StopAppAsync(package, ct);

        public Task<SysdResult<DesktopShortcutInfo>> GetDesktopShortcutAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).GetDesktopShortcutAsync(package, ct);

        public Task<SysdResult<DesktopShortcutInfo>> SetDesktopShortcutAsync(string package, bool on, CancellationToken ct = default) =>
            (current() ?? Nothing).SetDesktopShortcutAsync(package, on, ct);

        public Task<SysdResult<InstallerSourceInfo>> GetInstallerSourceAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).GetInstallerSourceAsync(package, ct);

        public Task<SysdResult<InstallerSourceInfo>> SetInstallerSourceAsync(string package, InstallerChoice choice, CancellationToken ct = default) =>
            (current() ?? Nothing).SetInstallerSourceAsync(package, choice, ct);

        public Task<SysdResult<MissingFunctionReport>> GetMissingFunctionsAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).GetMissingFunctionsAsync(package, ct);

        public Task<SysdResult<SysdEventBatch>> WaitEventsAsync(ulong epoch, ulong after, uint timeoutMs, CancellationToken ct = default) =>
            (current() ?? Nothing).WaitEventsAsync(epoch, after, timeoutMs, ct);

        public Task<SysdResult<LocationSettings>> GetLocationSettingsAsync(string package, CancellationToken ct = default) =>
            (current() ?? Nothing).GetLocationSettingsAsync(package, ct);

        public Task<SysdResult<bool>> SetManualLocationAsync(string package, ManualLocation? location, CancellationToken ct = default) =>
            (current() ?? Nothing).SetManualLocationAsync(package, location, ct);
    }
}

public class LibraryViewModelTests
{
    private static readonly KeyStrings Strings = new();

    [Fact]
    public async Task ServiceNotInstalled_ShowsProblemAndEmptyState_NoPackages()
    {
        var client = new SysdClient("andruna-test-absent-" + Guid.NewGuid().ToString("N"), TimeSpan.FromMilliseconds(100));
        var vm = TestServices.Library(new ServiceConnection(client, new FakeHost(false)), Strings);

        await vm.RefreshAsync();

        Assert.True(vm.HasProblem);
        Assert.Equal("ServiceNotInstalledTitle", vm.Problem!.Title);
        Assert.True(vm.ShowEmptyState);
        Assert.Equal("LibraryNoServiceTitle", vm.EmptyTitle);
        Assert.Empty(vm.Packages);
        Assert.False(vm.IsLoading);
    }

    [Fact]
    public async Task RunningWithoutApps_ShowsEmptyLibrary()
    {
        await using var sysd = FakeSysd.Running();
        var vm = TestServices.Library(new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings);

        await vm.RefreshAsync();

        Assert.False(vm.HasProblem);
        Assert.True(vm.ShowEmptyState);
        Assert.Equal("LibraryEmptyTitle", vm.EmptyTitle);
    }

    [Fact]
    public async Task RunningWithApps_ListsThemByName_WithoutInventedDetails()
    {
        await using var sysd = FakeSysd.Running("org.example.zeta", "org.example.alpha");
        var vm = TestServices.Library(new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings);

        await vm.RefreshAsync();

        Assert.False(vm.ShowEmptyState);
        Assert.Equal(["org.example.alpha", "org.example.zeta"], vm.Packages.Select(p => p.Label));
        Assert.All(vm.Packages, p => Assert.Equal(string.Empty, p.VersionText));
    }

    [Fact]
    public async Task ListFailure_AfterGoodStatus_IsAProblem_InTheUsersLanguage()
    {
        await using var sysd = new FakeSysd((id, req) => req.Kind == SysdWire.Kind.Status
            ? FakeSysd.Answer(id, req, [])
            : TestWire.Encode(new SysdResponse.Error(SysdErrorCode.Internal, "cannot read the package directory"), id));
        var vm = TestServices.Library(new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings);

        await vm.RefreshAsync();

        Assert.Equal(new UserMessage("ServiceErrorTitle", "SysdErrorInternal"), vm.Problem);
    }

    [Fact]
    public async Task OlderService_ListsNamesOnly_AndSaysSo()
    {
        await using var sysd = FakeSysd.Running("org.example.one");
        var vm = TestServices.Library(new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings);

        await vm.RefreshAsync();

        Assert.True(vm.NamesOnly);
        Assert.False(vm.HasProblem);
    }
}

public class AppPageViewModelTests
{
    private static readonly KeyStrings Strings = new();

    [Fact]
    public async Task KnownPackage_ShowsWhatSysdReported()
    {
        await using var sysd = FakeSysd.Running("org.example.one");
        var vm = new AppPageViewModel("org.example.one", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage());

        await vm.LoadAsync();

        Assert.False(vm.HasProblem);
        Assert.True(vm.IsInstalled);
        Assert.Equal("org.example.one", vm.Title);
        Assert.Equal("AppVersionUnknown", vm.VersionText);

        // Names only: pinning needs the AppUserModelID from ListPackageInfo.
        Assert.True(vm.CanOpen);
        Assert.False(vm.CanPin);
        Assert.True(vm.CanClearData);
        Assert.False(vm.ClearUnavailable);
    }

    [Fact]
    public async Task UnknownPackage_IsNotFound()
    {
        await using var sysd = FakeSysd.Running();
        var vm = new AppPageViewModel("org.example.gone", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage());

        await vm.LoadAsync();

        Assert.Equal("AppNotFoundTitle", vm.Problem!.Title);
        Assert.Equal("org.example.gone", vm.Title);
        Assert.Equal("AppVersionUnknown", vm.VersionText);
    }

    [Fact]
    public async Task NoService_ShowsPackageNameOnly()
    {
        var client = new SysdClient("andruna-test-absent-" + Guid.NewGuid().ToString("N"), TimeSpan.FromMilliseconds(100));
        var vm = new AppPageViewModel("org.example.one", new ServiceConnection(client, new FakeHost(true, () => false)), Strings, TestServices.AppPage());

        await vm.LoadAsync();

        Assert.Equal("ServiceNotRunningTitle", vm.Problem!.Title);
        Assert.Equal("org.example.one", vm.Title);
        Assert.Equal("AppVersionUnknown", vm.VersionText);
    }
}

public sealed class SettingsTests : IDisposable
{
    private static readonly KeyStrings Strings = new();
    private readonly string _dir = Path.Combine(Path.GetTempPath(), "andruna-tests-" + Guid.NewGuid().ToString("N"));

    public void Dispose()
    {
        if (Directory.Exists(_dir))
        {
            Directory.Delete(_dir, recursive: true);
        }
    }

    private SettingsViewModel CreateVm(SettingsStore store, ManagerSettings current) => new(
        store,
        current,
        current.Language,
        new AppIdentity("0.1.0", "x64"),
        new ServiceConnection(new SysdClient("andruna-test-absent-" + Guid.NewGuid().ToString("N"), TimeSpan.FromMilliseconds(100)), new FakeHost(false)),
        Strings,
        new WindowSizeStore(Path.Combine(_dir, "system")));

    [Fact]
    public void Store_MissingFile_GivesDefaults()
    {
        var settings = new SettingsStore(Path.Combine(_dir, "none.json")).Load();

        Assert.Equal(AppLanguage.System, settings.Language);
        Assert.Equal(AppTheme.System, settings.Theme);
    }

    [Fact]
    public void Store_CorruptFile_GivesDefaults()
    {
        Directory.CreateDirectory(_dir);
        var path = Path.Combine(_dir, "manager.json");
        File.WriteAllText(path, "{ \"language\": 7 ");

        Assert.Equal(new ManagerSettings(), new SettingsStore(path).Load());
    }

    [Fact]
    public void Store_RoundTrips_AsReadableJson()
    {
        var store = new SettingsStore(Path.Combine(_dir, "sub", "manager.json"));
        store.Save(new ManagerSettings { Language = AppLanguage.Hebrew, Theme = AppTheme.Dark });

        Assert.Equal(new ManagerSettings { Language = AppLanguage.Hebrew, Theme = AppTheme.Dark }, store.Load());
        Assert.Contains("\"hebrew\"", File.ReadAllText(store.Path));
    }

    [Fact]
    public void LanguageChange_IsSaved_AndNeedsRestart()
    {
        var store = new SettingsStore(Path.Combine(_dir, "manager.json"));
        var vm = CreateVm(store, new ManagerSettings());

        vm.LanguageIndex = (int)AppLanguage.Hebrew;

        Assert.True(vm.RestartRequired);
        Assert.Equal(AppLanguage.Hebrew, store.Load().Language);

        vm.LanguageIndex = (int)AppLanguage.System;
        Assert.False(vm.RestartRequired);
    }

    [Fact]
    public void ThemeChange_IsSaved_AndRaised()
    {
        var store = new SettingsStore(Path.Combine(_dir, "manager.json"));
        var vm = CreateVm(store, new ManagerSettings());
        AppTheme? raised = null;
        vm.ThemeChanged += (_, t) => raised = t;

        vm.ThemeIndex = (int)AppTheme.Dark;

        Assert.Equal(AppTheme.Dark, raised);
        Assert.Equal(AppTheme.Dark, store.Load().Theme);
        Assert.False(vm.RestartRequired);
    }

    [Fact]
    public void SaveFailure_IsShown()
    {
        Directory.CreateDirectory(_dir);

        // The settings path is an existing directory, so the file cannot be written.
        var blocked = Path.Combine(_dir, "blocked");
        Directory.CreateDirectory(blocked);
        Directory.CreateDirectory(blocked + ".tmp");
        var vm = CreateVm(new SettingsStore(blocked), new ManagerSettings());

        vm.ThemeIndex = (int)AppTheme.Light;

        Assert.Equal("SettingsSaveFailed", vm.SaveError);
    }

    [Fact]
    public async Task About_ReportsServiceState()
    {
        var vm = CreateVm(new SettingsStore(Path.Combine(_dir, "m.json")), new ManagerSettings());

        Assert.Equal("AboutVersionFormat:\u200E0.1.0\u200E|x64", vm.VersionText);
        await vm.LoadServiceInfoAsync();
        Assert.Equal("ServiceNotInstalledTitle", vm.ServiceText);
        Assert.Equal("ServiceNotInstalledMessage", vm.ServiceDetail);
    }

    [Fact]
    public async Task About_ShowsVersionUptimeAndHosts_WhenRunning()
    {
        await using var sysd = new FakeSysd((id, _) =>
            TestWire.Encode(new SysdResponse.StatusReply(new SysdStatus(4321, 90_061_000, 1, 2, 30_000, "0.1.0")), id));
        var vm = new SettingsViewModel(
            new SettingsStore(Path.Combine(_dir, "m.json")),
            new ManagerSettings(),
            AppLanguage.System,
            new AppIdentity("0.1.0", "x64"),
            new ServiceConnection(sysd.Client(), new FakeHost(true)),
            Strings,
            new WindowSizeStore(Path.Combine(_dir, "system")));

        await vm.LoadServiceInfoAsync();

        Assert.Equal("AboutServiceRunningFormat:\u200E0.1.0\u200E", vm.ServiceText);
        Assert.Equal("AboutServiceStatusFormat:25:01:01|2|4321", vm.ServiceDetail);
        Assert.True(vm.HasServiceDetail);
    }

    [Fact]
    public async Task About_FollowsTheService_WhileWatched_WithoutStartingIt()
    {
        var first = FakeSysd.Running();
        var pipe = first.PipeName;
        var host = new FakeHost(true, () => false);
        var client = new SysdClient(pipe, TimeSpan.FromMilliseconds(200), TimeSpan.FromSeconds(1));
        var vm = new SettingsViewModel(
            new SettingsStore(Path.Combine(_dir, "m.json")),
            new ManagerSettings(),
            AppLanguage.System,
            new AppIdentity("0.1.0", "x64"),
            new ServiceConnection(client, host, TimeSpan.FromMilliseconds(50)),
            Strings,
            new WindowSizeStore(Path.Combine(_dir, "system")));
        using var cts = new CancellationTokenSource();
        var watch = vm.WatchServiceAsync(TimeSpan.FromMilliseconds(50), cts.Token);

        async Task Eventually(string text)
        {
            var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(5);
            while (vm.ServiceText != text && DateTime.UtcNow < deadline)
            {
                await Task.Delay(20);
            }

            Assert.Equal(text, vm.ServiceText);
        }

        // Running, then sysd stops: the probe shows it stopped and does not start it.
        await Eventually("AboutServiceRunningFormat:\u200E0.1.0\u200E");
        await first.DisposeAsync();
        await Eventually("ServiceNotRunningTitle");
        // The title and the detail are set one after the other; wait for both.
        var detailDeadline = DateTime.UtcNow + TimeSpan.FromSeconds(5);
        while (vm.ServiceDetail != "ServiceNotRunningMessage" && DateTime.UtcNow < detailDeadline)
        {
            await Task.Delay(20);
        }

        Assert.Equal("ServiceNotRunningMessage", vm.ServiceDetail);
        Assert.Equal(0, host.StartCalls);

        // A sysd that answers with an error, then one that works again.
        await using var second = new FakeSysd(
            (id, _) => TestWire.Encode(new SysdResponse.Error(SysdErrorCode.Internal, "broken"), id), pipe);
        await Eventually("ServiceErrorTitle");
        Assert.Equal("SysdErrorInternal", vm.ServiceDetail);
        second.Handler = (id, req) => FakeSysd.Answer(id, req, []);
        await Eventually("AboutServiceRunningFormat:\u200E0.1.0\u200E");
        Assert.Equal("AboutServiceStatusFormat:0:01:01|0|4321", vm.ServiceDetail);

        // Leaving the page ends the watch; no request follows.
        cts.Cancel();
        await watch.WaitAsync(TimeSpan.FromSeconds(5));
        var late = 0;
        second.Handler = (id, req) =>
        {
            Interlocked.Increment(ref late);
            return FakeSysd.Answer(id, req, []);
        };
        // One that was on its way when the page was left may still arrive.
        await Task.Delay(300);
        var onItsWay = Volatile.Read(ref late);
        Assert.InRange(onItsWay, 0, 1);
        await Task.Delay(300);
        Assert.Equal(onItsWay, Volatile.Read(ref late));
        Assert.Equal(0, host.StartCalls);
    }

    [Theory]
    [InlineData(0UL, "0:00:00")]
    [InlineData(59_999UL, "0:00:59")]
    [InlineData(3_600_000UL, "1:00:00")]
    [InlineData(ulong.MaxValue, "256204778:48:05")]
    public void Uptime_IsHoursMinutesSeconds(ulong ms, string expected) =>
        Assert.Equal(expected, SettingsViewModel.FormatUptime(ms));
}

public class PermissionsTests
{
    /// <summary>What Notally 6.2 (F-Droid) requests, as sysd reads it from the APK.</summary>
    private static readonly string[] Notally =
    [
        "android.permission.FOREGROUND_SERVICE",
        "android.permission.FOREGROUND_SERVICE_MICROPHONE",
        "android.permission.FOREGROUND_SERVICE_DATA_SYNC",
        "android.permission.POST_NOTIFICATIONS",
        "android.permission.RECORD_AUDIO",
        "android.permission.SCHEDULE_EXACT_ALARM",
        "android.permission.WAKE_LOCK",
        "android.permission.RECEIVE_BOOT_COMPLETED",
        "com.omgodse.notally.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION",
    ];

    [Fact]
    public void RealAppPermissions_AreDescribed_AndTheAppsOwnAreLeftOut()
    {
        var list = Permissions.Describe(Notally, new KeyStrings(), "com.omgodse.notally");

        Assert.Equal(8, list.Count);
        Assert.DoesNotContain(list, p => p.Description == "PermOther");
        Assert.Equal(["Perm_POST_NOTIFICATIONS", "Perm_RECORD_AUDIO"], list.Take(2).Select(p => p.Description));
        Assert.Equal("Perm_FOREGROUND_SERVICE", list.Single(p => p.Name.EndsWith("_DATA_SYNC")).Description);
        Assert.Equal("Perm_SCHEDULE_EXACT_ALARM", list.Single(p => p.Name.EndsWith("EXACT_ALARM")).Description);
    }

    [Fact]
    public void OtherAppsPermissions_StayVisible_LauncherShortcutIsKnown()
    {
        var list = Permissions.Describe(
            ["de.szalkowski.activitylauncher.permission.LAUNCH_ACTIVITY", "com.example.other.permission.READ", "com.android.launcher.permission.INSTALL_SHORTCUT"],
            new KeyStrings(),
            "de.szalkowski.activitylauncher");

        Assert.Equal(
            [("com.android.launcher.permission.INSTALL_SHORTCUT", "Perm_INSTALL_SHORTCUT"), ("com.example.other.permission.READ", "PermOther")],
            list.Select(p => (p.Name, p.Description)));
    }

    [Fact]
    public void LibraryTile_IsNamedByItsLabel() =>
        Assert.Equal("Notally", new PackageTile("com.omgodse.notally", "Notally", "6.2 (57)").ToString());
}
