using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>The permissions the user turns on and off on the app's page (ADR 0203); sysd keeps and applies them.</summary>
public sealed class PermissionSettingTests : IDisposable
{
    private readonly string _dir = Path.Combine(Path.GetTempPath(), "andruna-tests-permissions-" + Guid.NewGuid().ToString("N"));

    private const string Package = "com.example.app";
    private const string Location = "android.permission-group.LOCATION";
    private const string Overlay = "android.permission.SYSTEM_ALERT_WINDOW";
    private static readonly KeyStrings Strings = new();

    private static FakeSysd Sysd(List<(string, bool)> asked, bool refuses = false)
    {
        var state = new Dictionary<string, PermissionState>
        {
            ["android.permission-group.MICROPHONE"] = PermissionState.Once,
            [Location] = PermissionState.Off,
            [Overlay] = PermissionState.On,
            ["android.permission-group.LATER"] = PermissionState.On,
        };
        return TestServices.PackageSysd([TestServices.Info(Package)], (id, req) =>
        {
            byte[] State() => TestWire.Encode(new SysdResponse.Permissions([.. state.Select(s => new PermissionSetting(s.Key, s.Value))]), id);
            switch (req.Kind)
            {
                case SysdWire.Kind.InspectPackage:
                    return TestWire.Encode(new SysdResponse.Details(new PackageDetails(
                        Package, 7, "1.2", "Example", 21, 34, "ab", 2,
                        ["android.permission.INTERNET", "android.permission.RECORD_AUDIO", "android.permission.ACCESS_FINE_LOCATION", Overlay],
                        [], string.Empty, 7, string.Empty)), id);
                case SysdWire.Kind.GetPermissions:
                    return State();
                case SysdWire.Kind.SetPermission:
                    asked.Add((req.Permission!, req.Allowed));
                    if (refuses)
                    {
                        return TestWire.Encode(new SysdResponse.Error(SysdErrorCode.NotPermitted, "no"), id);
                    }

                    state[req.Permission!] = req.Allowed ? PermissionState.On : PermissionState.Off;
                    return State();
                default:
                    return null;
            }
        });
    }

    public void Dispose()
    {
        if (Directory.Exists(_dir))
        {
            Directory.Delete(_dir, recursive: true);
        }
    }

    private async Task<AppPageViewModel> Page(FakeSysd sysd)
    {
        // sysd reads the permissions from the installed files.
        var paths = new AndrunaPaths(_dir);
        Directory.CreateDirectory(paths.AppDir(Package));
        File.WriteAllText(Path.Combine(paths.AppDir(Package), "base.apk"), "x");
        var vm = new AppPageViewModel(Package, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage(paths));
        await vm.LoadAsync();
        return vm;
    }

    /// <summary>The contacts have one switch, which says when Windows turns them off (ADR 0231).</summary>
    [Fact]
    public void Contacts_HaveASwitchThatSaysWhenWindowsIsOff()
    {
        const string Contacts = "android.permission-group.CONTACTS";
        var off = Permissions.Toggles([new PermissionSetting(Contacts, PermissionState.OnButOffInWindows)], Strings);
        Assert.Equal([new PermissionToggle(Contacts, "PermGroupContacts", "PermissionOffInWindows", true)], off);
        Assert.True(Permissions.IsToggled("android.permission.READ_CONTACTS", off));
        Assert.True(Permissions.IsToggled("android.permission.WRITE_CONTACTS", off));
        var on = Permissions.Toggles([new PermissionSetting(Contacts, PermissionState.On)], Strings);
        Assert.Equal(string.Empty, Assert.Single(on).Note);
    }

    /// <summary>A permission another app declares is shown by its name (ADR 0196); an unknown one of Android's is not.</summary>
    [Fact]
    public void APermissionAnotherAppDeclares_HasASwitch()
    {
        const string Read = "org.example.owner.permission.READ";
        var toggles = Permissions.Toggles(
            [new PermissionSetting(Read, PermissionState.On), new PermissionSetting("android.permission-group.NEWER", PermissionState.On)],
            Strings);
        Assert.Equal([new PermissionToggle(Read, "PermDeclared:\u2068" + Read + "\u2069", string.Empty, true)], toggles);
        Assert.True(Permissions.IsToggled(Read, toggles));
    }

    [Fact]
    public async Task TheAppPage_TurnsPermissionsOnAndOff()
    {
        var asked = new List<(string, bool)>();
        await using var sysd = Sysd(asked);
        var vm = await Page(sysd);

        // A permission of a newer sysd without a text here is left out.
        Assert.Equal(
            [
                new PermissionToggle("android.permission-group.MICROPHONE", "Perm_RECORD_AUDIO", "PermissionOnlyThisTime", true),
                new PermissionToggle(Location, "PermGroupLocation", string.Empty, false),
                new PermissionToggle(Overlay, "Perm_SYSTEM_ALERT_WINDOW", string.Empty, true),
            ],
            vm.PermissionToggles);
        // What has a switch is not listed a second time.
        Assert.Equal("Perm_INTERNET", Assert.Single(vm.PermissionList).Description);

        await vm.SetPermissionAsync(Location, true);
        await vm.SetPermissionAsync(Location, true);
        await vm.SetPermissionAsync(Overlay, false);
        Assert.Equal([(Location, true), (Overlay, false)], asked);
        Assert.Equal([true, true, false], vm.PermissionToggles.Select(t => t.IsOn));
        Assert.Null(vm.Notice);
    }

    [Fact]
    public async Task ARefusedChange_IsToldAndTheSwitchGoesBack()
    {
        await using var sysd = Sysd([], refuses: true);
        var vm = await Page(sysd);
        var before = vm.PermissionToggles;
        var raised = 0;
        vm.PropertyChanged += (_, e) => raised += e.PropertyName == nameof(vm.PermissionToggles) ? 1 : 0;
        await vm.SetPermissionAsync(Location, true);
        Assert.Equal("AppInstallerFailedTitle", vm.Notice?.Title);
        Assert.Equal(before, vm.PermissionToggles);
        Assert.Equal(1, raised);
    }
}
