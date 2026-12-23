using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// An app's shortcut on the desktop (ADR 0243): offered at the first
/// install and changed on the app's page. sysd makes and removes the file.
/// </summary>
public sealed class DesktopShortcutTests
{
    private const string Package = "com.example.app";
    private static readonly KeyStrings Strings = new();

    private static FakeSysd Sysd(List<bool> asked, ulong installed = 0, bool available = true, bool refuses = false)
    {
        var present = false;
        return TestServices.PackageSysd([TestServices.Info(Package)], (id, req) =>
        {
            switch (req.Kind)
            {
                case SysdWire.Kind.InspectPackage:
                    return TestWire.Encode(new SysdResponse.Details(new PackageDetails(
                        Package, 7, "1.2", "Example", 21, 34, "ab", 2, [], [], string.Empty, installed, string.Empty, [])), id);
                case SysdWire.Kind.BeginInstall:
                    return TestWire.Encode(new SysdResponse.InstallBegun(1), id);
                case SysdWire.Kind.WaitInstall:
                    return TestWire.Encode(new SysdResponse.Installed(new InstallOutcome(Package, 7, "1.2", installed != 0, CompileStatus.Compiled, string.Empty, 1)), id);
                case SysdWire.Kind.SetDesktopShortcut when refuses:
                    asked.Add(req.Allowed);
                    return TestWire.Encode(new SysdResponse.Error(SysdErrorCode.Internal, "full"), id);
                case SysdWire.Kind.SetDesktopShortcut:
                    asked.Add(req.Allowed);
                    present = available && req.Allowed;
                    return TestWire.Encode(new SysdResponse.DesktopShortcut(new(available, present)), id);
                case SysdWire.Kind.GetDesktopShortcut:
                    return TestWire.Encode(new SysdResponse.DesktopShortcut(new(available, present)), id);
                default:
                    return null;
            }
        });
    }

    private static async Task<InstallViewModel> InstallAsync(FakeSysd sysd, bool? adds)
    {
        var vm = new InstallViewModel(@"C:\x\app.apk", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, "en-US");
        await vm.InspectAsync();
        if (adds is { } a)
        {
            vm.AddsToDesktop = a;
        }

        await vm.InstallAsync();
        Assert.Equal(InstallStage.Done, vm.Stage);
        return vm;
    }

    private static AppPageViewModel Page(FakeSysd sysd) =>
        new(Package, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage());

    [Theory]
    [InlineData(null, 0)]
    [InlineData(false, 0)]
    [InlineData(true, 1)]
    public async Task AFirstInstall_AddsItOnlyWhenAsked(bool? adds, int requests)
    {
        var asked = new List<bool>();
        await using var sysd = Sysd(asked);
        var vm = await InstallAsync(sysd, adds);
        Assert.True(vm.AsksDesktop);
        Assert.Equal(Enumerable.Repeat(true, requests), asked);
        Assert.DoesNotContain("InstallDesktopFailed", vm.StatusText, StringComparison.Ordinal);
    }

    [Fact]
    public async Task AnUpdate_DoesNotAsk()
    {
        var asked = new List<bool>();
        await using var sysd = Sysd(asked, installed: 6);
        var vm = await InstallAsync(sysd, true);
        Assert.False(vm.AsksDesktop);
        Assert.Empty(asked);
    }

    [Theory]
    [InlineData(true, true)]
    [InlineData(false, false)]
    public async Task AShortcutThatWasNotMade_IsToldWithTheResult(bool available, bool refuses)
    {
        await using var sysd = Sysd([], available: available, refuses: refuses);
        var vm = await InstallAsync(sysd, true);
        Assert.Contains("InstallDesktopFailed", vm.StatusText, StringComparison.Ordinal);
    }

    [Fact]
    public async Task TheAppPage_AddsAndRemovesIt()
    {
        var asked = new List<bool>();
        await using var sysd = Sysd(asked);
        var vm = Page(sysd);
        await vm.LoadAsync();
        Assert.True(vm.ShowsDesktopShortcut && vm.CanChangeDesktopShortcut);
        Assert.Equal("AppDesktopAdd", vm.DesktopShortcutText);
        await vm.ToggleDesktopShortcutAsync();
        Assert.Equal("AppDesktopRemove", vm.DesktopShortcutText);
        await vm.ToggleDesktopShortcutAsync();
        Assert.Equal("AppDesktopAdd", vm.DesktopShortcutText);
        Assert.Equal([true, false], asked);
    }

    [Fact]
    public async Task TheAppPage_SaysThatAChangeFailed()
    {
        await using var sysd = Sysd([], refuses: true);
        var vm = Page(sysd);
        await vm.LoadAsync();
        await vm.ToggleDesktopShortcutAsync();
        Assert.Equal("AppDesktopFailedTitle", vm.Notice?.Title);
        Assert.Equal("AppDesktopAdd", vm.DesktopShortcutText);
        Assert.True(vm.CanChangeDesktopShortcut);
    }

    [Fact]
    public async Task TheAppPage_HidesTheButton_WithoutALauncherOrWithAnOlderSysd()
    {
        await using var none = Sysd([], available: false);
        await using var old = TestServices.PackageSysd([TestServices.Info(Package)]);
        foreach (var sysd in new[] { none, old })
        {
            var vm = Page(sysd);
            await vm.LoadAsync();
            Assert.False(vm.ShowsDesktopShortcut);
        }
    }
}
